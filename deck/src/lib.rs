//! Lumora Deck host: turns a phone or tablet on the home network into a
//! button deck for this PC. It serves the web client in `deck/web`, pairs
//! devices with a PIN, and runs the action behind each button.
//!
//! It runs as its own process (`lumora --deck-host`), never as administrator,
//! and is started and controlled by the Lumora app over `control`. Design,
//! wire protocol and file owners: `docs/DECK.md`.

pub mod adapter;
pub mod control;
pub mod errors;
pub mod services;

pub mod actions;
pub mod assets;
pub mod auth;
pub mod host;
pub mod http;
pub mod keys;
pub mod store;
pub mod validate;
pub mod ws;

pub mod apps;
pub mod photos;
pub mod weather;

/// Pure helpers for the Unix adapter (argument builders, .desktop parsing). Compiled everywhere so its tests run on any OS.
pub mod unix_tools;

#[cfg_attr(windows, path = "platform/windows.rs")]
#[cfg_attr(not(windows), path = "platform/unix.rs")]
pub mod platform;

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Everything the host is told at start. Built by `host_main` from the
/// command line and environment; tests build it by hand.
#[derive(Clone)]
pub struct HostOptions {
    /// Bind here and skip the network trust check (development and tests). None = ask the adapter.
    pub bind: Option<IpAddr>,
    /// 0 = any free port (tests).
    pub port: u16,
    /// Deck config, device list, photo secret. Created if missing, owner-only.
    pub data_dir: PathBuf,
    /// Photo mode folder; None = the adapter's Pictures folder.
    pub photos_dir: Option<PathBuf>,
    /// The Lumora app's control socket and the shared secret. None = standalone (development):
    /// no Lumora commands, settings come from these options only.
    pub control: Option<(SocketAddr, String)>,
    /// Open a pairing window at start and print the PIN through `log` (standalone only).
    pub pair_at_start: bool,
    /// Actions, Lumora commands included, are logged and answered Ok; nothing reaches the PC or the app.
    pub dry_run: bool,
    /// Invent a `live` reading every second (standalone development only).
    pub fake_live: bool,
    pub log: fn(&str),
}

/// What the host runs on. Real ones are wired in `host_main`; tests pass fakes.
#[derive(Clone)]
pub struct HostDeps {
    pub adapter: Arc<dyn adapter::Adapter>,
    pub catalog: Arc<dyn services::Catalog>,
    pub photos: Arc<dyn services::PhotoIndex>,
    pub weather: Arc<dyn services::WeatherSource>,
}

