//! ADR0407 + ADR0420: read-only metadata from agy's own summary database (`title`, workspace,
//! run status, subagent parent). Any problem means "unknown"; the database is never written.
use super::{AGY_HOOKS_DIRECTORY, bounded_text};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

const MAX_TITLE: usize = 160;
const MAX_FIELD: usize = 128;
const MAX_RAW_SUMMARY_BYTES: usize = 64 * 1024;
const RAW_SUMMARY_STATUS_FIELD: u64 = 5;
const RAW_SUMMARY_STATUS_IDLE: u64 = 1;
const RAW_SUMMARY_STATUS_RUNNING: u64 = 2;

/// Read-only metadata of one agy conversation from `conversation_summaries.db`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgyConversationMetadata {
    pub title: Option<String>,
    pub working_directory: Option<PathBuf>,
    pub status: Option<String>,
    pub not_fully_idle: bool,
    pub killed: bool,
    pub parent_conversation_id: Option<String>,
    /// ADR0422: `last_modified_time` as Unix milliseconds; `None` when absent or unparsable.
    pub last_modified_ms: Option<u64>,
}

fn sanitize(text: &str, max_chars: usize) -> Option<String> {
    let cleaned: String = bounded_text(text.trim(), max_chars * 4)
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn decode_percent(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok()?;
            let value = u8::from_str_radix(hex, 16).ok()?;
            out.push(value);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let decoded = decode_percent(rest)?;
    if decoded.is_empty() || decoded.len() > 4096 || decoded.chars().any(char::is_control) {
        return None;
    }
    // Windows file URIs look like `file:///C:/work`.
    let candidate = if decoded.len() >= 3
        && decoded.as_bytes()[0] == b'/'
        && decoded.as_bytes()[1].is_ascii_alphabetic()
        && decoded.as_bytes()[2] == b':'
    {
        PathBuf::from(&decoded[1..])
    } else {
        PathBuf::from(decoded)
    };
    if !candidate.is_absolute()
        || candidate
            .components()
            .any(|part| part.as_os_str() == AGY_HOOKS_DIRECTORY)
    {
        return None;
    }
    Some(candidate)
}

pub(crate) fn workspace_working_directory(workspace_uris: &str) -> Option<PathBuf> {
    let uris: Vec<String> = serde_json::from_str(workspace_uris).ok()?;
    uris.iter().find_map(|uri| file_uri_to_path(uri))
}

/// Read-only summary metadata of `conversation_id`, or `None` when unknown or unreadable.
#[must_use]
pub fn agy_conversation_metadata(
    home: &Path,
    conversation_id: Uuid,
) -> Option<AgyConversationMetadata> {
    let home = home.canonicalize().ok()?;
    let path = home.join("conversation_summaries.db");
    if !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let connection = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    connection.busy_timeout(Duration::from_millis(200)).ok()?;
    let id = conversation_id.hyphenated().to_string();
    let full = connection.query_row(
        "SELECT title, workspace_uris, status, not_fully_idle, killed, parent_conversation_id \
         FROM conversation_summaries WHERE conversation_id = ?1",
        [&id],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3).unwrap_or(0) != 0,
                row.get::<_, i64>(4).unwrap_or(0) != 0,
                row.get::<_, String>(5)?,
            ))
        },
    );
    match full.optional() {
        Ok(Some((title, workspace_uris, status, not_fully_idle, killed, parent))) => {
            let status =
                sanitize(&status, MAX_FIELD).or_else(|| raw_summary_status(&connection, &id));
            Some(AgyConversationMetadata {
                title: sanitize(&title, MAX_TITLE),
                working_directory: workspace_working_directory(&workspace_uris),
                status,
                not_fully_idle,
                killed,
                parent_conversation_id: sanitize(&parent, MAX_FIELD),
                last_modified_ms: last_modified_ms(&connection, &id),
            })
        }
        Ok(None) => None,
        Err(_) => {
            // Older/minimal summary tables may expose only `title`.
            let title: String = connection
                .query_row(
                    "SELECT title FROM conversation_summaries WHERE conversation_id = ?1",
                    [&id],
                    |row| row.get(0),
                )
                .optional()
                .ok()??;
            Some(AgyConversationMetadata {
                title: sanitize(&title, MAX_TITLE),
                ..AgyConversationMetadata::default()
            })
        }
    }
}

