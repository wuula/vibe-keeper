//! ADR0581: a read-only index of finished conversations in each tool's own records.
//!
//! Listing first compares file times only; record heads are parsed for the rows a page needs and
//! reused while the file is unchanged. Unreadable or unrecognised records are skipped.
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;
use vibe_protocol::ToolKind;

const RECENT_MS: u64 = 7 * 24 * 60 * 60 * 1000;
const FIRST_PAGE_MIN: usize = 20;
const FIRST_PAGE_MAX: usize = 200;
const PAGE_SIZE: usize = 50;
const MAX_DEPTH: usize = 4;
const MAX_ENTRIES: usize = 200_000;
const MAX_INDEXED: usize = 100_000;
const HEAD_BYTES: u64 = 1024 * 1024;
const TAIL_BYTES: u64 = 64 * 1024;
const MAX_TITLE_BYTES: u64 = 16 * 1024 * 1024;
const TITLE_CHARACTERS: usize = 120;
const BATCH: usize = 64;
const WORKERS: usize = 4;

/// One finished conversation as listed; `home` is the tool home that holds its record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastSession {
    pub tool: ToolKind,
    pub home: PathBuf,
    pub native_id: Uuid,
    /// The directory the conversation was started in, which the native resume command needs.
    pub working_directory: PathBuf,
    /// The tool's own title, or the first question.
    pub title: String,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub struct PastSessionQuery {
    /// Whitespace-separated terms; all must appear in the title or directory.
    pub text: String,
    pub directory: Option<PathBuf>,
    pub before: Option<PastSessionCursor>,
    /// Names the user gave conversations in Vibe Keeper; they replace the tool's title.
    pub names: HashMap<Uuid, String>,
}

/// The oldest row already shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PastSessionCursor {
    pub updated_at_ms: u64,
    pub native_id: Uuid,
}

impl std::fmt::Display for PastSessionCursor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}.{}", self.updated_at_ms, self.native_id)
    }
}

