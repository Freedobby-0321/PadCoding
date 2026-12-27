//! The HTTP side: login, the web page, the JSON API, the event stream and the terminal WebSocket.

use crate::auth::{Device, Guess, idle_days};
use crate::origin::{Peer, TunnelView, device_name, header};
use crate::session::{Client, Spec, ToClient};
use crate::util::{home_dir, now_ms};
use crate::{Event, Inner, folders, hostname, platform};
use axum::body::{Body, Bytes};
use axum::extract::FromRequestParts;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, header as h, request::Parts};
use axum::response::IntoResponse;
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::Serialize;
use serde_json::{Value, json};
use std::convert::Infallible;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};

const MAX_INPUT: usize = 256 * 1024; // largest WebSocket message (typing and pasting only)
const HTML: &str = "text/html; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const FONT: &str = "font/woff2";

type Reply = Response<Body>;

macro_rules! web {
    ($f:literal) => { include_bytes!(concat!("../../../server/public/", $f)) };
}
macro_rules! vendor {
    ($f:literal) => { include_bytes!(concat!("../vendor/", $f)) };
}

fn static_file(path: &str) -> Option<(&'static [u8], &'static str)> {
    Some(match path {
        "/" => (web!("index.html"), HTML),
        "/app.js" => (web!("app.js"), JS),
        "/style.css" => (web!("style.css"), CSS),
        "/vendor/xterm.js" => (vendor!("xterm.js"), JS),
        "/vendor/xterm.css" => (vendor!("xterm.css"), CSS),
        "/vendor/addon-fit.js" => (vendor!("addon-fit.js"), JS),
        "/vendor/addon-web-links.js" => (vendor!("addon-web-links.js"), JS),
        // A monospace font whose Hangul is exactly two cells wide: tablets have none, and Korean drifts apart without it.
        "/vendor/d2coding.woff2" => (vendor!("d2coding.woff2"), FONT),
        "/vendor/d2coding-bold.woff2" => (vendor!("d2coding-bold.woff2"), FONT),
        _ => return None,
    })
}

// ---------- answers ----------
// No framing by other sites (clickjacking), and never leak the URL (it may hold the token).
const SECURITY_HEADERS: [(HeaderName, &str); 5] = [
    (h::CACHE_CONTROL, "no-store"),
    (h::X_FRAME_OPTIONS, "DENY"),
    (h::CONTENT_SECURITY_POLICY, "default-src 'self'; script-src 'self'; connect-src 'self' ws: wss:; img-src 'self' data:; \
        style-src 'self' 'unsafe-inline'; font-src 'self' data:; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"),
    (h::REFERRER_POLICY, "no-referrer"),
    (h::X_CONTENT_TYPE_OPTIONS, "nosniff"),
];

fn reply(status: StatusCode, kind: &'static str, body: impl Into<Body>) -> Reply {
    let mut r = Response::new(body.into());
    *r.status_mut() = status;
    for (k, v) in SECURITY_HEADERS {
        r.headers_mut().insert(k, HeaderValue::from_static(v));
    }
    if !kind.is_empty() {
        r.headers_mut().insert(h::CONTENT_TYPE, HeaderValue::from_static(kind));
    }
    r
}

fn json_reply(status: StatusCode, v: &impl Serialize) -> Reply {
    reply(status, "application/json; charset=utf-8", serde_json::to_vec(v).unwrap_or_default())
}

fn ok(v: &impl Serialize) -> Reply {
    json_reply(StatusCode::OK, v)
}

fn error(status: StatusCode, message: &str) -> Reply {
    json_reply(status, &json!({ "error": message }))
}

fn failed(e: impl std::fmt::Display) -> Reply {
    error(StatusCode::INTERNAL_SERVER_ERROR, &format!("서버 오류: {e}"))
}

fn see_home() -> Reply {
    let mut r = reply(StatusCode::SEE_OTHER, "", Body::empty());
    r.headers_mut().insert(h::LOCATION, HeaderValue::from_static("/"));
    r
}

