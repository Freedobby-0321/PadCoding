//! PadCoding server core: terminal sessions, the web UI, login, and the WebSocket / Server-Sent-Events streams.
//! Used by the command-line server (padcoding-server) and the Windows tray app (desktop/src-tauri).

mod auth;
mod folders;
mod http;
mod origin;
mod osc;
mod platform;
mod qr;
mod session;
mod store;
mod totp;
mod tunnel;
mod util;

pub use auth::{Device, Guess};
pub use platform::quiet_command;
pub use qr::{svg_data_uri as qr_svg_data_uri, terminal as qr_terminal};
pub use session::SessionInfo;
pub use tunnel::{Tunnel, TunnelOptions, TunnelState};
pub use util::{append_private, home_dir, iso_time, now_ms, write_private};

use auth::{Auth, AuthEvent};
use axum::body::Bytes;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::json;
use session::{Session, Spec};
use std::collections::{HashMap, HashSet};
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio_util::sync::CancellationToken;
use tunnel::TunnelEvent;

const MAX_SESSIONS: usize = 20;
const MAX_ENDED: usize = 20;
const EXITED_KEEP: i64 = 60 * 60 * 1000; // an ended session stays listed this long
const EXITED_LIMIT: i64 = 24 * 60 * 60 * 1000; // ...and is dropped after this even if a screen still shows it

#[derive(Clone, Debug)]
pub struct Options {
    pub port: u16,
    pub host: String,
    pub config_dir: PathBuf,
    /// Fixed access token; made and saved when empty.
    pub token: String,
    /// The shell for sessions; the system's default when empty.
    pub shell: String,
    pub allow_header_token: bool,
    pub tunnel: TunnelOptions,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            port: 7681, host: "0.0.0.0".into(), config_dir: home_dir().join(".padcoding"), token: String::new(), shell: String::new(),
            allow_header_token: false, tunnel: TunnelOptions::default(),
        }
    }
}

/// What the program around the server may want to show.
#[derive(Clone, Debug)]
pub enum Event {
    Log(String),
    TunnelLog(String),
    /// A state file was damaged and set aside; the text says which.
    Damaged(String),
    Blocked { ip: String, what: Guess },
    Login { name: String, ip: String, mfa: bool },
    /// A script used the token header from an address not seen before.
    HeaderToken { ip: String },
    /// Devices, token or second factor changed.
    Change,
    Tunnel { state: TunnelState, url: String },
    Notify { name: String, message: String },
    Sessions,
}

/// An address the tablet can use on the home network.
#[derive(Clone, Debug, Serialize)]
pub struct LanUrl {
    pub name: String,
    pub url: String,
    pub tailscale: bool,
}

pub struct TotpInfo {
    pub secret: String,
    /// Set up in an authenticator app (a code was accepted at least once).
    pub used: bool,
    pub uri: String,
}

/// An open WebSocket or event stream. Signing a device out must also end what it already has open.
struct Conn {
    /// None for a script that uses the token header.
    device: Option<String>,
    mfa: bool,
    cancel: CancellationToken,
    /// Set for event streams.
    events: Option<mpsc::Sender<Bytes>>,
}

pub(crate) struct Inner {
    port: u16,
    host: String,
    config_dir: PathBuf,
    shell: String,
    allow_header_token: bool,
    auth: Mutex<Auth>,
    tunnel: Arc<Tunnel>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    creating: Mutex<()>,
    conns: Mutex<HashMap<u64, Conn>>,
    next_conn: AtomicU64,
    /// Goes up when every connection is closed (new token), so one being set up at that moment is noticed.
    epoch: AtomicU64,
    /// Device id -> when its cookie was last renewed.
    renewed: Mutex<HashMap<String, i64>>,
    header_seen: Mutex<HashSet<String>>,
    last_cross_log: Mutex<i64>,
    events: UnboundedSender<Event>,
    runtime: Handle,
    stopped: CancellationToken,
}

impl Inner {
    fn emit(&self, e: Event) {
        let _ = self.events.send(e);
    }

    /// Changes the login state and acts on what happened, whether or not the call succeeded.
    fn with_auth<T>(&self, f: impl FnOnce(&mut Auth) -> T) -> T {
        let mut auth = self.auth.lock();
        let result = f(&mut auth);
        let events = std::mem::take(&mut auth.events);
        drop(auth);
        for e in events {
            self.on_auth(e);
        }
        result
    }

