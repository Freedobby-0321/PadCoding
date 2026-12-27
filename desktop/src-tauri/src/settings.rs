//! ~/.padcoding/desktop.json. The Electron version reads and writes the same file, so going back to it works;
//! fields it does not know (and ones we do not know) are kept.

use crate::system;
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use padcoding_core::write_private;
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub struct Settings {
    file: PathBuf,
    all: Map<String, Value>,
    /// The file could not be read and was set aside.
    pub damaged: bool,
    /// The saved tunnel token cannot be read back (other Windows account, restored profile). The tunnel must not
    /// quietly fall back to a temporary address that bypasses whatever protects the fixed one.
    pub token_lost: bool,
}

/// Our own encrypted token. The Electron version's ("namedTokenEnc") is left as it is for that version.
const TOKEN: &str = "namedTokenDpapi";
const OLD_TOKEN: &str = "namedTokenEnc";

impl Settings {
    pub fn load(file: PathBuf) -> Settings {
        let (all, damaged) = match std::fs::read_to_string(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Map::new(), false),
            text => match text.ok().and_then(|t| serde_json::from_str(&t).ok()) {
                Some(all) => (all, false),
                None => {
                    // Damaged, not just missing: keep a copy (it holds the encrypted tunnel token) and say so.
                    let _ = std::fs::copy(&file, file.with_extension("json.bad"));
                    (Map::new(), true)
                }
            },
        };
        Settings { file, all, damaged, token_lost: false }
    }

    fn save(&self) -> Result<(), String> {
        let text = serde_json::to_string_pretty(&self.all).map_err(|e| e.to_string())?;
        write_private(&self.file, &text).map_err(|e| format!("설정을 저장하지 못했습니다: {e}"))
    }

    fn text(&self, key: &str) -> &str {
        self.all.get(key).and_then(Value::as_str).unwrap_or_default()
    }

    pub fn port(&self) -> u16 {
        self.all.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0).unwrap_or(7681)
    }

    pub fn internet(&self) -> bool {
        self.all.get("internet").and_then(Value::as_bool).unwrap_or(false)
    }

    pub fn prevent_sleep(&self) -> bool {
        self.all.get("preventSleep").and_then(Value::as_bool).unwrap_or(true)
    }

    pub fn public_url(&self) -> &str {
        self.text("publicUrl")
    }

    pub fn has_named_token(&self) -> bool {
        !self.text(TOKEN).is_empty() || !self.text(OLD_TOKEN).is_empty()
    }

    pub fn set(&mut self, key: &str, on: bool) -> Result<(), String> {
        self.all.insert(key.into(), json!(on));
        self.save()
    }

    /// The tunnel token, or "" (then `token_lost` says whether there should have been one).
    pub fn named_token(&mut self) -> String {
        let decode = |s: &str| B64.decode(s).ok();
        let token = if !self.text(TOKEN).is_empty() {
            decode(self.text(TOKEN)).and_then(|d| system::unprotect(&d))
        } else if !self.text(OLD_TOKEN).is_empty() {
            decode(self.text(OLD_TOKEN)).and_then(|d| system::electron_decrypt(&d))
        } else {
            self.token_lost = false;
            return String::new();
        };
        let token = token.and_then(|t| String::from_utf8(t).ok()).filter(|t| !t.is_empty());
        self.token_lost = token.is_none();
        token.unwrap_or_default()
    }

    /// `token`: None keeps the saved one, Some("") removes it.
    pub fn set_tunnel(&mut self, token: Option<&str>, public_url: &str) -> Result<(), String> {
        match token {
            None => {}
            Some("") => {
                self.all.remove(TOKEN);
                self.all.insert(OLD_TOKEN.into(), json!(""));
            }
            Some(t) => {
                let enc = system::protect(t.as_bytes()).ok_or("이 PC에서는 토큰을 안전하게 저장할 수 없습니다.")?;
                self.all.insert(TOKEN.into(), json!(B64.encode(enc)));
            }
        }
        self.all.insert("publicUrl".into(), json!(public_url));
        self.save()
    }
}

/// https://host, or "" for none. Anything else is refused.
pub fn check_public_url(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(String::new());
    }
    let u = url::Url::parse(raw).map_err(|_| "고정 주소는 https://pad.example.com 형식으로 적어 주세요.")?;
    if u.scheme() != "https" || !u.username().is_empty() || u.password().is_some() || u.path() != "/" || u.query().is_some() || u.fragment().is_some() {
        return Err("고정 주소는 https://호스트 형식이어야 합니다 (경로나 옵션 없이).".into());
    }
    Ok(u.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_urls() {
        assert_eq!(check_public_url(" https://pad.example.com/ ").unwrap(), "https://pad.example.com");
        assert_eq!(check_public_url("https://pad.example.com:8443").unwrap(), "https://pad.example.com:8443");
        assert_eq!(check_public_url("").unwrap(), "");
        for bad in ["pad.example.com", "http://pad.example.com", "https://a@b.c", "https://b.c/x", "https://b.c/?q", "https://b.c/#h"] {
            assert!(check_public_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn file_of_the_electron_version() {
        let dir = std::env::temp_dir().join(format!("padcoding-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("desktop.json");
        std::fs::write(&file, r#"{"port":7000,"internet":true,"preventSleep":false,"namedTokenEnc":"AAAA","publicUrl":"https://x.y","later":1}"#).unwrap();
        let mut s = Settings::load(file.clone());
        assert_eq!((s.port(), s.internet(), s.prevent_sleep(), s.public_url(), s.damaged), (7000, true, false, "https://x.y", false));
        assert_eq!(s.named_token(), "");
        assert!(s.token_lost);
        s.set("internet", false).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!((&v["later"], &v["namedTokenEnc"], &v["internet"]), (&json!(1), &json!("AAAA"), &json!(false)));
        #[cfg(windows)]
        {
            s.set_tunnel(Some("secret"), "https://x.y").unwrap();
            let mut again = Settings::load(file.clone());
            assert_eq!(again.named_token(), "secret");
            assert!(!again.token_lost);
        }
        s.set_tunnel(Some(""), "").unwrap();
        assert_eq!(s.named_token(), "");
        assert!(!s.token_lost && !s.has_named_token());
        std::fs::write(&file, "{half").unwrap();
        let s = Settings::load(file);
        assert!(s.damaged && s.port() == 7681 && dir.join("desktop.json.bad").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// CI makes one with a real Electron and passes it here (see rust.yml).
    #[cfg(windows)]
    #[test]
    fn token_of_a_real_electron() {
        let Ok(enc) = std::env::var("TEST_ELECTRON_TOKEN") else { return };
        let d = B64.decode(enc.trim()).unwrap();
        assert_eq!(system::electron_decrypt(&d).as_deref(), Some(b"tunnel-token-from-electron".as_slice()));
    }
}