fn set_cookie(mut r: Reply, cookie: &str) -> Reply {
    if let Ok(v) = HeaderValue::from_str(cookie) {
        r.headers_mut().append(h::SET_COOKIE, v);
    }
    r
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// `token`: already typed and right, only the code is missing.
fn login_page(status: StatusCode, message: &str, need_otp: bool, token: &str) -> Reply {
    const FIELD: &str = "padding:12px;font-size:16px;border-radius:8px;border:1px solid #444;background:#222;color:#eee";
    let alert = if message.is_empty() { String::new() } else {
        format!(r#"<div style="background:#4a1f1f;color:#ffb4b4;padding:10px 12px;border-radius:8px">{}</div>"#, escape(message))
    };
    let token_field = if token.is_empty() {
        let focus = if need_otp { "" } else { "autofocus" };
        format!(r#"<label for="token">접속 토큰</label><input id="token" name="token" {focus} style="{FIELD}">"#)
    } else {
        format!(r#"<input type="hidden" name="token" value="{}">"#, escape(token))
    };
    let otp_field = if need_otp {
        format!(r#"<label for="otp">인증 앱의 6자리 코드</label>
<input id="otp" name="otp" inputmode="numeric" pattern="[0-9 ]*" maxlength="7" autofocus autocomplete="one-time-code" style="{FIELD};letter-spacing:4px;font-size:22px">
<small style="color:#999">인터넷으로 접속할 때, 또는 이 PC에서 인터넷 접속을 켜 둔 동안에는 2단계 인증이 필요합니다. PC의 PadCoding에서 인증 앱을 설정하세요.</small>"#)
    } else { String::new() };
    let hint = if token.is_empty() { r#"<small style="color:#999">토큰은 PC의 PadCoding 창(또는 ~/.padcoding/token)에 있습니다.</small>"# } else { "" };
    reply(status, HTML, format!(r#"<!doctype html><html lang="ko"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><title>PadCoding 로그인</title>
<body style="font-family:system-ui,sans-serif;background:#16161a;color:#eee;display:grid;place-items:center;min-height:100vh;margin:0">
<form method="post" action="/login" autocomplete="off" style="display:grid;gap:12px;width:min(380px,90vw)">
<h2 style="margin:0">PadCoding</h2>
{alert}
{token_field}
{otp_field}
<button style="padding:12px;font-size:16px;border-radius:8px;border:0;background:#d97757;color:#fff">접속</button>
{hint}
</form></body></html>"#))
}

// ---------- server ----------
pub(crate) async fn serve(server: Arc<Inner>, listener: TcpListener) {
    while let Some(accepted) = server.stopped.run_until_cancelled(listener.accept()).await {
        let Ok((stream, addr)) = accepted else {
            sleep(Duration::from_millis(100)).await; // out of file handles, usually: do not spin
            continue;
        };
        let _ = stream.set_nodelay(true); // every key press is a tiny packet
        let server = server.clone();
        tokio::spawn(async move {
            let (s, ip) = (server.clone(), addr.ip());
            let service = hyper::service::service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                let s = s.clone();
                async move { Ok::<_, Infallible>(answer(s, ip, req.map(Body::new)).await) }
            });
            let conn = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(60)) // also ends idle connections
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades();
            let _ = server.stopped.run_until_cancelled(conn).await;
        });
    }
}

async fn answer(server: Arc<Inner>, addr: IpAddr, req: Request<Body>) -> Reply {
    let (mut parts, body) = req.into_parts();
    let r = Req { tunnel: server.tunnel.view(), epoch: server.epoch.load(Ordering::SeqCst), s: server, addr };
    if parts.headers.contains_key(h::UPGRADE) && header(&parts.headers, "connection").is_some_and(|c| c.to_ascii_lowercase().contains("upgrade")) {
        return r.upgrade(&mut parts).await;
    }
    let (mut res, fresh) = r.handle(&parts, body).await;
    if let Some(cookie) = fresh && !res.headers().contains_key(h::SET_COOKIE) {
        res = set_cookie(res, &cookie);
    }
    res
}

/// One request: the server, who asks, and the tunnel's state when it came in.
struct Req {
    s: Arc<Inner>,
    addr: IpAddr,
    tunnel: TunnelView,
    epoch: u64,
}

impl Req {
    fn peer<'a>(&'a self, headers: &'a HeaderMap) -> Peer<'a> {
        Peer { headers, addr: self.addr, tunnel: &self.tunnel }
    }

    /// One cookie name per port: two PadCoding servers on one host (browsers share cookies across ports) never clear each other's login.
    fn sid(&self) -> String {
        format!("pc_sid_{}", self.s.port)
    }

    fn cookie(&self, headers: &HeaderMap, name: &str) -> Option<String> {
        let all = header(headers, "cookie")?;
        let value = all.split(';').filter_map(|p| p.split_once('=')).rfind(|(k, _)| k.trim() == name)?.1;
        Some(percent_encoding::percent_decode_str(value.trim()).decode_utf8().ok()?.into_owned())
    }

    /// The signed-in device for this request. Internet requests need a 2FA device.
    fn device(&self, headers: &HeaderMap) -> Option<Device> {
        let cookie = self.cookie(headers, &self.sid())?;
        let peer = self.peer(headers);
        self.s.with_auth(|a| {
            let d = a.find_device(&cookie).filter(|d| d.mfa || !peer.external())?.clone();
            a.touch(&d.id, &peer.client_ip());
            Some(d)
        })
    }

    /// Scripts on the home network may use the X-PadCoding-Token header, but only when switched on (PADCODING_ALLOW_HEADER_TOKEN=1).
    fn header_token_ok(&self, headers: &HeaderMap) -> bool {
        let Some(token) = header(headers, "x-padcoding-token").filter(|t| self.s.allow_header_token && !t.is_empty()) else { return false };
        let peer = self.peer(headers);
        let ip = peer.client_ip();
        if !self.s.auth.lock().token_ok(&token) {
            self.s.with_auth(|a| a.note_failure(&ip, Guess::Token, self.addr));
            return false;
        }
        if peer.external() {
            return false; // a right token that is refused only for being external is not a guess
        }
        // This path leaves no device behind, so say so the first time an address uses it.
        let mut seen = self.s.header_seen.lock();
        if seen.len() > 200 {
            seen.clear();
        }
        if seen.insert(ip.clone()) {
            self.s.audit("header-token", &ip);
            self.s.emit(Event::HeaderToken { ip });
        }
        true
    }

    fn session_cookie(&self, headers: &HeaderMap, value: &str, mfa: bool) -> String {
        let secure = if self.peer(headers).https() { "; Secure" } else { "" };
        format!("{}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{secure}", self.sid(), idle_days(mfa) * 86400)
    }

    /// Signed-in devices get a fresh cookie about once a day, so "unused for N days" is what ends a login.
    fn renewal(&self, headers: &HeaderMap, d: &Device) -> Option<String> {
        let now = now_ms();
        let mut renewed = self.s.renewed.lock();
        if now - renewed.get(&d.id).copied().unwrap_or(0) < 24 * 60 * 60 * 1000 {
            return None;
        }
        renewed.insert(d.id.clone(), now);
        Some(self.session_cookie(headers, &self.cookie(headers, &self.sid())?, d.mfa))
    }

    fn clear_cookies(&self, r: Reply) -> Reply {
        let r = set_cookie(r, &format!("{}=; Path=/; Max-Age=0", self.sid()));
        set_cookie(r, "pc_token=; Path=/; Max-Age=0")
    }

    /// Token (+ code from the internet) -> new device session.
    fn try_login(&self, headers: &HeaderMap, token: &str, otp: &str) -> Reply {
        let peer = self.peer(headers);
        let (ip, outside) = (peer.client_ip(), peer.external());
        let refused = StatusCode::UNAUTHORIZED;
        if !self.s.auth.lock().token_ok(token) {
            self.s.with_auth(|a| a.note_failure(&ip, Guess::Token, self.addr));
            return login_page(refused, "토큰이 올바르지 않습니다.", outside, "");
        }
        if outside {
            // Only someone who knows the token gets this far, so the message can say why the code is not even tried.
            if self.s.auth.lock().otp_locked() {
                return login_page(StatusCode::TOO_MANY_REQUESTS, "인증 코드가 너무 많이 틀려 인터넷 로그인을 잠시 막았습니다. 15분 뒤에 다시 시도하세요.", true, "");
            }
            if otp.is_empty() {
                return login_page(StatusCode::OK, "", true, token);
            }
            let checked = self.s.with_auth(|a| {
                if a.check_otp(otp)? {
                    return Ok(None);
                }
                let what = if a.is_replayed_otp(otp)? { Guess::Replay } else { Guess::Otp };
                a.note_failure(&ip, what, self.addr);
                Ok::<_, std::io::Error>(Some(what))
            });
            match checked {
                Err(e) => return failed(e),
                Ok(None) => {}
                // Not a wrong guess for the overall limit, but not free either.
                Ok(Some(Guess::Replay)) => return login_page(refused, "방금 쓴 코드입니다. 인증 앱에 다음 코드가 나올 때까지 기다린 뒤 입력하세요.", true, token),
                Ok(Some(_)) => return login_page(refused, "인증 코드가 올바르지 않습니다.", true, token),
            }
        }
        let name = device_name(&header(headers, "user-agent").unwrap_or_default());
        match self.s.with_auth(|a| a.create_device(name, &ip, outside)) {
            Ok(cookie) => set_cookie(see_home(), &self.session_cookie(headers, &cookie, outside)),
            Err(e) => failed(e),
        }
    }

    /// The answer, and a renewed login cookie to go with it.
    async fn handle(&self, req: &Parts, body: Body) -> (Reply, Option<String>) {
        let headers = &req.headers;
        let peer = self.peer(headers);
        let path = req.uri.path();
        let read_only = matches!(req.method, Method::GET | Method::HEAD);
        if !read_only && peer.cross_site(path) {
            self.log_cross_site(headers);
            return (error(StatusCode::FORBIDDEN, "다른 사이트에서 보낸 요청은 받지 않습니다"), None);
        }
        let device = self.device(headers);
        let fresh = device.as_ref().and_then(|d| self.renewal(headers, d));
        // Someone who is already signed in is never locked out by what others do from the same address.
        if device.is_none() && self.s.auth.lock().is_blocked(&peer.client_ip(), self.addr) {
            let text = "잘못된 토큰이나 인증 코드가 너무 많이 입력되어 잠시 차단되었습니다. 15분 뒤에 다시 시도하세요.";
            return (reply(StatusCode::TOO_MANY_REQUESTS, "text/plain; charset=utf-8", text), None);
        }
        (self.route(req, body, device).await, fresh)
    }

    fn log_cross_site(&self, headers: &HeaderMap) {
        let now = now_ms();
        let mut last = self.s.last_cross_log.lock();
        if now - *last > 60_000 { // at most once a minute
            *last = now;
            let get = |n| header(headers, n).unwrap_or_else(|| "-".into()).chars().take(80).collect::<String>();
            self.s.emit(Event::Log(format!("다른 출처 요청을 거부했습니다: Origin={} Host={} Sec-Fetch-Site={}", get("origin"), get("host"), get("sec-fetch-site"))));
        }
    }

    async fn route(&self, req: &Parts, body: Body, device: Option<Device>) -> Reply {
        let headers = &req.headers;
        let (get, post, delete) = (req.method == Method::GET, req.method == Method::POST, req.method == Method::DELETE);
        let path = req.uri.path();
        let query = |name: &str| form_urlencoded::parse(req.uri.query().unwrap_or_default().as_bytes()).find(|(k, _)| k == name).map(|(_, v)| v.into_owned());

        // Login: GET /?token=... (what the app opens) or the login form (POST /login).
        // The authenticator code is only taken from the form, so it never ends up in a URL.
        if path == "/login" && post {
            let form = match read_body(body, 4096).await { Ok(b) => b, Err(r) => return r };
            let field = |name: &str| form_urlencoded::parse(&form).find(|(k, _)| k == name).map_or(String::new(), |(_, v)| v.into_owned());
            return self.try_login(headers, &field("token"), &field("otp"));
        }
        if path == "/" && get && let Some(token) = query("token") {
            return if device.is_some() { see_home() } else { self.try_login(headers, &token, "") };
        }
        if device.is_none() && !self.header_token_ok(headers) {
            return self.not_signed_in(headers, path);
        }

        if get && let Some((file, kind)) = static_file(path) {
            let mut r = reply(StatusCode::OK, kind, file);
            if kind == FONT {
                // Fonts are large and never change, so the browser may keep them (only for this signed-in user).
                r.headers_mut().insert(h::CACHE_CONTROL, HeaderValue::from_static("private, max-age=2592000"));
            }
            return r;
        }
        match path {
            "/api/info" if get => ok(&json!({
                "hostname": hostname(), "platform": platform::name(), "home": home_dir().to_string_lossy(),
                "external": self.peer(headers).external(), "now": now_ms(),
            })),
            "/api/dirs" if get => {
                let dir = query("path").unwrap_or_default();
                match tokio::task::spawn_blocking(move || folders::list(&dir)).await {
                    Ok(Ok(v)) => ok(&v),
                    Ok(Err(e)) => error(StatusCode::BAD_REQUEST, &e),
                    Err(e) => failed(e),
                }
            }
            "/api/sessions" if get => ok(&self.s.session_list()),
            "/api/sessions" if post => self.create_session(headers, body, device).await,
            "/api/devices" if get => {
                let list = self.s.auth.lock().list_devices();
                ok(&list.iter().map(|d| {
                    let mut v = json!(d);
                    v["current"] = Value::Bool(device.as_ref().is_some_and(|me| me.id == d.id));
                    v
                }).collect::<Vec<_>>())
            }
            "/api/logout" if post => {
                if let Some(d) = device && let Err(e) = self.s.with_auth(|a| a.revoke_device(&d.id)) {
                    return failed(e);
                }
                self.clear_cookies(ok(&json!({ "ok": true })))
            }
            "/api/events" if get => self.events(device),
            _ if delete => self.delete(path, device),
            _ => error(StatusCode::NOT_FOUND, "not found"),
        }
    }

    fn not_signed_in(&self, headers: &HeaderMap, path: &str) -> Reply {
        let refused = StatusCode::UNAUTHORIZED;
        let external = self.peer(headers).external();
        if let Some(sent) = header(headers, "x-padcoding-token") {
            if !self.s.allow_header_token {
                return error(refused, "토큰 헤더 접속은 꺼져 있습니다. 서버를 PADCODING_ALLOW_HEADER_TOKEN=1 로 시작하세요.");
            }
            if external && self.s.auth.lock().token_ok(&sent) {
                return error(refused, "인터넷 접속(터널)이 켜져 있는 동안에는 토큰 헤더 접속을 쓸 수 없습니다.");
            }
        }
        let r = if path == "/" { login_page(refused, "", external, "") } else { error(refused, "로그인이 필요합니다") };
        // Only a cookie that is really invalid is cleared. A valid home-network cookie that is refused just
        // because this request looks like internet traffic must survive for when it is used at home again.
        let dead = self.cookie(headers, &self.sid()).is_some_and(|c| !c.is_empty() && self.s.auth.lock().find_device(&c).is_none());
        if dead || self.cookie(headers, "pc_token").is_some() { self.clear_cookies(r) } else { r }
    }

    async fn create_session(&self, headers: &HeaderMap, body: Body, device: Option<Device>) -> Reply {
        let kind = header(headers, "content-type").unwrap_or_default();
        if !kind.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case("application/json") {
            return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "JSON으로 보내야 합니다");
        }
        let body = match read_body(body, 100_000).await { Ok(b) => b, Err(r) => return r };
        let bad = |e: &str| error(StatusCode::BAD_REQUEST, e);
        let Ok(spec) = serde_json::from_slice::<Value>(if body.is_empty() { b"{}" } else { &body }) else { return bad("올바른 요청이 아닙니다") };
        let s = self.s.clone();
        match tokio::task::spawn_blocking(move || s.create_session(Spec::parse(&spec)?)).await {
            Ok(Ok(session)) => {
                let info = session.info();
                self.s.audit("session", &format!("{} {} {}", device.map_or("script".into(), |d| d.name), info.kind, info.cwd));
                ok(&info)
            }
            Ok(Err(e)) => bad(&e),
            Err(e) => failed(e),
        }
    }

    fn delete(&self, path: &str, device: Option<Device>) -> Reply {
        let done = json!({ "ok": true });
        if let Some(id) = path.strip_prefix("/api/sessions/") {
            if !self.s.remove_session(id) {
                return error(StatusCode::NOT_FOUND, "세션이 없습니다");
            }
            self.s.sessions_changed();
            return ok(&done);
        }
        let Some(id) = path.strip_prefix("/api/devices/") else { return error(StatusCode::NOT_FOUND, "not found") };
        match self.s.with_auth(|a| a.revoke_device(id)) {
            Ok(true) if device.is_some_and(|d| d.id == id) => self.clear_cookies(ok(&done)),
            Ok(true) => ok(&done),
            Ok(false) => error(StatusCode::NOT_FOUND, "기기가 없습니다"),
            Err(e) => failed(e),
        }
    }

    /// Server-Sent Events: notifications and session-list changes for every open page.
    fn events(&self, device: Option<Device>) -> Reply {
        let (tx, rx) = mpsc::channel::<Bytes>(256);
        let _ = tx.try_send(Bytes::from_static(b": connected\n\n"));
        let Some(guard) = self.s.connect(device.as_ref(), self.epoch, Some(tx)) else { return error(StatusCode::UNAUTHORIZED, "로그인이 필요합니다") };
        let stream = futures_util::stream::unfold((rx, guard), |(mut rx, guard)| async move {
            let next = guard.cancel.run_until_cancelled(rx.recv()).await??;
            Some((Ok::<_, Infallible>(next), (rx, guard)))
        });
        let mut r = reply(StatusCode::OK, "text/event-stream; charset=utf-8", Body::from_stream(stream));
        r.headers_mut().insert(HeaderName::from_static("x-accel-buffering"), HeaderValue::from_static("no"));
        r
    }

    // ---------- terminal WebSocket ----------
    async fn upgrade(&self, req: &mut Parts) -> Reply {
        let headers = req.headers.clone();
        let peer = self.peer(&headers);
        let device = self.device(&headers);
        if device.is_none() && self.s.auth.lock().is_blocked(&peer.client_ip(), self.addr) {
            return error(StatusCode::TOO_MANY_REQUESTS, "잠시 차단되었습니다");
        }
        let id = form_urlencoded::parse(req.uri.query().unwrap_or_default().as_bytes()).find(|(k, _)| k == "session").map(|(_, v)| v.into_owned());
        let session = id.and_then(|id| self.s.sessions.lock().get(&id).cloned());
        let (Some(session), true) = (session, req.uri.path() == "/ws" && (device.is_some() || self.header_token_ok(&headers)) && peer.same_origin()) else {
            return error(StatusCode::FORBIDDEN, "이 터미널에 접속할 수 없습니다");
        };
        let ws = match WebSocketUpgrade::from_request_parts(req, &()).await {
            Ok(ws) => ws.max_message_size(MAX_INPUT).max_frame_size(MAX_INPUT),
            Err(e) => return e.into_response(),
        };
        // A terminal that stays on one WebSocket for weeks still gets its login renewed.
        let fresh = device.as_ref().and_then(|d| self.renewal(&headers, d));
        let (server, epoch) = (self.s.clone(), self.epoch);
        let r = ws.on_upgrade(move |ws| async move {
            if let Some(guard) = server.connect(device.as_ref(), epoch, None) {
                terminal(ws, &session, &guard).await;
                session.detach(guard.id);
            }
        });
        match fresh { Some(c) => set_cookie(r, &c), None => r }
    }
}

/// Shows a session on one screen until either side ends it. Returning drops the connection.
async fn terminal(ws: WebSocket, session: &crate::session::Session, guard: &crate::ConnGuard) {
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let queued = Arc::new(AtomicUsize::new(0));
    let alive = AtomicBool::new(true);
    session.attach(guard.id, Client { tx: tx.clone(), queued: queued.clone(), cancel: guard.cancel.clone() });
    if guard.server.sessions.lock().get(&session.id).is_none() {
        let _ = tx.send(ToClient::Close); // it was ended while this screen was opening
    }

    // Sending, receiving and checking are independent, so Ctrl+C gets through while a flood of output goes out.
    let send = async {
        while let Some(m) = rx.recv().await {
            let sent = match m {
                ToClient::Text(t) => {
                    let len = t.len();
                    let r = sink.send(Message::Text(t)).await;
                    queued.fetch_sub(len, Ordering::Relaxed);
                    r
                }
                ToClient::Ping => sink.send(Message::Ping(Bytes::new())).await,
                ToClient::Close => {
                    let _ = sink.send(Message::Close(Some(CloseFrame { code: 4000, reason: "session closed".into() }))).await;
                    sleep(Duration::from_secs(3)).await; // time for the other side to answer
                    return;
                }
            };
            if sent.is_err() {
                return;
            }
        }
    };
    let receive = async {
        while let Some(Ok(m)) = stream.next().await { // a bad or oversized frame ends this connection, never the server
            match m {
                Message::Text(t) => session.message(t.as_bytes()),
                Message::Binary(b) => session.message(&b),
                Message::Pong(_) => alive.store(true, Ordering::Relaxed),
                Message::Ping(_) => {}
                Message::Close(_) => return,
            }
        }
    };
    let check = async {
        loop {
            sleep(Duration::from_secs(30)).await;
            if !alive.swap(false, Ordering::Relaxed) {
                return;
            }
            let _ = tx.send(ToClient::Ping);
        }
    };
    tokio::select! {
        () = guard.cancel.cancelled() => {}
        () = send => {}
        () = receive => {}
        () = check => {}
    }
}

/// Reads a small body; the error is the answer to send.
async fn read_body(mut body: Body, limit: usize) -> Result<Vec<u8>, Reply> {
    let mut data = Vec::new();
    let read = async {
        while let Some(frame) = body.frame().await {
            let Ok(frame) = frame else { return Err(error(StatusCode::BAD_REQUEST, "요청을 끝까지 받지 못했습니다")) };
            if let Some(d) = frame.data_ref() {
                data.extend_from_slice(d);
            }
            if data.len() > limit {
                let mut r = error(StatusCode::PAYLOAD_TOO_LARGE, "요청이 너무 큽니다");
                r.headers_mut().insert(h::CONNECTION, HeaderValue::from_static("close"));
                return Err(r);
            }
        }
        Ok(())
    };
    match timeout(Duration::from_secs(60), read).await {
        Ok(Ok(())) => Ok(data),
        Err(_) => Err(error(StatusCode::REQUEST_TIMEOUT, "요청이 너무 느립니다")),
        Ok(Err(r)) => {
            // Answer first, and keep reading (and dropping) what the client is still sending for a moment: cutting the
            // connection while it uploads makes it see a reset instead of the answer. One that keeps sending is cut off.
            tokio::spawn(timeout(Duration::from_secs(2), async move {
                let mut dropped = 0;
                while let Some(Ok(f)) = body.frame().await {
                    dropped += f.data_ref().map_or(0, |d| d.len());
                    if dropped > 4 * 1024 * 1024 {
                        break;
                    }
                }
            }));
            Err(r)
        }
    }
}
