//! Pairing window, PINs and device tokens. Only sha256 hashes of tokens ever
//! touch disk (`tokens.json`). Port of the prototype's auth.js.

use crate::control::Pairing;
use crate::store::{make_private_dir, random_hex, write_file_durable};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PAIR_MS: u64 = 2 * 60 * 1000;
/// Bad PINs one address may try per window.
const MAX_TRIES: u8 = 5;
/// Bad PINs from all addresses together before the window closes: the most guesses a window ever allows.
const MAX_TOTAL_TRIES: u8 = 20;
const TOUCH_MS: u64 = 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    /// ISO 8601, UTC.
    pub paired_at: String,
    pub last_seen: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairError {
    Closed,
    BadPin { tries_left: u8 },
    /// The device list could not be saved; the PIN stays valid for another try.
    Failed,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    id: String,
    name: String,
    /// sha256 of the token, lower-case hex.
    hash: String,
    paired_at: String,
    last_seen: String,
    /// When `last_seen` was last written by this process (ms); 0 = not yet.
    #[serde(skip)]
    touched: u64,
}

#[derive(Serialize, Deserialize)]
struct File {
    devices: Vec<Stored>,
}

struct PairWindow {
    pin: String,
    /// Monotonic, so moving the PC clock back cannot revive a PIN.
    expires_at: Instant,
    /// Bad tries per address. Each entry needs a bad try and the window closes at MAX_TOTAL_TRIES, so it stays small.
    tries: HashMap<IpAddr, u8>,
    total: u8,
}

struct Inner {
    devices: Vec<Stored>,
    pairing: Option<PairWindow>,
}

pub struct Auth {
    dir: PathBuf,
    inner: Mutex<Inner>,
    /// Held across snapshot + write of `tokens.json`, so two commits cannot overwrite each other. Taken before `inner`.
    persisting: Mutex<()>,
    /// Added to both clocks; only tests move it.
    skew_ms: AtomicU64,
}

