//! One terminal session: a shell (usually running Claude Code) on a pseudo terminal, its replay buffer and the
//! screens that show it.

use crate::Inner;
use crate::osc::{Notice, Scanner};
use crate::util::{Utf8Stream, folder_error, hex, home_dir, now_ms, random, resolve};
use axum::extract::ws::Utf8Bytes;
use parking_lot::Mutex;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak, mpsc};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

const MAX_BUFFER: usize = 512 * 1024; // replay buffer per session (UTF-16 units, as the page counts)
const MAX_QUEUED: usize = 8 * 1024 * 1024; // output waiting for one slow screen

// Claude Code is "working" while its spinner keeps redrawing. When output stops for IDLE_AFTER after at least
// BUSY_MIN of work, it finished or wants input.
const IDLE_AFTER: i64 = 4000;
const BUSY_MIN: i64 = 8000;

const STRIP_ENV: [&str; 14] = [
    "PADCODING_TOKEN", "PADCODING_TUNNEL_TOKEN",
    // If the server itself runs inside Claude Code, new sessions must not think they are its children.
    "CLAUDECODE", "CLAUDE_PID", "CLAUDE_EFFORT", "CLAUDE_CODE_CHILD_SESSION", "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_MESSAGING_SOCKET", "CLAUDE_CODE_MESSAGING_TOKEN", "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_CODE_SESSION_ATTENDED", "CLAUDE_CODE_SSE_PORT", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CODE_EXECPATH",
];

/// What a client asks for (POST /api/sessions), already checked.
#[derive(Debug)]
pub struct Spec {
    pub cwd: PathBuf,
    pub kind: &'static str,
    pub cols: u16,
    pub rows: u16,
}

impl Spec {
    pub fn parse(v: &Value) -> Result<Spec, String> {
        let v = v.as_object().ok_or("올바른 요청이 아닙니다")?;
        let kind = match v.get("kind") {
            None => "claude",
            Some(k) => ["claude", "claude-continue", "shell"].into_iter().find(|x| k == x).ok_or("알 수 없는 실행 종류")?,
        };
        let cwd = match v.get("cwd") {
            None | Some(Value::Null) => home_dir(),
            Some(Value::String(s)) if s.is_empty() => home_dir(),
            Some(Value::String(s)) => resolve(s.as_ref()).map_err(|e| folder_error(&e))?,
            Some(_) => return Err("폴더 이름이 올바르지 않습니다".into()),
        };
        if !std::fs::metadata(&cwd).map_err(|e| folder_error(&e))?.is_dir() {
            return Err("폴더가 아닙니다".into());
        }
        Ok(Spec { cwd, kind, cols: size(v.get("cols"), 100, 10, 500), rows: size(v.get("rows"), 30, 5, 200) })
    }
}

/// A terminal size from JSON. Anything odd becomes a usable size, never an error.
fn size(v: Option<&Value>, default: u16, min: u16, max: u16) -> u16 {
    let Some(v) = v else { return default };
    let n = v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n| n.is_finite()).unwrap_or(0.0);
    n.clamp(min.into(), max.into()) as u16
}

pub enum ToClient {
    Text(Utf8Bytes),
    Ping,
    /// The session is over: close with code 4000, which tells the page not to reconnect.
    Close,
}

pub struct Client {
    pub tx: UnboundedSender<ToClient>,
    /// Bytes sent to `tx` that the network has not taken yet.
    pub queued: Arc<AtomicUsize>,
    /// Drops the connection.
    pub cancel: CancellationToken,
}

impl Client {
    fn send(&self, text: &Utf8Bytes) {
        // A screen that cannot keep up is disconnected instead of losing part of the output: it reconnects and gets
        // the replay buffer, which is always whole.
        if self.queued.fetch_add(text.len(), Ordering::Relaxed) > MAX_QUEUED {
            self.cancel.cancel();
        } else {
            let _ = self.tx.send(ToClient::Text(text.clone()));
        }
    }
}

struct Pty {
    master: Box<dyn MasterPty + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    input: mpsc::Sender<Vec<u8>>,
}

struct State {
    chunks: VecDeque<(String, usize)>,
    size: usize,
    clients: HashMap<u64, Client>,
    last_activity: i64,
    busy_since: Option<i64>,
    exited_at: Option<i64>,
    exit_code: Option<u32>,
    last_notify: i64,
    osc: Scanner,
}

pub struct Session {
    pub id: String,
    pub name: String,
    cwd: String,
    pub kind: &'static str,
    created_at: i64,
    state: Mutex<State>,
    /// None once the shell has ended or was told to.
    pty: Mutex<Option<Pty>>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub id: String,
    pub name: String,
    pub cwd: String,
    pub kind: &'static str,
    pub created_at: i64,
    pub last_activity: i64,
    pub exited: bool,
    pub exit_code: Option<u32>,
    pub clients: usize,
}

