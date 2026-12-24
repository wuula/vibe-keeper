//! ADR0451: line-by-line text search below one workspace root.
//!
//! The walk is the quick-open walk (noise folders and links skipped); every file is re-checked
//! through `vibe_platform::workspace_file_path` before it is read, and only UTF-8 files of at
//! most 1 MiB without NUL are searched. `regex` matches in linear time, so a hostile expression
//! cannot stall the Service beyond the time budget.
use regex::{NoExpand, Regex, RegexBuilder};
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use vibe_protocol::{
    WORKSPACE_FIND_FILES_MAX, WORKSPACE_REPLACE_MAX_CHARS, WORKSPACE_REPLACE_MAX_FILES,
    WORKSPACE_SEARCH_QUERY_MAX_CHARS, WORKSPACE_WRITE_MAX_BYTES, WorkspaceReplaceFileResult,
    WorkspaceReplaceTextResult, WorkspaceTextFileMatches, WorkspaceTextMatch, WorkspaceTextMatches,
    WorkspaceUndoReplaceResult,
};

const FILE_MAX_BYTES: u64 = 1024 * 1024;
const PREVIEW_MAX_CHARS: usize = 200;
const PREVIEW_BEFORE_CHARS: usize = 40;
const PATTERN_SIZE_LIMIT: usize = 1 << 20;
const GLOB_MAX_CHARS: usize = 512;
const GLOB_MAX_PATTERNS: usize = 32;
const WALK_BUDGET: Duration = Duration::from_secs(2);
const WALK_MAX_ENTRIES: usize = 200_000;

/// ADR0461 (M12-T07): bounded linear-time glob and folder filter for workspace search.
#[derive(Debug, Default)]
pub(super) struct PathFilter {
    dir_prefix: Option<String>,
    include: Vec<Regex>,
    exclude: Vec<Regex>,
}

fn glob_to_regex(raw: &str) -> Result<Regex, &'static str> {
    let pattern = raw.trim().replace('\\', "/");
    let pattern = pattern.trim_start_matches("./");
    if pattern.is_empty() {
        return Err("glob pattern cannot be empty");
    }
    let has_slash = pattern.contains('/');
    let mut source = String::with_capacity(pattern.len() * 2 + 8);
    source.push('^');
    if !has_slash {
        source.push_str("(?:.*/)?");
    }
    let chars: Vec<char> = pattern.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '*' => {
                if index + 1 < chars.len() && chars[index + 1] == '*' {
                    if index + 2 < chars.len() && chars[index + 2] == '/' {
                        source.push_str("(?:.*/)?");
                        index += 3;
                    } else {
                        source.push_str(".*");
                        index += 2;
                    }
                } else {
                    source.push_str("[^/]*");
                    index += 1;
                }
            }
            '?' => {
                source.push_str("[^/]");
                index += 1;
            }
            other => {
                source.push_str(&regex::escape(&other.to_string()));
                index += 1;
            }
        }
    }
    source.push('$');
    RegexBuilder::new(&source)
        .size_limit(1 << 16)
        .dfa_size_limit(1 << 16)
        .build()
        .map_err(|_| "the file filter pattern is not valid")
}

fn compile_globs(raw: Option<&str>) -> Result<Vec<Regex>, &'static str> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    if raw.chars().count() > GLOB_MAX_CHARS {
        return Err("the file filter is too long");
    }
    let mut compiled = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if compiled.len() >= GLOB_MAX_PATTERNS {
            return Err("too many file filter patterns");
        }
        compiled.push(glob_to_regex(trimmed)?);
    }
    Ok(compiled)
}

impl PathFilter {
    pub(super) fn parse(
        include_glob: Option<&str>,
        exclude_glob: Option<&str>,
        relative_dir: Option<&str>,
    ) -> Result<Self, &'static str> {
        let dir_prefix = match relative_dir.map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(raw) => {
                let normalized = raw.replace('\\', "/").trim_matches('/').to_owned();
                if normalized.is_empty() {
                    None
                } else if normalized
                    .split('/')
                    .any(|part| part.is_empty() || part == "." || part == "..")
                {
                    return Err("the search folder path is not valid");
                } else {
                    Some(format!("{normalized}/"))
                }
            }
        };
        Ok(Self {
            dir_prefix,
            include: compile_globs(include_glob)?,
            exclude: compile_globs(exclude_glob)?,
        })
    }

    pub(super) fn matches(&self, relative: &str) -> bool {
        let scoped = if let Some(prefix) = &self.dir_prefix {
            match relative.strip_prefix(prefix) {
                Some(rest) => rest,
                None => return false,
            }
        } else {
            relative
        };
        let any_match = |patterns: &[Regex]| {
            patterns
                .iter()
                .any(|re| re.is_match(relative) || (scoped != relative && re.is_match(scoped)))
        };
        if !self.include.is_empty() && !any_match(&self.include) {
            return false;
        }
        if any_match(&self.exclude) {
            return false;
        }
        true
    }
}

