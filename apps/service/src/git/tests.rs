use super::*;
use crate::{LocalEndpoint, ServiceConfig, ServiceServer};
use std::process::Command as StdCommand;
use std::sync::Arc;
use vibe_protocol::{
    GitConflict, GitFileState, GitHead, WorkspaceRootAddRequest, WorkspaceRootSource,
};

fn git(repo: &Path, args: &[&str]) -> String {
    let output = StdCommand::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/nonexistent/vibe-keeper-test-config")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fixture git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

/// Repository settings that win over the machine's own Git config, which the service honours.
fn pin_config(path: &Path) {
    for (key, value) in [
        ("user.name", "Fixture"),
        ("user.email", "fixture@example.invalid"),
        ("core.autocrlf", "false"),
        ("commit.gpgSign", "false"),
        ("tag.gpgSign", "false"),
    ] {
        git(path, &["config", key, value]);
    }
}

fn init(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    git(path, &["init", "-q"]);
    pin_config(path);
    std::fs::write(path.join("tracked.txt"), "one\n").unwrap();
    git(path, &["add", "."]);
    git(path, &["commit", "-q", "-m", "first"]);
}

async fn server(temporary: &tempfile::TempDir, name: &str) -> ServiceServer {
    let config = ServiceConfig::isolated(
        temporary.path().join("state"),
        LocalEndpoint::parse(name).unwrap(),
    );
    ServiceServer::bind(
        Arc::new(vibe_platform::testing::FakePlatform::new()),
        &config,
    )
    .await
    .unwrap()
}

async fn add_root(state: &ServiceState, path: &Path) -> WorkspaceRootId {
    state
        .workspace_root_add(WorkspaceRootAddRequest {
            source: WorkspaceRootSource::Directory {
                path: path.to_path_buf(),
            },
        })
        .await
        .unwrap()
        .root
        .id
}

fn target(root_id: WorkspaceRootId, repo: &str) -> GitRepoTarget {
    GitRepoTarget {
        root_id,
        repo: repo.into(),
    }
}

#[test]
fn porcelain_v2_records_parse_into_entries() {
    let output = b"# branch.oid 1111111111111111111111111111111111111111\0\
# branch.head main\0\
# branch.upstream origin/main\0\
# branch.ab +2 -3\0\
1 .M N... 100644 100644 100644 aaaa bbbb file with space.txt\0\
1 A. N... 000000 100644 100644 0000 cccc added.txt\0\
2 R. N... 100644 100644 100644 dddd dddd R100 new name.txt\0old name.txt\0\
u UU N... 100644 100644 100644 100644 e1 e2 e3 conflicted.txt\0\
1 .M SC.. 160000 160000 160000 ffff ffff vendor/sub\0\
? untracked.txt\0\
! ignored.log\0";
    let parsed = status::parse(output, false);
    assert!(!parsed.truncated);
    assert_eq!(
        parsed.head(),
        GitHead::Branch {
            name: "main".into(),
            oid: "1111111111111111111111111111111111111111".into()
        }
    );
    let upstream = parsed.upstream.clone().unwrap();
    assert_eq!(
        (upstream.name.as_str(), upstream.ahead, upstream.behind),
        ("origin/main", 2, 3)
    );
    let entries = &parsed.entries;
    assert_eq!(entries.len(), 6);
    assert_eq!(entries[0].path, "file with space.txt");
    assert_eq!(
        (entries[0].index, entries[0].worktree),
        (GitFileState::Unmodified, GitFileState::Modified)
    );
    assert_eq!(entries[1].index, GitFileState::Added);
    assert_eq!(entries[2].path, "new name.txt");
    assert_eq!(entries[2].original_path.as_deref(), Some("old name.txt"));
    assert_eq!(entries[2].index, GitFileState::Renamed);
    assert_eq!(entries[3].conflict, Some(GitConflict::BothModified));
    assert!(entries[4].submodule);
    assert_eq!(entries[5].worktree, GitFileState::Untracked);
}

#[test]
fn porcelain_v2_heads_and_unsafe_records() {
    let unborn = status::parse(b"# branch.oid (initial)\0# branch.head main\0", false);
    assert_eq!(
        unborn.head(),
        GitHead::Unborn {
            name: "main".into()
        }
    );
    let detached = status::parse(b"# branch.oid abc\0# branch.head (detached)\0", false);
    assert_eq!(detached.head(), GitHead::Detached { oid: "abc".into() });
    // Control characters and non-UTF-8 names are skipped and reported as incomplete.
    let unsafe_names = status::parse(b"? bad\x01name\0? \xff\xfe\0? fine.txt\0", false);
    assert_eq!(unsafe_names.entries.len(), 1);
    assert!(unsafe_names.truncated);
    // The last record of cut-off output is dropped.
    let cut = status::parse(b"? a.txt\0? b.t", true);
    assert_eq!(cut.entries.len(), 1);
    assert!(cut.truncated);
}

#[tokio::test]
async fn repositories_are_discovered_inside_and_around_roots() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-repos").await;
    let state = &server.state;
    let project = base.join("project");
    init(&project);
    init(&project.join("libs/inner"));
    std::fs::create_dir_all(project.join("node_modules/pkg")).unwrap();
    init(&project.join("node_modules/pkg"));
    git(
        &project,
        &["worktree", "add", "-q", "linked-tree", "-b", "feature"],
    );
    let root = add_root(state, &project).await;
    let repos = state.git_repos(root).await.unwrap();
    assert!(repos.supported);
    assert!(repos.git_version.is_some());
    let names: Vec<_> = repos.repositories.iter().map(|r| r.repo.as_str()).collect();
    assert_eq!(names, ["", "libs/inner", "linked-tree"]);
    assert_eq!(repos.repositories[0].scope, GitRepoScope::Inside);
    assert_eq!(repos.repositories[0].name, "project");
    assert!(repos.repositories[2].linked);

    // A root inside a larger repository is read-only and scoped to its prefix.
    std::fs::create_dir_all(project.join("docs/guide")).unwrap();
    std::fs::write(project.join("docs/guide/page.md"), "page\n").unwrap();
    std::fs::write(project.join("outside-scope.txt"), "x\n").unwrap();
    let sub = add_root(state, &project.join("docs")).await;
    let repos = state.git_repos(sub).await.unwrap();
    assert_eq!(
        repos.repositories[0].scope,
        GitRepoScope::ContainsRoot {
            prefix: "docs".into()
        }
    );
    let status = state.git_status(&target(sub, "")).await.unwrap();
    let paths: Vec<_> = status.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["docs/guide/page.md"]);

    // Plain folders have no repositories; invalid or non-top-level targets are refused.
    let plain = base.join("plain");
    std::fs::create_dir_all(plain.join("child")).unwrap();
    let plain_root = add_root(state, &plain).await;
    assert!(
        state
            .git_repos(plain_root)
            .await
            .unwrap()
            .repositories
            .is_empty()
    );
    assert_eq!(
        state
            .git_status(&target(plain_root, ""))
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        state
            .git_status(&target(root, "../plain"))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        state
            .git_status(&target(root, "libs"))
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        state
            .git_status(&target(SCRATCH_ROOT_ID, ""))
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn discovery_skips_dot_directories_and_entries_git_rejects() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-repos-hidden").await;
    let project = base.join("project");
    init(&project);
    init(&project.join("libs/inner"));
    git(
        &project,
        &["worktree", "add", "-q", "linked-tree", "-b", "feature"],
    );
    // Tool directories starting with "." are not searched, even for valid worktrees.
    std::fs::create_dir_all(project.join(".claude/worktrees")).unwrap();
    git(
        &project,
        &[
            "worktree",
            "add",
            "-q",
            ".claude/worktrees/agent",
            "-b",
            "agent",
        ],
    );
    init(&project.join(".venv/pkg"));
    // A leftover worktree whose `.git` file points at a removed directory is not a repository.
    std::fs::create_dir_all(project.join("stale")).unwrap();
    let gone = project.join(".git/worktrees/gone");
    std::fs::write(
        project.join("stale/.git"),
        format!("gitdir: {}\n", gone.display()),
    )
    .unwrap();
    // A `.git` directory that Git does not accept is skipped as well.
    std::fs::create_dir_all(project.join("broken/.git")).unwrap();
    let root = add_root(&server.state, &project).await;
    let repos = server.state.git_repos(root).await.unwrap();
    let names: Vec<_> = repos.repositories.iter().map(|r| r.repo.as_str()).collect();
    assert_eq!(names, ["", "libs/inner", "linked-tree"]);
    assert!(repos.repositories[2].linked);
    assert!(!repos.truncated);

    // A root that itself lies inside a dot directory is still recognised.
    let hidden = add_root(&server.state, &project.join(".claude/worktrees/agent")).await;
    let repos = server.state.git_repos(hidden).await.unwrap();
    assert_eq!(repos.repositories.len(), 1);
    assert_eq!(repos.repositories[0].repo, "");
    assert!(repos.repositories[0].linked);
}

