//! PadCoding tray app (Windows). Runs the PadCoding server in the background, sits in the notification area, and
//! shows a window with pairing QR codes, the second-factor setup, signed-in devices and settings.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod settings;
mod system;

use padcoding_core::{Event, Guess, Options, PadServer, TunnelOptions, TunnelState, append_private, home_dir, iso_time, now_ms, qr_svg_data_uri};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use settings::Settings;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;
use tauri::image::Image;
use tauri::menu::{CheckMenuItemBuilder, Menu, MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Emitter, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_notification::NotificationExt;

/// The only sites the window may open in the browser.
const LINK_HOSTS: [&str; 5] = ["github.com", "dash.cloudflare.com", "one.dash.cloudflare.com", "developers.cloudflare.com", "tailscale.com"];
const TRAY: &str = "tray";

struct App {
    pad: PadServer,
    settings: Mutex<Settings>,
    /// The tunnel's last problems, shown in the Internet tab.
    logs: Mutex<Vec<String>>,
    /// What the tray shows now: rebuilding its menu closes one the user has open, so only when something changed.
    shown: Mutex<String>,
    awake: Mutex<(bool, mpsc::Sender<bool>)>,
    push_pending: AtomicBool,
    copies: AtomicU64,
    quitting: AtomicBool,
}

fn main() {
    write_panics_to_log();
    let app = tauri::Builder::default()
        // One copy only: launching again just opens the window.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_window(app)))
        .plugin(tauri_plugin_notification::init())
        .invoke_handler(tauri::generate_handler![
            state, set_internet, set_prevent_sleep, set_auto_start, copy, revoke_device, rotate_token, reset_totp, save_tunnel, install_cloudflared
        ])
        .setup(|app| {
            if let Err(e) = start(app.handle()) {
                fail(&e);
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .unwrap_or_else(|e| fail(&e.to_string()));
    app.run(|app, event| match event {
        // Closing the window keeps the server running in the tray.
        RunEvent::ExitRequested { code: None, api, .. } => api.prevent_exit(),
        // Every way out ends the shells and the tunnel.
        RunEvent::Exit => {
            if let Some(a) = app.try_state::<App>() {
                a.pad.stop();
            }
        }
        _ => {}
    });
}

/// Anything that stops the app from starting is shown to the user, never swallowed.
fn fail(message: &str) -> ! {
    system::error_box("PadCoding을 시작할 수 없습니다", message);
    std::process::exit(1)
}

fn config_dir() -> PathBuf {
    std::env::var_os("PADCODING_CONFIG_DIR").filter(|d| !d.is_empty()).map_or_else(|| home_dir().join(".padcoding"), PathBuf::from)
}

/// There is no console to see it on. (A panic in one connection or session only ends that one.)
fn write_panics_to_log() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = append_private(&config_dir().join("error.log"), &format!("{} {info}\n", iso_time(now_ms())));
        default(info);
    }));
}

fn start(app: &AppHandle) -> Result<(), String> {
    let dir = config_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{} 폴더를 만들 수 없습니다: {e}", dir.display()))?;
    let mut settings = Settings::load(dir.join("desktop.json"));
    let port = settings.port();
    let options = Options {
        port, config_dir: dir,
        allow_header_token: std::env::var("PADCODING_ALLOW_HEADER_TOKEN").is_ok_and(|v| v == "1"),
        tunnel: TunnelOptions { named_token: settings.named_token(), public_url: settings.public_url().into(), cloudflared: String::new() },
        ..Options::default()
    };
    let (pad, mut events) = PadServer::new(options, tauri::async_runtime::handle().inner().clone())?;
    tauri::async_runtime::block_on(pad.start()).map_err(|e| match e.kind() {
        std::io::ErrorKind::AddrInUse => format!("{port} 포트를 다른 프로그램이 쓰고 있습니다.\n이전 버전의 PadCoding이나 start-pc.bat 서버 창이 켜져 있다면 닫고 다시 실행하세요."),
        _ => e.to_string(),
    })?;
    system::adopt_old_auto_start();

    let (damaged, token_lost, internet) = (settings.damaged, settings.token_lost, settings.internet());
    app.manage(App {
        pad: pad.clone(), settings: Mutex::new(settings), logs: Mutex::default(), shown: Mutex::default(), awake: Mutex::new((false, awake_thread())),
        push_pending: AtomicBool::new(false), copies: AtomicU64::new(0), quitting: AtomicBool::new(false),
    });

    let a = app.clone();
    tauri::async_runtime::spawn(async move {
        while let Some(e) = events.recv().await {
            on_event(&a, e);
        }
    });
    if damaged {
        toast(app, "설정 파일이 손상되어 기본값으로 시작합니다", "원본은 desktop.json.bad로 남겨 두었습니다. 고정 주소 설정은 다시 입력해야 할 수 있습니다.");
    }
    if internet && token_lost {
        toast_token_lost(app);
    } else if internet {
        pad.tunnel().start();
    }

    TrayIconBuilder::with_id(TRAY)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, e| if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e { show_window(tray.app_handle()) })
        .on_menu_event(|app, e| on_menu(app, e.id().as_ref()))
        .build(app).map_err(|e| e.to_string())?;
    update_tray(app);
    let a = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            update_awake(&a);
        }
    });

    // First run (nobody paired yet): open the window so the QR code is right there.
    if !std::env::args().any(|x| x == "--hidden") || pad.devices().is_empty() {
        show_window(app);
    }
    Ok(())
}