impl std::str::FromStr for PastSessionCursor {
    type Err = ();
    fn from_str(value: &str) -> Result<Self, ()> {
        let (at, id) = value.split_once('.').ok_or(())?;
        Ok(Self {
            updated_at_ms: at.parse().map_err(|_| ())?,
            native_id: Uuid::parse_str(id).map_err(|_| ())?,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PastSessionPage {
    pub sessions: Vec<PastSession>,
    pub next: Option<PastSessionCursor>,
}

type Stamp = (u64, Option<SystemTime>);

#[derive(Debug, Clone)]
struct Parsed {
    working_directory: PathBuf,
    title: String,
}

#[derive(Debug, Clone)]
struct Candidate {
    tool: ToolKind,
    home: PathBuf,
    native_id: Uuid,
    updated_at_ms: u64,
    source: Source,
}

#[derive(Debug, Clone)]
enum Source {
    Record {
        path: PathBuf,
        stamp: Stamp,
        /// Codex keeps generated titles outside the record.
        title: Option<String>,
    },
    Ready(Parsed),
}

impl Candidate {
    const fn cursor(&self) -> PastSessionCursor {
        PastSessionCursor {
            updated_at_ms: self.updated_at_ms,
            native_id: self.native_id,
        }
    }
}

/// Parsed record heads by path; `None` marks a record that is never listed.
#[derive(Debug, Default)]
pub struct PastSessionIndex {
    parsed: HashMap<PathBuf, (Stamp, Option<Parsed>)>,
}

impl PastSessionIndex {
    /// Newest first. Without a filter the first page holds the last seven days (ADR0581 rule 3).
    /// `excluded` names conversations that are open now.
    #[must_use]
    pub fn page<S: std::hash::BuildHasher>(
        &mut self,
        homes: &[(ToolKind, PathBuf)],
        query: &PastSessionQuery,
        excluded: &HashSet<Uuid, S>,
        now_ms: u64,
    ) -> PastSessionPage {
        let mut candidates = homes
            .iter()
            .flat_map(|(tool, home)| candidates(*tool, home))
            .filter(|row| !excluded.contains(&row.native_id))
            .filter(|row| query.before.is_none_or(|before| row.cursor() < before))
            .collect::<Vec<_>>();
        candidates.sort_by_key(|row| std::cmp::Reverse(row.cursor()));
        let terms = query
            .text
            .split_whitespace()
            .map(str::to_lowercase)
            .collect::<Vec<_>>();
        let recent_page = query.before.is_none() && terms.is_empty() && query.directory.is_none();
        let recent = now_ms.saturating_sub(RECENT_MS);
        let full = |row: &Candidate, count: usize| {
            if recent_page {
                count >= FIRST_PAGE_MAX || (count >= FIRST_PAGE_MIN && row.updated_at_ms < recent)
            } else {
                count >= PAGE_SIZE
            }
        };
        let mut page = PastSessionPage::default();
        for batch in candidates.chunks(BATCH) {
            self.parse_missing(batch);
            for row in batch {
                let Some(mut session) = self.session(row) else {
                    continue;
                };
                if let Some(name) = query.names.get(&row.native_id) {
                    session.title.clone_from(name);
                }
                if query
                    .directory
                    .as_ref()
                    .is_some_and(|directory| *directory != session.working_directory)
                    || !matches_terms(&session, &terms)
                {
                    continue;
                }
                if full(row, page.sessions.len()) {
                    page.next = page.sessions.last().map(|last| PastSessionCursor {
                        updated_at_ms: last.updated_at_ms,
                        native_id: last.native_id,
                    });
                    return page;
                }
                page.sessions.push(session);
            }
        }
        page
    }

    /// One conversation of `home`, whether or not it is open.
    #[must_use]
    pub fn find(&mut self, tool: ToolKind, home: &Path, native_id: Uuid) -> Option<PastSession> {
        let row = candidates(tool, home)
            .into_iter()
            .filter(|row| row.native_id == native_id)
            .max_by_key(Candidate::cursor)?;
        self.parse_missing(std::slice::from_ref(&row));
        self.session(&row)
    }

    fn session(&self, row: &Candidate) -> Option<PastSession> {
        let parsed = match &row.source {
            Source::Ready(parsed) => parsed,
            Source::Record { path, .. } => self.parsed.get(path)?.1.as_ref()?,
        };
        // Codex may name a conversation after its record head was parsed.
        let title = match &row.source {
            Source::Record { title, .. } => title.as_ref(),
            Source::Ready(_) => None,
        };
        Some(PastSession {
            tool: row.tool,
            home: row.home.clone(),
            native_id: row.native_id,
            working_directory: parsed.working_directory.clone(),
            title: title.unwrap_or(&parsed.title).clone(),
            updated_at_ms: row.updated_at_ms,
        })
    }

    fn parse_missing(&mut self, rows: &[Candidate]) {
        if self.parsed.len() > MAX_INDEXED {
            self.parsed.clear();
        }
        let missing = rows
            .iter()
            .filter_map(|row| match &row.source {
                Source::Record { path, stamp, title } => self
                    .parsed
                    .get(path)
                    .is_none_or(|(known, _)| known != stamp)
                    .then_some((row, path, *stamp, title.as_deref())),
                Source::Ready(_) => None,
            })
            .collect::<Vec<_>>();
        if missing.is_empty() {
            return;
        }
        let parsed = std::thread::scope(|scope| {
            let workers = missing
                .chunks(missing.len().div_ceil(WORKERS))
                .map(|rows| {
                    scope.spawn(move || {
                        rows.iter()
                            .map(|(row, path, stamp, title)| {
                                let parsed = parse(row.tool, row.native_id, path, *title);
                                ((*path).clone(), (*stamp, parsed))
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect::<Vec<_>>();
            workers
                .into_iter()
                .filter_map(|worker| worker.join().ok())
                .flatten()
                .collect::<Vec<_>>()
        });
        self.parsed.extend(parsed);
    }
}

fn matches_terms(session: &PastSession, terms: &[String]) -> bool {
    if terms.is_empty() {
        return true;
    }
    let text = format!(
        "{}\n{}",
        session.title,
        session.working_directory.to_string_lossy()
    )
    .to_lowercase();
    terms.iter().all(|term| text.contains(term))
}

fn candidates(tool: ToolKind, home: &Path) -> Vec<Candidate> {
    match tool {
        ToolKind::Codex => codex_candidates(home),
        ToolKind::Claude => claude_candidates(home),
        ToolKind::Pi => pi_candidates(home),
        ToolKind::Antigravity => agy_candidates(home).unwrap_or_default(),
    }
}

/// Regular `.jsonl` files exactly `depth` directories below `root`; links are never followed.
fn records(root: &Path, depth: usize) -> Vec<(PathBuf, fs::Metadata)> {
    fn walk(
        directory: &Path,
        depth: usize,
        visited: &mut usize,
        found: &mut Vec<(PathBuf, fs::Metadata)>,
    ) {
        let Ok(entries) = fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            *visited += 1;
            if *visited > MAX_ENTRIES {
                return;
            }
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if crate::is_unsafe_link(&metadata) {
                continue;
            }
            if metadata.is_dir() {
                if depth > 0 {
                    walk(&path, depth - 1, visited, found);
                }
            } else if depth == 0
                && metadata.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension == "jsonl")
            {
                found.push((path, metadata));
            }
        }
    }
    let mut found = Vec::new();
    if fs::symlink_metadata(root)
        .is_ok_and(|metadata| metadata.is_dir() && !crate::is_unsafe_link(&metadata))
    {
        walk(root, depth.min(MAX_DEPTH), &mut 0, &mut found);
    }
    found
}

fn modified_ms(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
        .and_then(|at| u64::try_from(at.as_millis()).ok())
        .unwrap_or(0)
}

fn record_candidate(
    tool: ToolKind,
    home: &Path,
    native_id: Uuid,
    path: PathBuf,
    metadata: &fs::Metadata,
) -> Candidate {
    Candidate {
        tool,
        home: home.to_path_buf(),
        native_id,
        updated_at_ms: modified_ms(metadata),
        source: Source::Record {
            path,
            stamp: (metadata.len(), metadata.modified().ok()),
            title: None,
        },
    }
}

fn claude_candidates(home: &Path) -> Vec<Candidate> {
    let mut newest = HashMap::<Uuid, Candidate>::new();
    for (path, metadata) in records(&home.join("projects"), 1) {
        let Some(id) = path
            .file_stem()
            .and_then(|stem| Uuid::parse_str(stem.to_str()?).ok())
        else {
            continue;
        };
        let row = record_candidate(ToolKind::Claude, home, id, path, &metadata);
        match newest.get(&id) {
            Some(known) if known.updated_at_ms >= row.updated_at_ms => {}
            _ => {
                newest.insert(id, row);
            }
        }
    }
    newest.into_values().collect()
}

fn pi_candidates(home: &Path) -> Vec<Candidate> {
    records(&home.join("sessions"), 1)
        .into_iter()
        .filter_map(|(path, metadata)| {
            let file = crate::pi_session_file(home, &path)?;
            Some(record_candidate(
                ToolKind::Pi,
                home,
                file.session_id,
                file.path,
                &metadata,
            ))
        })
        .collect()
}

/// A continued conversation has several records; the first holds its opening question.
fn codex_candidates(home: &Path) -> Vec<Candidate> {
    let mut titles = codex_titles(home);
    let mut rows = HashMap::<Uuid, (bool, Candidate)>::new();
    for (path, metadata) in records(&home.join("sessions"), 3) {
        let Some((id, segment)) = crate::codex::rollout_ids(&path) else {
            continue;
        };
        let row = record_candidate(ToolKind::Codex, home, id, path, &metadata);
        match rows.get_mut(&id) {
            Some((base, known)) => {
                let updated = known.updated_at_ms.max(row.updated_at_ms);
                if !*base && segment.is_none() {
                    *base = true;
                    *known = row;
                }
                known.updated_at_ms = updated;
            }
            None => {
                rows.insert(id, (segment.is_none(), row));
            }
        }
    }
    rows.into_values()
        .map(|(_, mut row)| {
            if let Source::Record { title, .. } = &mut row.source {
                *title = titles.remove(&row.native_id);
            }
            row
        })
        .collect()
}

/// Codex's append-only name index; the last name of a conversation wins.
fn codex_titles(home: &Path) -> HashMap<Uuid, String> {
    let path = home.join("session_index.jsonl");
    if !fs::symlink_metadata(&path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= MAX_TITLE_BYTES)
    {
        return HashMap::new();
    }
    let bytes = fs::read(&path).unwrap_or_default();
    bytes
        .split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let row: Value = serde_json::from_slice(line).ok()?;
            Some((
                Uuid::parse_str(row["id"].as_str()?).ok()?,
                clean(row["thread_name"].as_str()?)?,
            ))
        })
        .collect()
}

fn agy_candidates(home: &Path) -> Option<Vec<Candidate>> {
    let path = home.join("conversation_summaries.db");
    if !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let connection = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    connection.busy_timeout(Duration::from_millis(500)).ok()?;
    let mut statement = connection
        .prepare(
            "SELECT conversation_id, title, preview, workspace_uris, \
             CAST(ROUND((julianday(last_modified_time) - 2440587.5) * 86400000.0) AS INTEGER) \
             FROM conversation_summaries \
             WHERE parent_conversation_id = '' AND step_count > 0 LIMIT 20000",
        )
        .ok()?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<i64>>(4)?,
            ))
        })
        .ok()?;
    Some(
        rows.flatten()
            .filter_map(|(id, title, preview, workspaces, modified)| {
                let native_id = Uuid::parse_str(&id).ok()?;
                // Without its transcript the conversation could not be shown.
                crate::find_agy_transcript_file(home, native_id)?;
                Some(Candidate {
                    tool: ToolKind::Antigravity,
                    home: home.to_path_buf(),
                    native_id,
                    updated_at_ms: u64::try_from(modified?).ok()?,
                    source: Source::Ready(Parsed {
                        working_directory: crate::antigravity::workspace_working_directory(
                            &workspaces,
                        )?,
                        title: clean(&title).or_else(|| clean(&preview))?,
                    }),
                })
            })
            .collect(),
    )
}

/// One displayable line, or `None` when nothing visible remains.
fn clean(text: &str) -> Option<String> {
    // Input is cut first; a pasted question may hold megabytes.
    let line = text
        .chars()
        .take(TITLE_CHARACTERS * 8)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut title = line.chars().take(TITLE_CHARACTERS).collect::<String>();
    if line.chars().nth(TITLE_CHARACTERS).is_some() {
        title.push('…');
    }
    (!title.is_empty()).then_some(title)
}

/// Complete records from the first `HEAD_BYTES`, in order, until `visit` returns false.
fn head(path: &Path, mut visit: impl FnMut(&[u8]) -> bool) -> Option<()> {
    let mut reader = BufReader::with_capacity(64 * 1024, File::open(path).ok()?).take(HEAD_BYTES);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).ok()? == 0 || !visit(&line) {
            return Some(());
        }
    }
}