/// Entry point for `lumora --deck-host <args>`; `args` is everything after the flag.
/// `--control <ip:port>` plus the key as `--key <hex>` (or in `LUMORA_DECK_KEY`) when started by the Lumora app, or
/// `--standalone [--pair]` for development (environment switches in docs/DECK.md).
/// Returns the process exit code.
pub fn host_main(args: &[String]) -> i32 {
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let key = control_key(env(KEY_ENV), arg("--key"));
    // Apps the host launches must not inherit the key. Sound here: this runs first in main, before any thread exists.
    std::env::remove_var(KEY_ENV);
    let standalone = args.iter().any(|a| a == "--standalone");
    // A host stuck in its start (e.g. on an unreachable profile folder) would pile up with every retry of the app.
    if !standalone {
        std::thread::spawn(|| {
            if !handshake_in_time(&START_DONE, START_LIMIT) {
                // No log: writing host.log could hang on the very volume that hung the start.
                std::process::exit(4);
            }
        });
    }

    // Development may point everything at one throwaway folder.
    let dev_data = env("LUMORA_DECK_DATA").filter(|_| standalone).map(PathBuf::from);
    let (Some(data_dir), Some(cache_dir)) = (
        dev_data.clone().or_else(|| dirs::config_dir().map(|d| d.join("Lumora").join("deck"))),
        dev_data.map(|d| d.join("cache")).or_else(|| dirs::cache_dir().map(|d| d.join("Lumora").join("deck"))),
    ) else {
        eprintln!("Lumora Deck could not find your user folders.");
        return 1;
    };
    let _ = std::fs::create_dir_all(&cache_dir);
    let log_file = cache_dir.join("host.log");
    if std::fs::metadata(&log_file).is_ok_and(|m| m.len() > 256 * 1024) {
        let _ = std::fs::remove_file(&log_file);
    }
    let _ = LOG_FILE.set(log_file);

    // This process takes orders from phones, so it must never hold admin rights.
    if elevated() {
        log("Lumora Deck does not run as administrator.");
        return 3;
    }

    let mut opts = HostOptions {
        bind: None,
        port: control::DeckSettings::default().port,
        data_dir,
        photos_dir: None,
        control: None,
        pair_at_start: false,
        dry_run: env("LUMORA_DECK_DRY_RUN").is_some(),
        fake_live: false,
        log,
    };
    let mut stream = None;
    if standalone {
        opts.bind = env("LUMORA_DECK_HOST").and_then(|h| h.parse().ok());
        opts.port = env("LUMORA_DECK_PORT").and_then(|p| p.parse().ok()).unwrap_or(opts.port);
        opts.photos_dir = env("LUMORA_DECK_PHOTOS").map(PathBuf::from);
        opts.pair_at_start = args.iter().any(|a| a == "--pair");
        opts.fake_live = env("LUMORA_DECK_FAKE_LIVE").is_some();
    } else {
        let (Some(addr), Some(key)) = (arg("--control").and_then(|a| a.parse::<SocketAddr>().ok()), key) else {
            log("Lumora Deck is started by the Lumora app.");
            return 2;
        };
        if !addr.ip().is_loopback() {
            log("Lumora Deck only talks to the Lumora app on this PC.");
            return 2;
        }
        let settings = host::dial(&addr, &key).and_then(|s| first_settings(&s, &key).map(|set| (s, set)));
        let (s, settings) = match settings {
            Ok(v) => v,
            Err(e) => {
                log(&e);
                return 1;
            }
        };
        opts.port = settings.port;
        opts.photos_dir = settings.photos_dir.filter(|d| !d.is_empty()).map(PathBuf::from);
        opts.control = Some((addr, key));
        stream = Some(s);
    }

    let mut adapter = platform::new_adapter();
    if opts.dry_run {
        log("Dry run: actions are logged, nothing is sent to the PC.");
        adapter = Arc::new(adapter::DryRun { inner: adapter, log });
    }
    // Photo ids are keyed per run: phones ask for the list again when they reconnect.
    let mut secret = [0u8; 32];
    if getrandom::getrandom(&mut secret).is_err() {
        log("Lumora Deck could not get random numbers from the system.");
        return 1;
    }
    let photos_dir = opts.photos_dir.clone().or_else(|| adapter.pictures_dir()).unwrap_or_else(|| opts.data_dir.join("photos"));
    let deps = HostDeps {
        catalog: Arc::new(apps::AppCatalog::new(adapter.clone(), cache_dir.clone())),
        photos: Arc::new(photos::Photos::new(photos_dir, secret)),
        weather: Arc::new(weather::OpenMeteo::new(cache_dir)),
        adapter,
    };
    match stream {
        Some(s) => host::run_host_with(opts, deps, s),
        None => host::run_host(opts, deps),
    }
}

/// The app passes the control key here, not on the command line, which other users can read on Linux.
const KEY_ENV: &str = "LUMORA_DECK_KEY";

/// An explicit `--key` wins: the Explorer launch passes it, and the child inherits Explorer's environment, where a stale key may linger.
fn control_key(env: Option<String>, arg: Option<String>) -> Option<String> {
    arg.or(env)
}

/// Past this the host gives up so retries never leave stuck processes behind. Covers the app's 5 s Hello
/// wait, up to 5 s for its settings, and `Host::start_with` (data folder, and on a first run the app scan
/// for the starter deck, which can take seconds): 30 s leaves a slow healthy start room.
const START_LIMIT: Duration = Duration::from_secs(30);
/// Set once the host has started and logged it; a failed start reports and exits with the watchdog still armed.
pub(crate) static START_DONE: AtomicBool = AtomicBool::new(false);

/// Disarms the start watchdog.
pub(crate) fn start_done() {
    START_DONE.store(true, Ordering::SeqCst);
}

