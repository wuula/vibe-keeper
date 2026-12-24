//! Parser for `git status --porcelain=v2 -z --branch` (ADR0453).
use vibe_protocol::{
    GIT_STATUS_MAX_ENTRIES, GitConflict, GitFileState, GitHead, GitStatusEntry, GitUpstream,
};

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ParsedStatus {
    pub oid: Option<String>,
    pub head: Option<String>,
    pub upstream: Option<GitUpstream>,
    pub entries: Vec<GitStatusEntry>,
    pub truncated: bool,
}

impl ParsedStatus {
    pub(super) fn head(&self) -> GitHead {
        match (self.head.as_deref(), self.oid.as_deref()) {
            (Some("(detached)") | None, Some(oid)) if oid != "(initial)" => GitHead::Detached {
                oid: oid.to_owned(),
            },
            (Some(name), Some(oid)) if name != "(detached)" && oid != "(initial)" => {
                GitHead::Branch {
                    name: name.to_owned(),
                    oid: oid.to_owned(),
                }
            }
            (Some(name), _) if name != "(detached)" => GitHead::Unborn {
                name: name.to_owned(),
            },
            _ => GitHead::Unborn {
                name: String::new(),
            },
        }
    }
}

fn state(code: u8) -> Option<GitFileState> {
    Some(match code {
        b'.' => GitFileState::Unmodified,
        b'M' => GitFileState::Modified,
        b'T' => GitFileState::TypeChanged,
        b'A' => GitFileState::Added,
        b'D' => GitFileState::Deleted,
        b'R' => GitFileState::Renamed,
        b'C' => GitFileState::Copied,
        _ => return None,
    })
}

fn conflict(xy: &[u8]) -> Option<GitConflict> {
    Some(match xy {
        b"DD" => GitConflict::BothDeleted,
        b"AU" => GitConflict::AddedByUs,
        b"UD" => GitConflict::DeletedByThem,
        b"UA" => GitConflict::AddedByThem,
        b"DU" => GitConflict::DeletedByUs,
        b"AA" => GitConflict::BothAdded,
        b"UU" => GitConflict::BothModified,
        _ => return None,
    })
}

/// A usable repository-relative path: UTF-8, no control characters, not absolute.
fn path(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    (!text.is_empty()
        && !text.starts_with('/')
        && text.len() <= 4096
        && !text.chars().any(char::is_control))
    .then(|| text.to_owned())
}

/// Splits `count` space-separated fields, returning them and the remainder (the path).
fn fields(record: &[u8], count: usize) -> Option<(Vec<&[u8]>, &[u8])> {
    let mut parts = Vec::with_capacity(count);
    let mut rest = record;
    for _ in 0..count {
        let space = rest.iter().position(|b| *b == b' ')?;
        parts.push(&rest[..space]);
        rest = &rest[space + 1..];
    }
    Some((parts, rest))
}

/// Parses NUL-separated porcelain v2 output. Entries that cannot be represented safely (non-UTF-8
/// or control-character paths) are skipped and reported as `truncated`.
pub(super) fn parse(bytes: &[u8], stdout_truncated: bool) -> ParsedStatus {
    let mut parsed = ParsedStatus {
        truncated: stdout_truncated,
        ..ParsedStatus::default()
    };
    let mut records = bytes.split(|b| *b == 0).peekable();
    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        if records.peek().is_none() && stdout_truncated {
            break; // The last record may be cut off.
        }
        if let Some(header) = record.strip_prefix(b"# ") {
            let text = String::from_utf8_lossy(header);
            let (key, value) = text.split_once(' ').unwrap_or((&text, ""));
            match key {
                "branch.oid" => parsed.oid = Some(value.to_owned()),
                "branch.head" => parsed.head = Some(value.to_owned()),
                "branch.upstream" => {
                    parsed.upstream = Some(GitUpstream {
                        name: value.to_owned(),
                        ahead: 0,
                        behind: 0,
                    });
                }
                "branch.ab" => {
                    if let (Some(upstream), Some((ahead, behind))) =
                        (parsed.upstream.as_mut(), value.split_once(' '))
                    {
                        upstream.ahead = ahead.trim_start_matches('+').parse().unwrap_or(0);
                        upstream.behind = behind.trim_start_matches('-').parse().unwrap_or(0);
                    }
                }
                _ => {}
            }
            continue;
        }
        if parsed.entries.len() >= GIT_STATUS_MAX_ENTRIES {
            parsed.truncated = true;
            break;
        }
        let entry = match record.first() {
            Some(b'1') => fields(record, 8).and_then(|(parts, rest)| {
                let xy = parts[1];
                Some(GitStatusEntry {
                    path: path(rest)?,
                    original_path: None,
                    index: state(*xy.first()?)?,
                    worktree: state(*xy.get(1)?)?,
                    conflict: None,
                    submodule: parts[2].first() == Some(&b'S'),
                })
            }),
            Some(b'2') => {
                let original = records.next();
                fields(record, 9).and_then(|(parts, rest)| {
                    let xy = parts[1];
                    Some(GitStatusEntry {
                        path: path(rest)?,
                        original_path: Some(path(original?)?),
                        index: state(*xy.first()?)?,
                        worktree: state(*xy.get(1)?)?,
                        conflict: None,
                        submodule: parts[2].first() == Some(&b'S'),
                    })
                })
            }
            Some(b'u') => fields(record, 10).and_then(|(parts, rest)| {
                Some(GitStatusEntry {
                    path: path(rest)?,
                    original_path: None,
                    index: GitFileState::Unmodified,
                    worktree: GitFileState::Modified,
                    conflict: Some(conflict(parts[1])?),
                    submodule: parts[2].first() == Some(&b'S'),
                })
            }),
            Some(b'?') => record
                .strip_prefix(b"? ")
                .and_then(path)
                .map(|path| GitStatusEntry {
                    path,
                    original_path: None,
                    index: GitFileState::Unmodified,
                    worktree: GitFileState::Untracked,
                    conflict: None,
                    submodule: false,
                }),
            Some(b'!') => continue,
            _ => None,
        };
        match entry {
            Some(entry) => parsed.entries.push(entry),
            None => parsed.truncated = true,
        }
    }
    parsed
}