/// The newest `TAIL_BYTES`; the first partial line fails to parse and is skipped.
fn tail(path: &Path) -> Vec<u8> {
    let read = || {
        let mut file = File::open(path).ok()?;
        let length = file.metadata().ok()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(TAIL_BYTES)))
            .ok()?;
        let mut bytes = Vec::new();
        file.take(TAIL_BYTES).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    };
    read().unwrap_or_default()
}

fn contains(line: &[u8], text: &str) -> bool {
    line.windows(text.len()).any(|part| part == text.as_bytes())
}

fn parse(tool: ToolKind, id: Uuid, path: &Path, title: Option<&str>) -> Option<Parsed> {
    let parsed = match tool {
        ToolKind::Codex => parse_codex(id, path, title),
        ToolKind::Claude => parse_claude(id, path),
        ToolKind::Pi => parse_pi(id, path),
        ToolKind::Antigravity => None,
    }?;
    parsed.working_directory.is_absolute().then_some(parsed)
}

fn parse_codex(id: Uuid, path: &Path, title: Option<&str>) -> Option<Parsed> {
    let mut working_directory = None;
    let mut title = title.map(str::to_owned);
    let mut first = true;
    head(path, |line| {
        if first {
            first = false;
            let Ok(record) = serde_json::from_slice::<Value>(line) else {
                return false;
            };
            let payload = &record["payload"];
            if record["type"] != "session_meta"
                || payload["id"].as_str().and_then(|v| Uuid::parse_str(v).ok()) != Some(id)
                // Scripts and internal agents are not conversations the user would reopen.
                || matches!(payload["source"].as_str(), Some("subagent" | "exec" | "mcp"))
                || payload["source"].is_object()
            {
                return false;
            }
            working_directory = payload["cwd"].as_str().map(PathBuf::from);
            return title.is_none() && working_directory.is_some();
        }
        if contains(line, "\"user_message\"") || contains(line, "\"user\"") {
            title = serde_json::from_slice::<Value>(line)
                .ok()
                .and_then(|record| crate::history_text::codex_user_text(&record))
                .and_then(|text| clean(&text));
        }
        title.is_none()
    })?;
    Some(Parsed {
        working_directory: working_directory?,
        title: title?,
    })
}