/// ADR0422: agy stores `last_modified_time` as text such as `2026-11-26 13:46:01.299214+00:00`;
/// `SQLite`'s own date parser converts it, and anything it cannot parse stays unknown.
fn last_modified_ms(connection: &Connection, id: &str) -> Option<u64> {
    let value: Option<i64> = connection
        .query_row(
            "SELECT CAST(ROUND((julianday(last_modified_time) - 2440587.5) * 86400000.0) AS INTEGER) \
             FROM conversation_summaries WHERE conversation_id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten()?;
    u64::try_from(value?).ok().filter(|ms| *ms > 0)
}

/// ADR0546: when agy leaves the text `status` column empty on settled/older rows, fall back
/// to the `raw_summary` protobuf blob's field 5 (`1 = IDLE`, `2 = RUNNING`). Any missing column,
/// size bound violation, malformed wire data, or unknown enum value fails closed as `None`.
fn raw_summary_status(connection: &Connection, id: &str) -> Option<String> {
    let raw: Option<Vec<u8>> = connection
        .query_row(
            "SELECT raw_summary FROM conversation_summaries WHERE conversation_id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten()?;
    decode_raw_summary_status(&raw?).map(str::to_owned)
}

pub(super) fn decode_varint(bytes: &[u8], cursor: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for index in 0..10 {
        let byte = *bytes.get(*cursor)?;
        *cursor += 1;
        if index == 9 && byte > 1 {
            return None;
        }
        value |= u64::from(byte & 0x7f) << (index * 7);
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

fn decode_raw_summary_status(bytes: &[u8]) -> Option<&'static str> {
    if bytes.is_empty() || bytes.len() > MAX_RAW_SUMMARY_BYTES {
        return None;
    }
    let mut cursor = 0;
    let mut status_enum = None;
    while cursor < bytes.len() {
        let tag = decode_varint(bytes, &mut cursor)?;
        let field_number = tag >> 3;
        if field_number == 0 {
            return None;
        }
        let wire_type = tag & 0x07;
        match wire_type {
            0 => {
                let value = decode_varint(bytes, &mut cursor)?;
                if field_number == RAW_SUMMARY_STATUS_FIELD {
                    status_enum = Some(value);
                }
            }
            1 => {
                if field_number == RAW_SUMMARY_STATUS_FIELD {
                    return None;
                }
                cursor = cursor.checked_add(8)?;
                if cursor > bytes.len() {
                    return None;
                }
            }
            2 => {
                if field_number == RAW_SUMMARY_STATUS_FIELD {
                    return None;
                }
                let len = usize::try_from(decode_varint(bytes, &mut cursor)?).ok()?;
                cursor = cursor.checked_add(len)?;
                if cursor > bytes.len() {
                    return None;
                }
            }
            5 => {
                if field_number == RAW_SUMMARY_STATUS_FIELD {
                    return None;
                }
                cursor = cursor.checked_add(4)?;
                if cursor > bytes.len() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    match status_enum {
        Some(RAW_SUMMARY_STATUS_IDLE) => Some("CASCADE_RUN_STATUS_IDLE"),
        Some(RAW_SUMMARY_STATUS_RUNNING) => Some("CASCADE_RUN_STATUS_RUNNING"),
        _ => None,
    }
}

/// The non-empty title of `conversation_id`, or `None` when it is unknown or unreadable.
#[must_use]
pub fn agy_conversation_title(home: &Path, conversation_id: Uuid) -> Option<String> {
    agy_conversation_metadata(home, conversation_id).and_then(|meta| meta.title)
}