    fn on_auth(&self, e: AuthEvent) {
        match e {
            AuthEvent::Login { name, ip, mfa } => {
                self.audit("login", &format!("{name} {ip}{}", if mfa { " internet+2fa" } else { "" }));
                self.emit(Event::Login { name, ip, mfa });
            }
            AuthEvent::Blocked { ip, what } => {
                let kind = match what { Guess::Token => "token", Guess::Otp => "otp", Guess::Replay => "replay" };
                self.audit("blocked", &format!("{ip} {kind}"));
                self.emit(Event::Blocked { ip, what });
            }
            AuthEvent::Damaged(file) => {
                self.audit("damaged-file", &format!("{file} (copy kept as {file}.bad)"));
                self.emit(Event::Damaged(format!("{file} 파일이 손상되어 새로 시작합니다. 원본은 {file}.bad로 남겨 두었습니다.")));
            }
            AuthEvent::Change => self.emit(Event::Change),
            AuthEvent::Revoked(id) => {
                self.renewed.lock().remove(&id);
                self.audit("revoked", &id);
                self.drop_connections(|c| c.device.as_ref() == Some(&id));
            }
            AuthEvent::RevokedAll => {
                self.epoch.fetch_add(1, Ordering::SeqCst);
                self.renewed.lock().clear();
                self.audit("token-rotated", "");
                self.drop_connections(|_| true);
            }
            AuthEvent::RevokedMfa => {
                self.audit("2fa-reset", "");
                self.drop_connections(|c| c.mfa);
            }
        }
    }

    /// Who did what, one line each (never tokens or codes). Rotated at 512 KB.
    fn audit(&self, kind: &str, text: &str) {
        let file = self.config_dir.join("audit.log");
        if std::fs::metadata(&file).is_ok_and(|m| m.len() > 512 * 1024) {
            let _ = std::fs::rename(&file, self.config_dir.join("audit.log.1"));
        }
        let text: String = text.replace(['\r', '\n'], " ").chars().take(300).collect();
        let _ = append_private(&file, &format!("{} {kind} {text}\n", iso_time(now_ms())));
    }

    // ---------- open connections ----------
    /// Adds a connection. None if its login ended while it was being set up.
    fn connect(self: &Arc<Self>, device: Option<&Device>, epoch: u64, events: Option<mpsc::Sender<Bytes>>) -> Option<ConnGuard> {
        let id = self.next_conn.fetch_add(1, Ordering::Relaxed);
        let cancel = CancellationToken::new();
        self.conns.lock().insert(id, Conn { device: device.map(|d| d.id.clone()), mfa: device.is_some_and(|d| d.mfa), cancel: cancel.clone(), events });
        let guard = ConnGuard { server: self.clone(), id, cancel };
        // Looked at after it was added: a sign-out from now on finds it, one from before shows here.
        let valid = match device {
            Some(d) => self.auth.lock().has_device(&d.id),
            None => self.epoch.load(Ordering::SeqCst) == epoch,
        };
        (valid && !self.stopped.is_cancelled()).then_some(guard)
    }

    fn drop_connections(&self, which: impl Fn(&Conn) -> bool) {
        for c in self.conns.lock().values().filter(|c| which(c)) {
            c.cancel.cancel();
        }
    }

    /// To every open page. One that does not read is dropped; the browser opens a new stream.
    fn broadcast(&self, text: String) {
        let text = Bytes::from(text);
        for c in self.conns.lock().values() {
            if let Some(tx) = &c.events && tx.try_send(text.clone()).is_err() {
                c.cancel.cancel();
            }
        }
    }

    pub(crate) fn sessions_changed(&self) {
        self.broadcast("event: sessions\ndata: {}\n\n".into());
        self.emit(Event::Sessions);
    }

    pub(crate) fn notify(&self, s: &Session, message: &str) {
        if s.may_notify(now_ms()) {
            self.broadcast(format!("event: notify\ndata: {}\n\n", json!({ "session": s.id, "name": s.name, "message": message })));
            self.emit(Event::Notify { name: s.name.clone(), message: message.into() });
        }
    }

    // ---------- sessions ----------
    fn all_sessions(&self) -> Vec<Arc<Session>> {
        self.sessions.lock().values().cloned().collect()
    }

    /// Blocks for a moment: call it off the async threads.
    fn create_session(self: &Arc<Self>, spec: Spec) -> Result<Arc<Session>, String> {
        let _one_at_a_time = self.creating.lock();
        let (mut ended, live): (Vec<_>, Vec<_>) = self.all_sessions().into_iter().partition(|s| s.exited_at().is_some());
        if live.len() >= MAX_SESSIONS {
            return Err(format!("세션은 동시에 {MAX_SESSIONS}개까지 만들 수 있습니다"));
        }
        if self.stopped.is_cancelled() {
            return Err("서버가 종료되는 중입니다".into());
        }
        let session = Session::start(spec, &self.shell, Arc::downgrade(self))?;
        // Ended sessions are only kept for looking back: the oldest ones go first once there are too many.
        ended.sort_by_key(|s| s.exited_at());
        for old in &ended[..(ended.len() + 1).saturating_sub(MAX_ENDED)] {
            self.remove_session(&old.id);
        }
        self.sessions.lock().insert(session.id.clone(), session.clone());
        if self.stopped.is_cancelled() {
            session.kill(); // stop() may have looked before it was there
        }
        self.sessions_changed();
        Ok(session)
    }