fn parse_claude(id: Uuid, path: &Path) -> Option<Parsed> {
    let mut working_directory = None;
    let mut question = None;
    let mut generated = None;
    let mut custom = None;
    let mut foreign = false;
    let titles = |record: &Value, generated: &mut Option<String>, custom: &mut Option<String>| {
        match record["type"].as_str() {
            Some("ai-title") => {
                if let Some(title) = record["aiTitle"].as_str().and_then(clean) {
                    *generated = Some(title);
                }
            }
            Some("custom-title") => {
                if let Some(title) = record["customTitle"].as_str().and_then(clean) {
                    *custom = Some(title);
                }
            }
            _ => {}
        }
    };
    head(path, |line| {
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            return true;
        };
        foreign |= record["isSidechain"] == true
            || record["entrypoint"]
                .as_str()
                .is_some_and(|entry| entry.starts_with("sdk"))
            || record["sessionId"]
                .as_str()
                .is_some_and(|value| Uuid::parse_str(value).ok() != Some(id));
        if foreign {
            return false;
        }
        titles(&record, &mut generated, &mut custom);
        if working_directory.is_none() {
            working_directory = record["cwd"].as_str().map(PathBuf::from);
        }
        if question.is_none() && record["type"] == "user" {
            question = crate::history_text::claude_text(&record)
                .filter(|text| !claude_command(text))
                .and_then(|text| clean(&text));
        }
        question.is_none() || working_directory.is_none()
    })?;
    if foreign {
        return None;
    }
    for line in tail(path).split(|byte| *byte == b'\n') {
        if contains(line, "-title\"")
            && let Ok(record) = serde_json::from_slice::<Value>(line)
        {
            titles(&record, &mut generated, &mut custom);
        }
    }
    // A record holding only commands never became a conversation.
    let question = question?;
    Some(Parsed {
        working_directory: working_directory?,
        title: custom.or(generated).unwrap_or(question),
    })
}

