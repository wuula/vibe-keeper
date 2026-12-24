//! Codex `[tui].terminal_title` thread-id item (ADR0358).
//!
//! Reads and, only on explicit user request, edits exactly one key of the user's Codex
//! `config.toml`. Other content (including comments and secrets) is never logged or copied.
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};

/// Largest config file Vibe will parse; bigger files are reported unavailable.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
/// Official Codex 0.169 default title items, with the thread id first.
const DEFAULT_ITEMS: [&str; 3] = ["thread-id", "activity", "project-name"];
const THREAD_ID: &str = "thread-id";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexTitleConfigState {
    /// `terminal_title` includes `thread-id`.
    Configured,
    /// The key is absent or lacks the item and can be edited safely.
    Missing,
    /// Unreadable, unsafe or unexpected shape; only manual configuration is offered.
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexTitleConfig {
    pub state: CodexTitleConfigState,
    /// Content digest used as compare-and-swap token (`absent` when the file does not exist).
    pub revision: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CodexTitleConfigError {
    #[error("Codex config changed")]
    Conflict,
    #[error("Codex config cannot be edited safely")]
    Unavailable,
}

/// Path of the native Codex config inside one Home.
#[must_use]
pub fn codex_config_path(home: &Path) -> PathBuf {
    home.join("config.toml")
}

fn read(path: &Path) -> Result<Option<Vec<u8>>, CodexTitleConfigError> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(CodexTitleConfigError::Unavailable),
        Ok(metadata) => {
            if !metadata.is_file() || metadata.len() > MAX_CONFIG_BYTES {
                return Err(CodexTitleConfigError::Unavailable);
            }
            fs::read(path)
                .map(Some)
                .map_err(|_| CodexTitleConfigError::Unavailable)
        }
    }
}

fn revision(bytes: Option<&[u8]>) -> String {
    bytes.map_or_else(
        || "absent".to_owned(),
        |bytes| format!("{:x}", Sha256::digest(bytes)),
    )
}

/// Classifies the document. `Ok(None)` means already configured.
fn edited(bytes: Option<&[u8]>) -> Result<Option<String>, CodexTitleConfigError> {
    let text = match bytes {
        None => String::new(),
        Some(bytes) => std::str::from_utf8(bytes)
            .map_err(|_| CodexTitleConfigError::Unavailable)?
            .to_owned(),
    };
    let mut document = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|_| CodexTitleConfigError::Unavailable)?;
    let tui = document
        .entry("tui")
        .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()));
    let table = tui
        .as_table_like_mut()
        .ok_or(CodexTitleConfigError::Unavailable)?;
    match table.get_mut("terminal_title") {
        None => {
            let mut items = toml_edit::Array::new();
            for item in DEFAULT_ITEMS {
                items.push(item);
            }
            table.insert("terminal_title", toml_edit::value(items));
        }
        Some(item) => {
            let items = item
                .as_array_mut()
                .ok_or(CodexTitleConfigError::Unavailable)?;
            if items.iter().any(|v| v.as_str().is_none()) {
                return Err(CodexTitleConfigError::Unavailable);
            }
            if items.iter().any(|v| v.as_str() == Some(THREAD_ID)) {
                return Ok(None);
            }
            items.insert(0, THREAD_ID);
            // Only this one array is re-spaced; the rest of the document keeps its decor.
            items.fmt();
        }
    }
    Ok(Some(document.to_string()))
}

/// Reports whether this Home's Codex writes the thread id into the terminal title.
#[must_use]
pub fn codex_title_config(home: &Path) -> CodexTitleConfig {
    let path = codex_config_path(home);
    let (state, revision) = match read(&path) {
        Err(_) => (CodexTitleConfigState::Unavailable, String::new()),
        Ok(bytes) => {
            let state = match edited(bytes.as_deref()) {
                Ok(None) => CodexTitleConfigState::Configured,
                Ok(Some(_)) => CodexTitleConfigState::Missing,
                Err(_) => CodexTitleConfigState::Unavailable,
            };
            (state, revision(bytes.as_deref()))
        }
    };
    CodexTitleConfig {
        state,
        revision,
        path,
    }
}

/// Adds only the `thread-id` title item, if the file still matches `expected_revision`.
///
/// # Errors
/// `Conflict` when the file changed since it was read; `Unavailable` for unsafe paths,
/// unexpected shapes or write failures. The original file is never partially written.
pub fn enable_codex_title_thread_id(
    home: &Path,
    expected_revision: &str,
) -> Result<CodexTitleConfig, CodexTitleConfigError> {
    let path = codex_config_path(home);
    let bytes = read(&path)?;
    if revision(bytes.as_deref()) != expected_revision {
        return Err(CodexTitleConfigError::Conflict);
    }
    if let Some(text) = edited(bytes.as_deref())? {
        let parent = path.parent().ok_or(CodexTitleConfigError::Unavailable)?;
        let metadata =
            fs::symlink_metadata(parent).map_err(|_| CodexTitleConfigError::Unavailable)?;
        if !metadata.is_dir() {
            return Err(CodexTitleConfigError::Unavailable);
        }
        let mut temporary = tempfile_in(parent)?;
        temporary
            .1
            .write_all(text.as_bytes())
            .and_then(|()| temporary.1.sync_all())
            .map_err(|_| CodexTitleConfigError::Unavailable)?;
        #[cfg(unix)]
        if let Some(existing) = bytes.as_ref().and(fs::metadata(&path).ok()) {
            let _ = fs::set_permissions(&temporary.0, existing.permissions());
        }
        // Recheck immediately before the atomic replace; a concurrent edit is never overwritten.
        if revision(read(&path)?.as_deref()) != expected_revision {
            let _ = fs::remove_file(&temporary.0);
            return Err(CodexTitleConfigError::Conflict);
        }
        fs::rename(&temporary.0, &path).map_err(|_| {
            let _ = fs::remove_file(&temporary.0);
            CodexTitleConfigError::Unavailable
        })?;
    }
    Ok(codex_title_config(home))
}

