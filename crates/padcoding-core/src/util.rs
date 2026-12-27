//! Small helpers shared by the modules.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    getrandom::fill(&mut b).expect("the system's random source works");
    b
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn base64url(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// Same as JavaScript's encodeURIComponent.
pub fn encode_component(s: &str) -> String {
    const KEEP: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~').remove(b'*').remove(b'\'').remove(b'(').remove(b')');
    utf8_percent_encode(s, KEEP).to_string()
}

/// 2026-01-31T23:59:59.123Z
pub fn iso_time(ms: i64) -> String {
    let (days, rest) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    // Civil date from a day count (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60, rest % 1000)
}

/// Creates or replaces a file; a new one is only readable by its owner.
pub fn write_private(file: &Path, text: &str) -> io::Result<()> {
    private(fs::OpenOptions::new().write(true).create(true).truncate(true)).open(file)?.write_all(text.as_bytes())
}

pub fn append_private(file: &Path, text: &str) -> io::Result<()> {
    private(fs::OpenOptions::new().append(true).create(true)).open(file)?.write_all(text.as_bytes())
}

fn private(o: &mut fs::OpenOptions) -> &mut fs::OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(o, 0o600);
    o
}

pub fn home_dir() -> PathBuf {
    std::env::home_dir().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| PathBuf::from("/"))
}

/// An absolute path without "." and "..", by name only (links are not followed, and Windows does not turn it into \\?\...).
pub fn resolve(p: &Path) -> io::Result<PathBuf> {
    let mut out = PathBuf::new();
    for c in std::path::absolute(p)?.components() {
        match c {
            Component::ParentDir => { out.pop(); }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    Ok(out)
}

/// What to tell the person when a folder cannot be used.
pub fn folder_error(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => "폴더를 찾을 수 없습니다".into(),
        io::ErrorKind::PermissionDenied => "이 폴더를 열 권한이 없습니다".into(),
        io::ErrorKind::NotADirectory => "폴더가 아닙니다".into(),
        _ => format!("폴더를 열 수 없습니다: {e}"),
    }
}

/// Decodes UTF-8 that arrives in pieces: an unfinished character waits for the next piece.
#[derive(Default)]
pub struct Utf8Stream(Vec<u8>);

impl Utf8Stream {
    pub fn push(&mut self, data: &[u8]) -> String {
        self.0.extend_from_slice(data);
        let keep = self.unfinished();
        let rest = self.0.split_off(self.0.len() - keep);
        String::from_utf8_lossy(&std::mem::replace(&mut self.0, rest)).into_owned()
    }

    /// How many bytes at the end are the start of a character that is not complete yet.
    fn unfinished(&self) -> usize {
        for back in 1..=self.0.len().min(3) {
            let b = self.0[self.0.len() - back];
            let need = match b { 0xc2..=0xdf => 2, 0xe0..=0xef => 3, 0xf0..=0xf4 => 4, 0x80..=0xbf => continue, _ => return 0 };
            return if need > back { back } else { 0 };
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_in_pieces() {
        let text = "aé가나🙂\u{7f}끝";
        for size in 1..9 {
            let mut d = Utf8Stream::default();
            let out: String = text.as_bytes().chunks(size).map(|c| d.push(c)).collect();
            assert_eq!(out, text);
        }
        let mut d = Utf8Stream::default();
        assert_eq!(d.push(b"a\xffb"), "a\u{fffd}b");
        assert_eq!(d.push(b"\xea"), "");
        assert_eq!(d.push(b"x"), "\u{fffd}x");
    }

    #[test]
    fn times_and_encodings() {
        assert_eq!(iso_time(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_time(951_782_400_123), "2000-02-29T00:00:00.123Z");
        assert_eq!(iso_time(1_798_761_599_999), "2026-12-31T23:59:59.999Z");
        assert_eq!(base64url(&[0xfb, 0xff, 0xfe, 0x01]), "-__-AQ");
        assert_eq!(base64url(b"ab"), "YWI");
        assert_eq!(encode_component("a b/가-_.!~*'()"), "a%20b%2F%EA%B0%80-_.!~*'()");
    }

    #[cfg(unix)]
    #[test]
    fn paths() {
        for (p, want) in [("/a/b/../c/", "/a/c"), ("/", "/"), ("/../x", "/x"), ("/a/./b", "/a/b")] {
            assert_eq!(resolve(Path::new(p)).unwrap(), Path::new(want));
        }
    }
}
