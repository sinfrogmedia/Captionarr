//! Sign-in. Username and password come from `.env` (next to the program or in the data folder):
//!
//! ```text
//! CAPTIONARR_USERNAME=me
//! CAPTIONARR_PASSWORD=a long password
//! ```
//! or, instead of the plain password, a hash made with `captionarr hash-password`:
//! `CAPTIONARR_PASSWORD_HASH=scrypt:...`. Optional: `CAPTIONARR_SESSION_DAYS` (default 30).
//! With no username/password there is no sign-in.
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use hmac::{Hmac, Mac};
use parking_lot::Mutex;
use rand::RngCore;
use sha2::Sha256;
use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::paths;

pub const COOKIE: &str = "captionarr_session";
const MAX_FAILS: u32 = 5;
const LOCK: Duration = Duration::from_secs(15 * 60);
const SHORT_SESSION: u64 = 12 * 3600;

/// Reachable without signing in: the sign-in page. (And /static/: styles, typefaces and pictures that are the same for
/// everyone.)
pub const PUBLIC: &[&str] = &[
    "/login", "/logout", "/health", "/show-window", "/favicon.ico",
];

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_default().trim().to_string()
}

pub fn username() -> String {
    env("CAPTIONARR_USERNAME")
}

pub fn enabled() -> bool {
    !username().is_empty() && (!env("CAPTIONARR_PASSWORD").is_empty() || !env("CAPTIONARR_PASSWORD_HASH").is_empty())
}

