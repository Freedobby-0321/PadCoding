//! Cloudflare Tunnel (cloudflared) for internet access.
//!  - quick tunnel: free, no account, new https://*.trycloudflare.com URL on every start
//!  - named tunnel: token from the Cloudflare dashboard, fixed URL on your own domain

use crate::origin::TunnelView;
use crate::platform::{parent_pid, process_name, quiet_command, stop_process};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::runtime::Handle;
use tokio::time::{sleep, timeout};

const RETRY: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Default)]
pub struct TunnelOptions {
    pub named_token: String,
    pub public_url: String,
    /// Path of cloudflared; looked up when empty.
    pub cloudflared: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunnelState {
    Stopped,
    Starting,
    Running,
    /// It ended or failed and is tried again.
    Error,
    /// There is no cloudflared on this machine.
    Missing,
}

impl TunnelState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Error => "error",
            Self::Missing => "missing",
        }
    }
}

pub(crate) enum TunnelEvent {
    State(TunnelState, String),
    Log(String),
}

struct State {
    named_token: String,
    fixed_url: String,
    wanted: bool,
    state: TunnelState,
    url: String,
    /// Goes up with every start and stop: a task holding an older number belongs to a tunnel that was replaced.
    generation: u64,
    pid: Option<u32>,
}

pub struct Tunnel {
    port: u16,
    /// The address cloudflared forwards to: loopback unless the server listens on one specific address.
    target: String,
    explicit_bin: String,
    pid_file: PathBuf,
    runtime: Handle,
    state: Mutex<State>,
    /// Called with the state locked, so events arrive in order. It must not call back into the tunnel.
    sink: Box<dyn Fn(TunnelEvent) + Send + Sync>,
    cleaned: AtomicBool,
}

impl Tunnel {
    pub(crate) fn new(port: u16, target: String, pid_file: PathBuf, o: TunnelOptions, runtime: Handle, sink: Box<dyn Fn(TunnelEvent) + Send + Sync>) -> Arc<Tunnel> {
        let state = State {
            named_token: o.named_token, fixed_url: trim_url(&o.public_url), wanted: false, state: TunnelState::Stopped,
            url: String::new(), generation: 0, pid: None,
        };
        Arc::new(Tunnel { port, target, explicit_bin: o.cloudflared, pid_file, runtime, state: Mutex::new(state), sink, cleaned: AtomicBool::new(false) })
    }

    pub fn state(&self) -> TunnelState {
        self.state.lock().state
    }

    /// The public address, when it is known.
    pub fn url(&self) -> String {
        self.state.lock().url.clone()
    }

    pub fn is_named(&self) -> bool {
        !self.state.lock().named_token.is_empty()
    }

    /// Switched on (running, starting or retrying). Everything it carries counts as internet traffic.
    pub fn active(&self) -> bool {
        self.state.lock().wanted
    }

    pub(crate) fn view(&self) -> TunnelView {
        let s = self.state.lock();
        TunnelView { active: s.wanted, fixed_url: (!s.named_token.is_empty() && !s.fixed_url.is_empty()).then(|| s.fixed_url.clone()) }
    }

    /// Switch between quick and named tunnel; restarts it if it is running.
    pub fn configure(self: &Arc<Self>, named_token: &str, public_url: &str) {
        let url = trim_url(public_url);
        let restart = {
            let mut s = self.state.lock();
            let changed = s.named_token != named_token || s.fixed_url != url;
            s.named_token = named_token.to_owned();
            s.fixed_url = url;
            changed && s.wanted
        };
        if restart {
            self.stop();
            self.start();
        }
    }

    pub fn start(self: &Arc<Self>) {
        let mut s = self.state.lock();
        s.wanted = true;
        if s.pid.is_none() {
            self.spawn(&mut s);
        }
    }

    pub fn stop(&self) {
        let mut s = self.state.lock();
        s.wanted = false;
        s.generation += 1;
        if let Some(pid) = s.pid.take() {
            stop_process(pid);
            let _ = std::fs::remove_file(&self.pid_file);
        }
        s.url.clear();
        self.set_state(&mut s, TunnelState::Stopped);
    }

    fn set_state(&self, s: &mut State, state: TunnelState) {
        if s.state != state {
            s.state = state;
            (self.sink)(TunnelEvent::State(state, s.url.clone()));
        }
    }

    fn log(&self, line: impl Into<String>) {
        (self.sink)(TunnelEvent::Log(line.into()));
    }