fn on_event(app: &AppHandle, e: Event) {
    let a = app.state::<App>();
    match e {
        Event::Change => push_state(app),
        Event::Sessions => {
            push_state(app);
            update_awake(app);
        }
        Event::Tunnel { state, .. } => {
            if matches!(state, TunnelState::Running | TunnelState::Stopped) {
                a.logs.lock().clear(); // old errors do not belong next to a working tunnel
            }
            push_state(app);
            update_tray(app);
        }
        Event::TunnelLog(line) => {
            let mut logs = a.logs.lock();
            logs.push(format!("[터널] {}", hide_secrets(&line)).chars().take(300).collect());
            if logs.len() > 6 {
                logs.remove(0);
            }
            drop(logs);
            push_state(app);
        }
        Event::Login { name, ip, mfa } => {
            let how = if mfa { " · 인터넷(2단계 인증)" } else { "" };
            toast(app, "새 기기가 로그인했습니다", &format!("{name} · {ip}{how}\n모르는 기기라면 PadCoding 창에서 해제하세요."));
        }
        Event::HeaderToken { ip } => {
            toast(app, "토큰 헤더로 접속한 스크립트가 있습니다", &format!("{ip}\n기기 목록에는 나타나지 않습니다. 모르는 접속이면 설정에서 토큰을 재발급하세요."));
        }
        Event::Blocked { ip, what } => {
            let what = if what == Guess::Token { "토큰" } else { "인증 코드" };
            toast(app, "의심스러운 접속을 차단했습니다", &format!("{ip} 에서 잘못된 {what}가 반복되어 15분간 차단했습니다."));
        }
        Event::Damaged(text) => toast(app, "PadCoding", &text),
        Event::Log(_) | Event::Notify { .. } => {}
    }
}

/// Long runs of token characters are not for the screen.
fn hide_secrets(line: &str) -> String {
    let mut out = String::new();
    let mut word = String::new();
    for c in line.chars().map(Some).chain([None]) {
        match c {
            Some(c) if c.is_ascii_alphanumeric() || c == '_' || c == '-' => word.push(c),
            c => {
                out += if word.len() >= 40 { "…" } else { &word };
                word.clear();
                out.extend(c);
            }
        }
    }
    out
}

fn toast(app: &AppHandle, title: &str, body: &str) {
    let _ = app.notification().builder().title(title).body(body).show();
}

fn toast_token_lost(app: &AppHandle) {
    toast(app, "인터넷 접속을 켜지 못했습니다", "저장된 고정 주소 토큰을 읽을 수 없습니다. 인터넷 접속 탭에서 토큰을 다시 입력하세요.");
}

// ---------- keeping the PC awake ----------
fn awake_thread() -> mpsc::Sender<bool> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || rx.into_iter().for_each(system::keep_awake));
    tx
}

/// Keep the PC awake while a session is working or someone is watching it.
fn update_awake(app: &AppHandle) {
    let a = app.state::<App>();
    let want = a.settings.lock().prevent_sleep() && a.pad.is_busy();
    let mut awake = a.awake.lock();
    if awake.0 != want {
        awake.0 = want;
        let _ = awake.1.send(want);
    }
    drop(awake);
    update_tray(app);
}

