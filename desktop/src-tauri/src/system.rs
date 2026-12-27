//! Windows itself: encrypted storage, start with Windows, keeping the PC awake, message boxes.
//! Other systems get stand-ins, only so that the app compiles and its tests run there.

#[cfg(windows)]
pub use windows::*;
#[cfg(not(windows))]
pub use other::*;

#[cfg(windows)]
mod windows {
    use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
    use base64::{Engine, engine::general_purpose::STANDARD as B64};
    use std::ptr::{null, null_mut};
    use windows_registry::CURRENT_USER;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData};
    use windows_sys::Win32::System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
    use windows_sys::Win32::UI::WindowsAndMessaging::{IDOK, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_OKCANCEL, MB_SETFOREGROUND, MessageBoxW};

    // ---------- encrypted storage (DPAPI: only this Windows account can read it) ----------
    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() }
    }

    fn take(ok: i32, out: CRYPT_INTEGER_BLOB) -> Option<Vec<u8>> {
        if ok == 0 || out.pbData.is_null() {
            return None;
        }
        let data = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
        unsafe { LocalFree(out.pbData.cast()) };
        Some(data)
    }

    pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
        let ok = unsafe { CryptProtectData(&blob(data), null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) };
        take(ok, out)
    }

    pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
        let ok = unsafe { CryptUnprotectData(&blob(data), null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) };
        take(ok, out)
    }

    /// Reads what the Electron version's safeStorage wrote: "v10", a 12-byte nonce, then AES-256-GCM with a key that
    /// is itself DPAPI-protected in %APPDATA%\PadCoding\Local State.
    pub fn electron_decrypt(data: &[u8]) -> Option<Vec<u8>> {
        let (nonce, text) = data.strip_prefix(b"v10")?.split_at_checked(12)?;
        let file = std::path::Path::new(&std::env::var_os("APPDATA")?).join(r"PadCoding\Local State");
        let state: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()?;
        let key = B64.decode(state["os_crypt"]["encrypted_key"].as_str()?).ok()?;
        let key = unprotect(key.strip_prefix(b"DPAPI")?)?;
        Aes256Gcm::new_from_slice(&key).ok()?.decrypt(Nonce::from_slice(nonce), text).ok()
    }

    // ---------- start with Windows ----------
    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    /// Where Task Manager and Settings remember that the person switched an entry off.
    const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    const NAME: &str = "PadCoding";
    const ELECTRON_NAME: &str = "com.padcoding.desktop";

    fn enabled(name: &str) -> bool {
        let exists = CURRENT_USER.open(RUN).and_then(|k| k.get_string(name)).is_ok();
        let off = CURRENT_USER.open(APPROVED).and_then(|k| k.get_value(name)).is_ok_and(|v| v.first().is_some_and(|b| b & 1 == 1));
        exists && !off
    }

    fn remove(name: &str) {
        for key in [RUN, APPROVED] {
            if let Ok(k) = CURRENT_USER.options().read().write().open(key) {
                let _ = k.remove_value(name);
            }
        }
    }

    /// Only the installed program can start with Windows, not a development build.
    pub fn can_auto_start() -> bool {
        !cfg!(debug_assertions)
    }

    pub fn auto_start() -> bool {
        can_auto_start() && enabled(NAME)
    }

    pub fn set_auto_start(on: bool) -> Result<(), String> {
        remove(NAME);
        if on {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            CURRENT_USER.create(RUN).and_then(|k| k.set_string(NAME, format!("\"{}\" --hidden", exe.display()))).map_err(|e| format!("자동 실행을 등록하지 못했습니다: {e}"))?;
        }
        Ok(())
    }

    /// The Electron version registered itself under another name. Take its entry over, or both would start.
    pub fn adopt_old_auto_start() {
        if can_auto_start() && CURRENT_USER.open(RUN).and_then(|k| k.get_string(ELECTRON_NAME)).is_ok() {
            if enabled(ELECTRON_NAME) {
                let _ = set_auto_start(true);
            }
            remove(ELECTRON_NAME);
        }
    }

    // ---------- the rest ----------
    /// Windows keeps this per thread, so always call it from the same one.
    pub fn keep_awake(on: bool) {
        unsafe { SetThreadExecutionState(if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS }) };
    }

    fn message_box(title: &str, text: &str, style: u32) -> i32 {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        unsafe { MessageBoxW(null_mut(), wide(text).as_ptr(), wide(title).as_ptr(), style | MB_SETFOREGROUND) }
    }

    pub fn error_box(title: &str, text: &str) {
        message_box(title, text, MB_OK | MB_ICONERROR);
    }

    /// Waits for the answer; "no" is the default.
    pub fn confirm_box(title: &str, text: &str) -> bool {
        message_box(title, text, MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2) == IDOK
    }

    /// cloudflared is not bundled: install it with winget in a visible console window.
    pub fn install_cloudflared() -> std::io::Result<()> {
        use std::os::windows::process::CommandExt;
        // raw_arg: cmd has its own quoting rules. The empty pair of quotes is the window's title.
        padcoding_core::quiet_command("cmd.exe").raw_arg(
            "/c start \"\" cmd /k \"winget install --id Cloudflare.cloudflared -e --accept-package-agreements --accept-source-agreements \
             && echo. && echo 설치가 끝났습니다. 이 창을 닫고 PadCoding에서 인터넷 접속을 다시 켜세요.\"",
        ).spawn().map(drop)
    }
}

#[cfg(not(windows))]
mod other {
    pub fn protect(_: &[u8]) -> Option<Vec<u8>> { None }
    pub fn unprotect(_: &[u8]) -> Option<Vec<u8>> { None }
    pub fn electron_decrypt(_: &[u8]) -> Option<Vec<u8>> { None }
    pub fn can_auto_start() -> bool { false }
    pub fn auto_start() -> bool { false }
    pub fn set_auto_start(_: bool) -> Result<(), String> { Ok(()) }
    pub fn adopt_old_auto_start() {}
    pub fn keep_awake(_: bool) {}
    pub fn error_box(title: &str, text: &str) { eprintln!("{title}: {text}"); }
    pub fn confirm_box(_: &str, _: &str) -> bool { false }
    pub fn install_cloudflared() -> std::io::Result<()> { Err(std::io::ErrorKind::Unsupported.into()) }
}
