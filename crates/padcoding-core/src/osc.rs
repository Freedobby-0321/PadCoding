//! Finds notifications in terminal output: OSC 9 ("message"), OSC 777 ("notify;title;body") and the bare bell.
//! A sequence that is cut in two by a read boundary is put back together first.

const MAX_TAIL: usize = 4096;

#[derive(Debug, PartialEq)]
pub enum Notice {
    /// Free text from the terminal; may be empty.
    Text(String),
    Bell,
}

#[derive(Default)]
pub struct Scanner {
    /// The unfinished escape sequence at the end of the last output.
    tail: String,
}

impl Scanner {
    pub fn scan(&mut self, data: &str) -> Option<Notice> {
        if self.tail.is_empty() && !data.contains(['\x07', '\x1b']) {
            return None; // ordinary text
        }
        let text = std::mem::take(&mut self.tail) + data;
        let mut bell = false;
        let mut found = None;
        let mut rest = text.as_str();
        loop {
            let Some(at) = rest.find("\x1b]") else {
                bell |= rest.contains('\x07');
                break;
            };
            bell |= rest[..at].contains('\x07');
            let body = &rest[at + 2..];
            // Ends with BEL or ESC \ ; the BEL that ends a sequence is not a bell of its own.
            let end = [(body.find('\x07'), 1), (body.find("\x1b\\"), 2)].into_iter().filter_map(|(i, n)| Some((i?, n))).min();
            let Some((end, len)) = end else {
                if rest.len() - at < MAX_TAIL {
                    self.tail = rest[at..].to_owned();
                }
                break;
            };
            // An escape inside: this one was abandoned, look again from there.
            if let Some(esc) = body[..end].find('\x1b') {
                rest = &body[esc..];
                continue;
            }
            if found.is_none() {
                found = message(&body[..end]);
            }
            rest = &body[end + len..];
        }
        found.map(Notice::Text).or(bell.then_some(Notice::Bell))
    }
}

/// The text a person should see, if this OSC is a notification.
fn message(body: &str) -> Option<String> {
    let text = if let Some(b) = body.strip_prefix("9;") {
        // OSC 9;<number>;... are ConEmu/Windows Terminal commands (progress "9;4;1;50", current folder "9;9;C:\proj" on
        // every prompt ...), not messages for a person. Free text is.
        let digits = b.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && matches!(b.as_bytes().get(digits), None | Some(b';')) {
            return None;
        }
        b
    } else {
        let b = body.strip_prefix("777;notify;")?;
        b.split_once(';').map_or(b, |(_title, text)| text)
    };
    // Text from the terminal can be anything: strip control characters and cut it short.
    let clean: String = text.chars().map(|c| if c.is_ascii_control() { ' ' } else { c }).collect();
    Some(clean.trim().chars().take(120).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(parts: &[&str]) -> Vec<Option<Notice>> {
        let mut s = Scanner::default();
        parts.iter().map(|p| s.scan(p)).collect()
    }
    fn text(s: &str) -> Option<Notice> {
        Some(Notice::Text(s.into()))
    }

    #[test]
    fn messages() {
        assert_eq!(scan(&["x\x1b]9;hello\x07y"]), [text("hello")]);
        assert_eq!(scan(&["\x1b]9;안녕\x1b\\"]), [text("안녕")]);
        assert_eq!(scan(&["\x1b]777;notify;Title;a;b\x07"]), [text("a;b")]);
        assert_eq!(scan(&["\x1b]777;notify;only\x07"]), [text("only")]);
        assert_eq!(scan(&["\x1b]9;a\tb\r\n\x07"]), [text("a b")]);
        assert_eq!(scan(&["\x1b]9;\x07"]), [text("")]);
        assert_eq!(scan(&["\x1b]0;t\x07\x1b]9;one\x07\x1b]9;two\x07\x07"]), [text("one")]);
        assert_eq!(scan(&["\x1b]9;4 files changed\x07"]), [text("4 files changed")]);
    }

    #[test]
    fn not_messages() {
        for quiet in ["plain", "\x1b[31mred\x1b[0m", "\x1b]0;title\x07", "\x1b]9;4;1;50\x07", "\x1b]9;9;C:\\proj\x1b\\", "\x1b]9;4\x07", "\x1b]8;;http://x\x1b\\y\x1b]8;;\x1b\\"] {
            assert_eq!(scan(&[quiet]), [None], "{quiet:?}");
        }
    }

    #[test]
    fn bells() {
        assert_eq!(scan(&["a\x07"]), [Some(Notice::Bell)]);
        assert_eq!(scan(&["\x1b]0;t\x07\x07"]), [Some(Notice::Bell)]);
    }

    #[test]
    fn cut_in_two() {
        assert_eq!(scan(&["\x1b]9;hel", "lo\x07"]), [None, text("hello")]);
        assert_eq!(scan(&["\x1b]9;hello\x1b", "\\"]), [None, text("hello")]);
        assert_eq!(scan(&["\x1b]0;ti", "tle\x07", "\x07"]), [None, None, Some(Notice::Bell)]);
        assert_eq!(scan(&["\x1b]9;abandoned\x1b[0m \x1b]9;ok\x07"]), [text("ok")]);
        let long = format!("\x1b]9;{}", "x".repeat(MAX_TAIL));
        assert_eq!(scan(&[&long, "\x07"]), [None, Some(Notice::Bell)]);
    }
}