    fn spawn(self: &Arc<Self>, s: &mut State) {
        s.generation += 1;
        s.url.clear();
        self.set_state(s, TunnelState::Starting);
        let mut c = quiet_command(find_cloudflared(&self.explicit_bin)); // looked up every time: it may be installed while PadCoding runs
        c.args(["tunnel", "--no-autoupdate"]);
        if s.named_token.is_empty() {
            c.args(["--url", &format!("http://{}:{}", self.target, self.port)]);
        } else {
            c.arg("run");
        }
        // The tunnel token goes through the environment so it doesn't show in the process list.
        c.env("TUNNEL_TOKEN", &s.named_token).env_remove("PADCODING_TOKEN").env_remove("PADCODING_TUNNEL_TOKEN");
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());

        let _in_runtime = self.runtime.enter();
        let mut child = match tokio::process::Command::from(c).spawn() {
            Ok(child) => child,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                s.wanted = false;
                return self.set_state(s, TunnelState::Missing);
            }
            Err(e) => {
                self.log(format!("cloudflared 실행 실패: {e}. 10초 뒤 다시 시도합니다."));
                return self.retry(s);
            }
        };
        s.pid = child.id();
        if let Some(pid) = s.pid {
            let _ = std::fs::write(&self.pid_file, pid.to_string());
        }
        let generation = s.generation;
        let recent = Arc::new(Mutex::new(VecDeque::new()));
        let out = tokio::spawn(self.clone().read_lines(child.stdout.take(), generation, recent.clone()));
        let err = tokio::spawn(self.clone().read_lines(child.stderr.take(), generation, recent.clone()));
        let tunnel = self.clone();
        tokio::spawn(async move {
            let status = child.wait().await;
            // Its last words explain why it ended; they may still be on their way.
            let _ = timeout(Duration::from_millis(500), async { let _ = tokio::join!(out, err); }).await;
            let mut s = tunnel.state.lock();
            if s.generation != generation {
                return; // switched off or replaced
            }
            s.pid = None;
            s.url.clear();
            let _ = std::fs::remove_file(&tunnel.pid_file); // it ended: nothing left to clean up after it
            let code = status.ok().and_then(|c| c.code()).map_or("없음".into(), |c| c.to_string());
            tunnel.log(format!("터널이 종료되었습니다 (코드 {code}). 10초 뒤 다시 연결합니다."));
            for line in recent.lock().iter() {
                tunnel.log(format!("  {line}"));
            }
            tunnel.retry(&mut s);
        });
    }

    fn retry(self: &Arc<Self>, s: &mut State) {
        self.set_state(s, TunnelState::Error);
        let (tunnel, generation) = (self.clone(), s.generation);
        self.runtime.spawn(async move {
            sleep(RETRY).await;
            let mut s = tunnel.state.lock();
            if s.generation == generation && s.wanted {
                tunnel.spawn(&mut s);
            }
        });
    }

    async fn read_lines(self: Arc<Self>, stream: Option<impl AsyncRead + Unpin>, generation: u64, recent: Arc<Mutex<VecDeque<String>>>) {
        let Some(mut stream) = stream else { return };
        let mut carry: Vec<u8> = Vec::new();
        let mut buf = [0; 4096];
        loop {
            // A last line without a newline is still a line: it counts after a second of silence.
            let wait = Duration::from_secs(if carry.is_empty() { 3600 } else { 1 });
            let n = match timeout(wait, stream.read(&mut buf)).await {
                Err(_) => { self.line(&std::mem::take(&mut carry), generation, &recent); continue }
                Ok(Ok(n)) if n > 0 => n,
                Ok(_) => return self.line(&carry, generation, &recent),
            };
            carry.extend_from_slice(&buf[..n]);
            while let Some(i) = carry.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = carry.drain(..=i).collect();
                self.line(&line, generation, &recent);
            }
            let over = carry.len().saturating_sub(4096);
            carry.drain(..over);
        }
    }

    fn line(&self, raw: &[u8], generation: u64, recent: &Mutex<VecDeque<String>>) {
        let raw = String::from_utf8_lossy(raw);
        let line = strip_time(raw.trim());
        if line.is_empty() {
            return;
        }
        let mut s = self.state.lock();
        if s.generation != generation {
            return;
        }
        if line.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').any(|w| w == "ERR") {
            if !line.contains("Cannot determine default") {
                self.log(line);
            }
            return; // the address only counts when it is announced, never when an error line mentions a cloudflare host
        }
        {
            let mut recent = recent.lock();
            recent.push_back(line.to_owned());
            if recent.len() > 4 {
                recent.pop_front();
            }
        }
        if s.state == TunnelState::Running {
            return; // cloudflared reports several connections: announce once per start
        }
        if s.named_token.is_empty() {
            let Some(url) = quick_url(line) else { return };
            s.url = url;
        } else if line.contains("Registered tunnel connection") {
            s.url = s.fixed_url.clone();
        } else {
            return;
        }
        self.set_state(&mut s, TunnelState::Running);
    }

    /// Once, after the server has its port and before the tunnel can start: a cloudflared left over from a crashed
    /// run is stopped, even if the tunnel stays off. The pid file belongs to one server port, and only the process
    /// that holds that port gets here, so a leftover in it can only be ours.
    pub(crate) fn clean_leftover(&self) {
        if self.cleaned.swap(true, Ordering::Relaxed) {
            return;
        }
        if let Some(pid) = take_pid(&self.pid_file) {
            stop_if_cloudflared(pid);
        }
        // Older versions kept one shared tunnel.pid: only a cloudflared that lost its PadCoding is stopped from it.
        // Looking that up can take a moment on Windows, so it waits until the server is up.
        let legacy = self.pid_file.with_file_name("tunnel.pid");
        if legacy.exists() {
            self.runtime.spawn(async move {
                sleep(Duration::from_secs(3)).await;
                let _ = tokio::task::spawn_blocking(move || {
                    let Some(pid) = read_pid(&legacy) else { return };
                    let owned = process_name(pid).is_some() && !is_orphan(pid);
                    // The lookup took a while: the file may have been rewritten meanwhile.
                    if !owned && read_pid(&legacy) == Some(pid) {
                        let _ = std::fs::remove_file(&legacy);
                        stop_if_cloudflared(pid);
                    }
                }).await;
            });
        }
    }
}