fn session_days() -> u64 {
    env("CAPTIONARR_SESSION_DAYS").parse::<u64>().ok().filter(|d| *d >= 1).unwrap_or(30)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// ------------------------------------------------------------------------------------------- passwords
fn scrypt_params() -> scrypt::Params {
    scrypt::Params::new(14, 8, 1, 32).expect("scrypt params")
}

pub fn make_hash(password: &str) -> String {
    let mut salt = [0u8; 16];
    rand::rng().fill_bytes(&mut salt);
    let mut out = [0u8; 32];
    scrypt::scrypt(password.as_bytes(), &salt, &scrypt_params(), &mut out).expect("scrypt");
    format!("scrypt:{}:{}", URL_SAFE.encode(salt), URL_SAFE.encode(out))
}

fn check_hash(password: &str, stored: &str) -> bool {
    let parts: Vec<&str> = stored.split(':').collect();
    if parts.len() != 3 || parts[0] != "scrypt" {
        return false;
    }
    let (Ok(salt), Ok(want)) = (URL_SAFE.decode(parts[1]), URL_SAFE.decode(parts[2])) else { return false };
    let mut out = vec![0u8; want.len().max(1)];
    if scrypt::scrypt(password.as_bytes(), &salt, &scrypt_params(), &mut out).is_err() {
        return false;
    }
    ct_eq(&out, &want)
}

pub fn check(user: &str, password: &str) -> bool {
    if !enabled() {
        return false;
    }
    let user_ok = ct_eq(user.trim().to_lowercase().as_bytes(), username().to_lowercase().as_bytes());
    let stored = env("CAPTIONARR_PASSWORD_HASH");
    let pw_ok = if !stored.is_empty() {
        check_hash(password, &stored)
    } else {
        ct_eq(password.as_bytes(), env("CAPTIONARR_PASSWORD").as_bytes())
    };
    user_ok && pw_ok
}

// ------------------------------------------------------------------------------------------- sessions
static SECRET: Mutex<Option<Vec<u8>>> = Mutex::new(None);

fn key() -> Vec<u8> {
    let mut g = SECRET.lock();
    if g.is_none() {
        let file = paths::file(".session-secret");
        let mut s = std::fs::read(&file).unwrap_or_default();
        if s.len() < 32 {
            s = vec![0u8; 32];
            rand::rng().fill_bytes(&mut s);
            if paths::write_atomic(&file, &s).is_err() {
                tracing::warn!("couldn't save the session key: everybody is signed out on restart");
            }
        }
        *g = Some(s);
    }
    // changing the username or password signs every session out
    let cred = format!("{}\0{}{}", username(), env("CAPTIONARR_PASSWORD"), env("CAPTIONARR_PASSWORD_HASH"));
    let mut m = Hmac::<Sha256>::new_from_slice(g.as_ref().unwrap()).unwrap();
    m.update(cred.as_bytes());
    m.finalize().into_bytes().to_vec()
}

fn sign(body: &str) -> String {
    let mut m = Hmac::<Sha256>::new_from_slice(&key()).unwrap();
    m.update(body.as_bytes());
    URL_SAFE_NO_PAD.encode(m.finalize().into_bytes())
}

/// (token, expiry unix time)
pub fn make_token(remember: bool) -> (String, u64) {
    let exp = now() + if remember { session_days() * 86400 } else { SHORT_SESSION };
    let mut n = [0u8; 8];
    rand::rng().fill_bytes(&mut n);
    let body = serde_json::json!({"u": username(), "exp": exp, "n": hex(&n)}).to_string();
    let body = URL_SAFE_NO_PAD.encode(body);
    let sig = sign(&body);
    (format!("{body}.{sig}"), exp)
}

pub fn valid(token: Option<&str>) -> bool {
    let Some(token) = token else { return false };
    let Some((body, sig)) = token.rsplit_once('.') else { return false };
    if !ct_eq(sig.as_bytes(), sign(body).as_bytes()) {
        return false;
    }
    let Ok(raw) = URL_SAFE_NO_PAD.decode(body) else { return false };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&raw) else { return false };
    v["exp"].as_u64().unwrap_or(0) > now() && v["u"].as_str() == Some(username().as_str())
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ------------------------------------------------------------------------------------------- lockout
struct Fail {
    n: u32,
    first: Instant,
    until: Option<Instant>,
}
static FAILS: Mutex<Option<HashMap<String, Fail>>> = Mutex::new(None);

/// Which address a sign-in counts against. Behind a reverse proxy on this computer every visitor would share the
/// proxy's address, and one stranger could lock everybody out; the proxy's own X-Forwarded-For entry (the last
/// one) is used then. From anywhere else the header is ignored, or guessing could go on under made-up addresses.
pub fn client_ip(peer: std::net::IpAddr, forwarded: Option<&str>) -> String {
    let peer = peer.to_canonical();
    if peer.is_loopback() {
        if let Some(ip) = forwarded.and_then(|f| f.rsplit(',').next()).and_then(|s| s.trim().parse::<std::net::IpAddr>().ok()) {
            return ip.to_canonical().to_string();
        }
    }
    peer.to_string()
}

/// Seconds this address must still wait (0 = may try).
pub fn locked(ip: &str) -> u64 {
    let mut g = FAILS.lock();
    let map = g.get_or_insert_with(HashMap::new);
    let Some(f) = map.get(ip) else { return 0 };
    if let Some(u) = f.until {
        if u > Instant::now() {
            return (u - Instant::now()).as_secs();
        }
    }
    if f.first.elapsed() > LOCK {
        map.remove(ip);
    }
    0
}

/// Count a try, before the password is checked: many tries at the same moment can't slip past the limit.
/// `succeeded` takes it back.
pub fn attempt(ip: &str) {
    let mut g = FAILS.lock();
    let map = g.get_or_insert_with(HashMap::new);
    if map.len() > 10_000 {
        map.clear();
    }
    let f = map.entry(ip.to_string()).or_insert(Fail { n: 0, first: Instant::now(), until: None });
    if f.first.elapsed() > LOCK {
        *f = Fail { n: 0, first: Instant::now(), until: None };
    }
    f.n += 1;
    if f.n >= MAX_FAILS {
        f.until = Some(Instant::now() + LOCK);
    }
}

pub fn succeeded(ip: &str) {
    if let Some(m) = FAILS.lock().as_mut() {
        m.remove(ip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lockout() {
        let ip = "203.0.113.7";
        for _ in 0..MAX_FAILS {
            assert_eq!(locked(ip), 0);
            attempt(ip);
        }
        assert!(locked(ip) > 0);
        assert_eq!(locked("203.0.113.8"), 0, "other addresses aren't affected");
        succeeded(ip);
        assert_eq!(locked(ip), 0);
    }

    #[test]
    fn forwarded_address_only_from_a_local_proxy() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        assert_eq!(client_ip(ip("127.0.0.1"), Some("9.9.9.9, 198.51.100.2")), "198.51.100.2");
        assert_eq!(client_ip(ip("192.168.1.50"), Some("9.9.9.9")), "192.168.1.50");
        assert_eq!(client_ip(ip("::ffff:192.168.1.50"), None), "192.168.1.50");
        assert_eq!(client_ip(ip("127.0.0.1"), Some("junk")), "127.0.0.1");
    }
}