/// Builds the matcher for one query, or says why the query is not accepted.
pub(super) fn search_pattern(
    query: &str,
    match_case: bool,
    whole_word: bool,
    regex: bool,
) -> Result<Regex, &'static str> {
    if query.is_empty() || query.chars().count() > WORKSPACE_SEARCH_QUERY_MAX_CHARS {
        return Err("the search text must be 1 to 256 characters");
    }
    if query.chars().any(|c| c.is_control() && c != '\t') {
        return Err("the search text cannot contain line breaks or control characters");
    }
    let source = if regex {
        if whole_word {
            format!(r"\b(?:{query})\b")
        } else {
            query.to_owned()
        }
    } else {
        // A literal only needs a boundary on the sides that are word characters, so
        // "foo(" still finds "foo()" as a whole word.
        let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        let before = if whole_word && word(query.chars().next()) {
            r"\b"
        } else {
            ""
        };
        let after = if whole_word && word(query.chars().next_back()) {
            r"\b"
        } else {
            ""
        };
        format!("{before}{}{after}", regex::escape(query))
    };
    RegexBuilder::new(&source)
        .case_insensitive(!match_case)
        .size_limit(PATTERN_SIZE_LIMIT)
        .dfa_size_limit(PATTERN_SIZE_LIMIT)
        .build()
        .map_err(|_| "the search expression is not valid")
}

/// Searches the files below a canonical root until `max_matches` or `budget` ends it.
pub(super) fn search_text(
    root: &Path,
    pattern: &Regex,
    filter: &PathFilter,
    max_matches: usize,
    budget: Duration,
) -> WorkspaceTextMatches {
    let started = Instant::now();
    let listing = super::find_files(
        root,
        WORKSPACE_FIND_FILES_MAX,
        WALK_MAX_ENTRIES,
        WALK_BUDGET.min(budget),
    );
    let mut result = WorkspaceTextMatches {
        files: Vec::new(),
        truncated: listing.truncated,
    };
    let mut total = 0_usize;
    for relative in listing.files {
        if started.elapsed() > budget {
            result.truncated = true;
            break;
        }
        if !filter.matches(&relative) {
            continue;
        }
        let Some(text) = read_text(root, &relative) else {
            continue;
        };
        let (matches, full) = file_matches(&text, pattern, max_matches - total);
        total += matches.len();
        if !matches.is_empty() {
            result.files.push(WorkspaceTextFileMatches {
                relative_path: relative,
                matches,
            });
        }
        if full {
            result.truncated = true;
            break;
        }
    }
    result
}

/// Text of one verified regular file, or `None` when it is unavailable, large, binary or not UTF-8.
fn read_text(root: &Path, relative: &str) -> Option<String> {
    let path = vibe_platform::workspace_file_path(root, relative).ok()?;
    let file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > FILE_MAX_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    file.take(FILE_MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > FILE_MAX_BYTES || bytes.contains(&0) {
        return None;
    }
    let mut text = String::from_utf8(bytes).ok()?;
    if text.starts_with('\u{feff}') {
        text.drain(..'\u{feff}'.len_utf8());
    }
    Some(text)
}

/// Matches of one file, at most `room`; the flag is set when more matches were left out.
fn file_matches(text: &str, pattern: &Regex, room: usize) -> (Vec<WorkspaceTextMatch>, bool) {
    let mut matches = Vec::new();
    for (index, raw) in text.split('\n').enumerate() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let number = u32::try_from(index + 1).unwrap_or(u32::MAX);
        // Columns are counted incrementally, so many matches on one long line stay linear.
        let mut cursor = (0_usize, 0_usize);
        for found in pattern.find_iter(line) {
            if found.start() == found.end() {
                continue;
            }
            if matches.len() == room {
                return (matches, true);
            }
            let utf16 = |text: &str| text.encode_utf16().count();
            cursor.1 += utf16(&line[cursor.0..found.start()]);
            cursor.0 = found.start();
            let column = cursor.1;
            matches.push(text_match(line, number, column, found.start(), found.end()));
            cursor.1 += utf16(&line[found.start()..found.end()]);
            cursor.0 = found.end();
        }
    }
    (matches, false)
}

