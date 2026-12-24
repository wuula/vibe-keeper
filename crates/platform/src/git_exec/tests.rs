use super::*;
use std::process::Command as StdCommand;

fn isolated() -> Vec<(OsString, OsString)> {
    vec![
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        (
            "GIT_CONFIG_GLOBAL".into(),
            "/nonexistent/vibe-keeper-test-config".into(),
        ),
    ]
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = StdCommand::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/nonexistent/vibe-keeper-test-config")
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "fixture Git failed: {args:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn repository() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().canonicalize().unwrap().join("repository");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Fixture"]);
    git(&repo, &["config", "user.email", "fixture@example.invalid"]);
    git(&repo, &["config", "commit.gpgSign", "false"]);
    std::fs::write(repo.join("file.txt"), "original\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "fixture"]);
    (temp, repo)
}

#[cfg(unix)]
fn hook(repo: &Path, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = repo.join(".git/hooks").join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn versions_parse_across_distributions() {
    assert_eq!(
        GitVersion::parse("git version 2.54.0 (Apple Git-157)\n"),
        Some(GitVersion::new(2, 54, 0))
    );
    assert_eq!(
        GitVersion::parse("git version 2.45.1.windows.1"),
        Some(GitVersion::new(2, 45, 1))
    );
    assert_eq!(
        GitVersion::parse("git version 2.39"),
        Some(GitVersion::new(2, 39, 0))
    );
    assert_eq!(
        GitVersion::parse("git version 2.43.0-rc1"),
        Some(GitVersion::new(2, 43, 0))
    );
    assert_eq!(GitVersion::parse("hg version 6"), None);
    assert_eq!(GitVersion::parse("git version x.y"), None);
    assert!(GitVersion::new(2, 39, 5).supports(GitVersion::WORKBENCH));
    assert!(!GitVersion::new(2, 39, 5).supports(GitVersion::MERGE_FILE_OBJECT_ID));
    assert!(!GitVersion::new(2, 37, 9).supports(GitVersion::WORKBENCH));
}

#[tokio::test]
async fn installed_git_version_is_probed() {
    let version = git_version().await.unwrap();
    assert!(version.major >= 2);
    assert_eq!(git_version().await.unwrap(), version);
}

#[tokio::test]
async fn commands_reject_unsafe_roots() {
    assert_eq!(
        GitCommand::new(GitAccess::Read, Path::new("relative")).unwrap_err(),
        GitExecError::Invalid
    );
    let (_temp, repo) = repository();
    // Joining onto a canonical Windows path already resolves `..`.
    #[cfg(unix)]
    assert_eq!(
        GitCommand::new(GitAccess::Read, &repo.join("../repository")).unwrap_err(),
        GitExecError::Invalid
    );
    assert_eq!(
        GitCommand::new(GitAccess::Read, &repo.join("missing")).unwrap_err(),
        GitExecError::Unavailable
    );
}

#[cfg(unix)]
#[tokio::test]
async fn reads_never_run_filters_or_hooks_and_bound_output() {
    let (temp, repo) = repository();
    let marker = temp.path().join("filter-ran");
    git(
        &repo,
        &[
            "config",
            "filter.spy.clean",
            &format!("touch {}; cat", marker.display()),
        ],
    );
    std::fs::write(repo.join(".gitattributes"), "*.txt filter=spy\n").unwrap();
    std::fs::write(repo.join("file.txt"), "changed\n").unwrap();
    let marker_hook = temp.path().join("hook-ran");
    hook(
        &repo,
        "post-index-change",
        &format!("touch {}", marker_hook.display()),
    );
    let status = run_git(GitCommand::new(GitAccess::Read, &repo).unwrap().args([
        "status",
        "--porcelain=v2",
        "-z",
    ]))
    .await
    .unwrap();
    assert!(status.success());
    assert!(String::from_utf8_lossy(&status.stdout).contains("file.txt"));
    let diff = run_git(
        GitCommand::new(GitAccess::Read, &repo)
            .unwrap()
            .args(["diff"]),
    )
    .await
    .unwrap();
    assert!(diff.success());
    assert!(!marker.exists(), "read ran a configured filter");
    assert!(!marker_hook.exists(), "read ran a repository hook");
    std::fs::write(repo.join("file.txt"), "x".repeat(10_000)).unwrap();
    let bounded = run_git(
        GitCommand::new(GitAccess::Read, &repo)
            .unwrap()
            .budget(GitBudget {
                stdout_bytes: 100,
                stderr_bytes: 0,
                timeout: Some(Duration::from_secs(10)),
            })
            .args(["diff"]),
    )
    .await
    .unwrap();
    assert!(bounded.stdout_truncated);
    assert_eq!(bounded.stdout.len(), 100);
}

#[cfg(unix)]
#[tokio::test]
async fn writes_run_hooks_with_supplied_environment_stdin_and_progress() {
    let (temp, repo) = repository();
    let marker = temp.path().join("pre-commit-env");
    hook(
        &repo,
        "pre-commit",
        &format!(
            "printf \"$VK_LOGIN_VALUE\" > {}; printf 'one\\rtwo\\nthree' >&2",
            marker.display()
        ),
    );
    std::fs::write(repo.join("file.txt"), "changed\n").unwrap();
    git(&repo, &["add", "file.txt"]);
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let output = run_git(
        GitCommand::new(GitAccess::Write, &repo)
            .unwrap()
            .environment(isolated())
            .environment([("VK_LOGIN_VALUE", "from-login-shell")])
            .progress(sender)
            .stdin(b"message from stdin\n".to_vec())
            .args(["commit", "-q", "-F", "-"]),
    )
    .await
    .unwrap();
    assert!(
        output.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap(),
        "from-login-shell"
    );
    assert_eq!(
        git(&repo, &["log", "-1", "--format=%s"]),
        "message from stdin"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("three"));
    let mut lines = Vec::new();
    while let Ok(line) = receiver.try_recv() {
        lines.push(line);
    }
    assert_eq!(lines, ["one", "two", "three"]);
}

#[tokio::test]
async fn writes_never_wait_for_an_editor_or_a_terminal_prompt() {
    let (_temp, repo) = repository();
    std::fs::write(repo.join("file.txt"), "changed\n").unwrap();
    git(&repo, &["add", "file.txt"]);
    let started = std::time::Instant::now();
    let output = run_git(
        GitCommand::new(GitAccess::Write, &repo)
            .unwrap()
            .environment(isolated())
            .environment([("GIT_TERMINAL_PROMPT", "1")])
            .args(["commit"]),
    )
    .await
    .unwrap();
    assert!(
        !output.success(),
        "an empty editor message must abort the commit"
    );
    assert!(started.elapsed() < Duration::from_secs(10));
}

// Windows does not allow `*` in file names.
#[cfg(unix)]
#[tokio::test]
async fn literal_pathspecs_match_names_with_glob_characters() {
    let (_temp, repo) = repository();
    std::fs::write(repo.join("*.txt"), "star\n").unwrap();
    std::fs::write(repo.join("other.txt"), "other\n").unwrap();
    let output = run_git(
        GitCommand::new(GitAccess::Write, &repo)
            .unwrap()
            .environment(isolated())
            .args(["add", "--"])
            .arg(literal_pathspec("*.txt")),
    )
    .await
    .unwrap();
    assert!(output.success());
    assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]), "*.txt");
}