    fn remove_session(&self, id: &str) -> bool {
        let removed = self.sessions.lock().remove(id);
        if let Some(s) = &removed {
            s.kill();
        }
        removed.is_some()
    }

    fn session_list(&self) -> Vec<SessionInfo> {
        let mut list: Vec<_> = self.all_sessions().iter().map(|s| s.info()).collect();
        list.sort_by_key(|s| std::cmp::Reverse(s.last_activity));
        list
    }

    // ---------- background work ----------
    fn every(self: &Arc<Self>, period: Duration, work: impl Fn(&Arc<Inner>) + Send + 'static) {
        let server = self.clone();
        self.runtime.spawn(async move {
            let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay); // no burst after the PC slept
            while server.stopped.run_until_cancelled(tick.tick()).await.is_some() {
                work(&server);
            }
        });
    }

    fn start_timers(self: &Arc<Self>) {
        self.every(Duration::from_secs(1), |server| {
            // Spinner stopped after real work -> finished or waiting for input.
            for s in server.all_sessions() {
                if s.finished_work(now_ms()) {
                    server.notify(&s, "작업이 끝났거나 입력을 기다리고 있어요");
                }
            }
        });
        self.every(Duration::from_secs(60), |server| {
            server.with_auth(Auth::prune);
            // Ended sessions are listed for a while, then dropped.
            let now = now_ms();
            let gone = |s: &Session| s.exited_at().is_some_and(|at| now - at > EXITED_LIMIT || (now - at > EXITED_KEEP && s.info().clients == 0));
            let removed = server.all_sessions().iter().filter(|s| gone(s) && server.remove_session(&s.id)).count();
            if removed > 0 {
                server.sessions_changed();
            }
        });
        // Keep event streams alive through proxies (Cloudflare drops idle connections after ~100s).
        self.every(Duration::from_secs(25), |server| {
            server.broadcast(": ping\n\n".into());
            let ids: Vec<_> = server.conns.lock().values().filter_map(|c| c.device.clone()).collect();
            server.with_auth(|a| ids.iter().for_each(|id| a.keep_alive(id)));
        });
    }

    fn on_tunnel(&self, e: TunnelEvent) {
        match e {
            TunnelEvent::Log(line) => self.emit(Event::TunnelLog(line)),
            TunnelEvent::State(state, url) => {
                let file = self.config_dir.join("public-url");
                if state == TunnelState::Running && !url.is_empty() {
                    let _ = std::fs::write(file, format!("{url}\n"));
                } else {
                    let _ = std::fs::remove_file(file); // it would point at a dead address
                }
                self.emit(Event::Tunnel { state, url });
            }
        }
    }
}

/// Takes its connection off the list when it ends, however that happens.
struct ConnGuard {
    server: Arc<Inner>,
    id: u64,
    cancel: CancellationToken,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.server.conns.lock().remove(&self.id);
    }
}

#[derive(Clone)]
pub struct PadServer(Arc<Inner>);

impl PadServer {
    /// Loads the state files; nothing listens until `start`. The server's work runs on `runtime`.
    pub fn new(o: Options, runtime: Handle) -> Result<(PadServer, UnboundedReceiver<Event>), String> {
        let auth = Auth::new(&o.config_dir, &o.token)?;
        let (events, receiver) = mpsc::unbounded_channel();
        let any = matches!(o.host.as_str(), "0.0.0.0" | "::" | "127.0.0.1" | "::1" | "localhost" | "");
        let target = if any { "127.0.0.1".into() } else if o.host.contains(':') { format!("[{}]", o.host) } else { o.host.clone() };
        let pid_file = o.config_dir.join(format!("tunnel-{}.pid", o.port));
        let inner = Arc::new_cyclic(|me: &Weak<Inner>| {
            let me = me.clone();
            let sink = Box::new(move |e| if let Some(server) = me.upgrade() { server.on_tunnel(e) });
            Inner {
                port: o.port, host: o.host, shell: o.shell, allow_header_token: o.allow_header_token,
                tunnel: Tunnel::new(o.port, target, pid_file, o.tunnel, runtime.clone(), sink),
                config_dir: o.config_dir, auth: Mutex::new(auth), sessions: Default::default(), creating: Default::default(),
                conns: Default::default(), next_conn: AtomicU64::new(1), epoch: AtomicU64::new(0), renewed: Default::default(),
                header_seen: Default::default(), last_cross_log: Default::default(), events, runtime, stopped: CancellationToken::new(),
            }
        });
        inner.with_auth(|_| ()); // reports damaged files
        Ok((PadServer(inner), receiver))
    }