fn text_match(
    line: &str,
    number: u32,
    column: usize,
    start: usize,
    end: usize,
) -> WorkspaceTextMatch {
    let utf16 = |text: &str| u32::try_from(text.encode_utf16().count()).unwrap_or(u32::MAX);
    let before = &line[..start];
    let mut from = before
        .char_indices()
        .rev()
        .nth(PREVIEW_BEFORE_CHARS - 1)
        .map_or(0, |(index, _)| index);
    if from == 0 {
        from = before.len() - before.trim_start().len();
    }
    let to = line[from..]
        .char_indices()
        .nth(PREVIEW_MAX_CHARS)
        .map_or(line.len(), |(index, _)| from + index);
    let preview_start = utf16(&line[from..start]);
    WorkspaceTextMatch {
        line: number,
        column: u32::try_from(column + 1).unwrap_or(u32::MAX),
        length: utf16(&line[start..end]),
        preview: line[from..to].to_owned(),
        preview_start,
        preview_end: preview_start + utf16(&line[start..end.min(to)]),
    }
}

const UNDO_MAX_BATCHES: usize = 8;
const UNDO_MAX_BYTES: usize = 32 * 1024 * 1024;

struct UndoFileEntry {
    relative_path: String,
    original_bytes: Vec<u8>,
    after_revision: String,
}

struct UndoBatch {
    token: String,
    root: PathBuf,
    entries: Vec<UndoFileEntry>,
    bytes: usize,
}

static REPLACE_UNDO_BATCHES: LazyLock<Mutex<VecDeque<UndoBatch>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

fn store_undo_batch(root: &Path, entries: Vec<UndoFileEntry>, undo_bytes: usize) -> Option<String> {
    if entries.is_empty() || undo_bytes > UNDO_MAX_BYTES {
        return None;
    }
    let token = uuid::Uuid::new_v4().to_string();
    if let Ok(mut batches) = REPLACE_UNDO_BATCHES.lock() {
        while batches.len() >= UNDO_MAX_BATCHES
            || batches.iter().map(|b| b.bytes).sum::<usize>() + undo_bytes > UNDO_MAX_BYTES
        {
            if batches.pop_front().is_none() {
                break;
            }
        }
        batches.push_back(UndoBatch {
            token: token.clone(),
            root: root.to_path_buf(),
            entries,
            bytes: undo_bytes,
        });
    }
    Some(token)
}