/// Claude stores local commands such as `/clear` as user records.
fn claude_command(text: &str) -> bool {
    let text = text.trim_start();
    [
        "<command-",
        "<local-command-",
        "<bash-",
        "<task-notification>",
    ]
    .iter()
    .any(|tag| text.starts_with(tag))
}

fn parse_pi(id: Uuid, path: &Path) -> Option<Parsed> {
    let mut working_directory = None;
    let mut question = None;
    let mut name = None;
    let mut first = true;
    let named = |record: &Value| {
        (record["type"] == "session_info")
            .then(|| record["name"].as_str().and_then(clean))
            .flatten()
    };
    head(path, |line| {
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            return !first;
        };
        if first {
            first = false;
            if record["type"] == "session"
                && record["id"].as_str().and_then(|v| Uuid::parse_str(v).ok()) == Some(id)
            {
                working_directory = record["cwd"].as_str().map(PathBuf::from);
            }
            return working_directory.is_some();
        }
        name = named(&record).or_else(|| name.take());
        if record["type"] == "message" && record["message"]["role"] == "user" {
            question = clean(&crate::pi::message_text(&record["message"]));
        }
        question.is_none()
    })?;
    for line in tail(path).split(|byte| *byte == b'\n') {
        if contains(line, "\"session_info\"")
            && let Ok(record) = serde_json::from_slice::<Value>(line)
        {
            name = named(&record).or(name);
        }
    }
    let question = question?;
    Some(Parsed {
        working_directory: working_directory?,
        title: name.unwrap_or(question),
    })
}

#[cfg(test)]
mod tests;