    /// Opens the port and starts answering.
    pub async fn start(&self) -> io::Result<()> {
        let s = &self.0;
        let host = if s.host.is_empty() { "0.0.0.0" } else { &s.host };
        let listener = TcpListener::bind((host, s.port)).await?;
        let t = s.tunnel.clone();
        let _ = tokio::task::spawn_blocking(move || t.clean_leftover()).await; // we hold the port now
        s.start_timers();
        s.runtime.spawn(http::serve(s.clone(), listener));
        Ok(())
    }

    /// Ends the shells, the tunnel and every connection. Everything that must happen before the process exits is
    /// done when this returns.
    pub fn stop(&self) {
        let s = &self.0;
        s.stopped.cancel();
        s.tunnel.stop();
        s.drop_connections(|_| true);
        for session in s.all_sessions() {
            session.kill();
        }
    }

    pub fn port(&self) -> u16 {
        self.0.port
    }

    pub fn tunnel(&self) -> &Arc<Tunnel> {
        &self.0.tunnel
    }

    // ---------- login ----------
    pub fn token(&self) -> String {
        self.0.auth.lock().token().to_owned()
    }

    /// The pairing link for one of this server's addresses.
    pub fn login_url(&self, base: &str) -> String {
        format!("{base}/?token={}", util::encode_component(&self.token()))
    }

    pub fn totp(&self) -> Result<TotpInfo, String> {
        let t = self.0.with_auth(|a| a.ensure_totp().map(|t| t.clone())).map_err(|e| format!("2단계 인증 정보를 저장하지 못했습니다: {e}"))?;
        let uri = totp::otpauth_uri(&t.secret, &hostname());
        Ok(TotpInfo { secret: t.secret, used: t.used, uri })
    }

    pub fn devices(&self) -> Vec<Device> {
        self.0.auth.lock().list_devices()
    }

    /// Ok(false) when there is no such device.
    pub fn revoke_device(&self, id: &str) -> Result<bool, String> {
        self.0.with_auth(|a| a.revoke_device(id)).map_err(|e| format!("기기 목록을 저장하지 못했습니다: {e}"))
    }

    pub fn rotate_token(&self) -> Result<(), String> {
        self.0.with_auth(Auth::rotate_token)
    }

    pub fn reset_totp(&self) -> Result<(), String> {
        self.0.with_auth(Auth::reset_totp).map_err(|e| format!("2단계 인증 정보를 저장하지 못했습니다: {e}"))
    }

    // ---------- state ----------
    pub fn lan_urls(&self) -> Vec<LanUrl> {
        let s = &self.0;
        let any = matches!(s.host.as_str(), "0.0.0.0" | "::" | "");
        let mut out: Vec<_> = if_addrs::get_if_addrs().unwrap_or_default().into_iter()
            .filter_map(|i| match i.ip() {
                IpAddr::V4(ip) if !ip.is_loopback() && (any || ip.to_string() == s.host) => {
                    Some(LanUrl { name: i.name, url: format!("http://{ip}:{}", s.port), tailscale: ip.octets()[0] == 100 })
                }
                _ => None,
            })
            .collect();
        if !any && out.is_empty() {
            let host = if s.host.contains(':') { format!("[{}]", s.host) } else { s.host.clone() };
            out.push(LanUrl { name: String::new(), url: format!("http://{host}:{}", s.port), tailscale: false });
        }
        out
    }

    /// Sessions whose shell still runs.
    pub fn live_sessions(&self) -> usize {
        self.0.all_sessions().iter().filter(|s| s.exited_at().is_none()).count()
    }

    /// Something is going on: a session produced output in the last ten minutes, or someone is watching.
    pub fn is_busy(&self) -> bool {
        let now = now_ms();
        self.0.all_sessions().iter().map(|s| s.info()).any(|s| !s.exited && (s.clients > 0 || now - s.last_activity < 10 * 60 * 1000))
    }

    pub fn config_dir(&self) -> &Path {
        &self.0.config_dir
    }
}

fn hostname() -> String {
    gethostname::gethostname().to_string_lossy().into_owned()
}
