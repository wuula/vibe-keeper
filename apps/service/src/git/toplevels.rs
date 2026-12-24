//! ADR0513: repository top levels of session directories, for grouping the session list only.
//! File-system reads only (no Git process): look for `.git` in the path and each ancestor.
use super::{ApiError, invalid_request};
use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
};
use vibe_protocol::{GIT_TOPLEVELS_MAX, GitToplevels};

const PATH_MAX_BYTES: usize = 4096;

pub(super) async fn resolve(paths: Vec<String>) -> Result<GitToplevels, ApiError> {
    validate(&paths)?;
    let home = std::env::home_dir().filter(|home| home.is_absolute());
    tokio::task::spawn_blocking(move || toplevels(&paths, home.as_deref()))
        .await
        .map_err(|_| super::internal_error())
}

fn validate(paths: &[String]) -> Result<(), ApiError> {
    if paths.len() > GIT_TOPLEVELS_MAX {
        return Err(invalid_request("too many paths"));
    }
    let valid = |path: &String| {
        !path.is_empty()
            && path.len() <= PATH_MAX_BYTES
            && !path.chars().any(char::is_control)
            && Path::new(path).is_absolute()
            // `Path::components` drops inner `.` parts, so check the text itself.
            && path
                .split(['/', '\\'])
                .all(|part| part != "." && part != "..")
    };
    if paths.iter().all(valid) {
        Ok(())
    } else {
        Err(invalid_request("invalid session path"))
    }
}

/// Never treats `home` or a file system root as a repository: a dotfiles repository in the home
/// directory would otherwise swallow every session.
pub(super) fn toplevels(paths: &[String], home: Option<&Path>) -> GitToplevels {
    let mut known: HashMap<PathBuf, bool> = HashMap::new();
    let mut is_repo = |directory: &Path| {
        *known
            .entry(directory.to_path_buf())
            .or_insert_with(|| has_git(directory))
    };
    let toplevels = paths
        .iter()
        .map(|path| {
            Path::new(path)
                .ancestors()
                .take_while(|directory| directory.parent().is_some() && Some(*directory) != home)
                .find(|directory| is_repo(directory))
                .and_then(|directory| directory.to_str().map(str::to_owned))
        })
        .collect();
    GitToplevels { toplevels }
}

/// A `.git` directory holding `HEAD`, or a `.git` file (worktree, submodule) naming its Git
/// directory. A `.git` symbolic link is not followed.
fn has_git(directory: &Path) -> bool {
    let dot_git = directory.join(".git");
    let Ok(metadata) = std::fs::symlink_metadata(&dot_git) else {
        return false;
    };
    if metadata.is_dir() {
        return dot_git.join("HEAD").is_file();
    }
    if !metadata.is_file() {
        return false;
    }
    let mut head = [0u8; 7];
    std::fs::File::open(&dot_git)
        .and_then(|mut file| file.read_exact(&mut head))
        .is_ok_and(|()| &head == b"gitdir:")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(path: &Path) -> String {
        path.to_str().expect("utf-8 path").to_owned()
    }

    #[test]
    fn finds_the_enclosing_repository_and_stops_at_home() {
        let temp = tempfile::tempdir().expect("temp");
        let home = temp.path().join("home");
        let repo = home.join("work/repo");
        std::fs::create_dir_all(repo.join(".git")).expect("git dir");
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").expect("head");
        std::fs::create_dir_all(repo.join("apps/web")).expect("subdir");
        let worktree = home.join("work/linked");
        std::fs::create_dir_all(&worktree).expect("worktree");
        std::fs::write(worktree.join(".git"), "gitdir: /elsewhere\n").expect("git file");
        let fake = home.join("work/fake");
        std::fs::create_dir_all(fake.join(".git")).expect("fake git dir without HEAD");
        let plain = home.join("notes/today");
        std::fs::create_dir_all(&plain).expect("plain");
        // A dotfiles repository in home is never a group.
        std::fs::create_dir_all(home.join(".git")).expect("home git");
        std::fs::write(home.join(".git/HEAD"), "ref: refs/heads/main\n").expect("home head");

        let paths = [
            text(&repo),
            text(&repo.join("apps/web")),
            text(&repo.join("missing/later")),
            text(&worktree.join("src")),
            text(&fake),
            text(&plain),
            text(&home),
        ];
        let result = toplevels(&paths, Some(&home));
        assert_eq!(
            result.toplevels,
            vec![
                Some(text(&repo)),
                Some(text(&repo)),
                Some(text(&repo)),
                Some(text(&worktree)),
                None,
                None,
                None,
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_a_git_symlink() {
        let temp = tempfile::tempdir().expect("temp");
        let real = temp.path().join("real");
        std::fs::create_dir_all(real.join(".git")).expect("git dir");
        std::fs::write(real.join(".git/HEAD"), "ref: refs/heads/main\n").expect("head");
        let linked = temp.path().join("linked");
        std::fs::create_dir_all(&linked).expect("linked");
        std::os::unix::fs::symlink(real.join(".git"), linked.join(".git")).expect("symlink");
        let result = toplevels(&[text(&linked)], None);
        assert_eq!(result.toplevels, vec![None]);
    }

    #[test]
    fn rejects_relative_dotted_and_too_many_paths() {
        let absolute = text(&std::env::temp_dir());
        assert!(validate(std::slice::from_ref(&absolute)).is_ok());
        assert!(validate(&[]).is_ok());
        for bad in ["relative/dir", "", "/a/../b", "/a/./b", "/a\nb"] {
            assert!(validate(&[bad.to_owned()]).is_err(), "{bad:?}");
        }
        assert!(validate(&vec![absolute; GIT_TOPLEVELS_MAX + 1]).is_err());
    }
}
