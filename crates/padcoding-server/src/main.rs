//! PadCoding server, command-line version.
//!   padcoding-server [--port 7681] [--host 0.0.0.0] [--tunnel]
//! The Windows tray app (desktop/) runs the same core without a console.

use padcoding_core::{Event, Guess, Options, PadServer, TunnelOptions, TunnelState, home_dir, qr_terminal};
use std::io::Write;
use std::process::ExitCode;

// Like println!, but a closed console never ends the server (println! panics then).
macro_rules! say {
    ($($t:tt)*) => {{ let _ = writeln!(std::io::stdout(), $($t)*); }};
}
macro_rules! warn {
    ($($t:tt)*) => {{ let _ = writeln!(std::io::stderr(), $($t)*); }};
}

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

fn options() -> Result<(Options, bool), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |name: &str| args.iter().position(|a| a == name).map(|i| args.get(i + 1).cloned().unwrap_or_default());
    let or_env = |a: Option<String>, name| a.unwrap_or_else(|| env(name));
    let port = or_env(arg("--port"), "PADCODING_PORT");
    let host = or_env(arg("--host"), "PADCODING_HOST");
    let dir = env("PADCODING_CONFIG_DIR");
    let named_token = env("PADCODING_TUNNEL_TOKEN");
    let tunnel = args.iter().any(|a| a == "--tunnel") || env("PADCODING_TUNNEL") == "1" || !named_token.is_empty();
    let o = Options {
        port: if port.is_empty() { 7681 } else { port.parse().ok().filter(|p| *p > 0).ok_or(format!("포트 번호가 올바르지 않습니다: {port}"))? },
        host: if host.is_empty() { "0.0.0.0".into() } else { host },
        config_dir: if dir.is_empty() { home_dir().join(".padcoding") } else { dir.into() },
        token: env("PADCODING_TOKEN"),
        shell: env("PADCODING_SHELL"),
        allow_header_token: env("PADCODING_ALLOW_HEADER_TOKEN") == "1",
        tunnel: TunnelOptions { named_token, public_url: env("PADCODING_PUBLIC_URL"), cloudflared: env("PADCODING_CLOUDFLARED") },
    };
    Ok((o, tunnel))
}

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        say!("padcoding-server {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    enable_colours();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            warn!("\n시작할 수 없습니다: {e}\n");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    let (options, want_tunnel) = options()?;
    let (pad, mut events) = PadServer::new(options, tokio::runtime::Handle::current())?;
    pad.start().await.map_err(|e| match e.kind() {
        std::io::ErrorKind::AddrInUse => format!("{} 포트를 이미 다른 프로그램이 쓰고 있습니다", pad.port()),
        _ => e.to_string(),
    })?;

    say!("\nPadCoding 서버가 실행 중입니다.\n");
    say!("토큰: {}\n", pad.token());
    say!("태블릿 앱에 아래 주소를 붙여 넣거나 QR을 찍으세요:");
    let lans = pad.lan_urls();
    for l in &lans {
        say!("  {}  ({})", pad.login_url(&l.url), if l.tailscale { "Tailscale" } else { &l.name });
    }
    if let Some(l) = lans.iter().find(|l| !l.tailscale).or(lans.first()) {
        say!("{}", qr_terminal(&pad.login_url(&l.url)));
    }
    say!("종료하려면 Ctrl+C를 누르세요.\n");
    if want_tunnel {
        pad.tunnel().start();
    }

    let stop = stop_signal();
    tokio::pin!(stop);
    loop {
        tokio::select! {
            () = &mut stop => break,
            Some(e) = events.recv() => show(&pad, e),
        }
    }
    pad.stop();
    Ok(())
}

fn show(pad: &PadServer, e: Event) {
    match e {
        Event::Log(line) | Event::Damaged(line) => warn!("{line}"),
        Event::TunnelLog(line) => warn!("[터널] {line}"),
        Event::Blocked { ip, what } => {
            let what = if what == Guess::Token { "토큰" } else { "인증 코드" };
            warn!("[보안] {ip} 에서 잘못된 {what}가 반복되어 15분간 차단합니다.");
        }
        Event::Login { name, ip, mfa } => say!("[접속] 새 기기 로그인: {name} ({ip}{})", if mfa { ", 인터넷 + 2단계 인증" } else { "" }),
        Event::HeaderToken { ip } => say!("[접속] 토큰 헤더로 접속: {ip} (기기 목록에 남지 않습니다. 모르는 접속이면 토큰을 재발급하세요)"),
        Event::Notify { name, message } => say!("[알림] {name}: {message}"),
        Event::Tunnel { state: TunnelState::Starting, .. } => say!("Cloudflare 터널을 여는 중..."),
        Event::Tunnel { state: TunnelState::Missing, .. } => {
            warn!("\n[터널] cloudflared를 찾을 수 없습니다. 설치 후 다시 실행하세요:");
            warn!("  winget install --id Cloudflare.cloudflared\n");
        }
        Event::Tunnel { state: TunnelState::Running, url } => announce(pad, &url),
        Event::Tunnel { .. } | Event::Change | Event::Sessions => {}
    }
}

fn announce(pad: &PadServer, url: &str) {
    say!("\n==================== 외부 접속 ====================");
    if url.is_empty() {
        say!("Cloudflare 터널이 연결되었습니다. Cloudflare에서 지정한 주소로 접속하세요.");
    } else {
        say!("인터넷 어디서든 아래 주소로 접속할 수 있습니다 (앱에서 QR을 찍어도 됩니다):");
        say!("  {}", pad.login_url(url));
        say!("{}", qr_terminal(&pad.login_url(url)));
        if !pad.tunnel().is_named() {
            say!("(임시 주소라서 서버를 다시 켜면 바뀝니다.)");
        }
    }
    match pad.totp() {
        Ok(t) if t.used => say!("2단계 인증: 사용 중"),
        Ok(t) => {
            say!("\n인터넷 접속에는 2단계 인증이 필요합니다. 인증 앱(Google Authenticator 등)으로");
            say!("아래 QR을 찍어 등록하세요. 등록 후 처음 로그인하면 이 안내는 더 나오지 않습니다.");
            say!("{}", qr_terminal(&t.uri));
            say!("  (직접 입력: {})", t.secret);
        }
        Err(e) => warn!("[오류] {e}"),
    }
    say!("===================================================\n");
}

/// Ctrl+C, or being told to end (closing the console window on Windows).
#[cfg(unix)]
async fn stop_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let (mut term, mut hup) = (signal(SignalKind::terminate()).expect("signals work"), signal(SignalKind::hangup()).expect("signals work"));
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
        _ = hup.recv() => {}
    }
}

#[cfg(windows)]
async fn stop_signal() {
    use tokio::signal::windows;
    let (mut close, mut logoff, mut shutdown) = (windows::ctrl_close().expect("signals work"), windows::ctrl_logoff().expect("signals work"), windows::ctrl_shutdown().expect("signals work"));
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = close.recv() => {}
        _ = logoff.recv() => {}
        _ = shutdown.recv() => {}
    }
}

/// Older Windows consoles only show colours (the QR code's black on white) when asked to.
fn enable_colours() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::{ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_OUTPUT_HANDLE, SetConsoleMode};
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0;
        if GetConsoleMode(out, &mut mode) != 0 {
            SetConsoleMode(out, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        }
    }
}
