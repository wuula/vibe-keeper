use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

/// Newest-record budget for reads that only need the end of a session, such as the final reply
/// of a finished turn (ADR0574).
pub(crate) const RECENT_BUDGET: u64 = 2 * 1024 * 1024;

pub(crate) struct RecordWindow {
    pub bytes: Vec<u8>,
    pub truncated: bool,
    header_len: u64,
    tail_offset: u64,
}

impl RecordWindow {
    pub fn original_offset(&self, offset: u64) -> u64 {
        if self.truncated && offset >= self.header_len {
            self.tail_offset + offset - self.header_len
        } else {
            offset
        }
    }
}

/// Reads the complete first line (the session identity header) bounded by `limit`.
///
/// Callers use this to validate every candidate segment identity before any shared body budget
/// is spent. A header that cannot be read completely is reported as invalid data instead of
/// being silently treated as an empty session.
pub(crate) fn identity_header(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut header = Vec::new();
    let length = reader
        .by_ref()
        .take(limit + 1)
        .read_until(b'\n', &mut header)?;
    if length == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "session identity header is missing",
        ));
    }
    if header.len() as u64 > limit || !header.ends_with(b"\n") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "session identity header exceeds bound",
        ));
    }
    Ok(header)
}

/// Keeps the identity header and recent complete records, bounded independently of file size.
pub(crate) fn window(path: &Path, budget: u64) -> io::Result<RecordWindow> {
    let file = File::open(path)?;
    let length = file.metadata()?.len();
    let mut reader = BufReader::new(file);
    let mut bytes = Vec::new();
    if length <= budget {
        reader.take(budget).read_to_end(&mut bytes)?;
        return Ok(RecordWindow {
            bytes,
            truncated: false,
            header_len: 0,
            tail_offset: 0,
        });
    }
    reader
        .by_ref()
        .take(budget / 2)
        .read_until(b'\n', &mut bytes)?;
    if !bytes.ends_with(b"\n") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "session identity header exceeds bound",
        ));
    }
    let header_len = bytes.len() as u64;
    let tail_size = budget - header_len;
    let mut tail_offset = length;
    reader.seek(SeekFrom::Start(length - tail_size))?;
    let mut tail = Vec::new();
    reader.take(tail_size).read_to_end(&mut tail)?;
    // The seek may land inside UTF-8 or a JSON record. Discard that partial first line.
    if let Some(newline) = tail.iter().position(|byte| *byte == b'\n') {
        tail_offset = length - tail_size + newline as u64 + 1;
        bytes.extend_from_slice(&tail[newline + 1..]);
    }
    Ok(RecordWindow {
        bytes,
        truncated: true,
        header_len,
        tail_offset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::HistoryCollector;

    fn messages(path: &Path, budget: u64) -> Vec<vibe_protocol::ConversationMessage> {
        let window = window(path, budget).expect("window");
        let mut history = HistoryCollector::default();
        let mut offset = 0;
        for line in window.bytes.split_inclusive(|byte| *byte == b'\n') {
            history.set_record_identity("codex:test:session", window.original_offset(offset), line);
            history.codex(&serde_json::from_slice(line).expect("record"));
            offset += line.len() as u64;
        }
        history.finish().messages
    }

    #[test]
    fn messages_keep_identity_when_tail_moves_and_duplicate_text_is_distinct() {
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("records.jsonl");
        let record = b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"continue\"}}\n";
        let mut source = b"{\"type\":\"session_meta\",\"payload\":{}}\n".to_vec();
        for _ in 0..10 {
            source.extend_from_slice(record);
        }
        std::fs::write(&path, &source).expect("write");
        let first = messages(&path, 500);
        assert!(first.len() > 2);
        assert_ne!(first[0].id, first[1].id);
        source.extend_from_slice(record);
        std::fs::write(&path, &source).expect("append");
        let next = messages(&path, 500);
        assert_eq!(first[1].id, next[0].id);
        let complete = messages(&path, 2000);
        assert_eq!(
            next.last().expect("last").id,
            complete.last().expect("last").id
        );
    }

    #[test]
    fn identity_header_requires_a_complete_bounded_first_line() {
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("records.jsonl");
        std::fs::write(&path, b"{\"type\":\"session_meta\"}\nsecond\n").expect("write");
        assert_eq!(
            identity_header(&path, 1024).expect("complete header"),
            b"{\"type\":\"session_meta\"}\n"
        );
        std::fs::write(&path, b"{\"type\":\"session_meta\"}").expect("partial");
        assert!(identity_header(&path, 1024).is_err());
        std::fs::write(&path, b"").expect("empty");
        assert!(identity_header(&path, 1024).is_err());
        std::fs::write(&path, b"{\"type\":\"session_meta\",\"payload\":\"long\"}\n")
            .expect("oversized");
        assert!(identity_header(&path, 8).is_err());
    }
}
