//! Time-based one-time passwords (RFC 6238), compatible with Google Authenticator,
//! Microsoft Authenticator, Samsung Pass etc. 6 digits, 30-second steps, SHA-1.

use crate::util::{encode_component, random};
use hmac::{Hmac, KeyInit, Mac};
use subtle::ConstantTimeEq;

const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn base32_encode(data: &[u8]) -> String {
    let (mut bits, mut value) = (0u32, 0u32);
    let mut out = String::new();
    for &byte in data {
        value = ((value << 8) | byte as u32) & 0xffff;
        bits += 8;
        while bits >= 5 {
            out.push(ALPHABET[((value >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((value << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// None if there is a character that is not base32.
pub fn base32_decode(text: &str) -> Option<Vec<u8>> {
    let (mut bits, mut value) = (0u32, 0u32);
    let mut out = Vec::new();
    for c in text.chars().filter(|c| !c.is_whitespace() && *c != '=') {
        let i = ALPHABET.iter().position(|&a| a as char == c.to_ascii_uppercase())? as u32;
        value = ((value << 5) | i) & 0xffff;
        bits += 5;
        if bits >= 8 {
            out.push((value >> (bits - 8)) as u8);
            bits -= 8;
        }
    }
    Some(out)
}

pub fn generate_secret() -> String {
    base32_encode(&random::<20>())
}

fn hotp(key: &[u8], counter: u64) -> String {
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(key).expect("HMAC takes keys of any length");
    mac.update(&counter.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let at = (h[19] & 15) as usize;
    let n = u32::from_be_bytes([h[at], h[at + 1], h[at + 2], h[at + 3]]) & 0x7fff_ffff;
    format!("{:06}", n % 1_000_000)
}

/// The matched time step, or None. Codes from the previous/next step are accepted (clock drift),
/// but never a step at or before `last_counter` (no replay).
pub fn verify(secret: &str, code: &str, now_ms: i64, last_counter: i64) -> Option<i64> {
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let key = base32_decode(secret)?;
    let current = now_ms / 1000 / 30;
    (current - 1..=current + 1)
        .filter(|&step| step > last_counter && step >= 0)
        .find(|&step| bool::from(hotp(&key, step as u64).as_bytes().ct_eq(code.as_bytes())))
}

pub fn otpauth_uri(secret: &str, account: &str) -> String {
    format!("otpauth://totp/PadCoding:{}?secret={secret}&issuer=PadCoding&algorithm=SHA1&digits=6&period=30", encode_component(account))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

    #[test]
    fn rfc_vectors() {
        let key = base32_decode(SECRET).unwrap();
        assert_eq!(key, b"12345678901234567890");
        let codes = ["755224", "287082", "359152", "969429", "338314", "254676", "287922", "162583", "399871", "520489"]; // RFC 4226
        for (i, want) in codes.iter().enumerate() {
            assert_eq!(hotp(&key, i as u64), *want);
        }
        for (secs, want) in [(59, "287082"), (1111111109, "081804"), (1234567890, "005924"), (20000000000, "353130")] { // RFC 6238
            assert_eq!(verify(SECRET, want, secs * 1000, -1), Some(secs / 30));
        }
    }

    #[test]
    fn window_replay_and_junk() {
        let key = base32_decode(SECRET).unwrap();
        let now = 1_000_000 * 30_000;
        for d in -2..=2i64 {
            let ok = verify(SECRET, &hotp(&key, (1_000_000 + d) as u64), now, -1);
            assert_eq!(ok, (d.abs() <= 1).then_some(1_000_000 + d));
        }
        let code = hotp(&key, 1_000_000);
        assert_eq!(verify(SECRET, &code, now, 1_000_000), None);
        assert_eq!(verify(SECRET, &format!("{} {}", &code[..3], &code[3..]), now, 999_999), Some(1_000_000));
        for junk in ["", "12345", "1234567", "abcdef", "١٢٣٤٥٦"] {
            assert_eq!(verify(SECRET, junk, now, -1), None);
        }
    }

    #[test]
    fn base32_round_trip() {
        for n in 0..12 {
            let data: Vec<u8> = (0..n).map(|i: u8| i.wrapping_mul(37).wrapping_add(200)).collect();
            assert_eq!(base32_decode(&base32_encode(&data)).unwrap(), data);
        }
        assert_eq!(base32_decode("AB1"), None);
        assert_eq!(generate_secret().len(), 32);
    }
}