fn tempfile_in(parent: &Path) -> Result<(PathBuf, fs::File), CodexTitleConfigError> {
    for _ in 0..8 {
        let candidate = parent.join(format!(".config.toml.vibe-{}", uuid::Uuid::new_v4()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        if let Ok(file) = options.open(&candidate) {
            return Ok((candidate, file));
        }
    }
    Err(CodexTitleConfigError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(content: Option<&str>) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        if let Some(content) = content {
            fs::write(root.path().join("config.toml"), content).unwrap();
        }
        root
    }

    #[test]
    fn missing_key_gets_default_items_and_keeps_comments_and_other_keys() {
        let root = home(Some(
            "# mine\nmodel = \"x\" # keep\n\n[tui]\nanimations = false\n",
        ));
        let status = codex_title_config(root.path());
        assert_eq!(status.state, CodexTitleConfigState::Missing);
        let after = enable_codex_title_thread_id(root.path(), &status.revision).unwrap();
        assert_eq!(after.state, CodexTitleConfigState::Configured);
        let text = fs::read_to_string(root.path().join("config.toml")).unwrap();
        assert!(text.starts_with("# mine\nmodel = \"x\" # keep\n"));
        assert!(text.contains("animations = false"));
        assert!(text.contains(r#"terminal_title = ["thread-id", "activity", "project-name"]"#));
    }

    #[test]
    fn existing_items_get_only_a_leading_thread_id_and_configured_is_a_no_op() {
        let root = home(Some(
            "[tui]\nterminal_title = [\"activity\", \"thread-name\"]\n",
        ));
        let status = codex_title_config(root.path());
        enable_codex_title_thread_id(root.path(), &status.revision).unwrap();
        let text = fs::read_to_string(root.path().join("config.toml")).unwrap();
        assert!(text.contains(r#"terminal_title = ["thread-id", "activity", "thread-name"]"#));
        let again = codex_title_config(root.path());
        assert_eq!(again.state, CodexTitleConfigState::Configured);
        enable_codex_title_thread_id(root.path(), &again.revision).unwrap();
        assert_eq!(
            fs::read_to_string(root.path().join("config.toml")).unwrap(),
            text
        );
    }

    #[test]
    fn absent_file_is_created_and_concurrent_change_is_a_conflict() {
        let root = home(None);
        let status = codex_title_config(root.path());
        assert_eq!(
            (status.state, status.revision.as_str()),
            (CodexTitleConfigState::Missing, "absent")
        );
        fs::write(root.path().join("config.toml"), "model = \"y\"\n").unwrap();
        assert_eq!(
            enable_codex_title_thread_id(root.path(), &status.revision),
            Err(CodexTitleConfigError::Conflict)
        );
        assert_eq!(
            fs::read_to_string(root.path().join("config.toml")).unwrap(),
            "model = \"y\"\n"
        );
        let fresh = codex_title_config(root.path());
        enable_codex_title_thread_id(root.path(), &fresh.revision).unwrap();
        assert_eq!(
            codex_title_config(root.path()).state,
            CodexTitleConfigState::Configured
        );
    }

    #[test]
    fn unexpected_shapes_invalid_toml_and_links_are_unavailable_and_untouched() {
        for content in [
            "tui = 3\n",
            "[tui]\nterminal_title = \"x\"\n",
            "[tui]\nterminal_title = [1]\n",
            "not toml = = \n",
        ] {
            let root = home(Some(content));
            let status = codex_title_config(root.path());
            assert_eq!(
                status.state,
                CodexTitleConfigState::Unavailable,
                "{content}"
            );
            assert!(enable_codex_title_thread_id(root.path(), &status.revision).is_err());
            assert_eq!(
                fs::read_to_string(root.path().join("config.toml")).unwrap(),
                content
            );
        }
        #[cfg(unix)]
        {
            let root = home(None);
            let target = root.path().join("real.toml");
            fs::write(&target, "").unwrap();
            std::os::unix::fs::symlink(&target, root.path().join("config.toml")).unwrap();
            assert_eq!(
                codex_title_config(root.path()).state,
                CodexTitleConfigState::Unavailable
            );
        }
    }
}