impl Auth {
    /// Reads `tokens.json`. A missing file means no devices; an unreadable or
    /// corrupt one fails the open rather than silently forgetting every device.
    pub fn open(dir: &Path) -> std::io::Result<Auth> {
        let devices = match std::fs::read(dir.join("tokens.json")) {
            Ok(b) => serde_json::from_slice::<File>(&b).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?.devices,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        Ok(Auth { dir: dir.to_path_buf(), inner: Mutex::new(Inner { devices, pairing: None }), persisting: Mutex::new(()), skew_ms: AtomicU64::new(0) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn now(&self) -> u64 {
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        wall + self.skew_ms.load(Ordering::Relaxed)
    }

    fn instant(&self) -> Instant {
        Instant::now() + Duration::from_millis(self.skew_ms.load(Ordering::Relaxed))
    }

    fn persist_lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.persisting.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn persist(&self, list: &[Stored]) -> std::io::Result<()> {
        make_private_dir(&self.dir)?;
        let json = serde_json::to_vec_pretty(&File { devices: list.to_vec() }).map_err(std::io::Error::other)?;
        write_file_durable(&self.dir, &self.dir.join("tokens.json"), &json)
    }

    /// 6 digits, 2 minutes, 5 tries per address and 20 in all, single use. Replaces any open window.
    pub fn open_pairing(&self) -> Pairing {
        let mut inner = self.lock();
        match random_pin() {
            Some(pin) => {
                inner.pairing = Some(PairWindow { pin: pin.clone(), expires_at: self.instant() + Duration::from_millis(PAIR_MS), tries: HashMap::new(), total: 0 });
                Pairing { pin, expires_in: (PAIR_MS / 1000) as u32, tries_left: MAX_TRIES }
            }
            // No OS randomness means no PIN; the window stays closed.
            None => {
                inner.pairing = None;
                Pairing { pin: String::new(), expires_in: 0, tries_left: 0 }
            }
        }
    }

    pub fn close_pairing(&self) {
        self.lock().pairing = None;
    }

    pub fn pairing(&self) -> Option<Pairing> {
        let now = self.instant();
        let mut inner = self.lock();
        if inner.pairing.as_ref().is_some_and(|p| now >= p.expires_at) {
            inner.pairing = None;
        }
        let p = inner.pairing.as_ref()?;
        Some(Pairing { pin: p.pin.clone(), expires_in: (p.expires_at - now).as_millis().div_ceil(1000) as u32, tries_left: MAX_TRIES.min(MAX_TOTAL_TRIES - p.total) })
    }

    /// Persist-then-publish: the device only exists once the list is on disk.
    /// `ip` is the peer: its bad tries count against it alone, so one device cannot lock everyone out.
    pub fn pair(&self, ip: IpAddr, pin: &str, name: &str) -> Result<(String, DeviceInfo), PairError> {
        let now = self.now();
        let mono = self.instant();
        let _commit = self.persist_lock();
        let mut inner = self.lock();
        let Some(win) = inner.pairing.as_mut().filter(|p| mono < p.expires_at) else {
            inner.pairing = None;
            return Err(PairError::Closed);
        };
        let used = win.tries.get(&ip).copied().unwrap_or(0);
        if used >= MAX_TRIES {
            return Err(PairError::BadPin { tries_left: 0 });
        }
        // Fixed-length compare so the time taken does not depend on the guess.
        let mut given = [0u8; 6];
        for (d, s) in given.iter_mut().zip(pin.bytes()) {
            *d = s;
        }
        let same = ct_eq(&given, win.pin.as_bytes());
        if !(same && pin.len() == 6) {
            win.tries.insert(ip, used + 1);
            win.total += 1;
            if win.total >= MAX_TOTAL_TRIES {
                // The phone words "closed" right; tries left here would point at a window that is gone.
                inner.pairing = None;
                return Err(PairError::Closed);
            }
            // Never promise more than the shared budget still allows.
            let tries_left = (MAX_TRIES - used - 1).min(MAX_TOTAL_TRIES - win.total);
            return Err(PairError::BadPin { tries_left });
        }
        let mut raw = [0u8; 32];
        getrandom::getrandom(&mut raw).map_err(|_| PairError::Failed)?;
        let token = base64url(&raw);
        let t = iso(now);
        let d = Stored {
            id: format!("d_{}", random_hex(8).map_err(|_| PairError::Failed)?),
            name: sanitize_name(name),
            hash: sha256_hex(&token),
            paired_at: t.clone(),
            last_seen: t,
            touched: now,
        };
        let mut next = inner.devices.clone();
        next.push(d.clone());
        self.persist(&next).map_err(|_| PairError::Failed)?;
        inner.devices = next;
        inner.pairing = None;
        Ok((token, public(&d)))
    }

    /// Constant-time compare against every device.
    pub fn verify(&self, token: &str) -> Option<DeviceInfo> {
        if !(20..=200).contains(&token.len()) {
            return None;
        }
        let h = sha256_hex(token);
        let inner = self.lock();
        let mut hit = None;
        for d in &inner.devices {
            if ct_eq(h.as_bytes(), d.hash.as_bytes()) && hit.is_none() {
                hit = Some(public(d));
            }
        }
        hit
    }

    pub fn devices(&self) -> Vec<DeviceInfo> {
        self.lock().devices.iter().map(public).collect()
    }

    /// Whether `id` is still paired (sessions and queued presses check this).
    pub fn is_paired(&self, id: &str) -> bool {
        self.lock().devices.iter().any(|d| d.id == id)
    }

    /// Cuts the device off in memory first, then persists. Ok(false): no such
    /// device. Err: it is cut off now, but the file still lists it, so it would
    /// be back after a restart.
    pub fn revoke(&self, id: &str) -> Result<bool, String> {
        let _commit = self.persist_lock();
        let mut inner = self.lock();
        let before = inner.devices.len();
        inner.devices.retain(|d| d.id != id);
        if inner.devices.len() == before {
            return Ok(false);
        }
        let list = inner.devices.clone();
        drop(inner);
        self.persist(&list).map(|_| true).map_err(|_| "The device is disconnected, but the device list could not be saved, so it may be paired again after the next restart.".to_string())
    }

    /// Updates last_seen at most once a minute. Best effort.
    pub fn touch(&self, id: &str) {
        let now = self.now();
        // Best effort: skipped while another commit is writing rather than waiting for it.
        let Ok(_commit) = self.persisting.try_lock() else { return };
        let mut inner = self.lock();
        let Some(d) = inner.devices.iter_mut().find(|d| d.id == id) else { return };
        if now.saturating_sub(d.touched) < TOUCH_MS {
            return;
        }
        d.touched = now;
        d.last_seen = iso(now);
        let list = inner.devices.clone();
        // Not under the device lock: every socket reads it while this fsyncs.
        drop(inner);
        // last_seen is not worth failing a request for.
        let _ = self.persist(&list);
    }

    #[cfg(test)]
    pub(crate) fn advance(&self, ms: u64) {
        self.skew_ms.fetch_add(ms, Ordering::Relaxed);
    }
}

fn public(d: &Stored) -> DeviceInfo {
    DeviceInfo { id: d.id.clone(), name: d.name.clone(), paired_at: d.paired_at.clone(), last_seen: d.last_seen.clone() }
}

/// Uniform digits: bytes of 250 and above are thrown away, so `% 10` has no bias.
fn random_pin() -> Option<String> {
    let mut pin = String::new();
    while pin.len() < 6 {
        let mut buf = [0u8; 16];
        getrandom::getrandom(&mut buf).ok()?;
        for b in buf.into_iter().filter(|b| *b < 250) {
            if pin.len() < 6 {
                pin.push(char::from(b'0' + b % 10));
            }
        }
    }
    Some(pin)
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn base64url(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(char::from(A[((n >> (18 - 6 * i)) & 63) as usize]));
        }
    }
    out
}

pub(crate) fn sanitize_name(name: &str) -> String {
    // Bidi embeddings/isolates too: they could make a name read as another in Lumora's list.
    let clean: String = name
        .chars()
        .filter(|c| !(c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')))
        .collect();
    let short: String = clean.trim().chars().take(40).collect();
    if short.is_empty() { "Device".into() } else { short }
}

/// Milliseconds since the epoch as "2026-12-05T10:00:00.000Z".
pub(crate) fn iso(ms: u64) -> String {
    let days = (ms / 86_400_000) as i64;
    let rem = ms % 86_400_000;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rem / 3_600_000, rem / 60_000 % 60, rem / 1000 % 60, rem % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::temp_dir;
    use std::fs;

    const LAN: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 20));

    fn ip(n: u8) -> IpAddr {
        IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, n))
    }

    #[test]
    fn helpers() {
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(1_772_000_000_123), "2026-02-25T06:13:20.123Z");
        assert_eq!(base64url(b"\xfb\xff"), "-_8");
        assert_eq!(base64url(&[0u8; 32]).len(), 43);
        assert!(ct_eq(b"abc", b"abc") && !ct_eq(b"abc", b"abd") && !ct_eq(b"ab", b"abc"));
        for _ in 0..50 {
            let p = random_pin().unwrap();
            assert!(p.len() == 6 && p.bytes().all(|b| b.is_ascii_digit()));
        }
    }

