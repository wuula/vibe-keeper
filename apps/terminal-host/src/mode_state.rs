//! Terminal modes set by output the bounded history already dropped (ADR0565).
//!
//! Programs such as Codex enable mouse reporting and the alternate screen once at startup. When
//! that output is trimmed, a client attaching later cannot know the modes. This observer reads
//! only the dropped bytes, keeps a fixed set of mode values and never stores any screen text.
use std::fmt::Write as _;

/// Longer parameter lists are ignored as a whole.
const MAX_SEQUENCE_BYTES: usize = 128;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Parse {
    #[default]
    Ground,
    Escape,
    Csi,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // Independent terminal mode flags.
struct Modes {
    application_cursor: bool,
    application_keypad: bool,
    no_wraparound: bool,
    hidden_cursor: bool,
    alternate_scroll: bool,
    bracketed_paste: bool,
    /// 47, 1047 or 1049; 0 is the normal screen.
    alternate_screen: u16,
    /// 9, 1000, 1002 or 1003; 0 is off.
    mouse_tracking: u16,
    /// 1006 or 1016; 0 is the default encoding.
    mouse_encoding: u16,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct ModeTracker {
    state: Parse,
    sequence: Vec<u8>,
    overflow: bool,
    modes: Modes,
}

impl ModeTracker {
    pub(crate) fn observe(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.state == Parse::Ground {
                let Some(start) = bytes.iter().position(|&byte| byte == 0x1b) else {
                    return;
                };
                bytes = &bytes[start..];
            }
            self.step(bytes[0]);
            bytes = &bytes[1..];
        }
    }

    fn step(&mut self, byte: u8) {
        match (self.state, byte) {
            (_, 0x1b) => self.state = Parse::Escape,
            (_, 0x18 | 0x1a) => self.state = Parse::Ground,
            (Parse::Escape, b'[') => {
                self.state = Parse::Csi;
                self.sequence.clear();
                self.overflow = false;
            }
            (Parse::Escape, _) => {
                match byte {
                    b'c' => self.modes = Modes::default(),
                    b'=' => self.modes.application_keypad = true,
                    b'>' => self.modes.application_keypad = false,
                    _ => {}
                }
                self.state = Parse::Ground;
            }
            (Parse::Csi, 0x40..=0x7e) => {
                self.state = Parse::Ground;
                if !self.overflow {
                    self.apply(byte);
                }
            }
            (Parse::Csi, 0x20..=0x3f) => {
                if self.sequence.len() < MAX_SEQUENCE_BYTES {
                    self.sequence.push(byte);
                } else {
                    self.overflow = true;
                }
            }
            (Parse::Ground | Parse::Csi, _) => {}
        }
    }

    fn apply(&mut self, last: u8) {
        let enabled = match last {
            b'h' => true,
            b'l' => false,
            _ => return,
        };
        let Some(parameters) = self.sequence.strip_prefix(b"?") else {
            return;
        };
        for parameter in parameters.split(|&byte| byte == b';') {
            let Some(mode) = std::str::from_utf8(parameter)
                .ok()
                .and_then(|value| value.parse::<u16>().ok())
            else {
                continue;
            };
            let value = if enabled { mode } else { 0 };
            match mode {
                1 => self.modes.application_cursor = enabled,
                7 => self.modes.no_wraparound = !enabled,
                25 => self.modes.hidden_cursor = !enabled,
                1007 => self.modes.alternate_scroll = enabled,
                2004 => self.modes.bracketed_paste = enabled,
                47 | 1047 | 1049 => self.modes.alternate_screen = value,
                9 | 1000 | 1002 | 1003 => self.modes.mouse_tracking = value,
                1006 | 1016 => self.modes.mouse_encoding = value,
                _ => {}
            }
        }
    }

    /// Control sequences that bring a freshly reset terminal to the observed modes, followed by
    /// the start of a control sequence the trim point cut in half.
    pub(crate) fn restore(&self) -> String {
        let modes = &self.modes;
        let mut output = String::new();
        // The alternate screen goes first: switching may reset other state in a client.
        for mode in [
            modes.alternate_screen,
            u16::from(modes.application_cursor),
            modes.mouse_tracking,
            modes.mouse_encoding,
            if modes.alternate_scroll { 1007 } else { 0 },
            if modes.bracketed_paste { 2004 } else { 0 },
        ] {
            if mode != 0 {
                let _ = write!(output, "\x1b[?{mode}h");
            }
        }
        if modes.no_wraparound {
            output.push_str("\x1b[?7l");
        }
        if modes.hidden_cursor {
            output.push_str("\x1b[?25l");
        }
        if modes.application_keypad {
            output.push_str("\x1b=");
        }
        match self.state {
            Parse::Ground => {}
            Parse::Escape => output.push('\x1b'),
            Parse::Csi => {
                output.push_str("\x1b[");
                // Only ASCII parameter bytes are ever collected.
                output.extend(self.sequence.iter().map(|&byte| char::from(byte)));
            }
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn restored(parts: &[&str]) -> String {
        let mut tracker = ModeTracker::default();
        for part in parts {
            tracker.observe(part.as_bytes());
        }
        tracker.restore()
    }

    #[test]
    fn startup_modes_survive_later_output_and_split_reads() {
        assert_eq!(
            restored(&[
                "\x1b[?1049h\x1b[?10",
                "00h\x1b[?1002h\x1b[?1003h\x1b[?1015h\x1b[?1006h\x1b[?2004h",
                "正文\x1b[?25l\x1b[31mred\x1b[?2026h\x1b[?25h",
            ]),
            "\x1b[?1049h\x1b[?1003h\x1b[?1006h\x1b[?2004h"
        );
        assert_eq!(
            restored(&["\x1b[?1;1000;1006h\x1b[?7l\x1b[?25l\x1b="]),
            "\x1b[?1h\x1b[?1000h\x1b[?1006h\x1b[?7l\x1b[?25l\x1b="
        );
    }

    #[test]
    fn disabled_or_reset_modes_are_not_restored() {
        assert_eq!(restored(&["plain", "\x1b[1000h\x1b[?1000$p"]), "");
        assert_eq!(
            restored(&["\x1b[?1049;1003;1006h\x1b[?1003;1006l\x1b[?1049l"]),
            ""
        );
        assert_eq!(restored(&["\x1b[?1049;1003;1006;2004h\x1bc"]), "");
        let long = format!("\x1b[?{}1000h", "1;".repeat(MAX_SEQUENCE_BYTES));
        assert_eq!(restored(&[&long]), "");
    }

    #[test]
    fn a_control_sequence_cut_by_the_trim_point_is_completed() {
        assert_eq!(restored(&["\x1b[?1003h\x1b"]), "\x1b[?1003h\x1b");
        assert_eq!(restored(&["\x1b[38;5"]), "\x1b[38;5");
    }
}