fn trim_url(url: &str) -> String {
    url.trim_end_matches('/').to_owned()
}

fn find_cloudflared(explicit: &str) -> PathBuf {
    if !explicit.is_empty() {
        return explicit.into();
    }
    let mut known: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        known.push(r"C:\Program Files (x86)\cloudflared\cloudflared.exe".into());
        known.push(r"C:\Program Files\cloudflared\cloudflared.exe".into());
        if let Some(d) = std::env::var_os("LOCALAPPDATA") {
            known.push(Path::new(&d).join(r"Microsoft\WinGet\Links\cloudflared.exe"));
        }
    } else {
        known.extend(["/usr/local/bin/cloudflared".into(), "/usr/bin/cloudflared".into()]);
    }
    known.into_iter().find(|p| p.exists()).unwrap_or_else(|| "cloudflared".into())
}

/// Without the leading "2026-01-01T00:00:00Z".
fn strip_time(line: &str) -> &str {
    match line.split_once(char::is_whitespace) {
        Some((time, rest)) if time.len() > 1 && time.ends_with('Z') => rest.trim_start(),
        _ => line,
    }
}

/// The https://<words>.trycloudflare.com address in a line (not api.trycloudflare.com).
fn quick_url(line: &str) -> Option<String> {
    line.match_indices("https://").find_map(|(i, scheme)| {
        let rest = &line[i + scheme.len()..];
        let name = &rest[..rest.find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))?];
        (!name.is_empty() && name != "api" && rest[name.len()..].starts_with(".trycloudflare.com")).then(|| format!("https://{name}.trycloudflare.com"))
    })
}

fn read_pid(file: &Path) -> Option<u32> {
    std::fs::read_to_string(file).ok()?.split_whitespace().next()?.parse().ok().filter(|&p| p > 0)
}

fn take_pid(file: &Path) -> Option<u32> {
    let pid = read_pid(file);
    let _ = std::fs::remove_file(file);
    pid
}

fn stop_if_cloudflared(pid: u32) {
    if matches!(process_name(pid).as_deref(), Some("cloudflared" | "cloudflared.exe")) {
        stop_process(pid);
    }
}

/// A process whose parent is gone (or was replaced by something that is not PadCoding, in any of its versions):
/// a live tunnel of another PadCoding is not ours to stop. Anything unclear counts as "not an orphan".
fn is_orphan(pid: u32) -> bool {
    match parent_pid(pid) {
        None => false,
        Some(0) => !cfg!(windows),
        Some(1) if !cfg!(windows) => true,
        Some(parent) => !process_name(parent).is_some_and(|n| ["node", "electron", "padcoding"].iter().any(|p| n.starts_with(p))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines() {
        assert_eq!(strip_time("2026-01-01T00:00:00Z INF hi"), "INF hi");
        assert_eq!(strip_time("INF hi"), "INF hi");
        let url = Some("https://quick-brown-fox1.trycloudflare.com".to_owned());
        assert_eq!(quick_url("INF |  https://quick-brown-fox1.trycloudflare.com   |"), url);
        assert_eq!(quick_url("see https://developers.cloudflare.com and https://quick-brown-fox1.trycloudflare.com"), url);
        for no in ["https://api.trycloudflare.com/tunnel", "https://x.example.com", "https://", "https://.trycloudflare.com"] {
            assert_eq!(quick_url(no), None, "{no}");
        }
    }
}