    #[test]
    fn pin_works_once_and_refuses_an_address_after_5_bad_tries() {
        let dir = temp_dir("auth");
        let auth = Auth::open(&dir).unwrap();
        assert_eq!(auth.pair(LAN, "123456", "x").unwrap_err(), PairError::Closed);
        let pin = auth.open_pairing().pin;
        assert_eq!(auth.pairing().unwrap().tries_left, 5);
        let wrong = if pin == "000000" { "111111" } else { "000000" };
        for left in (0..5).rev() {
            assert_eq!(auth.pair(LAN, wrong, "x").unwrap_err(), PairError::BadPin { tries_left: left });
        }
        assert_eq!(auth.pair(LAN, &pin, "x").unwrap_err(), PairError::BadPin { tries_left: 0 }, "that address is refused, even with the right PIN");
        assert_eq!(auth.pairing().unwrap().tries_left, 5, "the window stays open for others");
        auth.close_pairing();

        let pin = auth.open_pairing().pin;
        assert!(matches!(auth.pair(LAN, &format!("{pin}0"), "x"), Err(PairError::BadPin { .. })), "a longer guess is wrong");
        let (token, dev) = auth.pair(LAN, &pin, &format!("My\u{0} Phone\n{}", "x".repeat(60))).unwrap();
        assert_eq!(dev.name.chars().count(), 40);
        assert!(!dev.name.contains(['\0', '\n']));
        assert_eq!(auth.pair(LAN, &pin, "again").unwrap_err(), PairError::Closed, "single use");
        assert_eq!(auth.verify(&token).unwrap().id, dev.id);
        assert!(auth.verify(&format!("{token}x")).is_none());
        assert!(auth.verify("short").is_none());
        let stored = fs::read_to_string(dir.join("tokens.json")).unwrap();
        assert!(!stored.contains(&token), "only the hash is stored");
        // A fresh open sees the device.
        assert_eq!(Auth::open(&dir).unwrap().verify(&token).unwrap().id, dev.id);

        let pin = auth.open_pairing().pin;
        auth.advance(PAIR_MS + 1);
        assert_eq!(auth.pair(LAN, &pin, "late").unwrap_err(), PairError::Closed, "expires after 2 minutes");
        auth.open_pairing();
        auth.advance(PAIR_MS);
        assert!(auth.pairing().is_none());
        assert!(auth.lock().pairing.is_none(), "an expired window is cleared when noticed");
        assert_eq!(sanitize_name(" \u{7} "), "Device");
        assert_eq!(sanitize_name("a\u{202E}b\u{2066}c\u{2069}"), "abc");
    }