/// ADR0461 (M12-T08): replaces matches across explicit regular UTF-8 files below a canonical root.
pub(super) fn replace_text_in_files(
    root: &Path,
    pattern: &Regex,
    replacement: &str,
    regex_mode: bool,
    relative_paths: &[String],
) -> Result<WorkspaceReplaceTextResult, &'static str> {
    if relative_paths.is_empty() || relative_paths.len() > WORKSPACE_REPLACE_MAX_FILES {
        return Err("replace batch must specify 1 to 500 files");
    }
    if replacement.chars().count() > WORKSPACE_REPLACE_MAX_CHARS || replacement.contains('\0') {
        return Err("replacement text is too long or contains NUL");
    }
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    let mut undo_entries = Vec::new();
    let mut undo_bytes = 0_usize;
    let mut total_replacements = 0_u32;

    for relative in relative_paths {
        let Ok(path) = vibe_platform::workspace_file_path(root, relative) else {
            skipped.push(relative.clone());
            continue;
        };
        let Ok(raw_bytes) = std::fs::read(&path) else {
            skipped.push(relative.clone());
            continue;
        };
        if raw_bytes.len() > WORKSPACE_WRITE_MAX_BYTES {
            skipped.push(relative.clone());
            continue;
        }
        let (has_bom, body) = match raw_bytes.strip_prefix(b"\xEF\xBB\xBF") {
            Some(rest) => (true, rest),
            None => (false, raw_bytes.as_slice()),
        };
        if body.contains(&0) {
            skipped.push(relative.clone());
            continue;
        }
        let Ok(text) = std::str::from_utf8(body) else {
            skipped.push(relative.clone());
            continue;
        };
        let count = u32::try_from(
            pattern
                .find_iter(text)
                .filter(|m| m.start() < m.end())
                .count(),
        )
        .unwrap_or(u32::MAX);
        if count == 0 {
            continue;
        }
        let replaced = if regex_mode {
            pattern.replace_all(text, replacement)
        } else {
            pattern.replace_all(text, NoExpand(replacement))
        };
        if replaced.as_ref() == text {
            continue;
        }
        let mut next_bytes = Vec::with_capacity(replaced.len() + if has_bom { 3 } else { 0 });
        if has_bom {
            next_bytes.extend_from_slice(b"\xEF\xBB\xBF");
        }
        next_bytes.extend_from_slice(replaced.as_bytes());
        if next_bytes.len() > WORKSPACE_WRITE_MAX_BYTES {
            skipped.push(relative.clone());
            continue;
        }
        let before_revision = super::file_read::revision_of(&raw_bytes);
        if vibe_platform::write_workspace_file_atomic(&path, &next_bytes).is_err() {
            skipped.push(relative.clone());
            continue;
        }
        let after_revision = super::file_read::revision_of(&next_bytes);
        undo_bytes = undo_bytes.saturating_add(raw_bytes.len());
        undo_entries.push(UndoFileEntry {
            relative_path: relative.clone(),
            original_bytes: raw_bytes,
            after_revision: after_revision.clone(),
        });
        total_replacements = total_replacements.saturating_add(count);
        files.push(WorkspaceReplaceFileResult {
            relative_path: relative.clone(),
            replacements: count,
            before_revision,
            after_revision,
        });
    }

    let undo_token = store_undo_batch(root, undo_entries, undo_bytes);

    Ok(WorkspaceReplaceTextResult {
        undo_token,
        files_changed: u32::try_from(files.len()).unwrap_or(u32::MAX),
        total_replacements,
        files,
        skipped,
    })
}

