//! Read-only Git diffs: literal arguments, no network/hooks/filters, bounded IO.
use std::path::{Component, Path, PathBuf};
use tokio::io::AsyncReadExt;
use vibe_protocol::{GitChangedFile, GitDiff};

const LIMIT: usize = 256 * 1024;
#[derive(Debug, Clone, Copy, thiserror::Error)]
pub enum GitWorkspaceError {
    #[error("invalid Git workspace request")]
    Invalid,
    #[error("Git repository or operation unavailable")]
    Unavailable,
    #[error("Git changed file unavailable")]
    Stale,
    #[error("Git read timed out")]
    Unknown,
}
type Result<T> = std::result::Result<T, GitWorkspaceError>;

fn directory(path: &Path) -> Result<PathBuf> {
    crate::git_exec::git_directory(path).map_err(|error| match error {
        crate::GitExecError::Invalid => GitWorkspaceError::Invalid,
        _ => GitWorkspaceError::Unavailable,
    })
}

/// Hardened read through the shared executor (ADR0453); `status`/`diff` also neutralize
/// configured filters. Rename detection stays off so the scoped list matches ADR0323.
async fn read(
    root: &Path,
    hooks: &Path,
    args: &[&str],
    allow_one: bool,
) -> Result<(Vec<u8>, bool)> {
    let filters = matches!(args.first(), Some(&"status" | &"diff"));
    let mut full = vec!["-c", "status.renames=false"];
    full.extend_from_slice(args);
    let output = crate::git_exec::run_legacy_read(root, hooks, &full, filters)
        .await
        .map_err(|error| match error {
            crate::GitExecError::TimedOut => GitWorkspaceError::Unknown,
            _ => GitWorkspaceError::Unavailable,
        })?;
    if !(output.success() || allow_one && output.code == Some(1)) {
        return Err(GitWorkspaceError::Unavailable);
    }
    Ok((output.stdout, output.stdout_truncated))
}

fn object_id(bytes: Vec<u8>, truncated: bool) -> Result<String> {
    let head = String::from_utf8(bytes)
        .map_err(|_| GitWorkspaceError::Unavailable)?
        .trim()
        .to_owned();
    if truncated || !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(GitWorkspaceError::Unavailable);
    }
    Ok(head)
}

async fn diff_base(root: &Path, hooks: &Path) -> Result<String> {
    let (bytes, truncated) = read(
        root,
        hooks,
        &["rev-parse", "--verify", "--quiet", "HEAD"],
        true,
    )
    .await?;
    if !bytes.is_empty() || truncated {
        return object_id(bytes, truncated);
    }
    // No first commit yet: compare the current worktree against an empty tree.
    // Hash without -w so this read never writes an object or assumes SHA-1.
    let (bytes, truncated) = read(
        root,
        hooks,
        &["hash-object", "-t", "tree", "--stdin"],
        false,
    )
    .await?;
    object_id(bytes, truncated)
}
async fn root(path: &Path, hooks: &Path) -> Result<PathBuf> {
    let (bytes, truncated) = read(path, hooks, &["rev-parse", "--show-toplevel"], false).await?;
    let text = String::from_utf8(bytes).map_err(|_| GitWorkspaceError::Unavailable)?;
    if truncated {
        return Err(GitWorkspaceError::Unavailable);
    }
    directory(Path::new(text.trim_end_matches(['\r', '\n'])))
}