    #[test]
    fn one_address_cannot_lock_out_another_and_20_bad_tries_close_the_window() {
        let auth = Auth::open(&temp_dir("auth")).unwrap();
        let pin = auth.open_pairing().pin;
        let wrong = if pin == "000000" { "111111" } else { "000000" };
        for _ in 0..6 {
            assert!(matches!(auth.pair(ip(66), wrong, "x"), Err(PairError::BadPin { .. })));
        }
        assert_eq!(auth.pair(ip(66), &pin, "x").unwrap_err(), PairError::BadPin { tries_left: 0 });
        assert_eq!(auth.pair(ip(7), wrong, "x").unwrap_err(), PairError::BadPin { tries_left: 4 }, "counted per address");
        assert!(auth.pair(ip(7), &pin, "Phone").is_ok());

        let pin = auth.open_pairing().pin;
        let wrong = if pin == "000000" { "111111" } else { "000000" };
        // Four tries per address, so the 20th comes from one that still has a try of its own.
        for n in 0..19u8 {
            let r = auth.pair(ip(100 + n / 4), wrong, "x");
            assert!(matches!(r, Err(PairError::BadPin { .. })));
            if n == 18 {
                assert_eq!(r.unwrap_err(), PairError::BadPin { tries_left: 1 }, "its own 2 left, but only 1 in all");
            }
            if n == 16 {
                assert_eq!(auth.pairing().unwrap().tries_left, 3, "never more than are left in all");
            }
        }
        assert_eq!(auth.pair(ip(104), wrong, "x").unwrap_err(), PairError::Closed, "the 20th bad try says closed, not tries left");
        assert!(auth.pairing().is_none());
        assert_eq!(auth.pair(ip(9), &pin, "x").unwrap_err(), PairError::Closed, "20 guesses per window at most");
    }

    #[test]
    fn write_failures_pair_keeps_the_pin_touch_is_harmless_revoke_still_cuts_off() {
        let dir = temp_dir("auth");
        let auth = Auth::open(&dir).unwrap();
        let (token, dev) = auth.pair(LAN, &auth.open_pairing().pin, "Phone").unwrap();
        // A folder in the file's place makes every later replace fail.
        fs::remove_file(dir.join("tokens.json")).unwrap();
        fs::create_dir(dir.join("tokens.json")).unwrap();
        fs::write(dir.join("tokens.json").join("x"), "").unwrap();

        let pin = auth.open_pairing().pin;
        assert_eq!(auth.pair(LAN, &pin, "Tablet").unwrap_err(), PairError::Failed);
        assert_eq!(auth.devices().len(), 1, "not published when the save failed");
        assert!(auth.pairing().is_some(), "the PIN stays valid for another try");

        auth.advance(5 * 60 * 1000);
        auth.touch(&dev.id);
        assert!(auth.verify(&token).is_some());
        assert!(auth.revoke(&dev.id).is_err());
        assert!(auth.verify(&token).is_none());
        assert!(!auth.is_paired(&dev.id));
        assert_eq!(auth.revoke(&dev.id), Ok(false), "already gone");

        fs::remove_dir_all(dir.join("tokens.json")).unwrap();
        let (_, tablet) = auth.pair(LAN, &auth.open_pairing().pin, "Tablet").unwrap();
        assert_eq!(auth.revoke(&tablet.id), Ok(true));
    }

    #[test]
    fn a_revoke_and_a_pairing_at_once_both_reach_the_file() {
        let dir = temp_dir("auth");
        let auth = std::sync::Arc::new(Auth::open(&dir).unwrap());
        for _ in 0..20 {
            let (_, old) = auth.pair(LAN, &auth.open_pairing().pin, "Old").unwrap();
            let pin = auth.open_pairing().pin;
            let a = auth.clone();
            let t = std::thread::spawn(move || a.revoke(&old.id));
            auth.pair(LAN, &pin, "New").unwrap();
            assert_eq!(t.join().unwrap(), Ok(true));
            let on_disk: Vec<String> = Auth::open(&dir).unwrap().devices().into_iter().map(|d| d.id).collect();
            assert_eq!(on_disk, auth.devices().into_iter().map(|d| d.id).collect::<Vec<_>>());
        }
    }

    #[test]
    fn corrupt_token_file_fails_the_open() {
        let dir = temp_dir("auth");
        fs::write(dir.join("tokens.json"), "{ nope").unwrap();
        assert!(Auth::open(&dir).is_err());
    }
}
