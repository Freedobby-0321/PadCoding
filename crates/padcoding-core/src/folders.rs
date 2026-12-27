//! The folder picker: sub-folders of a folder, and the drives on Windows.

use crate::util::{folder_error, home_dir, resolve};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

/// Blocks (an unreachable network drive can take seconds): call it off the async threads.
pub fn list(path: &str) -> Result<Value, String> {
    let dir = if path.is_empty() { home_dir() } else { resolve(path.as_ref()).map_err(|e| folder_error(&e))? };
    let mut dirs: Vec<String> = fs::read_dir(&dir).map_err(|e| folder_error(&e))?
        .flatten()
        .filter(|e| match e.file_type() {
            Ok(t) if t.is_dir() => true,
            // Links must also be openable: Windows keeps old-name junctions (Cookies, My Documents, 시작 메뉴 ...)
            // that point at real folders but refuse to be listed, so they would only lead to an error.
            Ok(t) if t.is_symlink() => fs::read_dir(e.path()).is_ok(),
            _ => false,
        })
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "$RECYCLE.BIN" && n != "System Volume Information")
        .collect();
    dirs.sort_by_cached_key(|n| sort_key(n));
    Ok(json!({
        "path": dir.to_string_lossy(), "parent": dir.parent().map(Path::to_string_lossy), "home": home_dir().to_string_lossy(),
        "sep": std::path::MAIN_SEPARATOR_STR, "roots": roots(), "dirs": dirs,
    }))
}

/// Hidden folders last; signs, digits, Hangul, then other letters, ignoring case.
fn sort_key(name: &str) -> (bool, Vec<(u8, char)>, String) {
    let class = |c: char| match c {
        '가'..='힣' | 'ㄱ'..='ㆎ' => 2,
        c if c.is_numeric() => 1,
        c if c.is_alphabetic() => 3,
        _ => 0,
    };
    (name.starts_with('.'), name.to_lowercase().chars().map(|c| (class(c), c)).collect(), name.to_owned())
}

fn roots() -> Vec<String> {
    if !cfg!(windows) {
        return vec!["/".into()];
    }
    static CACHE: Mutex<Option<(Instant, Vec<String>)>> = Mutex::new(None);
    // Asking an unreachable network drive can take seconds: ask at most every 30 s.
    let mut cache = CACHE.lock();
    match &*cache {
        Some((at, list)) if at.elapsed() < Duration::from_secs(30) => list.clone(),
        _ => {
            let list: Vec<_> = ('A'..='Z').map(|c| format!("{c}:\\")).filter(|d| fs::metadata(d).is_ok()).collect();
            *cache = Some((Instant::now(), list.clone()));
            list
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order() {
        let mut v = ["beta", ".git", "가방", "Alpha", "10", "_x", "alpha", "나무"];
        v.sort_by_cached_key(|n| sort_key(n));
        assert_eq!(v, ["_x", "10", "가방", "나무", "Alpha", "alpha", "beta", ".git"]);
    }
}