/// Waits up to `limit` for `done`; false = the start hung.
fn handshake_in_time(done: &AtomicBool, limit: Duration) -> bool {
    let deadline = std::time::Instant::now() + limit;
    while !done.load(Ordering::SeqCst) {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

static LOG_FILE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// The host has no window and usually no console, so its log also goes to a file in the cache folder.
fn log(msg: &str) {
    use std::io::Write;
    eprintln!("{msg}");
    if let Some(mut f) = LOG_FILE.get().and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok()) {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let _ = writeln!(f, "{secs} {msg}");
    }
}

/// The app sends its settings right after a good hello, with its proof of the key: whoever
/// answered on the control port without the key gets nothing done. Read byte by byte so
/// nothing after that line is swallowed; the host's own reader takes over next.
fn first_settings(stream: &std::net::TcpStream, key: &str) -> Result<control::DeckSettings, String> {
    use std::io::Read;
    let bad = || "The Lumora app did not send the deck settings.".to_string();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let (mut line, mut byte) = (Vec::new(), [0u8; 1]);
    let mut reader = stream;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() || line.len() > control::MAX_LINE {
            return Err(bad());
        }
        stream.set_read_timeout(Some(left)).map_err(|_| bad())?;
        match reader.read(&mut byte) {
            Ok(1) if byte[0] == b'\n' => break,
            Ok(1) => line.push(byte[0]),
            _ => return Err(bad()),
        }
    }
    stream.set_read_timeout(None).map_err(|_| bad())?;
    match serde_json::from_slice(&line) {
        Ok(control::ToHost::Settings { settings, proof }) if control::proof_ok(key, "app", &proof) => Ok(settings),
        Ok(control::ToHost::Settings { .. }) => Err("The control port did not answer as the Lumora app.".to_string()),
        _ => Err(bad()),
    }
}

/// Fails closed: if the question cannot be answered, the answer is yes.
#[cfg(windows)]
fn elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // SAFETY: the token handle is opened, read into a correctly sized struct, and closed here.
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return true;
        }
        let (mut e, mut n) = (TOKEN_ELEVATION::default(), 0u32);
        let ok = GetTokenInformation(token, TokenElevation, Some((&mut e as *mut TOKEN_ELEVATION).cast()), size_of::<TOKEN_ELEVATION>() as u32, &mut n).is_ok();
        let _ = CloseHandle(token);
        !ok || e.TokenIsElevated != 0
    }
}

#[cfg(unix)]
fn elevated() -> bool {
    // SAFETY: geteuid has no arguments and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(test)]
mod tests {
    #[test]
    fn control_key_prefers_the_argument() {
        let k = |s: &str| Some(s.to_string());
        assert_eq!(super::control_key(k("env"), k("arg")), k("arg"));
        assert_eq!(super::control_key(k("env"), None), k("env"));
        assert_eq!(super::control_key(None, None), None);
    }

    #[test]
    fn first_settings_needs_the_app_proof() {
        use crate::control::{proof, DeckSettings, ToHost};
        use std::io::Write;
        let key = "k".repeat(64);
        let try_with = |p: Option<String>| {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let host = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
            let mut app = l.accept().unwrap().0;
            let settings = DeckSettings { port: 9000, ..DeckSettings::default() };
            let mut line = match p {
                Some(proof) => serde_json::to_vec(&ToHost::Settings { settings, proof }).unwrap(),
                None => serde_json::to_vec(&serde_json::json!({ "t": "settings", "settings": settings })).unwrap(),
            };
            line.push(b'\n');
            app.write_all(&line).unwrap();
            super::first_settings(&host, &key).map(|s| s.port)
        };
        assert_eq!(try_with(Some(proof(&key, "app"))), Ok(9000));
        assert!(try_with(None).is_err(), "no proof");
        assert!(try_with(Some(proof(&key, "host"))).is_err(), "the host's own proof echoed back");
        assert!(try_with(Some(proof(&"x".repeat(64), "app"))).is_err(), "another key");
    }

    #[test]
    fn start_watchdog_gives_up_only_without_a_handshake() {
        use std::sync::atomic::AtomicBool;
        use std::time::Duration;
        assert!(!super::handshake_in_time(&AtomicBool::new(false), Duration::from_millis(100)));
        assert!(super::handshake_in_time(&AtomicBool::new(true), Duration::from_millis(100)));
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let d = done.clone();
        let t = std::thread::spawn(move || super::handshake_in_time(&d, Duration::from_secs(5)));
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(t.join().unwrap(), "a handshake that lands in time stops the watchdog");
    }
}
