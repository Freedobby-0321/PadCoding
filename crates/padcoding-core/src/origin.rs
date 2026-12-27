//! Where a request comes from: the home network, this PC, or the internet through a tunnel or proxy.
//! These rules decide who needs the second factor, so they fail closed.

use axum::http::HeaderMap;
use std::net::IpAddr;
use url::Url;

// Headers a reverse proxy (cloudflared, ngrok, Tailscale Funnel, nginx ...) adds. A direct connection from
// the home network or from this device never has them.
const CF_HEADERS: [&str; 3] = ["cf-connecting-ip", "cf-ray", "cf-visitor"];
const PROXY_HEADERS: [&str; 7] = ["x-forwarded-for", "x-forwarded-host", "x-forwarded-proto", "x-real-ip", "forwarded", "via", "true-client-ip"];

/// What the origin rules need to know about the tunnel.
#[derive(Default)]
pub struct TunnelView {
    /// Switched on (running, starting or retrying).
    pub active: bool,
    /// The public address of a named tunnel.
    pub fixed_url: Option<String>,
}

pub struct Peer<'a> {
    pub headers: &'a HeaderMap,
    pub addr: IpAddr,
    pub tunnel: &'a TunnelView,
}

/// A header as text; several of the same name are joined, so a second one never goes unseen.
pub fn header(h: &HeaderMap, name: &str) -> Option<String> {
    let all: Vec<_> = h.get_all(name).iter().map(|v| String::from_utf8_lossy(v.as_bytes())).collect();
    (!all.is_empty()).then(|| all.join(if name == "cookie" { "; " } else { ", " }))
}

impl Peer<'_> {
    fn get(&self, name: &str) -> Option<String> {
        header(self.headers, name)
    }

    fn loopback(&self) -> bool {
        self.addr.to_canonical().is_loopback()
    }

    /// Came in through a tunnel or proxy (the internet) instead of straight from the home network.
    /// While the tunnel is switched on, every connection from this PC counts, and so does any connection from
    /// this PC that carries a proxy header, whichever proxy it is.
    pub fn external(&self) -> bool {
        // Cloudflare headers count from any address (a tunnel may point at this PC's LAN address). Someone on the
        // home network who fakes them only makes their own login stricter.
        CF_HEADERS.iter().any(|h| self.headers.contains_key(*h))
            || (self.loopback() && (self.tunnel.active || PROXY_HEADERS.iter().any(|h| self.headers.contains_key(*h))))
    }

    /// The forwarded address is only believed from a proxy on this PC; from anyone else it could be made up to dodge
    /// the lockout. A tunnel pointed at this PC's LAN address arrives from a non-loopback peer: believe its address
    /// header only while the tunnel is on. (Faking it can only dodge the per-address lockout; the overall code limit
    /// still holds.)
    pub fn client_ip(&self) -> String {
        if self.external() && (self.loopback() || self.tunnel.active) {
            let cf = self.get("cf-connecting-ip").filter(|v| !v.trim().is_empty());
            let ip = cf.or_else(|| self.get("x-forwarded-for")?.rsplit(',').next().map(str::to_owned)).unwrap_or_default();
            if ip.trim().parse::<IpAddr>().is_ok() {
                return ip.trim().to_owned();
            }
        }
        self.addr.to_string()
    }

    /// Same rule as `external`: Cloudflare's header is believed from any peer. A client that fakes it only gets a
    /// Secure cookie its own browser refuses over http, which hurts nobody else.
    pub fn https(&self) -> bool {
        self.get("cf-visitor").is_some_and(|v| v.contains("https"))
            || (self.loopback() && self.get("x-forwarded-proto").as_deref() == Some("https"))
    }

    /// Origin header of a browser request against our own address. "null" (sandboxed pages, files) never matches.
    fn origin_matches(&self, origin: &str) -> bool {
        let Some(host) = url_host(origin) else { return false };
        self.get("host").as_ref() == Some(&host)
            // A named tunnel may rewrite the Host header: its own public address is still this server.
            || self.tunnel.fixed_url.as_deref().and_then(url_host).as_ref() == Some(&host)
            || (self.loopback() && self.get("x-forwarded-host").as_ref() == Some(&host))
    }

    /// Browsers always send Origin on WebSockets; scripts and the app's own clients may send none.
    /// Sec-Fetch-Site cannot be set by a web page, so "same-origin" settles it even if a tunnel rewrote the Host header.
    pub fn same_origin(&self) -> bool {
        self.get("sec-fetch-site").as_deref() == Some("same-origin") || self.get("origin").is_none_or(|o| self.origin_matches(&o))
    }

    /// A state-changing request (not GET or HEAD) from another site (browser fetch/form).
    pub fn cross_site(&self, path: &str) -> bool {
        if self.get("sec-fetch-site").is_some_and(|s| !matches!(s.as_str(), "" | "same-origin" | "none")) {
            return true;
        }
        // The login form is a page navigation, and with "Referrer-Policy: no-referrer" browsers send "Origin: null" for
        // those. It carries the token itself, so a forged one gets an attacker nothing.
        if self.get("origin").as_deref() == Some("null") && path == "/login" {
            return false;
        }
        !self.same_origin()
    }
}

