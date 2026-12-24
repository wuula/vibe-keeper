//! ADR0453 §5.10: paged commit history. The first page fixes the starting commits (all
//! branches, tags and HEAD, or one revision); later pages walk from the same commits, so new
//! commits made meanwhile never shift pages. Starting points go through standard input.
use super::{git_error, valid_repo_path};
use crate::{ApiError, ServiceState, invalid_request};
use vibe_platform::{GitAccess, GitBudget, GitCommand, GitExecError, run_git};
use vibe_protocol::{GIT_LOG_PAGE_MAX, GitLog, GitLogCommit, GitLogRequest};

const FIELD: char = '\u{1f}';
const TIPS_MAX: usize = 5000;

fn is_oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn plain(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && !text.starts_with('-')
        && !text.chars().any(char::is_control)
}

fn valid_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
}

/// Parses NUL-separated records of unit-separator fields.
pub(super) fn parse_log(bytes: &[u8]) -> Vec<GitLogCommit> {
    bytes
        .split(|b| *b == 0)
        .filter_map(|record| {
            let text = String::from_utf8_lossy(record);
            let text = text.trim_start_matches('\n');
            let fields: Vec<&str> = text.split(FIELD).collect();
            let [oid, parents, author, email, time, refs, subject] = fields[..] else {
                return None;
            };
            is_oid(oid).then(|| GitLogCommit {
                oid: oid.to_owned(),
                parents: parents
                    .split(' ')
                    .filter(|p| is_oid(p))
                    .map(str::to_owned)
                    .collect(),
                author: author.chars().take(200).collect(),
                email: email.chars().take(200).collect(),
                time: time.parse().unwrap_or(0),
                refs: refs
                    .split(", ")
                    .filter(|r| !r.is_empty())
                    .map(|r| r.chars().take(200).collect())
                    .collect(),
                subject: subject.chars().take(500).collect(),
            })
        })
        .collect()
}

impl ServiceState {
    pub(super) async fn git_log(&self, request: GitLogRequest) -> Result<GitLog, ApiError> {
        let filter = &request.filter;
        if !valid_request(&request) {
            return Err(invalid_request("invalid log request"));
        }
        let location = self.git_locate(&request.target).await?;
        let tips = match request.tips {
            Some(tips) => tips,
            None => starting_points(&location, filter).await?,
        };
        if tips.is_empty() {
            return Ok(GitLog {
                commits: Vec::new(),
                tips,
                has_more: false,
            });
        }
        let mut command = GitCommand::new(GitAccess::Read, &location.toplevel)
            .map_err(git_error)?
            .budget(GitBudget {
                stdout_bytes: 4 * 1024 * 1024,
                stderr_bytes: 0,
                timeout: Some(std::time::Duration::from_secs(10)),
            })
            .stdin(tips.join("\n").into_bytes())
            .args([
                "log",
                "--stdin",
                "--topo-order",
                "-z",
                "--decorate=short",
                "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%D%x1f%s",
            ])
            .arg(format!("--skip={}", request.skip))
            .arg(format!("--max-count={}", request.limit + 1));
        if let Some(author) = &filter.author {
            command = command
                .args(["--regexp-ignore-case", "--fixed-strings"])
                .arg(format!("--author={author}"));
        }
        if let Some(text) = &filter.text {
            command = command
                .args(["--regexp-ignore-case", "--fixed-strings"])
                .arg(format!("--grep={text}"));
        }
        if filter.author.is_some() && filter.text.is_some() {
            // Author and message filters must both match (Git ORs them otherwise).
            command = command.arg("--all-match");
        }
        if let Some(since) = &filter.since {
            command = command.arg(format!("--since={since}"));
        }
        if filter.follow {
            command = command.arg("--follow");
        }
        let scope = location.scope_pathspec().map(str::to_owned);
        match (&filter.path, scope) {
            (Some(path), _) => command = command.args(["--", path]),
            (None, Some(prefix)) => command = command.args(["--", &prefix]),
            (None, None) => {}
        }
        let output = run_git(command).await.map_err(git_error)?;
        if !output.success() {
            return Err(git_error(GitExecError::Unavailable));
        }
        let mut commits = parse_log(&output.stdout);
        if output.stdout_truncated {
            commits.pop();
        }
        let has_more = commits.len() > request.limit as usize || output.stdout_truncated;
        commits.truncate(request.limit as usize);
        Ok(GitLog {
            commits,
            tips,
            has_more,
        })
    }
}