#[cfg(unix)]
#[tokio::test]
async fn linked_repository_paths_are_refused() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-symlink").await;
    let outside = base.join("outside");
    init(&outside);
    let project = base.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::os::unix::fs::symlink(&outside, project.join("link")).unwrap();
    let root = add_root(&server.state, &project).await;
    assert!(
        server
            .state
            .git_status(&target(root, "link"))
            .await
            .is_err()
    );
    let repos = server.state.git_repos(root).await.unwrap();
    assert!(repos.repositories.is_empty());
}

#[tokio::test]
async fn status_reports_changes_conflicts_unborn_and_upstream() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-status").await;
    let state = &server.state;

    let empty = base.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    git(&empty, &["init", "-q"]);
    std::fs::write(empty.join("new.txt"), "new\n").unwrap();
    let empty_root = add_root(state, &empty).await;
    let status = state.git_status(&target(empty_root, "")).await.unwrap();
    assert_eq!(
        status.head,
        GitHead::Unborn {
            name: "main".into()
        }
    );
    assert_eq!(status.entries[0].worktree, GitFileState::Untracked);

    let project = base.join("project");
    init(&project);
    std::fs::write(project.join("rename-me.txt"), "same content for rename\n").unwrap();
    git(&project, &["add", "."]);
    git(&project, &["commit", "-q", "-m", "second"]);
    git(&project, &["branch", "upstream-base", "HEAD~1"]);
    git(&project, &["branch", "--set-upstream-to=upstream-base"]);
    git(&project, &["mv", "rename-me.txt", "renamed.txt"]);
    std::fs::write(project.join("tracked.txt"), "changed\n").unwrap();
    let root = add_root(state, &project).await;
    let status = state.git_status(&target(root, "")).await.unwrap();
    assert!(matches!(status.head, GitHead::Branch { ref name, .. } if name == "main"));
    let upstream = status.upstream.unwrap();
    assert_eq!(
        (upstream.name.as_str(), upstream.ahead, upstream.behind),
        ("upstream-base", 1, 0)
    );
    let renamed = status
        .entries
        .iter()
        .find(|e| e.path == "renamed.txt")
        .unwrap();
    assert_eq!(renamed.index, GitFileState::Renamed);
    assert_eq!(renamed.original_path.as_deref(), Some("rename-me.txt"));
    let modified = status
        .entries
        .iter()
        .find(|e| e.path == "tracked.txt")
        .unwrap();
    assert_eq!(modified.worktree, GitFileState::Modified);
    assert_eq!(status.operation, None);
    // The service honours the machine's own Git config, which may define filters (Git LFS does).
    let machine_filters = StdCommand::new("git")
        .current_dir(&project)
        .args(["config", "--get-regexp", r"^filter\."])
        .output()
        .unwrap()
        .status
        .success();
    assert_eq!(status.filter_uncertain, machine_filters);

    git(&project, &["reset", "-q", "--hard"]);
    git(&project, &["checkout", "-q", "-b", "other", "HEAD~1"]);
    std::fs::write(project.join("tracked.txt"), "theirs\n").unwrap();
    git(&project, &["commit", "-q", "-am", "theirs"]);
    git(&project, &["checkout", "-q", "main"]);
    std::fs::write(project.join("tracked.txt"), "ours\n").unwrap();
    git(&project, &["commit", "-q", "-am", "ours"]);
    let merge = StdCommand::new("git")
        .current_dir(&project)
        .env("GIT_CONFIG_GLOBAL", "/nonexistent/vibe-keeper-test-config")
        .args([
            "-c",
            "user.name=F",
            "-c",
            "user.email=f@e.invalid",
            "merge",
            "-q",
            "other",
        ])
        .output()
        .unwrap();
    assert!(!merge.status.success());
    let status = state.git_status(&target(root, "")).await.unwrap();
    assert_eq!(status.operation, Some(GitOperationState::Merge));
    let conflicted = status
        .entries
        .iter()
        .find(|e| e.path == "tracked.txt")
        .unwrap();
    assert_eq!(conflicted.conflict, Some(GitConflict::BothModified));
}

#[tokio::test]
async fn meta_stamps_follow_repository_metadata_only() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-stamps").await;
    let state = &server.state;
    let project = base.join("project");
    init(&project);
    let root = add_root(state, &project).await;
    let repo = target(root, "");
    let first = state.git_meta_stamps(&repo).await.unwrap().stamp;
    assert_eq!(state.git_meta_stamps(&repo).await.unwrap().stamp, first);
    // Editing a working-tree file alone does not touch metadata.
    std::fs::write(project.join("tracked.txt"), "edited\n").unwrap();
    assert_eq!(state.git_meta_stamps(&repo).await.unwrap().stamp, first);
    std::thread::sleep(std::time::Duration::from_millis(20));
    git(&project, &["add", "tracked.txt"]);
    let staged = state.git_meta_stamps(&repo).await.unwrap().stamp;
    assert_ne!(staged, first);
    std::thread::sleep(std::time::Duration::from_millis(20));
    git(&project, &["commit", "-q", "-m", "edit"]);
    let committed = state.git_meta_stamps(&repo).await.unwrap().stamp;
    assert_ne!(committed, staged);
    std::thread::sleep(std::time::Duration::from_millis(20));
    git(&project, &["branch", "topic"]);
    assert_ne!(state.git_meta_stamps(&repo).await.unwrap().stamp, committed);
    // Plain folders are not repositories.
    let plain = base.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let plain_root = add_root(state, &plain).await;
    assert!(
        state
            .git_meta_stamps(&target(plain_root, ""))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn configured_filters_mark_status_as_uncertain() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-filters").await;
    let project = base.join("project");
    init(&project);
    git(&project, &["config", "filter.upper.clean", "tr a-z A-Z"]);
    let root = add_root(&server.state, &project).await;
    let status = server.state.git_status(&target(root, "")).await.unwrap();
    assert!(status.filter_uncertain);
}

fn blob_request(
    root: WorkspaceRootId,
    path: &str,
    source: vibe_protocol::GitBlobSource,
) -> vibe_protocol::GitBlobRequest {
    vibe_protocol::GitBlobRequest {
        target: target(root, ""),
        path: path.into(),
        source,
    }
}