/// ADR0461 (M12-T08): restores files from a stored undo batch only when disk revisions still match.
pub(super) fn undo_replace_batch(
    root: &Path,
    token: &str,
) -> Result<WorkspaceUndoReplaceResult, &'static str> {
    let batch = {
        let mut batches = REPLACE_UNDO_BATCHES
            .lock()
            .map_err(|_| "undo store unavailable")?;
        let index = batches
            .iter()
            .position(|item| item.token == token && item.root == root)
            .ok_or("undo snapshot expired or not found")?;
        batches.remove(index).ok_or("undo snapshot not found")?
    };
    let mut restored_files = 0_u32;
    let mut skipped = Vec::new();
    for entry in batch.entries {
        let Ok(path) = vibe_platform::workspace_file_path(root, &entry.relative_path) else {
            skipped.push(entry.relative_path);
            continue;
        };
        let Ok(current) = std::fs::read(&path) else {
            skipped.push(entry.relative_path);
            continue;
        };
        if super::file_read::revision_of(&current) != entry.after_revision {
            skipped.push(entry.relative_path);
            continue;
        }
        if vibe_platform::write_workspace_file_atomic(&path, &entry.original_bytes).is_ok() {
            restored_files += 1;
        } else {
            skipped.push(entry.relative_path);
        }
    }
    Ok(WorkspaceUndoReplaceResult {
        restored_files,
        skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search(
        query: &str,
        match_case: bool,
        whole_word: bool,
        regex: bool,
        text: &str,
    ) -> Vec<WorkspaceTextMatch> {
        let pattern = search_pattern(query, match_case, whole_word, regex).unwrap();
        file_matches(text, &pattern, 100).0
    }

    #[test]
    fn literal_case_word_and_regex_matching() {
        let text = "Alpha alpha\nalphabet\r\nfoo(bar) foo()";
        let lines = |rows: &[WorkspaceTextMatch]| {
            rows.iter()
                .map(|row| (row.line, row.column))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            lines(&search("alpha", false, false, false, text)),
            [(1, 1), (1, 7), (2, 1)]
        );
        assert_eq!(
            lines(&search("alpha", true, false, false, text)),
            [(1, 7), (2, 1)]
        );
        assert_eq!(
            lines(&search("alpha", false, true, false, text)),
            [(1, 1), (1, 7)]
        );
        // Literal punctuation is escaped; a whole word only needs boundaries on word sides.
        assert_eq!(
            lines(&search("foo(", true, true, false, text)),
            [(3, 1), (3, 10)]
        );
        assert_eq!(
            lines(&search(r"fo+\(\w+\)", true, false, true, text)),
            [(3, 1)]
        );
        assert_eq!(
            lines(&search("alpha|bet", true, true, true, text)),
            [(1, 7)]
        );
        // Empty matches are ignored, and "\r" never shows up in a preview.
        assert!(search("x*", true, false, true, text).is_empty());
        assert_eq!(
            search("bet", true, false, false, text)[0].preview,
            "alphabet"
        );
    }

    #[test]
    fn columns_count_utf16_and_previews_stay_short() {
        let text = "  中文😀 needle 和 needle";
        let rows = search("needle", true, false, false, text);
        // "  中文😀 " is 2 + 2 + 2 (surrogate pair) + 1 UTF-16 units.
        assert_eq!((rows[0].column, rows[0].length), (8, 6));
        assert_eq!((rows[1].column, rows[1].length), (17, 6));
        // Leading whitespace is dropped from a preview that starts at the line start.
        assert_eq!(rows[0].preview, "中文😀 needle 和 needle");
        assert_eq!((rows[0].preview_start, rows[0].preview_end), (5, 11));
        let long = format!("{}needle{}", "a".repeat(500), "b".repeat(500));
        let row = &search("needle", true, false, false, &long)[0];
        assert_eq!(row.column, 501);
        assert_eq!(row.preview.chars().count(), PREVIEW_MAX_CHARS);
        assert!(row.preview.starts_with(&"a".repeat(PREVIEW_BEFORE_CHARS)));
        assert_eq!((row.preview_start, row.preview_end), (40, 46));
    }

    #[test]
    fn queries_are_bounded() {
        assert!(search_pattern("", true, false, false).is_err());
        assert!(search_pattern(&"a".repeat(257), true, false, false).is_err());
        assert!(search_pattern("a\nb", true, false, false).is_err());
        assert!(search_pattern("a\tb", true, false, false).is_ok());
        assert!(search_pattern("(", true, false, true).is_err());
        assert!(search_pattern("(", true, false, false).is_ok());
        assert!(search_pattern(r"\w{1000}{1000}", true, false, true).is_err());
        let pattern = search_pattern("a", true, false, false).unwrap();
        let (rows, full) = file_matches("aaaa", &pattern, 3);
        assert_eq!((rows.len(), full), (3, true));
    }

    #[test]
    fn path_filter_matches_globs_and_subdirectories() {
        let filter = PathFilter::parse(
            Some("*.ts, src/**/*.tsx"),
            Some("*.test.ts"),
            Some("apps/web"),
        )
        .unwrap();
        assert!(filter.matches("apps/web/src/App.ts"));
        assert!(filter.matches("apps/web/src/a/B.tsx"));
        assert!(!filter.matches("apps/web/src/App.test.ts"));
        assert!(!filter.matches("apps/web/README.md"));
        assert!(!filter.matches("crates/core/App.ts"));
        assert!(PathFilter::parse(None, None, Some("../escape")).is_err());
    }

    #[test]
    fn replace_in_files_preserves_bom_and_undoes_when_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("a.txt"), b"\xEF\xBB\xBFhello world\nhello\n").unwrap();
        std::fs::write(root.join("b.txt"), b"hello there\n").unwrap();
        let pattern = search_pattern("hello", true, false, false).unwrap();
        let result = replace_text_in_files(
            &root,
            &pattern,
            "hi",
            false,
            &["a.txt".to_owned(), "b.txt".to_owned()],
        )
        .unwrap();
        assert_eq!(result.files_changed, 2);
        assert_eq!(result.total_replacements, 3);
        assert!(result.undo_token.is_some());
        assert_eq!(
            std::fs::read(root.join("a.txt")).unwrap(),
            b"\xEF\xBB\xBFhi world\nhi\n"
        );
        // Diverge b.txt externally; undo should restore a.txt and skip b.txt.
        std::fs::write(root.join("b.txt"), b"edited outside\n").unwrap();
        let undone = undo_replace_batch(&root, result.undo_token.as_deref().unwrap()).unwrap();
        assert_eq!(undone.restored_files, 1);
        assert_eq!(undone.skipped, vec!["b.txt".to_owned()]);
        assert_eq!(
            std::fs::read(root.join("a.txt")).unwrap(),
            b"\xEF\xBB\xBFhello world\nhello\n"
        );
        assert_eq!(
            std::fs::read(root.join("b.txt")).unwrap(),
            b"edited outside\n"
        );
    }
}