/// host[:port], without the scheme's default port (like JavaScript's URL.host).
fn url_host(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    let host = u.host_str()?;
    Some(u.port().map_or_else(|| host.to_owned(), |p| format!("{host}:{p}")))
}

pub fn device_name(ua: &str) -> String {
    let first = |list: &[(&str, &'static str)]| list.iter().find(|(k, _)| ua.contains(k)).map(|(_, v)| *v);
    let os = first(&[("Android", "Android"), ("iPad", "iOS"), ("iPhone", "iOS"), ("Windows", "Windows"), ("Mac OS", "macOS"), ("Linux", "Linux")]).unwrap_or("알 수 없는 기기");
    let webview = ua.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').any(|w| w == "wv");
    if ua.contains("PadCoding") || (os == "Android" && webview) {
        return format!("{os} PadCoding 앱");
    }
    let browser = first(&[("SamsungBrowser", "Samsung Internet"), ("Edg/", "Edge"), ("Chrome/", "Chrome"), ("Firefox/", "Firefox"), ("Safari/", "Safari")]).unwrap_or("브라우저");
    format!("{os} {browser}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL: &str = "127.0.0.1";
    const LAN: &str = "192.168.0.20";

    fn with<T>(addr: &str, active: bool, headers: &[(&'static str, &str)], f: impl Fn(&Peer) -> T) -> T {
        let mut h = HeaderMap::new();
        for (k, v) in headers {
            h.append(*k, v.parse().unwrap());
        }
        let tunnel = TunnelView { active, fixed_url: active.then(|| "https://pad.example.com".into()) };
        f(&Peer { headers: &h, addr: addr.parse().unwrap(), tunnel: &tunnel })
    }

    #[test]
    fn external() {
        let ext = |a, on, h: &[_]| with(a, on, h, |p| p.external());
        assert!(!ext(LOCAL, false, &[]));
        assert!(!ext(LAN, false, &[]));
        assert!(!ext(LAN, true, &[]));
        for a in [LOCAL, "::1", "::ffff:127.0.0.1", "127.0.0.2"] {
            assert!(ext(a, true, &[]), "{a}");
            for h in PROXY_HEADERS.iter().chain(&CF_HEADERS) {
                assert!(ext(a, false, &[(h, "")]), "{a} {h}");
            }
        }
        assert!(ext(LAN, false, &[("cf-ray", "x")]));
        assert!(!ext(LAN, false, &[("x-forwarded-for", "1.2.3.4")]));
    }

    #[test]
    fn client_ip() {
        let ip = |a, on, h: &[_]| with(a, on, h, |p| p.client_ip());
        assert_eq!(ip(LOCAL, false, &[("cf-connecting-ip", " 1.2.3.4 ")]), "1.2.3.4");
        assert_eq!(ip(LOCAL, false, &[("x-forwarded-for", "9.9.9.9, 1.2.3.4")]), "1.2.3.4");
        assert_eq!(ip(LOCAL, false, &[("x-forwarded-for", "9.9.9.9"), ("x-forwarded-for", "1.2.3.4")]), "1.2.3.4");
        assert_eq!(ip(LOCAL, false, &[("cf-connecting-ip", "junk")]), LOCAL);
        assert_eq!(ip(LAN, false, &[("cf-connecting-ip", "1.2.3.4")]), LAN);
        assert_eq!(ip(LAN, true, &[("cf-connecting-ip", "1.2.3.4")]), "1.2.3.4");
        assert_eq!(ip(LAN, true, &[("x-forwarded-for", "1.2.3.4")]), LAN);
    }

    #[test]
    fn cross_site() {
        let x = |on, path: &str, h: &[_]| with(LAN, on, h, |p| p.cross_site(path));
        let host = ("host", "192.168.0.10:7681");
        assert!(!x(false, "/a", &[host]));
        assert!(!x(false, "/a", &[host, ("origin", "http://192.168.0.10:7681")]));
        assert!(x(false, "/a", &[host, ("origin", "http://192.168.0.10:3000")]));
        assert!(x(false, "/a", &[host, ("origin", "null")]));
        assert!(!x(false, "/login", &[host, ("origin", "null")]));
        assert!(x(false, "/login", &[host, ("origin", "null"), ("sec-fetch-site", "cross-site")]));
        assert!(!x(false, "/a", &[host, ("origin", "https://pad.x"), ("sec-fetch-site", "same-origin")]));
        assert!(x(false, "/a", &[host, ("origin", "https://pad.example.com")]));
        assert!(!x(true, "/a", &[host, ("origin", "https://pad.example.com")]));
        assert!(x(false, "/a", &[host, ("origin", "https://e.x"), ("x-forwarded-host", "e.x")])); // only believed from this PC
        assert!(!x(false, "/a", &[("host", "pad.x"), ("origin", "https://pad.x:443")]));
    }

    #[test]
    fn names() {
        assert_eq!(device_name("Mozilla/5.0 (Linux; Android 14; SM-X910; wv) Chrome/120"), "Android PadCoding 앱");
        assert_eq!(device_name("Mozilla/5.0 (Linux; Android 14) SamsungBrowser/23 Chrome/115"), "Android Samsung Internet");
        assert_eq!(device_name("Mozilla/5.0 (iPad; CPU OS 17 like Mac OS X) Version/17 Safari/605"), "iOS Safari");
        assert_eq!(device_name(""), "알 수 없는 기기 브라우저");
    }
}
