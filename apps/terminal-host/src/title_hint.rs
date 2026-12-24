//! Passive terminal-title observation (ADR0358).
//!
//! The PTY byte stream is forwarded unchanged; this observer only looks for OSC 0/2 title
//! sequences and keeps the one Codex thread-id prefix they contain. The rest of the title
//! (which may include a conversation-derived thread name) is discarded immediately.
use std::sync::Mutex;

/// Bounded title buffer; longer titles are dropped as a whole.
const MAX_TITLE_BYTES: usize = 512;
/// `8-4-4-4-5`: the shortest prefix official Codex 0.169 writes for `thread-id`.
pub const MIN_TITLE_PREFIX_LEN: usize = 29;

/// Latest observed title hint. `sequence` increases whenever the prefix changes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TitleHint {
    pub prefix: Option<String>,
    pub sequence: u64,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Parse {
    #[default]
    Ground,
    Escape,
    Osc,
    OscEscape,
}

/// Incremental OSC title parser that survives sequences split across PTY reads.
#[derive(Debug, Default)]
pub(crate) struct TitleObserver {
    state: Parse,
    buffer: Vec<u8>,
    overflow: bool,
}

impl TitleObserver {
    /// Feeds raw PTY bytes; updates `hint` only when a complete title changes the prefix.
    pub(crate) fn observe(&mut self, bytes: &[u8], hint: &Mutex<TitleHint>) {
        for &byte in bytes {
            if let Some(title) = self.step(byte) {
                let prefix = thread_id_prefix(&title);
                if let Ok(mut current) = hint.lock()
                    && current.prefix != prefix
                {
                    current.prefix = prefix;
                    current.sequence = current.sequence.saturating_add(1);
                }
            }
        }
    }

    fn start_osc(&mut self) {
        self.state = Parse::Osc;
        self.buffer.clear();
        self.overflow = false;
    }

    fn step(&mut self, byte: u8) -> Option<String> {
        match self.state {
            Parse::Ground => {
                if byte == 0x1b {
                    self.state = Parse::Escape;
                }
                None
            }
            Parse::Escape => {
                match byte {
                    b']' => self.start_osc(),
                    0x1b => {}
                    _ => self.state = Parse::Ground,
                }
                None
            }
            Parse::Osc => match byte {
                0x07 => self.finish(),
                0x1b => {
                    self.state = Parse::OscEscape;
                    None
                }
                // CAN/SUB abort a control string.
                0x18 | 0x1a => {
                    self.state = Parse::Ground;
                    None
                }
                _ => {
                    if self.buffer.len() < MAX_TITLE_BYTES {
                        self.buffer.push(byte);
                    } else {
                        self.overflow = true;
                    }
                    None
                }
            },
            Parse::OscEscape => {
                if byte == b'\\' {
                    return self.finish();
                }
                // An unterminated OSC followed by another escape sequence is abandoned.
                if byte == b']' {
                    self.start_osc();
                } else {
                    self.state = if byte == 0x1b {
                        Parse::Escape
                    } else {
                        Parse::Ground
                    };
                }
                None
            }
        }
    }

    fn finish(&mut self) -> Option<String> {
        self.state = Parse::Ground;
        if self.overflow {
            self.buffer.clear();
            return None;
        }
        let body = std::mem::take(&mut self.buffer);
        let separator = body.iter().position(|&b| b == b';')?;
        if !matches!(&body[..separator], b"0" | b"2") {
            return None;
        }
        Some(String::from_utf8_lossy(&body[separator + 1..]).into_owned())
    }
}

/// Returns the single lowercase UUID prefix (`8-4-4-4-5..12`) in a title, if exactly one.
#[must_use]
pub fn thread_id_prefix(title: &str) -> Option<String> {
    let bytes = title.as_bytes();
    let mut found: Option<&str> = None;
    let mut index = 0;
    while index < bytes.len() {
        if let Some(length) = uuid_prefix_at(bytes, index) {
            let candidate = &title[index..index + length];
            match found {
                Some(existing) if existing != candidate => return None,
                _ => found = Some(candidate),
            }
            index += length;
        } else {
            index += 1;
        }
    }
    found.map(str::to_owned)
}