// ---------- tray ----------
fn update_tray(app: &AppHandle) {
    let a = app.state::<App>();
    let Some(tray) = app.tray_by_id(TRAY) else { return };
    let mut shown = a.shown.lock();
    let sessions = a.pad.live_sessions();
    let tunnel = a.pad.tunnel().state();
    let (internet, prevent_sleep) = {
        let s = a.settings.lock();
        (s.internet() && !s.token_lost && tunnel != TunnelState::Missing, s.prevent_sleep())
    };
    let auto_start = system::auto_start();
    let now = format!("{sessions} {tunnel:?} {internet} {prevent_sleep} {auto_start}");
    if *shown == now {
        return;
    }
    let net = match tunnel {
        TunnelState::Stopped => "꺼짐",
        TunnelState::Starting => "연결 중…",
        TunnelState::Running => "켜짐",
        TunnelState::Error => "다시 연결 중…",
        TunnelState::Missing => "cloudflared 없음",
    };
    let menu = || -> tauri::Result<Menu<tauri::Wry>> {
        let label = |text: String| MenuItemBuilder::new(text).enabled(false).build(app);
        let check = |id: &str, text: &str, on: bool, enabled: bool| CheckMenuItemBuilder::with_id(id, text).checked(on).enabled(enabled).build(app);
        MenuBuilder::new(app)
            .item(&label(format!("PadCoding 실행 중 · 세션 {sessions}개"))?)
            .item(&label(format!("인터넷 접속: {net}"))?)
            .separator()
            .text("open", "열기 (접속 QR · 기기 관리)")
            .item(&check("internet", "인터넷 접속 켜기", internet, true)?)
            .item(&check("sleep", "작업 중에는 PC 절전 막기", prevent_sleep, true)?)
            .item(&check("autostart", "Windows 시작 시 자동 실행", auto_start, system::can_auto_start())?)
            .separator()
            .text("quit", "종료")
            .build()
    };
    let icon = if tunnel == TunnelState::Running { TRAY_ONLINE } else { TRAY_NORMAL };
    if let Ok(menu) = menu() && tray.set_menu(Some(menu)).is_ok() {
        *shown = now;
    }
    let _ = tray.set_icon(Some(icon));
    let _ = tray.set_tooltip(Some(format!("PadCoding · 세션 {sessions}개 · 인터넷 접속 {net}")));
}

const TRAY_NORMAL: Image = tauri::include_image!("../assets/tray.png");
const TRAY_ONLINE: Image = tauri::include_image!("../assets/tray-online.png");

fn on_menu(app: &AppHandle, id: &str) {
    if id == "open" {
        return show_window(app);
    }
    // The rest may wait for a disk or an answer: not on the thread that draws.
    let (app, id) = (app.clone(), id.to_owned());
    std::thread::spawn(move || {
        let a = app.state::<App>();
        let done = match id.as_str() {
            "internet" => { let on = !a.settings.lock().internet(); switch_internet(&app, on) }
            "sleep" => { let on = !a.settings.lock().prevent_sleep(); switch_prevent_sleep(&app, on) }
            "autostart" => switch_auto_start(&app, !system::auto_start()),
            "quit" => { quit(&app); Ok(()) }
            _ => Ok(()),
        };
        if let Err(e) = done {
            toast(&app, "PadCoding", &e);
        }
        // Windows already flipped the menu's checkbox; build it again so it shows the real state.
        a.shown.lock().clear();
        update_tray(&app);
    });
}

fn quit(app: &AppHandle) {
    let a = app.state::<App>();
    if a.quitting.swap(true, Ordering::SeqCst) {
        return; // the question is already on the screen
    }
    let running = a.pad.live_sessions();
    let text = format!("실행 중인 세션 {running}개가 함께 종료됩니다.\n\n창만 닫으면 서버는 트레이에서 계속 실행됩니다.");
    if running == 0 || system::confirm_box("PadCoding 종료", &text) {
        app.exit(0);
    } else {
        a.quitting.store(false, Ordering::SeqCst);
    }
}