fn decoded(blob: &vibe_protocol::GitBlob) -> String {
    use base64::Engine as _;
    String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(blob.content_base64.as_deref().unwrap())
            .unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn blobs_read_head_index_commit_and_conflict_stages() {
    use vibe_protocol::GitBlobSource as S;
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-blob").await;
    let state = &server.state;
    let project = base.join("project");
    init(&project);
    let first = git(&project, &["rev-parse", "HEAD"]);
    std::fs::write(project.join("tracked.txt"), "two\n").unwrap();
    git(&project, &["commit", "-q", "-am", "two"]);
    std::fs::write(project.join("tracked.txt"), "staged\n").unwrap();
    git(&project, &["add", "tracked.txt"]);
    std::fs::write(project.join("tracked.txt"), "worktree\n").unwrap();
    std::fs::write(project.join("bin.dat"), b"a\0b").unwrap();
    git(&project, &["add", "bin.dat"]);
    let root = add_root(state, &project).await;

    let head = state
        .git_blob(blob_request(root, "tracked.txt", S::Head))
        .await
        .unwrap();
    assert_eq!(decoded(&head), "two\n");
    let index = state
        .git_blob(blob_request(root, "tracked.txt", S::Index))
        .await
        .unwrap();
    assert_eq!(decoded(&index), "staged\n");
    let old = state
        .git_blob(blob_request(
            root,
            "tracked.txt",
            S::Commit {
                oid: first[..10].into(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(decoded(&old), "one\n");
    let missing = state
        .git_blob(blob_request(root, "bin.dat", S::Head))
        .await
        .unwrap();
    assert!(!missing.exists);
    let binary = state
        .git_blob(blob_request(root, "bin.dat", S::Index))
        .await
        .unwrap();
    assert!(binary.exists && binary.binary && binary.content_base64.is_none());
    let directory = state
        .git_blob(blob_request(root, "tracked.txt/x", S::Head))
        .await
        .unwrap();
    assert!(!directory.exists);

    for bad in ["../x", "/abs", "a//b", "a/./b", ""] {
        assert_eq!(
            state
                .git_blob(blob_request(root, bad, S::Head))
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidRequest,
            "{bad}"
        );
    }
    assert_eq!(
        state
            .git_blob(blob_request(root, "tracked.txt", S::Stage { stage: 4 }))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        state
            .git_blob(blob_request(
                root,
                "tracked.txt",
                S::Commit {
                    oid: "HEAD~1".into()
                }
            ))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
}

#[tokio::test]
async fn blobs_report_large_files_and_respect_partial_roots() {
    use vibe_protocol::GitBlobSource as S;
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-blob-large").await;
    let state = &server.state;
    let project = base.join("project");
    init(&project);
    let size = usize::try_from(vibe_protocol::GIT_BLOB_MAX_BYTES).unwrap() + 1;
    std::fs::write(project.join("large.txt"), "x".repeat(size)).unwrap();
    std::fs::create_dir_all(project.join("docs")).unwrap();
    std::fs::write(project.join("docs/a.md"), "doc\n").unwrap();
    git(&project, &["add", "."]);
    git(&project, &["commit", "-q", "-m", "large"]);
    let root = add_root(state, &project).await;
    let large = state
        .git_blob(blob_request(root, "large.txt", S::Head))
        .await
        .unwrap();
    assert!(large.too_large && large.content_base64.is_none());
    assert_eq!(large.size, u64::try_from(size).unwrap());
    let docs = add_root(state, &project.join("docs")).await;
    assert_eq!(
        decoded(
            &state
                .git_blob(blob_request(docs, "docs/a.md", S::Head))
                .await
                .unwrap()
        ),
        "doc\n"
    );
    assert_eq!(
        state
            .git_blob(blob_request(docs, "tracked.txt", S::Head))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
}

#[tokio::test]
async fn blobs_read_conflict_stages() {
    use vibe_protocol::GitBlobSource as S;
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-blob-stages").await;
    let state = &server.state;
    let project = base.join("project");
    init(&project);
    std::fs::write(project.join("tracked.txt"), "two\n").unwrap();
    git(&project, &["commit", "-q", "-am", "two"]);
    let root = add_root(state, &project).await;
    git(&project, &["checkout", "-q", "-b", "other", "HEAD~1"]);
    std::fs::write(project.join("tracked.txt"), "theirs\n").unwrap();
    git(&project, &["commit", "-q", "-am", "theirs"]);
    git(&project, &["checkout", "-q", "main"]);
    let _ = StdCommand::new("git")
        .current_dir(&project)
        .env("GIT_CONFIG_GLOBAL", "/nonexistent/vibe-keeper-test-config")
        .args([
            "-c",
            "user.name=F",
            "-c",
            "user.email=f@e.invalid",
            "merge",
            "-q",
            "other",
        ])
        .output()
        .unwrap();
    let stages: Vec<String> = futures_util::future::join_all(
        (1..=3).map(|stage| state.git_blob(blob_request(root, "tracked.txt", S::Stage { stage }))),
    )
    .await
    .into_iter()
    .map(|blob| decoded(&blob.unwrap()))
    .collect();
    assert_eq!(stages, ["one\n", "two\n", "theirs\n"]);
}

#[tokio::test]
async fn every_listed_git_method_is_dispatched() {
    let temporary = tempfile::tempdir().unwrap();
    let server = server(&temporary, "git-methods").await;
    let peer = Hello {
        component: vibe_protocol::ComponentKind::Desktop,
        component_version: "test".into(),
        protocols: vibe_protocol::ProtocolRange::CURRENT,
        capabilities: vibe_protocol::CapabilitySet::new(vec![]).unwrap(),
    };
    for method in vibe_protocol::GIT_METHODS {
        let request = Request::new(*method, serde_json::json!({})).unwrap();
        let response = dispatch(&request, Some(&peer), &server.state).await;
        let text = serde_json::to_string(&response).unwrap();
        assert!(
            !text.contains("unknown Git method"),
            "{method} is not dispatched"
        );
    }
    let unknown = Request::new("git.nope", serde_json::json!({})).unwrap();
    let text =
        serde_json::to_string(&dispatch(&unknown, Some(&peer), &server.state).await).unwrap();
    assert!(text.contains("unknown Git method"));
}

fn paths(root: WorkspaceRootId, list: &[&str]) -> vibe_protocol::GitPathsRequest {
    vibe_protocol::GitPathsRequest {
        target: target(root, ""),
        paths: list.iter().map(|p| (*p).to_owned()).collect(),
    }
}

fn staged_names(repo: &Path) -> String {
    git(repo, &["diff", "--cached", "--name-only"])
}

#[tokio::test]
async fn staging_and_unstaging_paths_change_only_the_index() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-stage").await;
    let state = &server.state;
    let project = base.join("project");
    init(&project);
    std::fs::write(project.join("tracked.txt"), "changed\n").unwrap();
    std::fs::write(project.join("new [x].txt"), "new\n").unwrap();
    std::fs::write(project.join("other.txt"), "other\n").unwrap();
    let root = add_root(state, &project).await;

    let staged = state
        .git_stage_paths(paths(root, &["tracked.txt", "new [x].txt"]))
        .await
        .unwrap();
    assert_eq!(staged.outcome, vibe_protocol::GitWriteOutcome::Succeeded);
    assert_eq!(staged_names(&project), "new [x].txt\ntracked.txt");
    let unstaged = state
        .git_unstage_paths(paths(root, &["tracked.txt"]))
        .await
        .unwrap();
    assert_eq!(unstaged.outcome, vibe_protocol::GitWriteOutcome::Succeeded);
    assert_eq!(staged_names(&project), "new [x].txt");
    assert_eq!(
        std::fs::read_to_string(project.join("tracked.txt")).unwrap(),
        "changed\n"
    );
    // Invalid input is refused before Git runs.
    assert_eq!(
        state
            .git_stage_paths(paths(root, &["../x"]))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
}

#[tokio::test]
async fn unstaging_works_before_the_first_commit_and_partial_roots_cannot_write() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-unstage-unborn").await;
    let state = &server.state;
    let empty = base.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    git(&empty, &["init", "-q"]);
    std::fs::write(empty.join("a.txt"), "a\n").unwrap();
    let root = add_root(state, &empty).await;
    state
        .git_stage_paths(paths(root, &["a.txt"]))
        .await
        .unwrap();
    assert_eq!(staged_names(&empty), "a.txt");
    state
        .git_unstage_paths(paths(root, &["a.txt"]))
        .await
        .unwrap();
    assert_eq!(staged_names(&empty), "");
    assert!(empty.join("a.txt").exists());

    let project = base.join("project");
    init(&project);
    std::fs::create_dir_all(project.join("docs")).unwrap();
    std::fs::write(project.join("docs/d.md"), "d\n").unwrap();
    let docs = add_root(state, &project.join("docs")).await;
    assert_eq!(
        state
            .git_stage_paths(paths(docs, &["docs/d.md"]))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
}

#[tokio::test]
async fn discarding_rolls_back_to_head_and_moves_new_files_away() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-discard").await;
    let state = &server.state;
    let project = base.join("project");
    init(&project);
    std::fs::write(project.join("tracked.txt"), "staged edit\n").unwrap();
    git(&project, &["add", "tracked.txt"]);
    std::fs::write(project.join("tracked.txt"), "worktree edit\n").unwrap();
    std::fs::write(project.join("added.txt"), "added\n").unwrap();
    git(&project, &["add", "added.txt"]);
    std::fs::write(project.join("scratch.txt"), "untracked\n").unwrap();
    std::fs::write(project.join("keep.txt"), "keep\n").unwrap();
    let root = add_root(state, &project).await;

    let result = state
        .git_discard(paths(root, &["tracked.txt", "added.txt", "scratch.txt"]))
        .await
        .unwrap();
    assert_eq!(
        result.outcome,
        vibe_protocol::GitWriteOutcome::Succeeded,
        "{}",
        result.output
    );
    assert_eq!(
        std::fs::read_to_string(project.join("tracked.txt")).unwrap(),
        "one\n"
    );
    assert!(!project.join("added.txt").exists());
    assert!(!project.join("scratch.txt").exists());
    assert!(project.join("keep.txt").exists());
    assert_eq!(staged_names(&project), "");
    // Conflicts and empty selections are refused.
    assert_eq!(
        state
            .git_discard(paths(root, &["keep-missing.txt"]))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
}

#[cfg(unix)]
fn hook(repo: &Path, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = repo.join(".git/hooks").join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn commit_request(root: WorkspaceRootId, message: &str) -> vibe_protocol::GitCommitRequest {
    vibe_protocol::GitCommitRequest {
        target: target(root, ""),
        message: message.into(),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn commits_run_hooks_and_show_their_output() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-commit").await;
    let state = &server.state;
    let project = base.join("project");
    init(&project);
    // Commits run with the user's configuration; give the fixture its own identity.
    git(&project, &["config", "user.name", "Fixture"]);
    git(
        &project,
        &["config", "user.email", "fixture@example.invalid"],
    );
    git(&project, &["config", "commit.gpgSign", "false"]);
    let root = add_root(state, &project).await;
    let first = git(&project, &["rev-parse", "HEAD"]);
    // A failing pre-commit hook blocks the commit and its message is shown.
    hook(
        &project,
        "pre-commit",
        "echo 'lint failed: semicolons' >&2; exit 1",
    );
    std::fs::write(project.join("tracked.txt"), "two\n").unwrap();
    git(&project, &["add", "tracked.txt"]);
    let failed = state
        .git_commit(commit_request(root, "second"))
        .await
        .unwrap();
    assert_eq!(failed.outcome, vibe_protocol::GitWriteOutcome::Failed);
    assert!(failed.output.contains("lint failed: semicolons"));
    assert_eq!(git(&project, &["rev-parse", "HEAD"]), first);
    // A passing hook commits; the message comes from standard input unchanged.
    hook(&project, "pre-commit", "echo 'checks passed'");
    let message = "second: with \"quotes\" and $(dollar)\n\nbody line";
    let done = state
        .git_commit(commit_request(root, message))
        .await
        .unwrap();
    assert_eq!(done.outcome, vibe_protocol::GitWriteOutcome::Succeeded);
    assert!(done.output.contains("checks passed"));
    assert_eq!(git(&project, &["log", "-1", "--format=%B"]), message);
    assert_eq!(git(&project, &["rev-parse", "HEAD~1"]), first);
    // ADR0469: amend and sign-off are no longer accepted.
    for extra in ["amend", "sign_off"] {
        let mut request = serde_json::json!({ "target": target(root, ""), "message": "x" });
        request[extra] = serde_json::Value::Bool(true);
        assert!(serde_json::from_value::<vibe_protocol::GitCommitRequest>(request).is_err());
    }
    // Empty messages are refused.
    assert_eq!(
        state
            .git_commit(commit_request(root, "  \n"))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
}

fn branch_request(
    root: WorkspaceRootId,
    action: vibe_protocol::GitBranchAction,
) -> vibe_protocol::GitBranchRequest {
    vibe_protocol::GitBranchRequest {
        target: target(root, ""),
        action,
    }
}

#[tokio::test]
async fn refs_list_branches_upstreams_and_tags() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-refs").await;
    let project = base.join("project");
    init(&project);
    git(&project, &["branch", "topic"]);
    git(&project, &["tag", "v1"]);
    std::fs::write(project.join("tracked.txt"), "two\n").unwrap();
    git(&project, &["commit", "-q", "-am", "second subject"]);
    git(&project, &["branch", "--set-upstream-to=topic"]);
    let root = add_root(&server.state, &project).await;
    let refs = server.state.git_refs(&target(root, "")).await.unwrap();
    let main = refs.local.iter().find(|b| b.name == "main").unwrap();
    assert!(main.current);
    assert_eq!(main.subject, "second subject");
    let upstream = main.upstream.as_ref().unwrap();
    assert_eq!(
        (upstream.name.as_str(), upstream.ahead, upstream.behind),
        ("topic", 1, 0)
    );
    assert!(refs.local.iter().any(|b| b.name == "topic" && !b.current));
    assert_eq!(
        refs.tags
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        ["v1"]
    );
    assert!(refs.remote.is_empty());
}

#[tokio::test]
async fn branch_creation_switching_and_rename() {
    use vibe_protocol::GitBranchAction as A;
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-branch").await;
    let state = &server.state;
    let project = base.join("project");
    init(&project);
    let root = add_root(state, &project).await;
    let head = || git(&project, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let exists = |name: &str| git(&project, &["branch", "--list", name]).contains(name);

    // Create without switching.
    let created = state
        .git_branch(branch_request(
            root,
            A::Create {
                name: "feature/a".into(),
                start: None,
                checkout: false,
            },
        ))
        .await
        .unwrap();
    assert_eq!(created.outcome, vibe_protocol::GitWriteOutcome::Succeeded);
    assert!(exists("feature/a"));
    assert_eq!(head(), "main");
    // Create and switch.
    let switched = state
        .git_branch(branch_request(
            root,
            A::Create {
                name: "work".into(),
                start: None,
                checkout: true,
            },
        ))
        .await
        .unwrap();
    assert_eq!(switched.outcome, vibe_protocol::GitWriteOutcome::Succeeded);
    assert_eq!(head(), "work");
    // Rename the current branch; HEAD follows.
    let renamed = state
        .git_branch(branch_request(
            root,
            A::Rename {
                from: "main".into(),
                to: "trunk".into(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(renamed.outcome, vibe_protocol::GitWriteOutcome::Succeeded);
    assert_eq!(head(), "work");
    assert!(exists("trunk"));
    assert!(!exists("main"));
}

#[tokio::test]
async fn branch_deletion_checkout_and_tags() {
    use vibe_protocol::GitBranchAction as A;
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-branch-2").await;
    let state = &server.state;
    let project = base.join("project");
    init(&project);
    let root = add_root(state, &project).await;
    let head = || git(&project, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let exists = |name: &str| git(&project, &["branch", "--list", name]).contains(name);

    // Deleting an unmerged branch needs force.
    git(&project, &["switch", "-q", "-c", "side"]);
    std::fs::write(project.join("tracked.txt"), "side\n").unwrap();
    git(&project, &["commit", "-q", "-am", "side work"]);
    git(&project, &["switch", "-q", "main"]);
    let refused = state
        .git_branch(branch_request(
            root,
            A::Delete {
                name: "side".into(),
                force: false,
            },
        ))
        .await
        .unwrap();
    assert_eq!(refused.outcome, vibe_protocol::GitWriteOutcome::Failed);
    assert!(
        refused.output.contains("not fully merged"),
        "{}",
        refused.output
    );
    let deleted = state
        .git_branch(branch_request(
            root,
            A::Delete {
                name: "side".into(),
                force: true,
            },
        ))
        .await
        .unwrap();
    assert_eq!(deleted.outcome, vibe_protocol::GitWriteOutcome::Succeeded);
    assert!(!exists("side"));
    // Checkout an existing branch.
    git(&project, &["branch", "side"]);
    let checkout = state
        .git_branch(branch_request(
            root,
            A::Checkout {
                name: "side".into(),
                remote: false,
            },
        ))
        .await
        .unwrap();
    assert_eq!(checkout.outcome, vibe_protocol::GitWriteOutcome::Succeeded);
    assert_eq!(head(), "side");
    // Annotated tag through stdin, then deleted.
    let tagged = state
        .git_branch(branch_request(
            root,
            A::CreateTag {
                name: "v1.0".into(),
                start: None,
                message: Some("release notes".into()),
            },
        ))
        .await
        .unwrap();
    assert_eq!(tagged.outcome, vibe_protocol::GitWriteOutcome::Succeeded);
    assert_eq!(git(&project, &["cat-file", "-t", "refs/tags/v1.0"]), "tag");
    let untagged = state
        .git_branch(branch_request(
            root,
            A::DeleteTag {
                name: "v1.0".into(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(untagged.outcome, vibe_protocol::GitWriteOutcome::Succeeded);
    assert!(git(&project, &["tag", "--list", "v1.0"]).is_empty());
}

#[tokio::test]
async fn invalid_branch_names_are_refused() {
    use vibe_protocol::GitBranchAction as A;
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-branch-3").await;
    let state = &server.state;
    let project = base.join("project");
    init(&project);
    let root = add_root(state, &project).await;
    // Invalid names never reach Git.
    for bad in ["-x", "a..b", "with space", "bad~name", ""] {
        assert_eq!(
            state
                .git_branch(branch_request(
                    root,
                    A::Create {
                        name: bad.into(),
                        start: None,
                        checkout: false
                    }
                ))
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidRequest,
            "{bad}"
        );
    }
}

fn log_request(root: WorkspaceRootId, limit: u32) -> vibe_protocol::GitLogRequest {
    vibe_protocol::GitLogRequest {
        target: target(root, ""),
        filter: vibe_protocol::GitLogFilter::default(),
        tips: None,
        skip: 0,
        limit,
    }
}

fn commit_as(repo: &Path, author: &str, message: &str, file: &str, body: &str) {
    std::fs::write(repo.join(file), body).unwrap();
    git(repo, &["add", file]);
    git(
        repo,
        &[
            "-c",
            &format!("user.name={author}"),
            "-c",
            "user.email=a@e.invalid",
            "commit",
            "-q",
            "-m",
            message,
        ],
    );
}

/// main: first, login page, login typo, readme (tag v1); side: login page + side work.
async fn log_fixture(state: &ServiceState, base: &Path) -> (WorkspaceRootId, PathBuf) {
    let project = base.join("project");
    init(&project);
    commit_as(&project, "Alice", "feat: login page", "login.txt", "1\n");
    git(&project, &["branch", "side"]);
    commit_as(&project, "Bob", "fix: login typo", "login.txt", "2\n");
    commit_as(&project, "Alice", "docs: readme", "readme.md", "r\n");
    git(&project, &["switch", "-q", "side"]);
    commit_as(&project, "Carol", "feat: side work", "side.txt", "s\n");
    git(&project, &["switch", "-q", "main"]);
    git(&project, &["tag", "v1"]);
    let root = add_root(state, &project).await;
    (root, project)
}

#[tokio::test]
async fn log_pages_stay_consistent_across_new_commits() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-log").await;
    let state = &server.state;
    let (root, project) = log_fixture(state, &base).await;

    let first = state.git_log(log_request(root, 3)).await.unwrap();
    assert_eq!(first.commits.len(), 3);
    assert!(first.has_more);
    assert_eq!(first.tips.len(), 2);
    // A commit made meanwhile does not shift the next page.
    commit_as(&project, "Dave", "later", "later.txt", "l\n");
    let mut next = log_request(root, 10);
    next.tips = Some(first.tips.clone());
    next.skip = 3;
    let second = state.git_log(next).await.unwrap();
    assert!(!second.has_more);
    // Commits made in the same second may tie in order; check decorations across pages.
    let decorated: Vec<&String> = first
        .commits
        .iter()
        .chain(&second.commits)
        .flat_map(|c| &c.refs)
        .collect();
    assert!(decorated.iter().any(|r| r.contains("main")));
    assert!(decorated.iter().any(|r| r.as_str() == "tag: v1"));
    let all: Vec<&str> = first
        .commits
        .iter()
        .chain(&second.commits)
        .map(|c| c.subject.as_str())
        .collect();
    assert_eq!(all.len(), 5);
    assert!(!all.contains(&"later"));
    let merged_parents = first
        .commits
        .iter()
        .chain(&second.commits)
        .filter(|c| c.parents.len() > 1)
        .count();
    assert_eq!(merged_parents, 0);
}

#[tokio::test]
async fn log_filters_by_author_text_path_revision_and_rename() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-log-filters").await;
    let state = &server.state;
    let (root, project) = log_fixture(state, &base).await;

    let filtered = |filter: vibe_protocol::GitLogFilter| {
        let mut request = log_request(root, 50);
        request.filter = filter;
        state.git_log(request)
    };
    let alice = filtered(vibe_protocol::GitLogFilter {
        author: Some("alice".into()),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(
        alice
            .commits
            .iter()
            .map(|c| c.subject.as_str())
            .collect::<Vec<_>>(),
        ["docs: readme", "feat: login page"]
    );
    let both = filtered(vibe_protocol::GitLogFilter {
        author: Some("alice".into()),
        text: Some("LOGIN".into()),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(
        both.commits
            .iter()
            .map(|c| c.subject.as_str())
            .collect::<Vec<_>>(),
        ["feat: login page"]
    );
    let path = filtered(vibe_protocol::GitLogFilter {
        path: Some("login.txt".into()),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(path.commits.len(), 2);
    let side = filtered(vibe_protocol::GitLogFilter {
        revision: Some("side".into()),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(side.commits[0].subject, "feat: side work");
    assert!(!side.commits.iter().any(|c| c.subject == "docs: readme"));
    git(&project, &["mv", "login.txt", "signin.txt"]);
    git(&project, &["commit", "-q", "-m", "rename"]);
    let follow = filtered(vibe_protocol::GitLogFilter {
        path: Some("signin.txt".into()),
        follow: true,
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(follow.commits.len(), 3);
    for bad in [
        vibe_protocol::GitLogFilter {
            revision: Some("--all".into()),
            ..Default::default()
        },
        vibe_protocol::GitLogFilter {
            since: Some("yesterday".into()),
            ..Default::default()
        },
        vibe_protocol::GitLogFilter {
            path: Some("../x".into()),
            ..Default::default()
        },
        vibe_protocol::GitLogFilter {
            follow: true,
            ..Default::default()
        },
    ] {
        assert_eq!(
            filtered(bad).await.unwrap_err().code,
            ErrorCode::InvalidRequest
        );
    }
    assert_eq!(
        state.git_log(log_request(root, 0)).await.unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    let unknown = filtered(vibe_protocol::GitLogFilter {
        revision: Some("no-such-branch".into()),
        ..Default::default()
    })
    .await;
    assert_eq!(unknown.unwrap_err().code, ErrorCode::InvalidRequest);
}

#[tokio::test]
async fn log_of_an_unborn_repository_is_empty() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-log-empty").await;
    let empty = base.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    git(&empty, &["init", "-q"]);
    let root = add_root(&server.state, &empty).await;
    let log = server.state.git_log(log_request(root, 10)).await.unwrap();
    assert!(log.commits.is_empty() && log.tips.is_empty() && !log.has_more);
}

#[tokio::test]
async fn commit_detail_lists_files_against_parent_root_or_base() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-commit-detail").await;
    let state = &server.state;
    let project = base.join("project");
    init(&project);
    let first = git(&project, &["rev-parse", "HEAD"]);
    commit_as(
        &project,
        "Alice",
        "feat: add\n\nlonger body",
        "new.txt",
        "n\n",
    );
    git(&project, &["mv", "tracked.txt", "moved.txt"]);
    git(&project, &["commit", "-q", "-m", "rename"]);
    let head = git(&project, &["rev-parse", "HEAD"]);
    let root = add_root(state, &project).await;
    let detail = |oid: &str, base: Option<&str>| {
        state.git_commit_detail(vibe_protocol::GitCommitDetailRequest {
            target: target(root, ""),
            oid: oid.into(),
            base: base.map(str::to_owned),
        })
    };
    let renamed = detail(&head, None).await.unwrap();
    assert_eq!(renamed.message, "rename");
    assert_eq!(renamed.files.len(), 1);
    assert_eq!(renamed.files[0].status, "R");
    assert_eq!(
        renamed.files[0].original_path.as_deref(),
        Some("tracked.txt")
    );
    assert_eq!(renamed.files[0].path, "moved.txt");
    let root_commit = detail(&first, None).await.unwrap();
    assert!(root_commit.base.is_none());
    assert_eq!(
        root_commit
            .files
            .iter()
            .map(|f| (f.status.as_str(), f.path.as_str()))
            .collect::<Vec<_>>(),
        [("A", "tracked.txt")]
    );
    let range = detail(&head, Some(&first)).await.unwrap();
    let mut paths: Vec<_> = range.files.iter().map(|f| f.path.as_str()).collect();
    paths.sort_unstable();
    assert_eq!(paths, ["moved.txt", "new.txt"]);
    let second = git(&project, &["rev-parse", "HEAD~1"]);
    assert_eq!(
        detail(&second, None).await.unwrap().message,
        "feat: add\n\nlonger body"
    );
    assert_eq!(
        detail("HEAD", None).await.unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        detail(&"0".repeat(40), None).await.unwrap_err().code,
        ErrorCode::NotFound
    );
}

fn history(
    root: WorkspaceRootId,
    action: vibe_protocol::GitHistoryAction,
) -> vibe_protocol::GitHistoryRequest {
    vibe_protocol::GitHistoryRequest {
        target: target(root, ""),
        action,
    }
}

/// main: first → second (tracked.txt=two); side (from first): side.txt.
async fn history_fixture(state: &ServiceState, base: &Path) -> (WorkspaceRootId, PathBuf) {
    let project = base.join("project");
    init(&project);
    git(&project, &["config", "user.name", "Fixture"]);
    git(
        &project,
        &["config", "user.email", "fixture@example.invalid"],
    );
    git(&project, &["config", "commit.gpgSign", "false"]);
    git(&project, &["branch", "side"]);
    commit_as(&project, "A", "second", "tracked.txt", "two\n");
    git(&project, &["switch", "-q", "side"]);
    commit_as(&project, "B", "side work", "side.txt", "s\n");
    git(&project, &["switch", "-q", "main"]);
    let root = add_root(state, &project).await;
    (root, project)
}

#[tokio::test]
async fn history_actions_apply_cherry_pick_revert_reset_and_checkout() {
    use vibe_protocol::{GitHistoryAction as H, GitResetMode};
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-history").await;
    let state = &server.state;
    let (root, project) = history_fixture(state, &base).await;
    let head = || git(&project, &["rev-parse", "HEAD"]);
    let side = git(&project, &["rev-parse", "side"]);
    let second = head();

    let picked = state
        .git_history_action(history(root, H::CherryPick { oid: side.clone() }))
        .await
        .unwrap();
    assert_eq!(
        picked.outcome,
        vibe_protocol::GitWriteOutcome::Succeeded,
        "{}",
        picked.output
    );
    assert!(project.join("side.txt").exists());
    // The fixture goes back by itself (ADR0467: no undo in the app).
    git(&project, &["reset", "-q", "--hard", &second]);

    let reverted = state
        .git_history_action(history(
            root,
            H::Revert {
                oid: second.clone(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(project.join("tracked.txt")).unwrap(),
        "one\n"
    );
    assert_eq!(reverted.outcome, vibe_protocol::GitWriteOutcome::Succeeded);
    git(&project, &["reset", "-q", "--hard", &second]);

    let soft = state
        .git_history_action(history(
            root,
            H::Reset {
                oid: side.clone(),
                mode: GitResetMode::Soft,
            },
        ))
        .await
        .unwrap();
    assert_eq!(soft.outcome, vibe_protocol::GitWriteOutcome::Succeeded);
    assert_eq!(head(), side);
    git(&project, &["reset", "-q", "--hard", &second]);

    let detached = state
        .git_history_action(history(root, H::Checkout { oid: side.clone() }))
        .await
        .unwrap();
    assert!(
        git(&project, &["status", "--porcelain=v2", "--branch"])
            .contains("# branch.head (detached)")
    );
    assert_eq!(detached.outcome, vibe_protocol::GitWriteOutcome::Succeeded);
}

#[tokio::test]
async fn merges_and_rebases_onto_a_branch() {
    use vibe_protocol::GitHistoryAction as H;
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-history-merge").await;
    let state = &server.state;
    let (root, project) = history_fixture(state, &base).await;
    let head = || git(&project, &["rev-parse", "HEAD"]);
    let side = git(&project, &["rev-parse", "side"]);
    let second = head();
    let merged = state
        .git_history_action(history(
            root,
            H::Merge {
                revision: "side".into(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        merged.outcome,
        vibe_protocol::GitWriteOutcome::Succeeded,
        "{}",
        merged.output
    );
    assert_eq!(
        git(&project, &["rev-list", "--parents", "-n1", "HEAD"])
            .split(' ')
            .count(),
        3
    );
    git(&project, &["reset", "-q", "--hard", &second]);

    let rebased = state
        .git_history_action(history(
            root,
            H::Rebase {
                onto: "side".into(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        rebased.outcome,
        vibe_protocol::GitWriteOutcome::Succeeded,
        "{}",
        rebased.output
    );
    assert_eq!(git(&project, &["rev-parse", "HEAD~1"]), side);
}

#[tokio::test]
async fn hard_resets_discard_edits_and_conflicts_stop_in_place() {
    use vibe_protocol::{GitHistoryAction as H, GitResetMode};
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-history-hard").await;
    let state = &server.state;
    let (root, project) = history_fixture(state, &base).await;
    let second = git(&project, &["rev-parse", "HEAD"]);
    let first = git(&project, &["rev-parse", "HEAD~1"]);
    std::fs::write(project.join("tracked.txt"), "uncommitted edit\n").unwrap();
    let hard = state
        .git_history_action(history(
            root,
            H::Reset {
                oid: first.clone(),
                mode: GitResetMode::Hard,
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        hard.outcome,
        vibe_protocol::GitWriteOutcome::Succeeded,
        "{}",
        hard.output
    );
    assert_eq!(
        std::fs::read_to_string(project.join("tracked.txt")).unwrap(),
        "one\n"
    );
    assert_eq!(git(&project, &["rev-parse", "HEAD"]), first);
    git(&project, &["reset", "-q", "--hard", &second]);

    // A conflicting cherry-pick stops in place; the Git view shows the operation.
    git(&project, &["switch", "-q", "-c", "other", &first]);
    commit_as(&project, "C", "other edit", "tracked.txt", "other\n");
    let other = git(&project, &["rev-parse", "HEAD"]);
    git(&project, &["switch", "-q", "main"]);
    let conflict = state
        .git_history_action(history(root, H::CherryPick { oid: other }))
        .await
        .unwrap();
    assert_eq!(conflict.outcome, vibe_protocol::GitWriteOutcome::Failed);
    let status = state.git_status(&target(root, "")).await.unwrap();
    assert_eq!(
        status.operation,
        Some(vibe_protocol::GitOperationState::CherryPick)
    );
    // Invalid input never reaches Git.
    for action in [
        H::CherryPick { oid: "HEAD".into() },
        H::Merge {
            revision: "--abort".into(),
        },
        H::Rebase { onto: "a b".into() },
    ] {
        assert_eq!(
            state
                .git_history_action(history(root, action))
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidRequest
        );
    }
}

#[tokio::test]
async fn blame_groups_lines_by_commit_and_marks_uncommitted_lines() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-blame").await;
    let state = &server.state;
    let project = base.join("project");
    init(&project);
    commit_as(&project, "Alice", "three lines", "code.txt", "a\nb\nc\n");
    let first = git(&project, &["rev-parse", "HEAD"]);
    commit_as(&project, "Bob", "change b", "code.txt", "a\nB\nc\n");
    std::fs::write(project.join("code.txt"), "a\nB\nc\nlocal\n").unwrap();
    let root = add_root(state, &project).await;
    let request = |revision: Option<String>| vibe_protocol::GitBlameRequest {
        target: target(root, ""),
        path: "code.txt".into(),
        revision,
    };
    let blame = state.git_blame(request(None)).await.unwrap();
    let shape: Vec<(u32, u32)> = blame.hunks.iter().map(|h| (h.start, h.count)).collect();
    assert_eq!(shape, [(1, 1), (2, 1), (3, 1), (4, 1)]);
    let author = |oid: &str| blame.commits.iter().find(|c| c.oid == oid).unwrap();
    assert_eq!(author(&blame.hunks[0].oid).author, "Alice");
    assert_eq!(author(&blame.hunks[1].oid).summary, "change b");
    assert!(author(&blame.hunks[3].oid).uncommitted);
    assert_eq!(blame.hunks[0].oid, blame.hunks[2].oid);
    let old = state.git_blame(request(Some(first))).await.unwrap();
    assert_eq!(
        old.hunks
            .iter()
            .map(|h| (h.start, h.count))
            .collect::<Vec<_>>(),
        [(1, 3)]
    );
    assert_eq!(old.commits.len(), 1);
    assert_eq!(
        state
            .git_blame(request(Some("HEAD".into())))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    let missing = vibe_protocol::GitBlameRequest {
        target: target(root, ""),
        path: "nope.txt".into(),
        revision: None,
    };
    assert_eq!(
        state.git_blame(missing).await.unwrap_err().code,
        ErrorCode::NotFound
    );
}

fn integrate(
    root: WorkspaceRootId,
    action: vibe_protocol::GitIntegrateAction,
) -> vibe_protocol::GitIntegrateRequest {
    vibe_protocol::GitIntegrateRequest {
        target: target(root, ""),
        action,
    }
}

/// main and other both change tracked.txt from "one".
async fn conflict_fixture(state: &ServiceState, base: &Path) -> (WorkspaceRootId, PathBuf) {
    let project = base.join("project");
    init(&project);
    git(&project, &["config", "user.name", "Fixture"]);
    git(
        &project,
        &["config", "user.email", "fixture@example.invalid"],
    );
    git(&project, &["config", "commit.gpgSign", "false"]);
    git(&project, &["switch", "-q", "-c", "other"]);
    commit_as(&project, "B", "theirs", "tracked.txt", "theirs\n");
    git(&project, &["switch", "-q", "main"]);
    commit_as(&project, "A", "ours", "tracked.txt", "ours\n");
    let root = add_root(state, &project).await;
    (root, project)
}

#[tokio::test]
async fn merge_conflicts_resolve_by_side_and_continue() {
    use vibe_protocol::{GitHistoryAction as H, GitIntegrateAction as I};
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-integrate").await;
    let state = &server.state;
    let (root, project) = conflict_fixture(state, &base).await;
    assert_eq!(
        state
            .git_integrate(integrate(root, I::Continue))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    let merge = state
        .git_history_action(history(
            root,
            H::Merge {
                revision: "other".into(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(merge.outcome, vibe_protocol::GitWriteOutcome::Failed);
    // Continuing with unresolved files fails and shows why.
    let early = state
        .git_integrate(integrate(root, I::Continue))
        .await
        .unwrap();
    assert_eq!(early.outcome, vibe_protocol::GitWriteOutcome::Failed);
    let theirs = state
        .git_integrate(integrate(
            root,
            I::TakeTheirs {
                paths: vec!["tracked.txt".into()],
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        theirs.outcome,
        vibe_protocol::GitWriteOutcome::Succeeded,
        "{}",
        theirs.output
    );
    assert_eq!(
        std::fs::read_to_string(project.join("tracked.txt")).unwrap(),
        "theirs\n"
    );
    let done = state
        .git_integrate(integrate(root, I::Continue))
        .await
        .unwrap();
    assert_eq!(
        done.outcome,
        vibe_protocol::GitWriteOutcome::Succeeded,
        "{}",
        done.output
    );
    assert_eq!(
        git(&project, &["rev-list", "--parents", "-n1", "HEAD"])
            .split(' ')
            .count(),
        3
    );
    assert_eq!(
        state.git_status(&target(root, "")).await.unwrap().operation,
        None
    );
    assert_eq!(
        state
            .git_integrate(integrate(
                root,
                I::TakeOurs {
                    paths: vec!["../x".into()]
                }
            ))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
}

#[tokio::test]
async fn rebases_skip_cherry_picks_abort_and_manual_resolution_stages() {
    use vibe_protocol::{GitHistoryAction as H, GitIntegrateAction as I};
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-integrate-2").await;
    let state = &server.state;
    let (root, project) = conflict_fixture(state, &base).await;
    let ours = git(&project, &["rev-parse", "HEAD"]);
    // Rebase main onto other: the conflicting commit is skipped.
    state
        .git_history_action(history(
            root,
            H::Rebase {
                onto: "other".into(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        state.git_status(&target(root, "")).await.unwrap().operation,
        Some(vibe_protocol::GitOperationState::Rebase)
    );
    let skipped = state.git_integrate(integrate(root, I::Skip)).await.unwrap();
    assert_eq!(
        skipped.outcome,
        vibe_protocol::GitWriteOutcome::Succeeded,
        "{}",
        skipped.output
    );
    assert_eq!(
        git(&project, &["rev-parse", "HEAD"]),
        git(&project, &["rev-parse", "other"])
    );
    git(&project, &["reset", "-q", "--hard", &ours]);
    // A conflicting cherry-pick is aborted back to where it started.
    let other = git(&project, &["rev-parse", "other"]);
    state
        .git_history_action(history(root, H::CherryPick { oid: other }))
        .await
        .unwrap();
    let aborted = state
        .git_integrate(integrate(root, I::Abort))
        .await
        .unwrap();
    assert_eq!(
        aborted.outcome,
        vibe_protocol::GitWriteOutcome::Succeeded,
        "{}",
        aborted.output
    );
    assert_eq!(git(&project, &["rev-parse", "HEAD"]), ours);
    // Merge again, resolve by hand and mark resolved; skip is refused for merges.
    state
        .git_history_action(history(
            root,
            H::Merge {
                revision: "other".into(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        state
            .git_integrate(integrate(root, I::Skip))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    std::fs::write(project.join("tracked.txt"), "both\n").unwrap();
    state
        .git_integrate(integrate(
            root,
            I::MarkResolved {
                paths: vec!["tracked.txt".into()],
            },
        ))
        .await
        .unwrap();
    let status = state.git_status(&target(root, "")).await.unwrap();
    assert!(status.entries.iter().all(|entry| entry.conflict.is_none()));
    state
        .git_integrate(integrate(root, I::Continue))
        .await
        .unwrap();
    assert_eq!(git(&project, &["show", "HEAD:tracked.txt"]), "both");
}

#[tokio::test]
async fn merge_file_returns_stages_and_diff3_regions() {
    use base64::Engine as _;
    use vibe_protocol::GitHistoryAction as H;
    let decode = |value: &Option<String>| {
        String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(value.as_deref().unwrap())
                .unwrap(),
        )
        .unwrap()
    };
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-merge-file").await;
    let state = &server.state;
    let project = base.join("project");
    init(&project);
    git(&project, &["config", "user.name", "Fixture"]);
    git(
        &project,
        &["config", "user.email", "fixture@example.invalid"],
    );
    commit_as(&project, "A", "base", "code.txt", "top\nmiddle\nbottom\n");
    git(&project, &["switch", "-q", "-c", "other"]);
    commit_as(
        &project,
        "B",
        "theirs",
        "code.txt",
        "TOP\nmiddle\nbottom theirs\n",
    );
    git(&project, &["switch", "-q", "main"]);
    commit_as(
        &project,
        "A",
        "ours",
        "code.txt",
        "top\nmiddle\nbottom ours\n",
    );
    let root = add_root(state, &project).await;
    let request = |path: &str| vibe_protocol::GitMergeFileRequest {
        target: target(root, ""),
        path: path.into(),
    };
    assert_eq!(
        state
            .git_merge_file(request("code.txt"))
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    state
        .git_history_action(history(
            root,
            H::Merge {
                revision: "other".into(),
            },
        ))
        .await
        .unwrap();
    let merge = state.git_merge_file(request("code.txt")).await.unwrap();
    assert_eq!(merge.conflicts, 1);
    assert_eq!(decode(&merge.base_base64), "top\nmiddle\nbottom\n");
    assert_eq!(decode(&merge.ours_base64), "top\nmiddle\nbottom ours\n");
    assert_eq!(decode(&merge.theirs_base64), "TOP\nmiddle\nbottom theirs\n");
    let merged = decode(&merge.merged_base64);
    // The one-sided change (TOP) merges cleanly; the last line conflicts.
    assert!(merged.starts_with("TOP\nmiddle\n<<<<<<< ours\nbottom ours\n||||||| base\nbottom\n=======\nbottom theirs\n>>>>>>> theirs\n"), "{merged}");
    assert!(!merge.binary);
    assert_eq!(
        state
            .git_merge_file(request("../x"))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
}

fn stash(
    root: WorkspaceRootId,
    action: vibe_protocol::GitStashAction,
) -> vibe_protocol::GitStashRequest {
    vibe_protocol::GitStashRequest {
        target: target(root, ""),
        action,
    }
}

#[tokio::test]
async fn stashes_save_pop_and_drop() {
    use vibe_protocol::GitStashAction as S;
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-stash").await;
    let state = &server.state;
    let (root, project) = history_fixture(state, &base).await;
    let repo = target(root, "");
    let list = || state.git_stashes(&repo);
    assert!(list().await.unwrap().entries.is_empty());
    std::fs::write(project.join("tracked.txt"), "wip\n").unwrap();
    std::fs::write(project.join("new.txt"), "untracked\n").unwrap();
    let saved = state
        .git_stash(stash(
            root,
            S::Save {
                message: Some("my work".into()),
                include_untracked: true,
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        saved.outcome,
        vibe_protocol::GitWriteOutcome::Succeeded,
        "{}",
        saved.output
    );
    assert!(!project.join("new.txt").exists());
    let entries = list().await.unwrap().entries;
    assert_eq!(entries.len(), 1);
    assert!(entries[0].message.contains("my work"));
    // A stale index/oid pair is refused; pop applies and removes.
    let entry = list().await.unwrap().entries[0].clone();
    assert_eq!(
        state
            .git_stash(stash(
                root,
                S::Pop {
                    index: 0,
                    oid: "0".repeat(40)
                }
            ))
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleTarget
    );
    let popped = state
        .git_stash(stash(
            root,
            S::Pop {
                index: 0,
                oid: entry.oid.clone(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        popped.outcome,
        vibe_protocol::GitWriteOutcome::Succeeded,
        "{}",
        popped.output
    );
    assert!(list().await.unwrap().entries.is_empty());
    assert_eq!(
        std::fs::read_to_string(project.join("tracked.txt")).unwrap(),
        "wip\n"
    );
    assert!(project.join("new.txt").exists());
    // Save again, then drop.
    state
        .git_stash(stash(
            root,
            S::Save {
                message: None,
                include_untracked: true,
            },
        ))
        .await
        .unwrap();
    let entry = list().await.unwrap().entries[0].clone();
    let dropped = state
        .git_stash(stash(
            root,
            S::Drop {
                index: 0,
                oid: entry.oid.clone(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(dropped.outcome, vibe_protocol::GitWriteOutcome::Succeeded);
    assert!(list().await.unwrap().entries.is_empty());
}

#[tokio::test]
async fn stashes_apply_and_refuse_bad_messages() {
    use vibe_protocol::GitStashAction as S;
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-stash-apply").await;
    let state = &server.state;
    let (root, project) = history_fixture(state, &base).await;
    let repo = target(root, "");
    let list = || state.git_stashes(&repo);
    std::fs::write(project.join("tracked.txt"), "wip\n").unwrap();
    std::fs::write(project.join("new.txt"), "untracked\n").unwrap();
    state
        .git_stash(stash(
            root,
            S::Save {
                message: None,
                include_untracked: true,
            },
        ))
        .await
        .unwrap();
    let entry = list().await.unwrap().entries[0].clone();
    // Apply keeps the entry.
    let applied = state
        .git_stash(stash(
            root,
            S::Apply {
                index: 0,
                oid: entry.oid.clone(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(
        applied.outcome,
        vibe_protocol::GitWriteOutcome::Succeeded,
        "{}",
        applied.output
    );
    assert_eq!(list().await.unwrap().entries.len(), 1);
    assert_eq!(
        state
            .git_stash(stash(
                root,
                S::Save {
                    message: Some("bad\nmessage".into()),
                    include_untracked: false,
                }
            ))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
}

#[tokio::test]
async fn askpass_questions_flow_from_the_cli_helper_to_the_main_window_and_back() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-askpass").await;
    let state = &server.state;
    init(&base.join("p"));
    let root = add_root(state, &base.join("p")).await;
    let hello = |component| Hello {
        component,
        component_version: "test".into(),
        protocols: vibe_protocol::ProtocolRange::CURRENT,
        capabilities: vibe_protocol::CapabilitySet::new(vec![]).unwrap(),
    };
    let (desktop, cli) = (
        hello(vibe_protocol::ComponentKind::Desktop),
        hello(vibe_protocol::ComponentKind::Cli),
    );
    let call = |method: &str, params: serde_json::Value| Request::new(method, params).unwrap();
    let location = state.git_locate(&target(root, "")).await.unwrap();
    let (scope, _environment) = state.git_network_environment(&location).await;
    let token = scope.token.clone();
    let ask = call(
        "git.helper.askpass",
        serde_json::json!({"token": token, "prompt": "Password for 'https://u@example.com': "}),
    );
    // The main window cannot impersonate the helper.
    let refused = serde_json::to_string(&dispatch(&ask, Some(&desktop), state).await).unwrap();
    assert!(refused.contains("only the Git helper may ask"), "{refused}");
    let (answered, ()) = tokio::join!(dispatch(&ask, Some(&cli), state), async {
        let pending = call(
            "git.prompt.pending",
            serde_json::json!({"target": target(root, "")}),
        );
        let prompt = loop {
            let response =
                serde_json::to_value(dispatch(&pending, Some(&desktop), state).await).unwrap();
            if let Some(prompt) = response["result"]["prompt"].as_object() {
                break prompt.clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        assert_eq!(prompt["secret"], true);
        let answer = call(
            "git.prompt.answer",
            serde_json::json!({"target": target(root, ""), "id": prompt["id"], "answer": "s3cret"}),
        );
        let response =
            serde_json::to_value(dispatch(&answer, Some(&desktop), state).await).unwrap();
        assert_eq!(response["result"]["accepted"], true);
    });
    let answered = serde_json::to_value(answered).unwrap();
    assert_eq!(answered["result"]["answer"], "s3cret");
    drop(scope);
    let expired = serde_json::to_string(&dispatch(&ask, Some(&cli), state).await).unwrap();
    assert!(
        expired.contains("unknown or expired helper token"),
        "{expired}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn network_git_asks_through_the_helper_environment() {
    use std::os::unix::fs::PermissionsExt as _;
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    init(&base.join("p"));
    let record = base.join("asked");
    let helper = base.join("helper.sh");
    std::fs::write(
        &helper,
        format!(
            "#!/bin/sh\nprintf '%s|%s\\n' \"$VIBE_GIT_HELPER_TOKEN\" \"$1\" >> '{}'\necho answered\n",
            record.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let output = run_git(
        GitCommand::new(GitAccess::Network, &base.join("p"))
            .unwrap()
            .environment(askpass::helper_environment(&helper, "tok", "/tmp/s.sock"))
            .environment([
                ("GIT_CONFIG_GLOBAL", "/nonexistent"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
            ])
            .args(["credential", "fill"])
            .stdin(b"protocol=https\nhost=example.com\n\n".to_vec()),
    )
    .await
    .unwrap();
    assert!(output.success());
    let filled = String::from_utf8(output.stdout).unwrap();
    assert!(
        filled.contains("username=answered") && filled.contains("password=answered"),
        "{filled}"
    );
    let asked = std::fs::read_to_string(record).unwrap();
    assert!(
        asked.starts_with("tok|Username for 'https://example.com': "),
        "{asked}"
    );
}

async fn remote_done(
    state: &ServiceState,
    root: WorkspaceRootId,
    action: vibe_protocol::GitRemoteAction,
) -> vibe_protocol::GitRemoteFinished {
    let started = state
        .git_remote_start(vibe_protocol::GitRemoteRequest {
            target: target(root, ""),
            action,
        })
        .await
        .unwrap();
    let location = state.git_locate(&target(root, "")).await.unwrap();
    for _ in 0..2000 {
        let status = state.git_remote_status(&location);
        if status.running.is_none()
            && let Some(finished) = status.finished
            && finished.op_id == started.op_id
        {
            return finished;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("network operation did not finish");
}

fn push_action(branch: &str, upstream: bool, force: bool) -> vibe_protocol::GitRemoteAction {
    vibe_protocol::GitRemoteAction::Push {
        remote: "origin".into(),
        branch: branch.into(),
        remote_branch: branch.into(),
        set_upstream: upstream,
        force_with_lease: force,
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn fetch_pull_push_with_a_local_bare_remote() {
    use vibe_protocol::{GitPullMode, GitRemoteAction as A, GitWriteOutcome as O};
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-remote").await;
    let state = &server.state;
    init(&base.join("seed"));
    git(&base, &["clone", "-q", "--bare", "seed", "remote.git"]);
    git(&base, &["clone", "-q", "remote.git", "a"]);
    git(&base, &["clone", "-q", "remote.git", "b"]);
    let a = base.join("a");
    let b = base.join("b");
    pin_config(&a);
    pin_config(&b);
    let root = add_root(state, &a).await;
    assert_eq!(
        state.git_remotes(&target(root, "")).await.unwrap().names,
        ["origin"]
    );

    // Push a new branch with upstream.
    git(&a, &["switch", "-q", "-c", "feature"]);
    std::fs::write(a.join("tracked.txt"), "a1\n").unwrap();
    git(&a, &["commit", "-qam", "a1"]);
    let pushed = remote_done(state, root, push_action("feature", true, false)).await;
    let result = pushed.result.expect("push result");
    assert_eq!(result.outcome, O::Succeeded, "{}", result.output);
    assert_eq!(
        pushed.command,
        "git push --progress --set-upstream origin refs/heads/feature:refs/heads/feature"
    );
    assert_eq!(
        git(&base.join("remote.git"), &["rev-parse", "feature"]),
        git(&a, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        git(&a, &["rev-parse", "--abbrev-ref", "@{u}"]),
        "origin/feature"
    );

    // Someone else pushes; fetch shows we are behind and pull fast-forwards.
    git(&b, &["fetch", "-q"]);
    git(&b, &["switch", "-q", "feature"]);
    std::fs::write(b.join("tracked.txt"), "b1\n").unwrap();
    git(&b, &["commit", "-qam", "b1"]);
    git(&b, &["push", "-q"]);
    let fetched = remote_done(
        state,
        root,
        A::Fetch {
            remote: None,
            prune: true,
        },
    )
    .await;
    assert_eq!(fetched.result.unwrap().outcome, O::Succeeded);
    let status = state.git_status(&target(root, "")).await.unwrap();
    assert_eq!(
        status.upstream.as_ref().map(|u| (u.ahead, u.behind)),
        Some((0, 1))
    );
    let pulled = remote_done(
        state,
        root,
        A::Pull {
            mode: GitPullMode::Merge,
            autostash: true,
        },
    )
    .await;
    let pulled = pulled.result.unwrap();
    assert_eq!(pulled.outcome, O::Succeeded, "{}", pulled.output);
    assert_eq!(
        std::fs::read_to_string(a.join("tracked.txt")).unwrap(),
        "b1\n"
    );

    // The remote moved again after we last looked: a lease push is refused, and after a
    // fetch `--force-if-includes` still refuses to overwrite unseen work.
    git(&a, &["pull", "-q", "--ff-only"]);
    std::fs::write(b.join("tracked.txt"), "b2\n").unwrap();
    git(&b, &["commit", "-qam", "b2"]);
    git(&b, &["push", "-q"]);
    git(&a, &["commit", "-q", "--amend", "-m", "rewritten"]);
    let refused = remote_done(state, root, push_action("feature", false, true))
        .await
        .result
        .unwrap();
    assert_eq!(refused.outcome, O::Failed, "{}", refused.output);
    remote_done(
        state,
        root,
        A::Fetch {
            remote: Some("origin".into()),
            prune: false,
        },
    )
    .await;
    let refused = remote_done(state, root, push_action("feature", false, true))
        .await
        .result
        .unwrap();
    assert_eq!(refused.outcome, O::Failed, "{}", refused.output);
    assert_eq!(
        git(
            &base.join("remote.git"),
            &["log", "-1", "--format=%s", "feature"]
        ),
        "b2"
    );

    // Unknown remotes and option-like names never reach Git.
    for action in [
        A::Fetch {
            remote: Some("--upload-pack=touch x".into()),
            prune: false,
        },
        A::Push {
            remote: "elsewhere".into(),
            branch: "feature".into(),
            remote_branch: "feature".into(),
            set_upstream: false,
            force_with_lease: false,
        },
        A::Push {
            remote: "origin".into(),
            branch: "feature".into(),
            remote_branch: "-f".into(),
            set_upstream: false,
            force_with_lease: false,
        },
    ] {
        let error = state
            .git_remote_start(vibe_protocol::GitRemoteRequest {
                target: target(root, ""),
                action,
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
    }
}

#[tokio::test]
async fn a_cancelled_network_operation_ends_git_and_reports_unknown() {
    use vibe_protocol::{GitRemoteAction as A, GitWriteOutcome as O};
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let server = server(&temporary, "git-remote-cancel").await;
    let state = &server.state;
    let a = base.join("a");
    init(&a);
    git(&a, &["config", "protocol.ext.allow", "always"]);
    git(&a, &["remote", "add", "slow", "ext::sh -c sleep% 30"]);
    let root = add_root(state, &a).await;
    let started = state
        .git_remote_start(vibe_protocol::GitRemoteRequest {
            target: target(root, ""),
            action: A::Fetch {
                remote: Some("slow".into()),
                prune: false,
            },
        })
        .await
        .unwrap();
    let location = state.git_locate(&target(root, "")).await.unwrap();
    let running = state.git_remote_status(&location).running.expect("running");
    assert_eq!(running.op_id, started.op_id);
    // A second operation on the same repository waits for the first.
    let busy = state
        .git_remote_start(vibe_protocol::GitRemoteRequest {
            target: target(root, ""),
            action: A::Fetch {
                remote: None,
                prune: false,
            },
        })
        .await
        .unwrap_err();
    assert_eq!(busy.code, ErrorCode::Conflict);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!state.git_remote_cancel(&location, "other"));
    let clock = std::time::Instant::now();
    assert!(state.git_remote_cancel(&location, &started.op_id));
    let finished = loop {
        if let Some(finished) = state.git_remote_status(&location).finished {
            break finished;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    assert!(clock.elapsed() < std::time::Duration::from_secs(10));
    assert!(finished.cancelled);
    assert_eq!(finished.result.unwrap().outcome, O::Unknown);
}

#[cfg(unix)]
#[test]
fn retired_rebase_files_are_removed_once_stale_without_following_links() {
    let state = tempfile::tempdir().unwrap();
    let parent = state.path().join("git-rebase");
    let (old, fresh) = (parent.join("old"), parent.join("fresh"));
    for directory in [&old, &fresh] {
        std::fs::create_dir_all(directory).unwrap();
        std::fs::write(directory.join("todo"), "pick 1\n").unwrap();
    }
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), parent.join("link")).unwrap();
    let two_days = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 24 * 3600);
    std::fs::File::open(&old)
        .unwrap()
        .set_modified(two_days)
        .unwrap();
    remove_retired_rebase_files(state.path());
    assert!(!old.exists());
    // A rebase stopped moments ago may still need its files; links are never followed.
    assert!(fresh.join("todo").is_file());
    assert!(outside.path().is_dir());
    // Once nothing is left the directory itself goes; a missing directory is a no-op.
    std::fs::remove_dir_all(&fresh).unwrap();
    std::fs::remove_file(parent.join("link")).unwrap();
    remove_retired_rebase_files(state.path());
    assert!(!parent.exists());
    remove_retired_rebase_files(state.path());
}