fn command(shell: &str, kind: &str) -> CommandBuilder {
    let claude = if kind == "claude-continue" { "claude --continue" } else { "claude" };
    if cfg!(windows) {
        let mut c = CommandBuilder::new(if shell.is_empty() { "powershell.exe" } else { shell });
        c.arg("-NoLogo");
        if kind != "shell" {
            c.args(["-NoExit", "-Command", claude]);
        }
        return c;
    }
    let from_env = std::env::var("SHELL").ok().filter(|s| !s.is_empty());
    let sh = if shell.is_empty() { from_env.unwrap_or_else(|| "bash".into()) } else { shell.to_owned() };
    let mut c = CommandBuilder::new(&sh);
    if kind == "shell" {
        c.arg("-l");
    } else {
        // When Claude Code exits, drop to a shell instead of closing the session.
        c.args(["-lc", &format!("{claude}; exec \"$0\" -l"), &sh]); // the shell is passed as $0, so a path with spaces stays one word
    }
    c
}

impl Session {
    /// Starts the shell. Blocks for a moment (starting a process).
    pub(crate) fn start(spec: Spec, shell: &str, server: Weak<Inner>) -> Result<Arc<Session>, String> {
        let fail = |e: &dyn std::fmt::Display| format!("셸을 시작하지 못했습니다: {e}");
        let mut c = command(shell, spec.kind);
        // Exactly the server's own environment (the crate's default adds to it).
        c.env_clear();
        for (k, v) in std::env::vars_os() {
            c.env(k, v);
        }
        c.env("TERM", "xterm-256color");
        c.env("COLORTERM", "truecolor");
        if !cfg!(windows) && std::env::var_os("LANG").is_none_or(|v| v.is_empty()) {
            c.env("LANG", "C.UTF-8");
        }
        for k in STRIP_ENV {
            c.env_remove(k);
        }
        c.cwd(&spec.cwd);

        let pair = native_pty_system().openpty(pty_size(spec.cols, spec.rows)).map_err(|e| fail(&e))?;
        let reader = pair.master.try_clone_reader().map_err(|e| fail(&e))?;
        let mut writer = pair.master.take_writer().map_err(|e| fail(&e))?;
        let mut child = pair.slave.spawn_command(c).map_err(|e| fail(&e))?;
        drop(pair.slave);

        // Writing can block while the program is not reading, so it has its own thread.
        let (input, queue) = mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            for data in queue {
                if writer.write_all(&data).and_then(|()| writer.flush()).is_err() {
                    break; // the shell has ended
                }
            }
        });

        let now = now_ms();
        let cwd = spec.cwd.to_string_lossy().into_owned();
        let session = Arc::new(Session {
            id: hex(&random::<6>()),
            name: spec.cwd.file_name().map_or_else(|| cwd.clone(), |n| n.to_string_lossy().into_owned()),
            cwd,
            kind: spec.kind,
            created_at: now,
            state: Mutex::new(State {
                chunks: VecDeque::new(), size: 0, clients: HashMap::new(), last_activity: now, busy_since: None,
                exited_at: None, exit_code: None, last_notify: 0, osc: Scanner::default(),
            }),
            pty: Mutex::new(Some(Pty { master: pair.master, killer: child.clone_killer(), input })),
        });

        let (read_all, all_read) = mpsc::channel::<()>();
        let (s, w) = (session.clone(), server.clone());
        std::thread::spawn(move || {
            s.read(reader, &w);
            drop(read_all);
        });
        let s = session.clone();
        std::thread::spawn(move || {
            let code = child.wait().map_or(1, |c| c.exit_code());
            // Show the last output before saying that it ended. Something left running in the background can keep the
            // terminal open, and on Windows it stays open until it is closed from here.
            if cfg!(windows) {
                std::thread::sleep(Duration::from_millis(150));
                s.pty.lock().take();
            }
            let _ = all_read.recv_timeout(Duration::from_millis(500));
            s.pty.lock().take();
            s.ended(code);
            if let Some(server) = server.upgrade() {
                server.sessions_changed();
            }
        });
        Ok(session)
    }

    fn read(&self, mut reader: Box<dyn Read + Send>, server: &Weak<Inner>) {
        let mut text = Utf8Stream::default();
        let mut buf = vec![0; 64 * 1024];
        let mut asked = !cfg!(windows);
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            let mut data = text.push(&buf[..n]);
            // Windows' console asks where the cursor is before it shows anything (portable-pty opens it that way). No
            // screen may be there to answer, and every replay would ask again: answer it here, once.
            if !asked && let Some(at) = data.find("\x1b[6n") {
                asked = true;
                data.replace_range(at..at + 4, "");
                self.input(b"\x1b[1;1R".to_vec());
            }
            if data.is_empty() {
                continue;
            }
            let notice = self.output(data);
            if let (Some(notice), Some(server)) = (notice, server.upgrade()) {
                let message = match notice {
                    Notice::Text(t) if t.is_empty() => "Claude Code 알림".into(),
                    Notice::Text(t) => format!("[터미널] {t}"), // says where it came from: a program can print anything
                    Notice::Bell if self.kind == "shell" => "터미널에서 알림이 왔어요".into(),
                    Notice::Bell => "Claude Code가 확인을 기다리고 있어요".into(),
                };
                server.notify(self, &message);
            }
        }
    }

    fn output(&self, data: String) -> Option<Notice> {
        let message = Utf8Bytes::from(json!({ "t": "o", "d": data }).to_string());
        let now = now_ms();
        let mut s = self.state.lock();
        if s.busy_since.is_none() || now - s.last_activity > IDLE_AFTER {
            s.busy_since = Some(now);
        }
        s.last_activity = now;
        let notice = s.osc.scan(&data);
        let len = data.encode_utf16().count();
        s.chunks.push_back((data, len));
        s.size += len;
        while s.size > MAX_BUFFER && s.chunks.len() > 1 {
            s.size -= s.chunks.pop_front().map_or(0, |c| c.1);
        }
        for c in s.clients.values() {
            c.send(&message);
        }
        notice
    }

    fn ended(&self, code: u32) {
        let mut s = self.state.lock();
        s.exited_at = Some(now_ms());
        s.exit_code = Some(code);
        for c in s.clients.values() {
            c.send(&exit_message(Some(code)));
        }
    }

    /// Adds a screen and sends it what is there so far. Done under one lock, so no output is lost or doubled.
    pub fn attach(&self, id: u64, client: Client) {
        let mut s = self.state.lock();
        let all: String = s.chunks.iter().map(|c| c.0.as_str()).collect();
        client.send(&json!({ "t": "o", "d": all }).to_string().into());
        if s.exited_at.is_some() {
            client.send(&exit_message(s.exit_code));
        }
        s.clients.insert(id, client);
    }

    pub fn detach(&self, id: u64) {
        self.state.lock().clients.remove(&id);
    }

    /// A message from a screen; anything that is not one of ours is ignored.
    pub fn message(&self, raw: &[u8]) {
        let Ok(msg) = serde_json::from_slice::<Value>(raw) else { return };
        match (msg["t"].as_str(), msg["d"].as_str()) {
            (Some("i"), Some(d)) => {
                self.state.lock().busy_since = None; // typing is not "work"
                self.input(d.as_bytes().to_vec());
            }
            (Some("r"), _) => {
                let to = pty_size(size(msg.get("c"), 10, 10, 500), size(msg.get("r"), 5, 5, 200));
                if let Some(p) = &*self.pty.lock() {
                    let _ = p.master.resize(to);
                }
            }
            _ => {}
        }
    }

    fn input(&self, data: Vec<u8>) {
        if let Some(p) = &*self.pty.lock() {
            let _ = p.input.send(data);
        }
    }

    /// Ends the shell (if it still runs) and closes every screen.
    pub fn kill(&self) {
        if let Some(mut p) = self.pty.lock().take() {
            let _ = p.killer.kill();
            // Closing a Windows console waits for the programs in it to go.
            std::thread::spawn(move || drop(p));
        }
        self.close_clients();
    }

    pub fn close_clients(&self) {
        for (_, c) in self.state.lock().clients.drain() {
            let _ = c.tx.send(ToClient::Close);
        }
    }

    /// True once when Claude Code stopped after real work: it finished or is waiting for input.
    pub fn finished_work(&self, now: i64) -> bool {
        let mut s = self.state.lock();
        let Some(since) = s.busy_since else { return false };
        if s.exited_at.is_some() || self.kind == "shell" || now - s.last_activity < IDLE_AFTER {
            return false;
        }
        s.busy_since = None;
        s.last_activity - since >= BUSY_MIN
    }

    /// At most one notification in five seconds.
    pub fn may_notify(&self, now: i64) -> bool {
        let mut s = self.state.lock();
        let ok = now - s.last_notify >= 5000;
        if ok {
            s.last_notify = now;
        }
        ok
    }

    pub fn exited_at(&self) -> Option<i64> {
        self.state.lock().exited_at
    }

    pub fn info(&self) -> SessionInfo {
        let s = self.state.lock();
        SessionInfo {
            id: self.id.clone(), name: self.name.clone(), cwd: self.cwd.clone(), kind: self.kind, created_at: self.created_at,
            last_activity: s.last_activity, exited: s.exited_at.is_some(), exit_code: s.exit_code, clients: s.clients.len(),
        }
    }
}

fn exit_message(code: Option<u32>) -> Utf8Bytes {
    json!({ "t": "x", "code": code }).to_string().into()
}

fn pty_size(cols: u16, rows: u16) -> PtySize {
    PtySize { cols, rows, pixel_width: 0, pixel_height: 0 }
}
