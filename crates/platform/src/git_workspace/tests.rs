use super::*;
use std::process::Command as StdCommand;

fn git(repo: &Path, args: &[&str]) -> String {
    let output = StdCommand::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", repo.join("absent-global-config"))
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "fixture Git failed");
    String::from_utf8(output.stdout).unwrap().trim().into()
}
fn repository() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().canonicalize().unwrap().join("repository");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("file.txt"), "original\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "fixture"]);
    (temp, repo)
}

#[tokio::test]
async fn diff_is_on_demand_scoped_bounded_and_keeps_staged_and_untracked_changes() {
    let (_temp, repo) = repository();
    std::fs::write(repo.join("file.txt"), "staged\n").unwrap();
    git(&repo, &["add", "."]);
    std::fs::write(repo.join("file.txt"), "final\n").unwrap();
    std::fs::write(repo.join("new.txt"), "new content\n").unwrap();
    let list = git_diff(&repo, None).await.unwrap();
    assert_eq!(list.files.len(), 2);
    assert!(list.patch.is_empty());
    let diff = git_diff(&repo, Some("file.txt")).await.unwrap();
    assert!(diff.patch.contains("-original") && diff.patch.contains("+final"));
    assert_eq!(
        git_diff(&repo, Some("new.txt")).await.unwrap().patch,
        "new content\n"
    );
    assert!(git_diff(&repo, Some("../outside")).await.is_err());
    std::fs::write(repo.join("new.txt"), vec![b'a'; LIMIT + 100]).unwrap();
    let large = git_diff(&repo, Some("new.txt")).await.unwrap();
    assert!(large.truncated);
    assert_eq!(large.patch.len(), LIMIT);
    std::fs::write(repo.join("new.txt"), vec![0xff; LIMIT]).unwrap();
    let invalid_encoding = git_diff(&repo, Some("new.txt")).await.unwrap();
    assert!(invalid_encoding.truncated);
    assert!(invalid_encoding.patch.len() <= LIMIT);
    std::fs::create_dir(repo.join("sub")).unwrap();
    std::fs::write(repo.join("sub/nested"), "sub\n").unwrap();
    let nested = git_diff(&repo.join("sub"), None).await.unwrap();
    assert_eq!(nested.files.len(), 1);
    assert_eq!(nested.files[0].path, "nested");
}

#[tokio::test]
async fn diff_handles_binary_files_and_deleted_parent_directories() {
    let (_temp, repo) = repository();
    std::fs::create_dir_all(repo.join("nested/deep")).unwrap();
    std::fs::write(repo.join("nested/deep/deleted.txt"), "deleted content\n").unwrap();
    std::fs::write(repo.join("binary.dat"), b"old\0bytes").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "more files"]);
    std::fs::remove_dir_all(repo.join("nested")).unwrap();
    std::fs::write(repo.join("binary.dat"), b"new\0bytes").unwrap();
    std::fs::write(repo.join("untracked.dat"), b"untracked\0bytes").unwrap();
    assert!(
        git_diff(&repo, Some("binary.dat"))
            .await
            .unwrap()
            .patch
            .contains("Binary files")
    );
    assert_eq!(
        git_diff(&repo, Some("untracked.dat")).await.unwrap().patch,
        "Binary file\n"
    );
    assert!(
        git_diff(&repo, Some("nested/deep/deleted.txt"))
            .await
            .unwrap()
            .patch
            .contains("-deleted content")
    );
}

#[tokio::test]
async fn unborn_repository_diff_includes_changes_after_staging() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().canonicalize().unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("first.txt"), "staged\n").unwrap();
    git(&repo, &["add", "."]);
    std::fs::write(repo.join("first.txt"), "latest\n").unwrap();
    let diff = git_diff(&repo, Some("first.txt")).await.unwrap();
    assert!(diff.patch.contains("+latest"));
    assert!(!diff.patch.contains("+staged"));
}

#[cfg(unix)]
#[tokio::test]
async fn diff_never_runs_repository_hooks_or_filters_and_rejects_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let (_temp, repo) = repository();
    std::fs::write(repo.join(".gitattributes"), "file.txt filter=trap\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "attributes"]);
    let hook = repo.join(".git/hooks/post-checkout");
    std::fs::write(&hook, "#!/bin/sh\ntouch hook-executed\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(
        &repo,
        &["config", "filter.trap.smudge", "touch filter-executed; cat"],
    );
    git(
        &repo,
        &[
            "config",
            "filter.trap.process",
            "touch process-executed; exit 1",
        ],
    );
    git(&repo, &["config", "filter.trap.required", "true"]);
    std::fs::write(repo.join("file.txt"), "changed\n").unwrap();
    assert!(
        git_diff(&repo, Some("file.txt"))
            .await
            .unwrap()
            .patch
            .contains("+changed")
    );
    for name in ["hook-executed", "filter-executed", "process-executed"] {
        assert!(!repo.join(name).exists());
    }
    symlink(repo.parent().unwrap(), repo.join("outside-link")).unwrap();
    assert!(git_diff(&repo, Some("outside-link")).await.is_err());
}