// ---------- window ----------
fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    // Made anew each time: a closed window (and its browser processes) takes no memory. Not on this thread, where
    // WebView2 could wait for itself.
    let app = app.clone();
    std::thread::spawn(move || {
        let w = WebviewWindowBuilder::new(&app, "main", WebviewUrl::App("index.html".into()))
            .title("PadCoding")
            .inner_size(980.0, 760.0)
            .min_inner_size(720.0, 560.0)
            .background_color(tauri::window::Color(0x16, 0x16, 0x1a, 0xff))
            .initialization_script(include_str!("bridge.js"))
            // The window only ever shows our own page. Links (README, Cloudflare dashboard) open in the browser.
            .on_navigation(|url| url.scheme() == "tauri" || url.host_str() == Some("tauri.localhost"))
            .on_new_window(|url, _| {
                if url.scheme() == "https" && url.host_str().is_some_and(|h| LINK_HOSTS.contains(&h)) {
                    let _ = open::that_detached(url.as_str());
                }
                NewWindowResponse::Deny
            })
            .build();
        match w {
            Ok(w) => { let _ = w.set_focus(); }
            Err(tauri::Error::WebviewLabelAlreadyExists(_)) => {} // clicked twice
            Err(e) => system::error_box("PadCoding", &format!("창을 열 수 없습니다. WebView2 런타임이 설치되어 있는지 확인하세요.\n\n{e}")),
        }
    });
}

/// Tells the window to read the state again, at most every 150 ms.
fn push_state(app: &AppHandle) {
    if app.state::<App>().push_pending.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        app.state::<App>().push_pending.store(false, Ordering::SeqCst);
        let _ = app.emit("changed", ());
    });
}

// ---------- actions ----------
fn switch_internet(app: &AppHandle, on: bool) -> Result<(), String> {
    let a = app.state::<App>();
    let saved = a.settings.lock().set("internet", on); // the choice is kept; the tunnel itself starts once the token can be read again
    a.logs.lock().clear();
    let token_lost = a.settings.lock().token_lost;
    if on && token_lost {
        toast_token_lost(app);
    } else if on && saved.is_ok() {
        a.pad.tunnel().start();
    } else if !on {
        a.pad.tunnel().stop(); // off means off, whether or not it could be saved
    }
    update_tray(app);
    push_state(app);
    saved
}

fn switch_prevent_sleep(app: &AppHandle, on: bool) -> Result<(), String> {
    app.state::<App>().settings.lock().set("preventSleep", on)?;
    update_awake(app);
    push_state(app);
    Ok(())
}

fn switch_auto_start(app: &AppHandle, on: bool) -> Result<(), String> {
    if system::can_auto_start() {
        system::set_auto_start(on)?;
        update_tray(app);
        push_state(app);
    }
    Ok(())
}

/// Asks in a message box, without holding up the window.
async fn confirm(text: String) -> bool {
    tauri::async_runtime::spawn_blocking(move || system::confirm_box("PadCoding", &text)).await.unwrap_or(false)
}

// ---------- window <-> app: the functions of bridge.js ----------
#[tauri::command(async)]
fn state(a: tauri::State<App>) -> Result<Value, String> {
    let pad = &a.pad;
    let lan: Vec<_> = pad.lan_urls().into_iter().map(|l| {
        let login = pad.login_url(&l.url);
        json!({ "name": l.name, "url": l.url, "tailscale": l.tailscale, "qr": qr_svg_data_uri(&login), "login": login })
    }).collect();
    let t = pad.totp()?;
    let url = pad.tunnel().url();
    let login = if url.is_empty() { String::new() } else { pad.login_url(&url) };
    let mut devices = pad.devices();
    devices.sort_by_key(|d| std::cmp::Reverse(d.last_seen));
    let awake = a.awake.lock().0;
    let s = a.settings.lock();
    Ok(json!({
        "token": pad.token(),
        "lan": lan,
        "internet": {
            "enabled": s.internet(), "state": pad.tunnel().state().as_str(), "url": url,
            "qr": if login.is_empty() { String::new() } else { qr_svg_data_uri(&login) }, "login": login,
            "named": s.has_named_token(), "tokenLost": s.token_lost, "logs": *a.logs.lock(), "publicUrl": s.public_url(),
        },
        "totp": { "used": t.used, "secret": t.secret, "qr": qr_svg_data_uri(&t.uri) },
        "devices": devices,
        "sessions": pad.live_sessions(),
        "settings": { "preventSleep": s.prevent_sleep(), "autoStart": system::auto_start(), "canAutoStart": system::can_auto_start(), "sleepBlocked": awake },
    }))
}