fn is_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

fn uuid_prefix_at(bytes: &[u8], start: usize) -> Option<usize> {
    if start > 0 && (is_hex(bytes[start - 1]) || bytes[start - 1] == b'-') {
        return None;
    }
    let mut position = start;
    for (group, length) in [8, 4, 4, 4].into_iter().enumerate() {
        let _ = group;
        if bytes.len() < position + length + 1
            || !bytes[position..position + length]
                .iter()
                .copied()
                .all(is_hex)
            || bytes[position + length] != b'-'
        {
            return None;
        }
        position += length + 1;
    }
    let tail = bytes[position..]
        .iter()
        .take(12)
        .take_while(|b| is_hex(**b))
        .count();
    if tail < 5
        || bytes
            .get(position + tail)
            .is_some_and(|b| is_hex(*b) || *b == b'-')
    {
        return None;
    }
    Some(position + tail - start)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(chunks: &[&[u8]]) -> TitleHint {
        let hint = Mutex::new(TitleHint::default());
        let mut observer = TitleObserver::default();
        for chunk in chunks {
            observer.observe(chunk, &hint);
        }
        hint.into_inner().unwrap()
    }

    const TITLE: &[u8] = b"\x1b]0;01a1dab5-a75e-76d3-b833-df6d9... | work\x07";

    #[test]
    fn truncated_codex_title_yields_prefix_and_rest_is_discarded() {
        let hint = feed(&[TITLE]);
        assert_eq!(
            hint.prefix.as_deref(),
            Some("01a1dab5-a75e-76d3-b833-df6d9")
        );
        assert_eq!(hint.sequence, 1);
        assert_eq!(hint.prefix.unwrap().len(), MIN_TITLE_PREFIX_LEN);
    }

    #[test]
    fn split_sequences_st_terminator_full_uuid_and_cjk_names() {
        let (a, b) = TITLE.split_at(9);
        assert!(feed(&[a, b]).prefix.is_some());
        let full = "\x1b]2;01a00000-0001-7000-8000-000000000001 | 中文标题... | work\x1b\\";
        assert_eq!(
            feed(&[full.as_bytes()]).prefix.as_deref(),
            Some("01a00000-0001-7000-8000-000000000001")
        );
    }

    #[test]
    fn empty_title_clears_and_unchanged_title_keeps_sequence() {
        let hint = feed(&[TITLE, TITLE, b"\x1b]0;\x07"]);
        assert_eq!(hint.prefix, None);
        assert_eq!(hint.sequence, 2);
    }

    #[test]
    fn other_osc_kinds_oversized_aborted_and_ambiguous_titles_are_ignored() {
        assert_eq!(
            feed(&[b"\x1b]7;file:///01a1dab5-a75e-76d3-b833-df6d9aaaaaaa\x07"]).prefix,
            None
        );
        assert_eq!(feed(&[b"\x1b]7501;state=idle\x07"]).prefix, None);
        let mut long = b"\x1b]0;01a1dab5-a75e-76d3-b833-df6d9 ".to_vec();
        long.extend(std::iter::repeat_n(b'x', MAX_TITLE_BYTES));
        long.push(0x07);
        assert_eq!(feed(&[&long]).prefix, None);
        assert_eq!(
            feed(&[b"\x1b]0;01a1dab5-a75e-76d3-b833-df6d9\x18 tail\x07"]).prefix,
            None
        );
        assert_eq!(
            feed(&[b"\x1b]0;01a1dab5-a75e-76d3-b833-df6d9 | 01a1dab5-b079-7010-8379-589b4\x07"])
                .prefix,
            None
        );
        assert_eq!(
            feed(&[b"\x1b]0;01a1dab5-a75e-76d3-b833 | work\x07"]).prefix,
            None
        );
        assert_eq!(
            feed(&[b"\x1b]0;001a1dab5-a75e-76d3-b833-df6d9\x07"]).prefix,
            None
        );
    }

    #[test]
    fn plain_output_never_sets_a_hint() {
        assert_eq!(
            feed(&[b"01a1dab5-a75e-76d3-b833-df6d9 printed\r\n"]).prefix,
            None
        );
    }
}