/// The commits a log walks from: one revision, or every branch, remote branch, tag and HEAD.
async fn starting_points(
    location: &super::Location,
    filter: &vibe_protocol::GitLogFilter,
) -> Result<Vec<String>, ApiError> {
    let mut command = GitCommand::new(GitAccess::Read, &location.toplevel)
        .map_err(git_error)?
        .budget(GitBudget {
            stdout_bytes: 1024 * 1024,
            ..GitBudget::QUERY
        })
        .args(["rev-parse", "--verify", "-q"]);
    command = match &filter.revision {
        Some(revision) => command.arg(format!("{revision}^{{commit}}")),
        None => {
            // All references plus HEAD; unborn repositories have none.
            GitCommand::new(GitAccess::Read, &location.toplevel)
                .map_err(git_error)?
                .budget(GitBudget {
                    stdout_bytes: 1024 * 1024,
                    ..GitBudget::QUERY
                })
                .args(["rev-parse", "--branches", "--remotes", "--tags"])
        }
    };
    let output = run_git(command).await.map_err(git_error)?;
    let mut tips: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| is_oid(line))
        .map(str::to_owned)
        .collect();
    if filter.revision.is_some() && tips.is_empty() {
        return Err(invalid_request("unknown revision"));
    }
    if filter.revision.is_none() {
        let head = run_git(
            GitCommand::new(GitAccess::Read, &location.toplevel)
                .map_err(git_error)?
                .args(["rev-parse", "-q", "--verify", "HEAD^{commit}"]),
        )
        .await
        .map_err(git_error)?;
        let head = String::from_utf8_lossy(&head.stdout).trim().to_owned();
        if is_oid(&head) {
            tips.push(head);
        }
    }
    tips.sort();
    tips.dedup();
    tips.truncate(TIPS_MAX);
    Ok(tips)
}

fn valid_request(request: &GitLogRequest) -> bool {
    let filter = &request.filter;
    !(request.limit == 0
        || request.limit > GIT_LOG_PAGE_MAX
        || filter.revision.as_deref().is_some_and(|r| !plain(r, 255))
        || filter.author.as_deref().is_some_and(|a| !plain(a, 200))
        || filter.text.as_deref().is_some_and(|t| !plain(t, 200))
        || filter.path.as_deref().is_some_and(|p| !valid_repo_path(p))
        || filter.since.as_deref().is_some_and(|d| !valid_date(d))
        || (filter.follow && filter.path.is_none())
        || request
            .tips
            .as_ref()
            .is_some_and(|tips| tips.len() > TIPS_MAX || !tips.iter().all(|t| is_oid(t))))
}

/// Parses `diff-tree -z --name-status` output (`status\0path\0` or `R100\0from\0to\0`).
pub(super) fn parse_name_status(
    bytes: &[u8],
    max: usize,
) -> (Vec<vibe_protocol::GitChangedPath>, bool) {
    let mut parts = bytes
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned());
    let mut files = Vec::new();
    while let Some(status) = parts.next() {
        let letter = status.chars().next().unwrap_or('M').to_string();
        let renamed = matches!(letter.as_str(), "R" | "C");
        let Some(first) = parts.next() else { break };
        let (path, original_path) = if renamed {
            let Some(second) = parts.next() else { break };
            (second, Some(first))
        } else {
            (first, None)
        };
        if files.len() == max {
            return (files, true);
        }
        files.push(vibe_protocol::GitChangedPath {
            path,
            original_path,
            status: letter,
        });
    }
    (files, false)
}

impl ServiceState {
    /// ADR0453 §5.10: message, authorship and changed files of one commit (against its first
    /// parent, or against `base` to compare two commits).
    pub(super) async fn git_commit_detail(
        &self,
        request: vibe_protocol::GitCommitDetailRequest,
    ) -> Result<vibe_protocol::GitCommitDetail, ApiError> {
        if !is_oid(&request.oid) || request.base.as_deref().is_some_and(|b| !is_oid(b)) {
            return Err(invalid_request("invalid commit id"));
        }
        let location = self.git_locate(&request.target).await?;
        let read = |args: Vec<String>| {
            let command = GitCommand::new(GitAccess::Read, &location.toplevel).map(|command| {
                command
                    .budget(GitBudget {
                        stdout_bytes: 2 * 1024 * 1024,
                        stderr_bytes: 0,
                        timeout: Some(std::time::Duration::from_secs(10)),
                    })
                    .args(args)
            });
            async move {
                run_git(command.map_err(git_error)?)
                    .await
                    .map_err(git_error)
            }
        };
        let meta = read(vec![
            "show".into(),
            "-s".into(),
            "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%cn%x1f%ct%x1f%B".into(),
            format!("{}^{{commit}}", request.oid),
        ])
        .await?;
        if !meta.success() {
            return Err(ApiError::new(
                vibe_protocol::ErrorCode::NotFound,
                "no such commit",
                false,
            ));
        }
        let text = String::from_utf8_lossy(&meta.stdout).into_owned();
        let fields: Vec<&str> = text.splitn(8, FIELD).collect();
        let [
            oid,
            parents,
            author,
            email,
            author_time,
            committer,
            committer_time,
            message,
        ] = fields[..]
        else {
            return Err(git_error(GitExecError::Unavailable));
        };
        let parents: Vec<String> = parents
            .split(' ')
            .filter(|p| is_oid(p))
            .map(str::to_owned)
            .collect();
        let base = request.base.clone().or_else(|| parents.first().cloned());
        let mut args: Vec<String> = vec![
            "diff-tree".into(),
            "-r".into(),
            "-z".into(),
            "-M".into(),
            "--name-status".into(),
            "--no-commit-id".into(),
        ];
        match &base {
            Some(base) => args.extend([base.clone(), oid.to_owned()]),
            None => args.extend(["--root".into(), oid.to_owned()]),
        }
        if let Some(prefix) = location.scope_pathspec() {
            args.extend(["--".into(), prefix.to_owned()]);
        }
        let diff = read(args).await?;
        if !diff.success() {
            return Err(git_error(GitExecError::Unavailable));
        }
        let (files, truncated) =
            parse_name_status(&diff.stdout, vibe_protocol::GIT_STATUS_MAX_ENTRIES);
        let mut message = message.trim_end().to_owned();
        if message.len() > 64 * 1024 {
            let mut end = 64 * 1024;
            while !message.is_char_boundary(end) {
                end -= 1;
            }
            message.truncate(end);
        }
        Ok(vibe_protocol::GitCommitDetail {
            oid: oid.to_owned(),
            parents,
            author: author.to_owned(),
            email: email.to_owned(),
            author_time: author_time.parse().unwrap_or(0),
            committer: committer.to_owned(),
            committer_time: committer_time.parse().unwrap_or(0),
            message,
            base,
            files,
            truncated: truncated || diff.stdout_truncated,
        })
    }
}