#[tauri::command(async)]
fn set_internet(app: AppHandle, on: bool) -> Result<(), String> {
    switch_internet(&app, on)
}

#[tauri::command(async)]
fn set_prevent_sleep(app: AppHandle, on: bool) -> Result<(), String> {
    switch_prevent_sleep(&app, on)
}

#[tauri::command(async)]
fn set_auto_start(app: AppHandle, on: bool) -> Result<(), String> {
    switch_auto_start(&app, on)
}

/// Tokens do not stay in the clipboard for long, and never get into its history.
#[tauri::command(async)]
fn copy(app: AppHandle, text: String) -> Result<(), String> {
    set_clipboard(&text).map_err(|e| format!("복사하지 못했습니다: {e}"))?;
    let mine = app.state::<App>().copies.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(30));
        if app.state::<App>().copies.load(Ordering::SeqCst) == mine && let Ok(mut c) = arboard::Clipboard::new() && c.get_text().is_ok_and(|t| t == text) {
            let _ = c.clear();
        }
    });
    Ok(())
}

fn set_clipboard(text: &str) -> Result<(), arboard::Error> {
    let mut c = arboard::Clipboard::new()?;
    let set = c.set();
    #[cfg(windows)]
    let set = { use arboard::SetExtWindows; set.exclude_from_history().exclude_from_cloud() };
    set.text(text)
}

#[tauri::command(async)]
fn revoke_device(a: tauri::State<App>, id: String) -> Result<bool, String> {
    a.pad.revoke_device(&id)
}

#[tauri::command]
async fn rotate_token(app: AppHandle) -> Result<bool, String> {
    let ok = confirm("토큰을 재발급할까요?\n\n모든 기기가 로그아웃되고, 태블릿 앱에서 새 QR을 찍어 다시 추가해야 합니다.".into()).await;
    if ok {
        app.state::<App>().pad.rotate_token()?;
    }
    Ok(ok)
}

#[tauri::command]
async fn reset_totp(app: AppHandle) -> Result<bool, String> {
    let ok = confirm("2단계 인증을 다시 설정할까요?\n\n인증 앱에 새 항목을 등록해야 하고, 인터넷으로 로그인한 기기는 모두 로그아웃됩니다.".into()).await;
    if ok {
        app.state::<App>().pad.reset_totp()?;
    }
    Ok(ok)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
struct TunnelForm {
    named_token: Option<String>,
    public_url: Option<String>,
    reset: bool,
}

/// A blank token field means "keep the saved token". Going back to the temporary address is its own action.
#[tauri::command(async)]
fn save_tunnel(app: AppHandle, cfg: TunnelForm) -> Result<(), String> {
    let a = app.state::<App>();
    let token = cfg.named_token.as_deref().map(str::trim).filter(|t| !t.is_empty());
    let (token, url) = if cfg.reset { (Some(""), String::new()) } else { (token, settings::check_public_url(cfg.public_url.as_deref().unwrap_or_default())?) };
    let (named_token, start) = {
        let mut s = a.settings.lock();
        s.set_tunnel(token, &url)?;
        let t = s.named_token();
        (t, s.internet() && !s.token_lost)
    };
    a.logs.lock().clear();
    a.pad.tunnel().configure(&named_token, &url);
    // The switch was on but the tunnel could not start (token unreadable): the new settings may fix that.
    if start && !a.pad.tunnel().active() {
        a.pad.tunnel().start();
    }
    update_tray(&app);
    push_state(&app);
    Ok(())
}

#[tauri::command(async)]
fn install_cloudflared() -> Result<(), String> {
    system::install_cloudflared().map_err(|e| format!("설치 창을 열지 못했습니다: {e}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn secrets_in_logs() {
        let token = "eyJ".repeat(20);
        assert_eq!(super::hide_secrets(&format!("ERR bad token={token}, retry in-10-s")), "ERR bad token=…, retry in-10-s");
        assert_eq!(super::hide_secrets("가나 abc"), "가나 abc");
    }
}