#[cfg(unix)]
fn alive(pid: i32) -> bool {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

#[cfg(unix)]
async fn wait_for_pid(path: &Path) -> i32 {
    for _ in 0..200 {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("hook never started");
}

#[cfg(unix)]
async fn wait_dead(pid: i32) -> bool {
    for _ in 0..100 {
        if !alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[cfg(unix)]
#[tokio::test]
async fn timeouts_end_the_whole_process_group() {
    let (temp, repo) = repository();
    let pid_file = temp.path().join("grandchild.pid");
    hook(
        &repo,
        "pre-commit",
        &format!("sleep 30 & echo $! > {}; wait", pid_file.display()),
    );
    std::fs::write(repo.join("file.txt"), "changed\n").unwrap();
    git(&repo, &["add", "file.txt"]);
    let started = std::time::Instant::now();
    let result = run_git(
        GitCommand::new(GitAccess::Write, &repo)
            .unwrap()
            .environment(isolated())
            .budget(GitBudget {
                timeout: Some(Duration::from_millis(1500)),
                ..GitBudget::WRITE
            })
            .args(["commit", "-q", "-m", "slow"]),
    )
    .await;
    assert_eq!(result.unwrap_err(), GitExecError::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(10));
    let grandchild = wait_for_pid(&pid_file).await;
    assert!(
        wait_dead(grandchild).await,
        "hook grandchild survived the timeout"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn dropping_the_future_cancels_the_whole_process_group() {
    let (temp, repo) = repository();
    let pid_file = temp.path().join("grandchild.pid");
    hook(
        &repo,
        "pre-commit",
        &format!("sleep 30 & echo $! > {}; wait", pid_file.display()),
    );
    std::fs::write(repo.join("file.txt"), "changed\n").unwrap();
    git(&repo, &["add", "file.txt"]);
    let command = GitCommand::new(GitAccess::Network, &repo)
        .unwrap()
        .environment(isolated())
        .args(["commit", "-q", "-m", "cancelled"]);
    let task = tokio::spawn(run_git(command));
    let grandchild = wait_for_pid(&pid_file).await;
    task.abort();
    let _ = task.await;
    assert!(
        wait_dead(grandchild).await,
        "hook grandchild survived cancellation"
    );
}