/// Parses `git blame --porcelain`: a header `<oid> <orig> <final> [<count>]` starts each group;
/// commit details follow the first time an id appears; content lines start with a tab.
pub(super) fn parse_blame(text: &str) -> vibe_protocol::GitBlame {
    use vibe_protocol::{GitBlameCommit, GitBlameHunk};
    let mut hunks: Vec<GitBlameHunk> = Vec::new();
    let mut commits: Vec<GitBlameCommit> = Vec::new();
    let mut current: Option<usize> = None;
    for line in text.lines() {
        if line.starts_with('\t') {
            continue;
        }
        let mut parts = line.split(' ');
        let first = parts.next().unwrap_or_default();
        if is_oid(first) {
            let (Some(_orig), Some(final_line)) = (parts.next(), parts.next()) else {
                continue;
            };
            let Ok(final_line) = final_line.parse::<u32>() else {
                continue;
            };
            if let Some(index) = commits.iter().position(|c| c.oid == first) {
                current = Some(index);
            } else {
                commits.push(GitBlameCommit {
                    oid: first.to_owned(),
                    author: String::new(),
                    time: 0,
                    summary: String::new(),
                    uncommitted: first.bytes().all(|b| b == b'0'),
                });
                current = Some(commits.len() - 1);
            }
            // Extend the previous hunk when the same commit continues on the next line.
            let extends = hunks
                .last()
                .is_some_and(|last| last.oid == first && last.start + last.count == final_line);
            if let (true, Some(last)) = (extends, hunks.last_mut()) {
                last.count += 1;
            } else {
                hunks.push(GitBlameHunk {
                    start: final_line,
                    count: 1,
                    oid: first.to_owned(),
                });
            }
            continue;
        }
        let Some(index) = current else { continue };
        let commit = &mut commits[index];
        let value = line.split_once(' ').map_or("", |(_, rest)| rest);
        match first {
            "author" => commit.author = value.chars().take(200).collect(),
            "author-time" => commit.time = value.parse().unwrap_or(0),
            "summary" => commit.summary = value.chars().take(300).collect(),
            _ => {}
        }
    }
    vibe_protocol::GitBlame {
        hunks,
        commits,
        truncated: false,
    }
}

impl ServiceState {
    /// ADR0453 §5.11: who last changed each line (no textconv; working-tree file by default).
    pub(super) async fn git_blame(
        &self,
        request: vibe_protocol::GitBlameRequest,
    ) -> Result<vibe_protocol::GitBlame, ApiError> {
        if !valid_repo_path(&request.path)
            || request.revision.as_deref().is_some_and(|r| !is_oid(r))
        {
            return Err(invalid_request("invalid blame request"));
        }
        let location = self.git_locate(&request.target).await?;
        if let Some(prefix) = location.scope_pathspec()
            && !request.path.starts_with(&format!("{prefix}/"))
        {
            return Err(invalid_request("path is outside the workspace root"));
        }
        let mut command = GitCommand::new(GitAccess::Read, &location.toplevel)
            .map_err(git_error)?
            .budget(GitBudget {
                stdout_bytes: 8 * 1024 * 1024,
                stderr_bytes: 0,
                timeout: Some(std::time::Duration::from_secs(20)),
            })
            .args(["blame", "--porcelain", "--no-textconv"]);
        if let Some(revision) = &request.revision {
            command = command.arg(revision);
        }
        let output = run_git(command.args(["--", &request.path]))
            .await
            .map_err(git_error)?;
        if !output.success() {
            return Err(ApiError::new(
                vibe_protocol::ErrorCode::NotFound,
                "the file has no history here",
                false,
            ));
        }
        let mut blame = parse_blame(&String::from_utf8_lossy(&output.stdout));
        blame.truncated = output.stdout_truncated;
        Ok(blame)
    }
}
