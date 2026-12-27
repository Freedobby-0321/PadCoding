//! JSON state files: written through a temp file, and set aside (never silently dropped) when damaged.

use crate::util::write_private;
use serde::{Serialize, de::DeserializeOwned};
use std::{fs, io, path::Path};

/// Ok(None) when the file does not exist; Err when it is damaged (a copy is kept as <name>.bad).
pub fn load<T: DeserializeOwned>(file: &Path) -> Result<Option<T>, ()> {
    let text = match fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            set_aside(file);
            return Err(());
        }
    };
    serde_json::from_str(&text).map(Some).map_err(|_| set_aside(file))
}

fn set_aside(file: &Path) {
    let mut bad = file.as_os_str().to_owned();
    bad.push(".bad");
    let _ = fs::copy(file, bad);
}

/// Write to a temp file and rename, so a crash never leaves a half-written file.
pub fn save<T: Serialize>(file: &Path, value: &T) -> io::Result<()> {
    let text = serde_json::to_string_pretty(value)?;
    let mut tmp = file.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = Path::new(&tmp);
    let Err(e) = write_private(tmp, &text).and_then(|()| fs::rename(tmp, file)) else { return Ok(()) };
    let _ = fs::remove_file(tmp); // never leave a half-written copy of a secret behind
    // Only when Windows refuses to replace a file a virus scanner is looking at: write in place instead.
    // Any other failure (disk full ...) must not touch the file that is still good.
    let held = matches!(e.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::ResourceBusy) || (cfg!(windows) && e.raw_os_error() == Some(32));
    if !held || !file.exists() {
        return Err(e);
    }
    write_private(file, &text)
}