/// Reads scoped changed paths and an optional bounded patch. No automatic file reads.
/// # Errors
/// Rejects invalid targets, unsafe paths, unavailable Git, and exceeded command budgets.
pub async fn git_diff(workspace: &Path, relative: Option<&str>) -> Result<GitDiff> {
    // Shares the workbench read slots; waits briefly instead of failing when they are busy.
    let _slot = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::git_exec::READ_SLOTS.acquire(),
    )
    .await
    .map_err(|_| GitWorkspaceError::Unavailable)?
    .map_err(|_| GitWorkspaceError::Unavailable)?;
    let directory = directory(workspace)?;
    let hooks = tempfile::tempdir().map_err(|_| GitWorkspaceError::Unavailable)?;
    let root = root(&directory, hooks.path()).await?;
    // Keep scope exactly equal to the already authorized directory.
    let prefix = directory
        .strip_prefix(&root)
        .map_err(|_| GitWorkspaceError::Invalid)?;
    let (bytes, mut truncated) = read(
        &directory,
        hooks.path(),
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--",
            ".",
        ],
        false,
    )
    .await?;
    let mut files = Vec::new();
    for raw in bytes.split_inclusive(|b| *b == 0) {
        if raw.last() != Some(&0) {
            truncated = true;
            break;
        }
        let raw = std::str::from_utf8(&raw[..raw.len() - 1])
            .map_err(|_| GitWorkspaceError::Unavailable)?;
        if raw.len() < 4 {
            continue;
        }
        let name = Path::new(&raw[3..])
            .strip_prefix(prefix)
            .map_err(|_| GitWorkspaceError::Unavailable)?;
        let name = name
            .to_str()
            .ok_or(GitWorkspaceError::Unavailable)?
            .replace('\\', "/");
        if name.chars().any(char::is_control) {
            continue;
        }
        if files.len() == 256 {
            truncated = true;
            break;
        }
        files.push(GitChangedFile {
            path: name,
            status: raw[..2].into(),
        });
    }
    let mut patch = String::new();
    if let Some(relative) = relative {
        let entry = files
            .iter()
            .find(|file| file.path == relative)
            .ok_or(GitWorkspaceError::Stale)?;
        let candidate = diff_file(&directory, relative)?;
        if entry.status == "??" {
            let (text, cut) = untracked_content(&directory, relative, &candidate).await?;
            patch = text;
            truncated |= cut;
        } else {
            let base = diff_base(&directory, hooks.path()).await?;
            let args = [
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--relative",
                "--no-color",
                &base,
                "--",
                relative,
            ];
            let (bytes, cut) = read(&directory, hooks.path(), &args, false).await?;
            let (text, encoding_cut) = bounded_text(&bytes);
            truncated |= cut || encoding_cut;
            patch = text;
        }
    }
    Ok(GitDiff {
        root: directory,
        files,
        patch,
        truncated,
    })
}

fn diff_file(directory: &Path, relative: &str) -> Result<PathBuf> {
    if relative.len() > 32768
        || relative.contains(['\\', ':'])
        || relative.chars().any(char::is_control)
        || Path::new(relative)
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(GitWorkspaceError::Invalid);
    }
    // A deleted subtree has no leaf/parent to inspect. Validate the nearest existing
    // ancestor and every component above it, still rejecting links and path escapes.
    let candidate = directory.join(relative);
    let mut existing = Path::new(relative);
    loop {
        match std::fs::symlink_metadata(directory.join(existing)) {
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                existing = existing.parent().ok_or(GitWorkspaceError::Invalid)?;
            }
            Err(_) => return Err(GitWorkspaceError::Invalid),
        }
    }
    crate::workspace_file_path(
        directory,
        existing.to_str().ok_or(GitWorkspaceError::Invalid)?,
    )
    .map_err(|_| GitWorkspaceError::Invalid)?;
    Ok(candidate)
}

async fn untracked_content(
    directory: &Path,
    relative: &str,
    candidate: &Path,
) -> Result<(String, bool)> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let file = options
        .open(candidate)
        .map_err(|_| GitWorkspaceError::Unavailable)?;
    crate::workspace_file_path(directory, relative).map_err(|_| GitWorkspaceError::Invalid)?;
    let file = tokio::fs::File::from_std(file);
    if !file
        .metadata()
        .await
        .map_err(|_| GitWorkspaceError::Unavailable)?
        .is_file()
    {
        return Err(GitWorkspaceError::Invalid);
    }
    let mut bytes = Vec::new();
    file.take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| GitWorkspaceError::Unavailable)?;
    let mut truncated = bytes.len() > LIMIT;
    bytes.truncate(LIMIT);
    let content = if bytes.contains(&0) {
        "Binary file\n".into()
    } else {
        let (text, encoding_cut) = bounded_text(&bytes);
        truncated |= encoding_cut;
        text
    };
    Ok((content, truncated))
}

fn bounded_text(bytes: &[u8]) -> (String, bool) {
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    let truncated = text.len() > LIMIT;
    if truncated {
        let mut end = LIMIT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    (text, truncated)
}

#[cfg(test)]
mod tests;
