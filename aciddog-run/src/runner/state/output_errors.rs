use regex::Regex;

/// Detect configured error messages in bytes newly emitted by the child PTY.
///
/// This deliberately does not inspect the emulator's visible screen. Terminal
/// buffers and scrollback can show the same old line again after an alternate
/// screen closes (for example, after Claude's `/login` flow). Each match here
/// is identified by its absolute position in the normalized output stream, so
/// only a newly emitted occurrence can trigger another error.
pub struct OutputErrorDetector {
    patterns: Vec<Regex>,
    last_match_end: Vec<u64>,
    buffer: String,
    buffer_start: u64,
    ansi: AnsiState,
}

#[derive(Clone, Copy, Default)]
enum AnsiState {
    #[default]
    Text,
    Escape,
    Csi,
    Osc,
    OscEscape,
}

impl OutputErrorDetector {
    const KEEP_BYTES: usize = 4096;

    pub fn new(patterns: Vec<Regex>) -> Self {
        let count = patterns.len();
        Self {
            patterns,
            last_match_end: vec![0; count],
            buffer: String::new(),
            buffer_start: 0,
            ansi: AnsiState::Text,
        }
    }

    /// Feed one raw PTY output chunk. Returns the newest matched text when at
    /// least one configured pattern has a previously unseen occurrence.
    pub fn push(&mut self, bytes: &[u8]) -> Option<String> {
        for &byte in bytes {
            match self.ansi {
                AnsiState::Text => match byte {
                    0x1b => self.ansi = AnsiState::Escape,
                    b'\n' | b'\r' | b'\t' => self.push_text_byte(b' '),
                    0x20..=0x7e => self.push_text_byte(byte),
                    // The configured messages are ASCII. Treat printable
                    // Unicode (such as Claude's middle-dot separator) as
                    // spacing so regexes can accept it without decoding UTF-8
                    // across read boundaries.
                    0x80..=0xff => self.push_text_byte(b' '),
                    _ => {}
                },
                AnsiState::Escape => {
                    self.ansi = match byte {
                        b'[' => AnsiState::Csi,
                        b']' => AnsiState::Osc,
                        _ => AnsiState::Text,
                    };
                }
                AnsiState::Csi => {
                    if (0x40..=0x7e).contains(&byte) {
                        self.ansi = AnsiState::Text;
                    }
                }
                AnsiState::Osc => match byte {
                    0x07 => self.ansi = AnsiState::Text,
                    0x1b => self.ansi = AnsiState::OscEscape,
                    _ => {}
                },
                AnsiState::OscEscape => {
                    self.ansi = if byte == b'\\' {
                        AnsiState::Text
                    } else {
                        AnsiState::Osc
                    };
                }
            }
        }

        if self.buffer.len() > Self::KEEP_BYTES {
            let remove = self.buffer.len() - Self::KEEP_BYTES;
            self.buffer.drain(..remove);
            self.buffer_start += remove as u64;
        }

        let mut newest: Option<(u64, String)> = None;
        for (index, pattern) in self.patterns.iter().enumerate() {
            for found in pattern.find_iter(&self.buffer) {
                let absolute_end = self.buffer_start + found.end() as u64;
                if absolute_end <= self.last_match_end[index] {
                    continue;
                }
                self.last_match_end[index] = absolute_end;
                if newest.as_ref().is_none_or(|(end, _)| absolute_end > *end) {
                    newest = Some((absolute_end, found.as_str().to_string()));
                }
            }
        }
        newest.map(|(_, text)| text)
    }

    fn push_text_byte(&mut self, byte: u8) {
        // All normalized bytes are ASCII, so String byte offsets and stream
        // positions are identical (important for the occurrence watermark).
        self.buffer.push(byte as char);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detector() -> OutputErrorDetector {
        OutputErrorDetector::new(vec![
            Regex::new(r"(?i)login\s+expired\s*(?:-)?\s*please\s+run\s+/login").unwrap(),
        ])
    }

    #[test]
    fn matches_split_ansi_styled_output_once() {
        let mut detector = detector();
        assert!(detector.push(b"\x1b[31mLogin exp").is_none());
        assert!(
            detector
                .push(b"ired\x1b[0m - Please run /login\r\n")
                .is_some()
        );
        assert!(detector.push(b"unrelated redraw output").is_none());
    }

    #[test]
    fn restored_screen_and_scrollback_do_not_replay_old_match() {
        let mut detector = detector();
        assert!(
            detector
                .push(b"Login expired - Please run /login\r\n")
                .is_some()
        );

        // Enter and leave an alternate screen as `/login` commonly does.
        // The terminal restores the old primary buffer locally; those old
        // text bytes are not a new child-output occurrence.
        assert!(
            detector
                .push(b"\x1b[?1049hOAuth login\x1b[?1049l")
                .is_none()
        );
        assert!(detector.push(b"prompt ready\r\n").is_none());

        // A genuinely fresh expiry message still triggers again.
        assert!(
            detector
                .push(b"Login expired - Please run /login\r\n")
                .is_some()
        );
    }

    #[test]
    fn accepts_unicode_separator_after_normalization() {
        let mut detector = detector();
        assert!(
            detector
                .push("Login expired · Please run /login".as_bytes())
                .is_some()
        );
    }
}
