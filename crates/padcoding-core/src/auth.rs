//! Authentication state for one PadCoding server:
//!  - the access token (pairing secret, kept in <config dir>/token)
//!  - per-device login sessions (cookie "<id>.<secret>", revocable)
//!  - the TOTP secret used as a second factor for internet (tunnel) logins
//!  - brute-force protection per client (IPv6 clients are grouped by /64) and for codes overall
//!
//! Every method only changes state and notes what happened in `events`; the server acts on those right after
//! the call (`Inner::with_auth`), also when the call failed because the disk did.

use crate::util::{base64url, hex, now_ms, random, write_private};
use crate::{store, totp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use subtle::ConstantTimeEq;

const MIN_TOKEN_LENGTH: usize = 16;
const MAX_FAILURES: u32 = 10; // per client
const MAX_PEER_FAILURES: u32 = 100; // everything arriving over one connection address (a LAN client faking addresses)
const MAX_OTP_FAILURES: u32 = 20; // all clients together: stops spreading guesses over many addresses
const FAILURE_WINDOW: i64 = 15 * 60 * 1000;
const BLOCK_TIME: i64 = 15 * 60 * 1000;
const DAY: i64 = 24 * 60 * 60 * 1000;

/// A device unused this many days has to log in again.
pub fn idle_days(mfa: bool) -> i64 {
    if mfa { 14 } else { 90 }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Guess {
    Token,
    Otp,
    /// A right code that was used before.
    Replay,
}

#[derive(Debug, PartialEq)]
pub enum AuthEvent {
    Login { name: String, ip: String, mfa: bool },
    Blocked { ip: String, what: Guess },
    Damaged(&'static str),
    /// Anything the UI shows.
    Change,
    /// The connections of these devices must be closed.
    Revoked(String),
    RevokedAll,
    RevokedMfa,
}

/// One entry of devices.json.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) hash: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub created_at: i64,
    pub last_seen: i64,
    #[serde(default)]
    pub last_ip: Option<String>,
    #[serde(default)]
    pub mfa: bool,
}

impl Device {
    fn expired(&self, now: i64) -> bool {
        now - self.last_seen > idle_days(self.mfa) * DAY
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Totp {
    pub secret: String,
    pub last_counter: i64,
    #[serde(default)]
    pub used: bool,
    #[serde(default)]
    pub created_at: i64,
}

#[derive(Clone, Copy)]
struct Failures {
    count: u32,
    first: i64,
    blocked_until: i64,
}

pub struct Auth {
    dir: PathBuf,
    fixed_token: bool,
    token: String,
    devices: Vec<Device>,
    totp: Option<Totp>,
    failures: HashMap<String, Failures>,
    otp_failures: Failures,
    pub(crate) events: Vec<AuthEvent>,
}

impl Auth {
    pub fn new(dir: &Path, env_token: &str) -> Result<Auth, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{} 폴더를 만들 수 없습니다: {e}", dir.display()))?;
        if !env_token.is_empty() && env_token.chars().count() < MIN_TOKEN_LENGTH {
            return Err(format!("PADCODING_TOKEN은 {MIN_TOKEN_LENGTH}자 이상이어야 합니다."));
        }
        let mut events = Vec::new();
        let mut damaged = |file| events.push(AuthEvent::Damaged(file));
        let devices = store::load::<Vec<Device>>(&dir.join("devices.json")).unwrap_or_else(|()| { damaged("devices.json"); None }).unwrap_or_default();
        let totp = store::load::<Option<Totp>>(&dir.join("totp.json")).unwrap_or_else(|()| { damaged("totp.json"); None }).flatten();
        let mut auth = Auth {
            dir: dir.to_owned(), fixed_token: !env_token.is_empty(), token: env_token.to_owned(), devices, totp,
            failures: HashMap::new(), otp_failures: Failures { count: 0, first: 0, blocked_until: 0 }, events,
        };
        if env_token.is_empty() {
            let saved = std::fs::read_to_string(dir.join("token")).unwrap_or_default().trim().to_owned();
            auth.token = if saved.len() >= MIN_TOKEN_LENGTH { saved } else { auth.new_token().map_err(|e| format!("토큰을 저장할 수 없습니다: {e}"))? };
        }
        Ok(auth)
    }

    fn save_devices(&self) -> io::Result<()> {
        store::save(&self.dir.join("devices.json"), &self.devices)
    }

    // ---------- token ----------
    fn new_token(&self) -> io::Result<String> {
        let t = base64url(&random::<18>());
        write_private(&self.dir.join("token"), &format!("{t}\n"))?;
        Ok(t)
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn token_ok(&self, t: &str) -> bool {
        !t.is_empty() && bool::from(t.as_bytes().ct_eq(self.token.as_bytes()))
    }

    /// New token; every device has to pair again and every open connection is closed.
    pub fn rotate_token(&mut self) -> Result<(), String> {
        if self.fixed_token {
            return Err("PADCODING_TOKEN으로 지정한 토큰은 여기서 바꿀 수 없습니다.".into());
        }
        self.token = self.new_token().map_err(|e| format!("토큰을 저장하지 못했습니다: {e}"))?;
        self.devices.clear();
        // Whatever happens to the disk, the connections of the old devices end now.
        self.events.extend([AuthEvent::RevokedAll, AuthEvent::Change]);
        self.save_devices().map_err(|e| format!("기기 목록을 저장하지 못했습니다: {e}"))
    }

    // ---------- second factor (TOTP) ----------
    pub fn ensure_totp(&mut self) -> io::Result<&mut Totp> {
        if self.totp.is_none() {
            let t = Totp { secret: totp::generate_secret(), last_counter: -1, used: false, created_at: now_ms() };
            self.save_totp(&t)?;
            self.totp = Some(t);
        }
        Ok(self.totp.as_mut().expect("just made"))
    }

    fn save_totp(&self, t: &Totp) -> io::Result<()> {
        store::save(&self.dir.join("totp.json"), t)
    }

    /// New authenticator secret; devices signed in from the internet must sign in again.
    pub fn reset_totp(&mut self) -> io::Result<()> {
        self.totp = None;
        self.devices.retain(|d| !d.mfa);
        self.events.extend([AuthEvent::RevokedMfa, AuthEvent::Change]);
        let saved = self.save_devices();
        self.ensure_totp()?;
        saved
    }

    /// A right code that was already used: refused by `check_otp`, but not a wrong guess.
    pub fn is_replayed_otp(&mut self, code: &str) -> io::Result<bool> {
        let t = self.ensure_totp()?;
        Ok(totp::verify(&t.secret, code, now_ms(), -1).is_some())
    }

    /// True only for a fresh, correct code.
    pub fn check_otp(&mut self, code: &str) -> io::Result<bool> {
        let t = self.ensure_totp()?;
        let Some(step) = totp::verify(&t.secret, code, now_ms(), t.last_counter) else { return Ok(false) };
        t.last_counter = step;
        let first = !std::mem::replace(&mut t.used, true);
        let t = t.clone();
        if first {
            self.events.push(AuthEvent::Change);
        }
        self.save_totp(&t)?;
        Ok(true)
    }

    // ---------- devices ----------
    /// Returns the new device's cookie value.
    pub fn create_device(&mut self, name: String, ip: &str, mfa: bool) -> io::Result<String> {
        let id = hex(&random::<8>());
        let secret = base64url(&random::<32>());
        let now = now_ms();
        self.devices.push(Device { id: id.clone(), hash: sha256(&secret), name: name.clone(), created_at: now, last_seen: now, last_ip: Some(ip.into()), mfa });
        if let Err(e) = self.save_devices() {
            self.devices.pop();
            return Err(e);
        }
        self.events.extend([AuthEvent::Login { name, ip: ip.into(), mfa }, AuthEvent::Change]);
        Ok(format!("{id}.{secret}"))
    }

    /// The device behind a session cookie. Devices unused for too long no longer count.
    pub fn find_device(&self, cookie: &str) -> Option<&Device> {
        let (id, secret) = cookie.split_once('.')?;
        let d = self.devices.iter().find(|d| d.id == id)?;
        let right = bool::from(d.hash.as_bytes().ct_eq(sha256(secret).as_bytes()));
        (right && !d.expired(now_ms())).then_some(d)
    }

    pub fn touch(&mut self, id: &str, ip: &str) {
        let now = now_ms();
        let Some(d) = self.devices.iter_mut().find(|d| d.id == id) else { return };
        if now - d.last_seen < 60 * 1000 && d.last_ip.as_deref() == Some(ip) {
            return;
        }
        d.last_seen = now;
        d.last_ip = Some(ip.into());
        let _ = self.save_devices(); // kept in memory; saved again on the next change
    }

    /// An open connection keeps its device "in use", so an attached tablet is never expired mid-session.
    pub fn keep_alive(&mut self, id: &str) {
        let now = now_ms();
        let Some(d) = self.devices.iter_mut().find(|d| d.id == id) else { return };
        if now - d.last_seen >= 10 * 60 * 1000 { // far below the idle limit, so a rare write is enough
            d.last_seen = now;
            let _ = self.save_devices();
        }
    }

    pub fn has_device(&self, id: &str) -> bool {
        self.devices.iter().any(|d| d.id == id)
    }

    /// Without the hashes.
    pub fn list_devices(&self) -> Vec<Device> {
        self.devices.iter().map(|d| Device { hash: String::new(), ..d.clone() }).collect()
    }

    /// Ok(false) when there is no such device.
    pub fn revoke_device(&mut self, id: &str) -> io::Result<bool> {
        let before = self.devices.len();
        self.devices.retain(|d| d.id != id);
        if self.devices.len() == before {
            return Ok(false);
        }
        self.events.extend([AuthEvent::Revoked(id.into()), AuthEvent::Change]);
        self.save_devices().map(|()| true)
    }

    // ---------- brute-force protection ----------
    /// What a failure is counted against: the client address, and the connection it came over. The connection of a
    /// tunnel (or of this PC) is loopback and carries everybody, so one person must not be able to fill it for all.
    fn keys(ip: &str, peer: IpAddr) -> Vec<(String, u32, String)> {
        let mut keys = vec![(rate_key(ip), MAX_FAILURES, ip.to_owned())];
        if !peer.to_canonical().is_loopback() {
            keys.push((format!("peer:{}", rate_key(&peer.to_string())), MAX_PEER_FAILURES, peer.to_string()));
        }
        keys
    }

    pub fn is_blocked(&self, ip: &str, peer: IpAddr) -> bool {
        let now = now_ms();
        Self::keys(ip, peer).iter().any(|(k, ..)| self.failures.get(k).is_some_and(|f| f.blocked_until > now))
    }

    /// Too many wrong authenticator codes overall: internet logins wait, whoever asks.
    pub fn otp_locked(&self) -> bool {
        self.otp_failures.blocked_until > now_ms()
    }

    /// `ip` is the client as far as we can tell (it can be a forwarded address); `peer` is who actually connected.
    /// Counting both means a LAN client that invents addresses still runs into the limit of the connection it uses.
    pub fn note_failure(&mut self, ip: &str, what: Guess, peer: IpAddr) {
        let now = now_ms();
        for (key, max, shown) in Self::keys(ip, peer) {
            let f = self.failures.entry(key).or_insert(Failures { count: 0, first: now, blocked_until: 0 });
            if count(f, max, now) {
                self.events.push(AuthEvent::Blocked { ip: shown, what });
            }
        }
        if what == Guess::Otp && count(&mut self.otp_failures, MAX_OTP_FAILURES, now) {
            self.events.push(AuthEvent::Blocked { ip: "여러 주소".into(), what });
        }
    }

    /// Once a minute: forget old failures, and drop devices that can no longer log in.
    pub fn prune(&mut self) {
        let now = now_ms();
        self.failures.retain(|_, f| f.blocked_until >= now || now - f.first <= FAILURE_WINDOW);
        let expired: Vec<_> = self.devices.iter().filter(|d| d.expired(now)).map(|d| d.id.clone()).collect();
        if !expired.is_empty() {
            self.devices.retain(|d| !expired.contains(&d.id));
            let _ = self.save_devices();
            self.events.extend(expired.into_iter().map(AuthEvent::Revoked));
            self.events.push(AuthEvent::Change);
        }
    }
}

/// Counts one failure; true when it starts a block. A running block outlasts the counting window.
fn count(f: &mut Failures, max: u32, now: i64) -> bool {
    if now - f.first > FAILURE_WINDOW {
        (f.count, f.first) = (0, now);
    }
    f.count += 1;
    let starts = f.count >= max && f.blocked_until <= now;
    if starts {
        f.blocked_until = now + BLOCK_TIME;
    }
    starts
}

fn sha256(s: &str) -> String {
    hex(&Sha256::digest(s.as_bytes()))
}

/// Counting key for a client address: IPv6 clients can switch addresses freely inside their /64.
fn rate_key(ip: &str) -> String {
    let ip = ip.trim().split('%').next().unwrap_or_default();
    let v6 = match ip.parse::<IpAddr>() {
        Ok(IpAddr::V4(a)) => return a.to_string(),
        Ok(IpAddr::V6(a)) => a,
        Err(_) => return if ip.is_empty() { "unknown".into() } else { ip.into() },
    };
    let s = v6.segments();
    // IPv4-mapped (::ffff:a.b.c.d) and NAT64 (64:ff9b::a.b.c.d) addresses are single IPv4 clients.
    if matches!(s, [0, 0, 0, 0, 0, 0xffff, ..] | [0x64, 0xff9b, 0, 0, 0, 0, ..]) {
        let [.., a, b, c, d] = v6.octets();
        return Ipv4Addr::new(a, b, c, d).to_string();
    }
    format!("{}/64", Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_keys() {
        for (ip, key) in [
            ("1.2.3.4", "1.2.3.4"), ("", "unknown"), ("::ffff:1.2.3.4", "1.2.3.4"), ("::ffff:102:304", "1.2.3.4"), ("64:ff9b::1.2.3.4", "1.2.3.4"),
            ("2001:db8:1:2:3:4:5:6", "2001:db8:1:2::/64"), ("2001:db8:1:2::1", "2001:db8:1:2::/64"), ("fe80::1%wlan0", "fe80::/64"), ("::1", "::/64"),
        ] {
            assert_eq!(rate_key(ip), key, "{ip}");
        }
    }

    #[test]
    fn a_block_starts_once_and_outlasts_the_window() {
        let mut f = Failures { count: 0, first: 0, blocked_until: 0 };
        assert!((0..9).all(|i| !count(&mut f, 10, i)));
        assert!(count(&mut f, 10, FAILURE_WINDOW));
        assert!(!count(&mut f, 10, FAILURE_WINDOW));
        for _ in 0..20 {
            assert!(!count(&mut f, 10, FAILURE_WINDOW + 10)); // still blocked: no second notice
        }
        assert_eq!(f.blocked_until, FAILURE_WINDOW + BLOCK_TIME);
        let later = f.first + FAILURE_WINDOW;
        assert!(count(&mut f, 10, later), "keeps guessing after the block ended");
    }
}
