//! The running host: ties store, auth, the listener and the phone protocol
//! together, watches the network, and talks to the Lumora app over the
//! control channel.
//!
//! Threads (std only):
//! - accept: one per listener; polls a non-blocking listener so a network
//!   change can stop it, and hands each socket to its own connection thread
//!   (`http::serve`, which becomes `ws::run_session` on upgrade).
//! - action worker: one for the whole host, so only one action runs at a time.
//! - watcher: re-checks the network every 30 s and rebinds on any change;
//!   also pushes weather every 15 minutes.
//! - control reader and status sender: only when a supervisor is attached.

use crate::adapter::NetworkStatus;
use crate::auth::Auth;
use crate::control::{Audio, AudioApp, AudioDevice, Device, FromHost, Hello, HostStatus, Live, LumoraCmd, ToHost, VolumeSet, VolumeTarget, MAX_LINE};
use crate::errors::{ActionError, ActionResult};
use crate::store::{make_private_dir, starter_config, Store, Validate};
use crate::validate::Config;
use crate::validate::{validate_config, ValidateOpts};
use crate::ws::{self, Job, SessionRef, VolumeQueue, WeatherWait};
use crate::{http, HostDeps, HostOptions};
use serde_json::json;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const MAX_CONNECTIONS: usize = 64;
/// Sockets from one address that have not finished their HTTP head or WebSocket login.
// A browser opens up to 6 connections at once to load the page, plus the WebSocket.
const MAX_UNADMITTED_PER_IP: usize = 12;
const MAX_PENDING_LOGINS: usize = 8;
/// One address may not hold more than half of the pre-login WebSocket slots.
const MAX_PENDING_LOGINS_PER_IP: usize = 4;
const NETWORK_CHECK: Duration = Duration::from_secs(30);
const WEATHER_EVERY: Duration = Duration::from_secs(15 * 60);
const LUMORA_WAIT: Duration = Duration::from_secs(5);
/// A volume change is a quick call in the app; a slower answer means it is busy, and the next change will follow.
const VOLUME_WAIT: Duration = Duration::from_secs(2);
/// How often the development feed (`LUMORA_DECK_FAKE_LIVE`) sends sound state, like the app.
const FAKE_AUDIO_TICK: Duration = Duration::from_millis(125);
/// A phone that logs in gets the latest `live` only if it is younger than this.
const LIVE_FRESH: Duration = Duration::from_secs(5);
/// After a settings restart the old host may still hold the port for a moment.
const BIND_RETRY: Duration = Duration::from_secs(3);

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// One bound address. Connection threads hold it and quit when `stop` is set.
pub(crate) struct Listen {
    pub host_header: String,
    pub origin: String,
    /// The PC's mDNS name with the port ("mypc.local:7777"), if it has a
    /// usable one. Its address follows the PC to a new IP, and the phone's
    /// pairing (kept per address) with it.
    pub name_host: Option<String>,
    ip: Ipv4Addr,
    port: u16,
    prefix: u8,
    iface: String,
    /// `Shared::generation` when this listener started.
    pub generation: u64,
    pub stop: AtomicBool,
}

impl Listen {
    /// The Host header names this listener: its IP or its .local name.
    pub fn host_ok(&self, host: &str) -> bool {
        host == self.host_header || self.name_host.as_deref() == Some(host)
    }

    /// Loopback, or inside the bound interface's IPv4 subnet.
    pub fn peer_allowed(&self, peer: IpAddr) -> bool {
        let peer = match peer {
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => IpAddr::V4(v4),
                None => return v6.is_loopback(),
            },
            v4 => v4,
        };
        let IpAddr::V4(p) = peer else { return false };
        if p.is_loopback() {
            return true;
        }
        // prefix 0 means "unknown", never "everyone".
        if self.prefix == 0 || self.ip.is_loopback() {
            return false;
        }
        let mask = u32::MAX << (32 - u32::from(self.prefix.min(32)));
        u32::from(p) & mask == u32::from(self.ip) & mask
    }
}

#[derive(Default)]
struct Admission {
    per_ip: HashMap<IpAddr, usize>,
    pending_logins: usize,
    logins_per_ip: HashMap<IpAddr, usize>,
}

/// Counts one socket against the connection caps until dropped.
pub(crate) struct AdmitGuard {
    shared: Arc<Shared>,
    pub ip: IpAddr,
    unadmitted: bool,
    pending_login: bool,
}

impl AdmitGuard {
    /// The head is in (plain request) or the login succeeded (WebSocket).
    pub fn done(&mut self) {
        let mut a = lock(&self.shared.admission);
        if std::mem::take(&mut self.unadmitted) {
            if let Some(n) = a.per_ip.get_mut(&self.ip) {
                *n -= 1;
                if *n == 0 {
                    a.per_ip.remove(&self.ip);
                }
            }
        }
        if std::mem::take(&mut self.pending_login) {
            a.pending_logins -= 1;
            if let Some(n) = a.logins_per_ip.get_mut(&self.ip) {
                *n -= 1;
                if *n == 0 {
                    a.logins_per_ip.remove(&self.ip);
                }
            }
        }
    }
    /// Takes a pre-login WebSocket slot; false when all are taken.
    pub fn start_login(&mut self) -> bool {
        let mut a = lock(&self.shared.admission);
        let mine = a.logins_per_ip.get(&self.ip).copied().unwrap_or(0);
        if a.pending_logins >= MAX_PENDING_LOGINS || mine >= MAX_PENDING_LOGINS_PER_IP {
            return false;
        }
        a.logins_per_ip.insert(self.ip, mine + 1);
        a.pending_logins += 1;
        self.pending_login = true;
        true
    }
}

impl Drop for AdmitGuard {
    fn drop(&mut self) {
        self.done();
        self.shared.conns.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(crate) struct LumoraState {
    pub cmds: Vec<String>,
    /// None until the supervisor has sent its scene list.
    pub scenes: Option<Vec<String>>,
}

impl LumoraState {
    pub fn message(&self) -> serde_json::Value {
        json!({ "t": "lumora", "cmds": self.cmds, "scenes": self.scenes.as_deref().unwrap_or(&[]) })
    }
}

pub(crate) fn live_is_fresh(age: Duration) -> bool {
    age < LIVE_FRESH
}

/// Invented readings for development (`LUMORA_DECK_FAKE_LIVE`): slow waves, always in range.
pub(crate) fn fake_live(tick: u64) -> Live {
    // Triangle wave between lo and hi, with an even period in ticks.
    let wave = |period: u64, lo: u64, hi: u64| {
        let (phase, half) = (tick % period, period / 2);
        lo + (hi - lo) * (if phase < half { phase } else { period - phase }) / half
    };
    Live {
        cpu: Some(wave(36, 8, 85) as u8),
        cpu_temp: Some(wave(62, 38, 82) as i16),
        gpu: Some(wave(54, 5, 95) as u8),
        gpu_temp: Some(wave(70, 35, 88) as i16),
        ram: Some(wave(210, 40, 75) as u8),
        fps: (tick / 20 % 3 == 1).then(|| wave(18, 48, 144) as u16),
        recording: tick / 25 % 3 == 1,
        replay: tick / 35 % 2 == 1,
        mic_muted: Some(tick / 20 % 3 == 2),
        overlay: tick / 30 % 2 == 1,
        power: Some(Live::POWER[(tick / 40 % 3) as usize].into()),
        scene: None,
        brightness: wave(300, 20, 100) as u8,
        effect: Live::EFFECTS[(tick / 30 % 4) as usize].into(),
    }
}

/// Invented sound state for development: levels the phone sets stick, meters move.
pub(crate) fn fake_audio() -> Audio {
    let app = |i: u8, name: &str, level: u8| AudioApp { id: format!("{:016x}", 0xa0 + u64::from(i)), name: name.into(), level, muted: false, active: true, peak: Some(0) };
    Audio {
        output: Some(AudioDevice { name: "Speakers".into(), level: 42, muted: false, peak: Some(0) }),
        mic: Some(AudioDevice { name: "Microphone".into(), level: 80, muted: false, peak: None }),
        apps: vec![app(1, "Spotify", 70), app(2, "Discord", 55), app(3, "Firefox", 100), app(4, "Game", 90), app(5, "System sounds", 100)],
        per_app: true,
        note: None,
    }
}

/// One tick of the fake meters: a slow beat per app, scaled by its level and mute, and the output follows the loudest.
fn fake_meters(a: &mut Audio, tick: u64) {
    for (i, app) in a.apps.iter_mut().enumerate() {
        let beat = [90u64, 35, 70, 20, 55, 15, 80, 40][((tick + i as u64 * 3) % 8) as usize];
        app.peak = Some(if app.muted || !app.active { 0 } else { (beat * u64::from(app.level) / 100) as u8 });
    }
    let loudest = a.apps.iter().filter_map(|x| x.peak).max().unwrap_or(0);
    if let Some(o) = &mut a.output {
        o.peak = Some(if o.muted { 0 } else { (u64::from(loudest) * u64::from(o.level) / 100) as u8 });
    }
}

/// Applies a checked change to the fake state (development only).
fn apply_fake(a: &mut Audio, set: &VolumeSet) {
    let dev = match set.target {
        VolumeTarget::Output => a.output.as_mut().map(|d| (&mut d.level, &mut d.muted)),
        VolumeTarget::Mic => a.mic.as_mut().map(|d| (&mut d.level, &mut d.muted)),
        VolumeTarget::App => a.apps.iter_mut().find(|x| Some(&x.id) == set.app.as_ref()).map(|x| (&mut x.level, &mut x.muted)),
    };
    if let Some((level, muted)) = dev {
        *level = set.level.unwrap_or(*level);
        *muted = set.muted.unwrap_or(*muted);
    }
}

#[derive(Default)]
pub(crate) struct Presses {
    pub per_device: HashMap<String, usize>,
    pub total: usize,
}

type Answer = (bool, Option<String>);

struct Control {
    writer: Mutex<TcpStream>,
    next_req: AtomicU64,
    /// Run requests waiting for the app's answer: (ok, message).
    waiting: Mutex<HashMap<u64, mpsc::Sender<Answer>>>,
}

#[derive(Default)]
struct Wake {
    stop: bool,
}

/// Everything the threads share.
pub(crate) struct Shared {
    /// Random per host run: /probe answers it, so a phone can tell that the
    /// .local name leads to the same PC as the address it came from.
    pub instance: String,
    pub log: fn(&str),
    pub deps: HostDeps,
    pub store: Store,
    pub auth: Auth,
    pub lumora: Arc<Mutex<LumoraState>>,
    /// Latest `live` message (JSON text) and when it arrived. Display data only.
    pub live: Mutex<Option<(Instant, String)>>,
    /// Latest sound state, its `audio` message, and when it arrived. Volume changes are checked against it.
    pub audio: Mutex<Option<(Instant, Audio, String)>>,
    /// Development only (`LUMORA_DECK_FAKE_LIVE`): the invented sound state that volume changes go to.
    fake_audio: Option<Mutex<Audio>>,
    /// Volume changes waiting to go to the app, one per target (`ws::volume_worker`).
    pub volume: (Mutex<VolumeQueue>, Condvar),
    pub sessions: Mutex<Vec<SessionRef>>,
    admission: Mutex<Admission>,
    conns: AtomicUsize,
    pub presses: Mutex<Presses>,
    pub jobs: mpsc::Sender<Job>,
    /// Bumped on every listener change; presses queued before it are dropped.
    pub generation: AtomicU64,
    pub stopping: AtomicBool,
    pub weather_wait: Mutex<WeatherWait>,
    dry_run: bool,
    listen: Mutex<Option<(Arc<Listen>, JoinHandle<()>)>>,
    /// state, reason, hint for HostStatus.
    blocked: Mutex<Option<(String, Option<String>)>>,
    bind: Option<IpAddr>,
    port: u16,
    control: Option<Control>,
    wake: (Mutex<Wake>, Condvar),
}

impl Shared {
    fn admit(self: &Arc<Self>, ip: IpAddr) -> Option<AdmitGuard> {
        let mut a = lock(&self.admission);
        let n = a.per_ip.get(&ip).copied().unwrap_or(0);
        if self.conns.load(Ordering::Relaxed) >= MAX_CONNECTIONS || n >= MAX_UNADMITTED_PER_IP {
            return None;
        }
        a.per_ip.insert(ip, n + 1);
        self.conns.fetch_add(1, Ordering::Relaxed);
        Some(AdmitGuard { shared: self.clone(), ip, unadmitted: true, pending_login: false })
    }

    pub fn broadcast(&self, msg: &str) {
        for s in lock(&self.sessions).iter() {
            s.push(msg.to_string());
        }
    }

    /// Clamps, remembers and pushes one `live` reading; each phone keeps only the newest (`SessionRef::push_live`).
    fn on_live(&self, live: Live) {
        let mut m = serde_json::to_value(live.clamped()).unwrap_or_default();
        m["t"] = "live".into();
        let m = m.to_string();
        *lock(&self.live) = Some((Instant::now(), m.clone()));
        for s in lock(&self.sessions).iter() {
            s.push_live(m.clone());
        }
    }

    /// Clamps, remembers and pushes one sound state; like `live`, each phone keeps only the newest.
    fn on_audio(&self, audio: Audio) {
        let audio = audio.clamped();
        let mut m = serde_json::to_value(&audio).unwrap_or_default();
        m["t"] = "audio".into();
        let m = m.to_string();
        *lock(&self.audio) = Some((Instant::now(), audio, m.clone()));
        for s in lock(&self.sessions).iter() {
            s.push_audio(m.clone());
        }
    }

    /// The latest sound state, if it is fresh enough to act on.
    pub fn fresh_audio(&self) -> Option<Audio> {
        lock(&self.audio).as_ref().filter(|(at, ..)| live_is_fresh(at.elapsed())).map(|(_, a, _)| a.clone())
    }

    /// Sends the current config to every session. Read under the sessions lock, which login holds
    /// while it sends its snapshot and registers, so each phone gets revisions in order and misses none.
    pub fn broadcast_config(&self) -> Arc<Config> {
        let sessions = lock(&self.sessions);
        let cfg = self.store.get();
        let msg = json!({ "t": "config", "config": *cfg }).to_string();
        for s in sessions.iter() {
            s.push(msg.clone());
        }
        cfg
    }

    fn url(&self) -> Option<String> {
        lock(&self.listen).as_ref().map(|(l, _)| l.origin.clone())
    }

    fn status(&self) -> HostStatus {
        let online: Vec<String> = lock(&self.sessions).iter().map(|s| s.device_id.clone()).collect();
        let blocked = lock(&self.blocked).clone();
        let url = self.url();
        let state = if url.is_some() { "running" } else if blocked.is_some() { "blocked" } else { "starting" };
        HostStatus {
            state: state.into(),
            url,
            reason: blocked.as_ref().map(|b| b.0.clone()),
            hint: blocked.and_then(|b| b.1),
            pairing: self.auth.pairing(),
            audio: !online.is_empty() && self.store.get().has_volume_widget(),
            devices: self
                .auth
                .devices()
                .into_iter()
                .map(|d| Device { online: online.contains(&d.id), id: d.id, name: d.name, paired_at: d.paired_at, last_seen: d.last_seen })
                .collect(),
        }
    }

    /// Stops the listener and everything that came in through it.
    fn drop_listener(&self) {
        let mut listen = lock(&self.listen);
        let Some((l, accept)) = listen.take() else { return };
        l.stop.store(true, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.auth.close_pairing();
        for s in lock(&self.sessions).iter() {
            s.close();
        }
        // Joined under the lock, so once `url()` says None the port is really closed.
        let _ = accept.join();
    }

    /// Where we should listen now, or why not.
    fn wanted(&self) -> Result<(Ipv4Addr, u8, String), (String, Option<String>)> {
        match self.bind {
            Some(IpAddr::V4(ip)) => {
                // An explicit address skips the trust check; the subnet is only known if the adapter reports the same address.
                let n = self.deps.adapter.network_status();
                Ok(if n.address == Some(ip) { (ip, n.prefix_len, n.iface) } else { (ip, 0, String::new()) })
            }
            Some(IpAddr::V6(_)) => Err(("Deck can only listen on an IPv4 address.".into(), None)),
            None => trusted(&self.deps.adapter.network_status()),
        }
    }

    fn check_network(self: &Arc<Self>) {
        let wanted = self.wanted();
        let current = lock(&self.listen).as_ref().map(|(l, _)| (l.ip, l.prefix, l.iface.clone(), l.port));
        match wanted {
            Ok((ip, prefix, iface)) => {
                if current.as_ref().is_some_and(|(i, p, f, _)| *i == ip && *p == prefix && *f == iface) {
                    return;
                }
                self.drop_listener();
                // Keep the port we got when the configured one is 0 (tests), so phones keep their address.
                let port = current.map(|c| c.3).filter(|_| self.port == 0).unwrap_or(self.port);
                match self.listen_on(ip, prefix, iface, port) {
                    Ok(()) => *lock(&self.blocked) = None,
                    Err(e) => {
                        (self.log)(&format!("could not listen on {ip}:{port}: {e}"));
                        *lock(&self.blocked) = Some(bind_failure(&e, ip, port));
                    }
                }
            }
            Err(why) => {
                self.drop_listener();
                *lock(&self.blocked) = Some(why);
            }
        }
    }

    fn listen_on(self: &Arc<Self>, ip: Ipv4Addr, prefix: u8, iface: String, port: u16) -> std::io::Result<()> {
        let until = Instant::now() + BIND_RETRY;
        let listener = loop {
            match TcpListener::bind((ip, port)) {
                Err(e) if e.kind() == ErrorKind::AddrInUse && Instant::now() < until => thread::sleep(Duration::from_millis(250)),
                r => break r?,
            }
        };
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let host_header = format!("{ip}:{port}");
        let generation = self.generation.load(Ordering::SeqCst);
        let name_host = local_name().map(|n| format!("{n}:{port}"));
        let l = Arc::new(Listen { origin: format!("http://{host_header}"), host_header, name_host, ip, port, prefix, iface, generation, stop: AtomicBool::new(false) });
        let (shared, l2) = (self.clone(), l.clone());
        let accept = thread::Builder::new().name("deck-accept".into()).spawn(move || accept_loop(shared, listener, l2))?;
        (self.log)(&format!("serving {}", l.origin));
        *lock(&self.listen) = Some((l, accept));
        Ok(())
    }

    fn request_stop(&self) {
        lock(&self.wake.0).stop = true;
        self.wake.1.notify_all();
        lock(&self.volume.0).stop = true;
        self.volume.1.notify_all();
    }

    fn send_control(&self, msg: &FromHost) -> std::io::Result<()> {
        let Some(c) = &self.control else { return Ok(()) };
        let mut line = serde_json::to_vec(msg).map_err(std::io::Error::other)?;
        line.push(b'\n');
        lock(&c.writer).write_all(&line)
    }

    /// Sends one Lumora command to the app and waits for its answer, which
    /// means "submitted", not "done".
    pub fn run_lumora(&self, cmd: LumoraCmd) -> ActionResult {
        let unavailable = || ActionError::new("unavailable", "Lumora is not running this feature on this PC.");
        let name = serde_json::to_value(&cmd).ok().and_then(|v| v.get("cmd")?.as_str().map(String::from)).unwrap_or_default();
        let Some(c) = &self.control else { return Err(unavailable()) };
        if !lock(&self.lumora).cmds.contains(&name) {
            return Err(unavailable());
        }
        if self.dry_run {
            (self.log)(&format!("dry run: lumora {name}"));
            return Ok(());
        }
        answered(self.ask(c, |req| FromHost::Run { req, cmd }, LUMORA_WAIT))
    }

    /// Sends one checked volume change to the app (or the development fake) and waits for its answer.
    pub fn run_volume(&self, set: VolumeSet) -> ActionResult {
        if let Some(fake) = &self.fake_audio {
            apply_fake(&mut lock(fake), &set);
            return Ok(());
        }
        let Some(c) = &self.control else { return Err(ActionError::new("unavailable", "Volume needs Lumora running on this PC.")) };
        if self.dry_run {
            (self.log)(&format!("dry run: volume {:?}", set.target));
            return Ok(());
        }
        answered(self.ask(c, |req| FromHost::Volume { req, set }, VOLUME_WAIT))
    }

    /// One request to the app; None when it could not be sent or no answer came within `wait`.
    fn ask(&self, c: &Control, msg: impl FnOnce(u64) -> FromHost, wait: Duration) -> Option<Answer> {
        let req = c.next_req.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        lock(&c.waiting).insert(req, tx);
        let answer = match self.send_control(&msg(req)) {
            Ok(()) => rx.recv_timeout(wait).ok(),
            Err(_) => None,
        };
        lock(&c.waiting).remove(&req);
        answer
    }

    fn on_control(&self, msg: ToHost) {
        match msg {
            // shortcut: port and photo folder changes take effect when the app restarts the host.
            ToHost::Settings { .. } => {}
            ToHost::Lumora { cmds, scenes } => {
                let mut l = lock(&self.lumora);
                l.cmds = cmds;
                l.scenes = Some(scenes);
                let m = l.message().to_string();
                drop(l);
                self.broadcast(&m);
            }
            ToHost::Live { live } => self.on_live(live),
            ToHost::Audio { audio } => self.on_audio(audio),
            ToHost::OpenPairing => {
                self.auth.open_pairing();
            }
            ToHost::ClosePairing => self.auth.close_pairing(),
            ToHost::Revoke { id } => {
                // Sessions and queued presses of the device stop on their own once it is gone from auth.
                if let Err(e) = self.auth.revoke(&id) {
                    (self.log)(&e);
                }
            }
            ToHost::Ran { req, ok, message } => {
                if let Some(c) = &self.control {
                    if let Some(tx) = lock(&c.waiting).remove(&req) {
                        let _ = tx.send((ok, message));
                    }
                }
            }
            ToHost::Stop => self.request_stop(),
        }
    }
}

fn answered(answer: Option<Answer>) -> ActionResult {
    match answer {
        Some((true, _)) => Ok(()),
        Some((false, msg)) => Err(ActionError::failed(msg.filter(|m| !m.is_empty()).unwrap_or_else(|| "Lumora could not do that.".into()))),
        None => Err(ActionError::new("timeout", "Lumora did not answer in time.").hint("Check that Lumora is running.")),
    }
}

/// The adapter's network, if Deck may be served on it.
fn trusted(n: &NetworkStatus) -> Result<(Ipv4Addr, u8, String), (String, Option<String>)> {
    match n.address {
        _ if !n.ok => Err((n.reason.clone().unwrap_or_else(|| "This network is not trusted.".into()), n.hint.clone())),
        Some(ip) if n.prefix_len > 0 && n.prefix_len <= 32 => Ok((ip, n.prefix_len, n.iface.clone())),
        _ => Err(("Lumora could not work out this network's address range.".into(), Some("Check the network connection and try again.".into()))),
    }
}

fn accept_loop(shared: Arc<Shared>, listener: TcpListener, listen: Arc<Listen>) {
    while !listen.stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                let _ = stream.set_nonblocking(false);
                let Some(guard) = shared.admit(peer.ip()) else {
                    http::busy(stream);
                    continue;
                };
                let (s, l) = (shared.clone(), listen.clone());
                // If the spawn fails the closure and its guard are dropped, which frees the slot.
                let _ = thread::Builder::new().name("deck-conn".into()).spawn(move || {
                    // One bug must not take the host down: a panic ends only this connection.
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| http::serve(&s, &l, stream, peer, guard)));
                });
            }
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Dials the app and says hello, all within 5 seconds.
pub fn dial(addr: &SocketAddr, key: &str) -> Result<TcpStream, String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let fail = |e: std::io::Error| format!("Could not reach the Lumora app: {e}");
    let s = TcpStream::connect_timeout(addr, Duration::from_secs(5)).map_err(fail)?;
    let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
    s.set_write_timeout(Some(left)).map_err(fail)?;
    let mut line = serde_json::to_vec(&Hello { proof: crate::control::proof(key, "host"), pid: std::process::id() }).map_err(|e| e.to_string())?;
    line.push(b'\n');
    (&s).write_all(&line).map_err(fail)?;
    s.set_write_timeout(Some(Duration::from_secs(5))).map_err(fail)?;
    Ok(s)
}

/// Reads app messages until the connection closes or sends something it
/// should not; either way the host then stops.
fn control_reader(shared: Arc<Shared>, stream: TcpStream) {
    let mut r = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        line.clear();
        // Bounded before allocating: a line longer than MAX_LINE is a protocol error.
        match (&mut r).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut line) {
            Ok(n) if n > 0 && line.last() == Some(&b'\n') => {}
            _ => break,
        }
        match serde_json::from_slice::<ToHost>(&line) {
            Ok(ToHost::Stop) => break,
            Ok(msg) => shared.on_control(msg),
            Err(_) => {
                (shared.log)("the Lumora app sent a message the host does not understand");
                break;
            }
        }
    }
    shared.request_stop();
}

/// Sends HostStatus whenever it changes (the pairing countdown changes it every second).
fn status_sender(shared: Arc<Shared>) {
    let mut last: Option<HostStatus> = None;
    while !shared.stopping.load(Ordering::SeqCst) {
        let now = shared.status();
        if last.as_ref() != Some(&now) {
            if shared.send_control(&FromHost::Status { status: now.clone() }).is_err() {
                break;
            }
            last = Some(now);
        }
        thread::sleep(Duration::from_millis(200));
    }
}

fn watcher(shared: Arc<Shared>) {
    let mut weather_at = Instant::now();
    loop {
        let w = lock(&shared.wake.0);
        let (w, _) = shared.wake.1.wait_timeout_while(w, NETWORK_CHECK, |w| !w.stop).unwrap_or_else(|p| p.into_inner());
        if w.stop {
            break;
        }
        drop(w);
        shared.check_network();
        if weather_at.elapsed() >= WEATHER_EVERY {
            weather_at = Instant::now();
            if !lock(&shared.sessions).is_empty() {
                ws::push_weather(&shared, None);
            }
        }
    }
    shared.stopping.store(true, Ordering::SeqCst);
    shared.drop_listener();
}

/// Development only: feeds `fake_live` once a second and the fake sound state 8 times a second,
/// through the same paths as the app's, until the host stops.
fn fake_live_feed(shared: Arc<Shared>) {
    for tick in 0u64.. {
        if tick % 8 == 0 {
            shared.on_live(fake_live(tick / 8));
        }
        if let Some(fake) = &shared.fake_audio {
            let mut a = lock(fake);
            fake_meters(&mut a, tick);
            let a = a.clone();
            shared.on_audio(a);
        }
        let w = lock(&shared.wake.0);
        let (w, _) = shared.wake.1.wait_timeout_while(w, FAKE_AUDIO_TICK, |w| !w.stop).unwrap_or_else(|p| p.into_inner());
        if w.stop {
            break;
        }
    }
}

/// Only AddrInUse means another app has the port; right after wake the address may simply not be there yet.
/// The PC's mDNS name ("mypc.local"), as macOS, Windows and avahi announce
/// it. Only a plain DNS label is used. Whether a phone can reach it is for
/// the phone to find out (/probe); this only names it.
fn local_name() -> Option<String> {
    if cfg!(test) {
        return Some("lumora-test.local".into());
    }
    let raw = if cfg!(target_os = "macos") {
        let out = std::process::Command::new("/usr/sbin/scutil").args(["--get", "LocalHostName"]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
        String::from_utf8(out.stdout).ok()?
    } else if cfg!(windows) {
        std::env::var("COMPUTERNAME").ok()?
    } else {
        std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?
    };
    mdns_label(&raw).map(|l| format!("{l}.local"))
}

/// The first label of a host name, lower case, if it is a valid DNS label.
fn mdns_label(raw: &str) -> Option<String> {
    let label = raw.trim().split('.').next()?.to_ascii_lowercase();
    let ok = (1..=63).contains(&label.len())
        && label.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label != "localhost";
    ok.then_some(label)
}

fn bind_failure(e: &std::io::Error, ip: Ipv4Addr, port: u16) -> (String, Option<String>) {
    if e.kind() == ErrorKind::AddrInUse {
        (format!("Port {port} is in use by another app."), Some("Pick another port in the Deck tab, or close the other app.".into()))
    } else {
        (format!("Deck could not listen on {ip}:{port}."), Some("Deck tries again by itself; check that this PC is connected to the network.".into()))
    }
}

/// Well inside the 30 s start watchdog, so a slow first-run scan cannot keep Deck from ever starting.
const STARTER_SCAN_LIMIT: Duration = Duration::from_secs(10);

/// Installed apps for the starter deck, or none if the scan fails or takes longer than `limit`.
/// A late scan only finishes into a dropped channel: the config is written by the caller alone.
fn starter_apps(catalog: &Arc<dyn crate::services::Catalog>, limit: Duration) -> Vec<crate::adapter::AppEntry> {
    let (tx, rx) = mpsc::channel();
    let c = catalog.clone();
    let scan = move || {
        let apps = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.list(false))).ok().and_then(Result::ok);
        let _ = tx.send(apps.unwrap_or_default());
    };
    if thread::Builder::new().name("deck-starter-scan".into()).spawn(scan).is_err() {
        return Vec::new();
    }
    rx.recv_timeout(limit).unwrap_or_default()
}

/// A running host. Tests drive it directly; `run_host` wraps it for the binary.
pub struct Host {
    shared: Arc<Shared>,
    control: Option<TcpStream>,
    threads: Vec<JoinHandle<()>>,
}

impl Host {
    pub fn start(opts: HostOptions, deps: HostDeps) -> Result<Host, String> {
        let control = match &opts.control {
            // Dialling here skips the app-proof check `host_main` does (`first_settings`), so only tests may.
            #[cfg(test)]
            Some((addr, key)) => Some(dial(addr, key)?),
            #[cfg(not(test))]
            Some(_) => return Err("Use run_host_with: the app's proof must be checked first.".into()),
            None => None,
        };
        Self::start_with(opts, deps, control)
    }

    /// As `start`, with the connection to the app already made and greeted
    /// (`host_main` reads the first settings from it before building `deps`).
    pub fn start_with(opts: HostOptions, deps: HostDeps, control_stream: Option<TcpStream>) -> Result<Host, String> {
        make_private_dir(&opts.data_dir).map_err(|e| format!("Could not create the deck data folder: {e}"))?;
        let lumora = Arc::new(Mutex::new(LumoraState::default()));
        let validate: Validate = {
            let (catalog, lumora) = (deps.catalog.clone(), lumora.clone());
            Box::new(move |raw, loading, previous| {
                // Scenes are checked on save only, against the list the app last sent.
                let scenes = if loading { None } else { lock(&lumora).scenes.clone() };
                validate_config(raw, &ValidateOpts { has_app: &|id| catalog.has(id), allow_missing_apps: loading, previous, lumora_scenes: scenes.as_deref() })
            })
        };
        let catalog = deps.catalog.clone();
        let store = Store::open(&opts.data_dir, validate, &|| starter_config(&starter_apps(&catalog, STARTER_SCAN_LIMIT)))
            .map_err(|e| match e.to_string() {
                // Its own reason: the config was readable, the copy of it was not writable.
                e if e.starts_with(crate::store::ARCHIVE_FAILED) => e,
                e => format!("Could not read the deck config: {e}"),
            })?;
        if store.recovered() {
            (opts.log)("Your deck could not be read, so it was restored from the backup copy (config.backup.json).");
        }
        let auth = Auth::open(&opts.data_dir).map_err(|e| format!("Could not read the device list: {e}"))?;
        let control = match &control_stream {
            Some(s) => Some(Control {
                writer: Mutex::new(s.try_clone().map_err(|e| e.to_string())?),
                next_req: AtomicU64::new(1),
                waiting: Mutex::new(HashMap::new()),
            }),
            None => None,
        };
        let (jobs, jobs_rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            instance: crate::store::random_hex(8).map_err(|e| format!("Deck could not start: {e}"))?,
            log: opts.log,
            deps,
            store,
            auth,
            lumora,
            live: Mutex::new(None),
            audio: Mutex::new(None),
            fake_audio: opts.fake_live.then(|| Mutex::new(fake_audio())),
            volume: (Mutex::new(VolumeQueue::default()), Condvar::new()),
            sessions: Mutex::new(Vec::new()),
            admission: Mutex::new(Admission::default()),
            conns: AtomicUsize::new(0),
            presses: Mutex::new(Presses::default()),
            jobs,
            generation: AtomicU64::new(0),
            stopping: AtomicBool::new(false),
            weather_wait: Mutex::new(WeatherWait::default()),
            dry_run: opts.dry_run,
            listen: Mutex::new(None),
            blocked: Mutex::new(None),
            bind: opts.bind,
            port: opts.port,
            control,
            wake: (Mutex::new(Wake::default()), Condvar::new()),
        });
        shared.check_network();
        let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| thread::Builder::new().name(name.into()).spawn(f).map_err(|e| e.to_string());
        let mut threads = Vec::new();
        let s = shared.clone();
        // Detached on stop: an action stuck in the adapter must not hang shutdown.
        spawn("deck-actions", Box::new(move || ws::action_worker(s, jobs_rx)))?;
        let s = shared.clone();
        threads.push(spawn("deck-volume", Box::new(move || ws::volume_worker(s)))?);
        let s = shared.clone();
        threads.push(spawn("deck-watch", Box::new(move || watcher(s)))?);
        if opts.fake_live {
            let s = shared.clone();
            threads.push(spawn("deck-fake-live", Box::new(move || fake_live_feed(s)))?);
        }
        if let Some(stream) = &control_stream {
            let (s, r) = (shared.clone(), stream.try_clone().map_err(|e| e.to_string())?);
            threads.push(spawn("deck-control", Box::new(move || control_reader(s, r)))?);
            let s = shared.clone();
            threads.push(spawn("deck-status", Box::new(move || status_sender(s)))?);
        } else if opts.pair_at_start {
            (opts.log)(&format!("Pairing is open for 2 minutes. Enter this PIN on the device: {}", shared.auth.open_pairing().pin));
        }
        Ok(Host { shared, control: control_stream, threads })
    }

    pub fn url(&self) -> Option<String> {
        self.shared.url()
    }

    pub fn auth(&self) -> &Auth {
        &self.shared.auth
    }

    /// Blocks until the app says stop or the control connection closes.
    fn wait(&self) {
        let w = lock(&self.shared.wake.0);
        drop(self.shared.wake.1.wait_while(w, |w| !w.stop));
    }

    pub fn stop(mut self) {
        self.shared.request_stop();
        let _ = self.shared.jobs.send(Job::Stop);
        if let Some(c) = self.control.take() {
            let _ = c.shutdown(Shutdown::Both);
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        self.shared.stopping.store(true, Ordering::SeqCst);
        self.shared.drop_listener();
    }
}

/// Starts the host and blocks until it is told to stop or the control
/// connection closes. Returns the process exit code.
pub fn run_host(opts: HostOptions, deps: HostDeps) -> i32 {
    let log = opts.log;
    run(log, Host::start(opts, deps))
}

/// As `run_host`, on a connection to the app that `dial` already made.
pub fn run_host_with(opts: HostOptions, deps: HostDeps, control: TcpStream) -> i32 {
    let log = opts.log;
    let mut tell = control.try_clone().ok();
    // The watchdog stays armed through the failure report below: a stalled write must not leave a stuck host.
    let host = Host::start_with(opts, deps, Some(control));
    if let (Err(e), Some(w)) = (&host, tell.as_mut()) {
        // The app would otherwise only see the process exit; the full error still goes to the log.
        if let Ok(mut line) = serde_json::to_vec(&FromHost::Status { status: start_failure(e) }) {
            line.push(b'\n');
            let _ = w.write_all(&line);
        }
        // Closing with the app's messages unread can send a reset that discards the status: finish
        // our side, then drain until the app closes or a second passes.
        let _ = w.shutdown(std::net::Shutdown::Write);
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut buf = [0u8; 4096];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || w.set_read_timeout(Some(left)).is_err() || !matches!(w.read(&mut buf), Ok(n) if n > 0) {
                break;
            }
        }
    }
    run(log, host)
}

/// "Could not read the device list: <OS detail>" becomes a short reason; the detail stays in host.log.
fn start_failure(e: &str) -> HostStatus {
    let reason = e.split(": ").next().unwrap_or(e).trim_end_matches('.');
    HostStatus {
        state: "blocked".into(),
        reason: Some(format!("Deck could not start. {reason}.")),
        hint: Some("The details are in host.log in Lumora's cache folder.".into()),
        ..HostStatus::default()
    }
}

fn run(log: fn(&str), host: Result<Host, String>) -> i32 {
    match host {
        Ok(host) => {
            if let Some(url) = host.url() {
                log(&format!("Lumora Deck is running. Open this on your phone or tablet: {url}"));
            }
            // Disarmed only now: the start and its log are done, normal operation begins.
            crate::start_done();
            host.wait();
            host.stop();
            0
        }
        Err(e) => {
            log(&e);
            1
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::adapter::{AppEntry, FakeAdapter};
    use crate::services::{fake, PhotoFile};
    use crate::store::tests::temp_dir;
    use serde_json::Value;
    use tungstenite::client::IntoClientRequest;
    use tungstenite::protocol::{frame::coding::CloseCode, Message, WebSocket};

    pub const APP: &str = "app_aaaaaaaaaaaaaaaaaaaaaaaa";
    pub const PHOTO_ID: &str = "ffffffffffffffffffffffffffffffff";

    pub static LOGS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    fn log(m: &str) {
        lock(&LOGS).push(m.to_string());
    }

    pub struct Ctx {
        pub host: Option<Host>,
        pub adapter: Arc<FakeAdapter>,
        pub port: u16,
        pub token: String,
    }

    impl Ctx {
        pub fn host(&self) -> &Host {
            self.host.as_ref().unwrap()
        }
        pub fn origin(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }
    }

    impl Drop for Ctx {
        fn drop(&mut self) {
            if let Some(h) = self.host.take() {
                h.stop();
            }
        }
    }

    pub fn deps(adapter: Arc<FakeAdapter>, dir: &std::path::Path) -> HostDeps {
        let app = AppEntry { app_id: APP.into(), name: "Thing".into(), launch: String::new(), icon: String::new() };
        std::fs::write(dir.join("photo.jpg"), "jpegbytes").unwrap();
        let photo = PhotoFile { path: dir.join("photo.jpg"), content_type: "image/jpeg", size: 9 };
        HostDeps {
            adapter,
            catalog: Arc::new(fake::Apps(vec![app])),
            photos: Arc::new(fake::Photos(vec![(PHOTO_ID.into(), photo)])),
            weather: Arc::new(fake::Weather(Some(json!({ "place": "Here", "temp": 20 })))),
        }
    }

    pub fn opts(dir: &std::path::Path, control: Option<(SocketAddr, String)>) -> HostOptions {
        HostOptions {
            bind: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            port: 0,
            data_dir: dir.join("data"),
            photos_dir: None,
            control,
            pair_at_start: false,
            dry_run: false,
            fake_live: false,
            log,
        }
    }

    /// A host on 127.0.0.1 with one paired device ("Phone") and a deck holding `b_mediaplay`.
    pub fn setup_with(adapter: FakeAdapter, control: Option<(SocketAddr, String)>) -> Ctx {
        setup_full(adapter, control, false)
    }

    fn setup_full(adapter: FakeAdapter, control: Option<(SocketAddr, String)>, dry_run: bool) -> Ctx {
        let dir = temp_dir("host");
        std::fs::create_dir_all(dir.join("data")).unwrap();
        let cfg = json!({ "revision": 1, "weather": { "city": "Here" }, "buttons": [{ "id": "b_mediaplay", "action": { "type": "media", "key": "playpause" } }] });
        std::fs::write(dir.join("data").join("config.json"), cfg.to_string()).unwrap();
        let adapter = Arc::new(adapter);
        let host = Host::start(HostOptions { dry_run, ..opts(&dir, control) }, deps(adapter.clone(), &dir)).unwrap();
        let port = host.url().unwrap().rsplit(':').next().unwrap().parse().unwrap();
        let (token, _) = host.auth().pair(IpAddr::V4(Ipv4Addr::LOCALHOST), &host.auth().open_pairing().pin, "Phone").unwrap();
        Ctx { host: Some(host), adapter, port, token }
    }

    pub fn setup() -> Ctx {
        setup_with(FakeAdapter::default(), None)
    }

    /// Sends raw bytes and returns everything until the server closes.
    pub fn raw(port: u16, request: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(request.as_bytes()).unwrap();
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    }

    pub struct Resp {
        pub status: u16,
        pub head: String,
        pub body: String,
    }
    impl Resp {
        pub fn header(&self, name: &str) -> Option<String> {
            self.head.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
            })
        }
    }

    pub fn get(ctx: &Ctx, path: &str, extra: &[(&str, &str)]) -> Resp {
        let mut req = format!("GET {path} HTTP/1.1\r\n");
        if !extra.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
            req += &format!("Host: 127.0.0.1:{}\r\n", ctx.port);
        }
        for (k, v) in extra {
            req += &format!("{k}: {v}\r\n");
        }
        req += "\r\n";
        let text = raw(ctx.port, &req);
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let status = head.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        Resp { status, head: head.to_string(), body: body.to_string() }
    }

    /// A phone: a tungstenite client that buffers messages so tests can wait for one type.
    pub struct Phone {
        pub ws: WebSocket<TcpStream>,
        queue: Vec<Value>,
    }

    pub fn connect_with(ctx: &Ctx, origin: &str) -> Result<Phone, u16> {
        let stream = TcpStream::connect(("127.0.0.1", ctx.port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        let mut req = format!("ws://127.0.0.1:{}/ws", ctx.port).into_client_request().unwrap();
        req.headers_mut().insert("Origin", origin.parse().unwrap());
        match tungstenite::client::client(req, stream) {
            Ok((ws, _)) => Ok(Phone { ws, queue: Vec::new() }),
            Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r))) => Err(r.status().as_u16()),
            Err(e) => panic!("handshake: {e}"),
        }
    }

    pub fn connect(ctx: &Ctx) -> Phone {
        connect_with(ctx, &ctx.origin()).unwrap()
    }

    pub fn logged_in(ctx: &Ctx) -> Phone {
        let mut p = connect(ctx);
        p.send(json!({ "t": "hello", "token": ctx.token }));
        p.next("ready");
        p
    }

    impl Phone {
        pub fn send(&mut self, v: Value) {
            self.ws.send(Message::Text(v.to_string())).unwrap();
        }
        pub fn next(&mut self, t: &str) -> Value {
            if let Some(i) = self.queue.iter().position(|m| m["t"] == t) {
                return self.queue.remove(i);
            }
            loop {
                match self.ws.read() {
                    Ok(Message::Text(s)) => {
                        let m: Value = serde_json::from_str(&s).unwrap();
                        if m["t"] == t {
                            return m;
                        }
                        self.queue.push(m);
                    }
                    Ok(_) => {}
                    Err(e) => panic!("waiting for {t}: {e}"),
                }
            }
        }
        /// Reads until the server's close frame and returns its code (0 if the socket just died).
        pub fn closed(&mut self) -> u16 {
            loop {
                match self.ws.read() {
                    Ok(Message::Close(f)) => return f.map(|f| u16::from(f.code)).unwrap_or(0),
                    Ok(_) => {}
                    Err(_) => return 0,
                }
            }
        }
        pub fn close(mut self) {
            let _ = self.ws.close(Some(tungstenite::protocol::CloseFrame { code: CloseCode::Normal, reason: "".into() }));
            let _ = self.ws.flush();
        }
    }

    // ---- control channel ----

    struct Sup {
        r: BufReader<TcpStream>,
        w: TcpStream,
    }
    impl Sup {
        fn send(&mut self, m: &ToHost) {
            self.w.write_all(format!("{}\n", serde_json::to_string(m).unwrap()).as_bytes()).unwrap();
        }
        fn next(&mut self) -> FromHost {
            let mut line = String::new();
            self.r.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
        }
        fn status_until(&mut self, f: impl Fn(&HostStatus) -> bool) -> HostStatus {
            loop {
                if let FromHost::Status { status } = self.next() {
                    if f(&status) {
                        return status;
                    }
                }
            }
        }
    }

    fn with_supervisor() -> (Ctx, Sup) {
        with_supervisor_opts(false)
    }

    fn with_supervisor_opts(dry_run: bool) -> (Ctx, Sup) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let t = thread::spawn(move || l.accept().unwrap().0);
        let ctx = setup_full(FakeAdapter::default(), Some((addr, "k".repeat(64))), dry_run);
        let s = t.join().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        let mut sup = Sup { r: BufReader::new(s.try_clone().unwrap()), w: s };
        let mut hello = String::new();
        sup.r.read_line(&mut hello).unwrap();
        let hello: Hello = serde_json::from_str(&hello).unwrap();
        assert_eq!(hello.proof, crate::control::proof(&"k".repeat(64), "host"));
        assert_eq!(hello.pid, std::process::id());
        (ctx, sup)
    }

    #[test]
    fn control_status_pairing_revoke_and_lumora_round_trip() {
        let (ctx, mut sup) = with_supervisor();
        let s = sup.status_until(|s| s.state == "running" && s.devices.len() == 1);
        assert_eq!(s.url, Some(ctx.origin()));
        assert!(!s.devices[0].online);

        sup.send(&ToHost::OpenPairing);
        let s = sup.status_until(|s| s.pairing.is_some());
        assert_eq!(s.pairing.unwrap().tries_left, 5);
        sup.send(&ToHost::ClosePairing);
        sup.status_until(|s| s.pairing.is_none());

        sup.send(&ToHost::Lumora { cmds: vec!["save-replay".into(), "scene".into()], scenes: vec!["Night".into()] });
        let mut phone = logged_in(&ctx);
        assert_eq!(phone.next("lumora"), json!({ "t": "lumora", "cmds": ["save-replay", "scene"], "scenes": ["Night"] }));
        sup.status_until(|s| s.devices.first().is_some_and(|d| d.online));

        let cfg = phone.next("config")["config"].clone();
        let deck = json!({ "buttons": [
            { "id": "b_lumoraclip", "action": { "type": "lumora", "cmd": "save-replay" } },
            { "id": "b_lumoramic0", "action": { "type": "lumora", "cmd": "toggle-mic" } },
            { "id": "b_lumoranite", "action": { "type": "lumora", "cmd": "scene", "scene": "Night" } },
        ] });
        let bad = json!({ "buttons": [{ "id": "b_lumoraxxxx", "action": { "type": "lumora", "cmd": "scene", "scene": "Nope" } }] });
        phone.send(json!({ "t": "saveConfig", "req": 1, "rev": cfg["revision"], "config": bad }));
        assert_eq!(phone.next("error")["error"], "invalid", "scene names are checked against Lumora's list");
        phone.send(json!({ "t": "saveConfig", "req": 2, "rev": cfg["revision"], "config": deck }));
        let rev = phone.next("saved")["rev"].clone();

        phone.send(json!({ "t": "press", "req": 3, "id": "b_lumoraclip", "rev": rev }));
        let (req, cmd) = loop {
            if let FromHost::Run { req, cmd } = sup.next() {
                break (req, cmd);
            }
        };
        assert_eq!(cmd, LumoraCmd::SaveReplay);
        sup.send(&ToHost::Ran { req, ok: true, message: None });
        assert_eq!(phone.next("result"), json!({ "t": "result", "req": 3, "id": "b_lumoraclip", "ok": true }));

        phone.send(json!({ "t": "press", "req": 4, "id": "b_lumoramic0", "rev": rev }));
        assert_eq!(phone.next("result")["error"]["code"], "unavailable", "not in the app's command list");

        phone.send(json!({ "t": "press", "req": 5, "id": "b_lumoranite", "rev": rev }));
        let req = loop {
            if let FromHost::Run { req, cmd } = sup.next() {
                assert_eq!(cmd, LumoraCmd::Scene { scene: "Night".into() });
                break req;
            }
        };
        sup.send(&ToHost::Ran { req, ok: false, message: Some("No lights found.".into()) });
        let r = phone.next("result");
        assert_eq!((r["error"]["code"].as_str(), r["error"]["message"].as_str()), (Some("failed"), Some("No lights found.")));

        let id = ctx.host().auth().devices()[0].id.clone();
        sup.send(&ToHost::Revoke { id });
        assert_eq!(phone.closed(), 4003);
        sup.status_until(|s| s.devices.is_empty());
    }

    #[test]
    fn volume_widgets_get_audio_and_their_changes_reach_the_app() {
        let (ctx, mut sup) = with_supervisor();
        let mut phone = logged_in(&ctx);
        let cfg = phone.next("config")["config"].clone();
        assert!(!sup.status_until(|s| s.devices.first().is_some_and(|d| d.online)).audio, "no volume widget yet");
        let deck = json!({ "buttons": [
            { "id": "b_volmixer00", "size": "2x2", "action": { "type": "widget", "widget": "volume", "target": "mixer" } },
            { "id": "b_mediaplay", "action": { "type": "media", "key": "mute" } },
        ] });
        phone.send(json!({ "t": "saveConfig", "req": 1, "rev": cfg["revision"], "config": deck }));
        let rev = phone.next("saved")["rev"].clone();
        sup.status_until(|s| s.audio);

        let mut audio = fake_audio();
        audio.output.as_mut().unwrap().level = 250;
        let app = audio.apps[1].id.clone();
        sup.send(&ToHost::Audio { audio });
        let got = phone.next("audio");
        assert_eq!((got["output"]["level"].clone(), got["apps"][1]["id"].clone()), (json!(100), json!(app)), "clamped and forwarded");

        phone.send(json!({ "t": "set", "req": 2, "id": "b_volmixer00", "rev": rev, "app": app, "level": 30 }));
        let (req, set) = loop {
            if let FromHost::Volume { req, set } = sup.next() {
                break (req, set);
            }
        };
        assert_eq!(set, VolumeSet { target: VolumeTarget::App, app: Some(app.clone()), level: Some(30), muted: None });
        sup.send(&ToHost::Ran { req, ok: true, message: None });
        assert_eq!(phone.next("setResult"), json!({ "t": "setResult", "req": 2, "id": "b_volmixer00", "ok": true }));

        phone.send(json!({ "t": "set", "req": 3, "id": "b_mediaplay", "rev": rev, "muted": true }));
        assert_eq!(phone.next("setResult")["ok"], false, "not a widget");
        phone.send(json!({ "t": "set", "req": 4, "id": "b_volmixer00", "rev": rev, "app": "0123456789abcdef", "level": 5 }));
        assert_eq!(phone.next("setResult")["error"]["code"], "unavailable", "unknown app");
        phone.send(json!({ "t": "set", "req": 5, "id": "b_volmixer00", "rev": 0, "muted": true }));
        assert_eq!(phone.next("stale")["req"], 5);
        phone.send(json!({ "t": "set", "req": 6, "id": "b_volmixer00", "rev": rev, "muted": true }));
        let set = loop {
            if let FromHost::Volume { req, set } = sup.next() {
                sup.send(&ToHost::Ran { req, ok: false, message: Some("No speakers.".into()) });
                break set;
            }
        };
        assert_eq!(set.target, VolumeTarget::Output);
        assert_eq!(phone.next("setResult")["error"]["message"], "No speakers.");
    }

    #[test]
    fn standalone_volume_is_unavailable_and_fake_audio_takes_changes() {
        let ctx = setup();
        let set = VolumeSet { target: VolumeTarget::Output, app: None, level: Some(5), muted: None };
        assert_eq!(ctx.host().shared.run_volume(set.clone()).unwrap_err().code, "unavailable");
        let mut a = fake_audio();
        apply_fake(&mut a, &set);
        let first = a.apps[0].id.clone();
        apply_fake(&mut a, &VolumeSet { target: VolumeTarget::App, app: Some(first), level: None, muted: Some(true) });
        assert_eq!((a.output.as_ref().unwrap().level, a.apps[0].muted), (5, true));
        fake_meters(&mut a, 3);
        assert_eq!(a.apps[0].peak, Some(0), "a muted app is silent");
        assert_eq!(a.clone().clamped(), a, "fake state stays in range");
    }

    #[test]
    fn host_stops_when_the_control_connection_closes() {
        let (ctx, sup) = with_supervisor();
        let port = ctx.port;
        drop(sup);
        let t = Instant::now();
        while ctx.host().url().is_some() {
            assert!(t.elapsed() < Duration::from_secs(5), "still listening");
            thread::sleep(Duration::from_millis(20));
        }
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    }

    #[test]
    fn a_garbage_control_line_stops_the_host() {
        let (ctx, mut sup) = with_supervisor();
        sup.w.write_all(b"{\"t\":\"runShell\",\"cmd\":\"x\"}\n").unwrap();
        let t = Instant::now();
        while ctx.host().url().is_some() {
            assert!(t.elapsed() < Duration::from_secs(5), "still listening");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_revoked_phone_gets_no_live_after_the_revoke_end_to_end() {
    // The reading lands in the slot after the revoke, before the socket thread has noticed.
        let ctx = setup();
        let mut p = logged_in(&ctx);
        let id = ctx.host().auth().devices()[0].id.clone();
        assert_eq!(ctx.host().auth().revoke(&id), Ok(true));
        for s in lock(&ctx.host().shared.sessions).iter() {
            s.push_live(r#"{"t":"live"}"#.into());
        }
        loop {
            match p.ws.read() {
                Ok(Message::Text(t)) => assert!(!t.contains(r#""t":"live""#), "live after revoke"),
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => {}
            }
        }
        assert!(p.queue.iter().all(|m| m["t"] != "live"));
    }

    #[test]
    fn live_freshness_is_five_seconds() {
        assert!(live_is_fresh(Duration::from_millis(4999)));
        assert!(!live_is_fresh(LIVE_FRESH));
    }

    #[test]
    fn fake_live_stays_in_range_and_fps_comes_and_goes() {
        let all: Vec<Live> = (0..600).map(fake_live).collect();
        assert!(all.iter().all(|l| *l == l.clone().clamped()));
        assert!(all.iter().any(|l| l.fps.is_some()) && all.iter().any(|l| l.fps.is_none()));
        assert!(all.iter().any(|l| l.recording) && all.iter().any(|l| !l.recording));
        assert!(all.iter().all(|l| l.power.is_some() && !l.effect.is_empty()));
    }

    #[test]
    fn live_reaches_logged_in_phones_clamped_and_a_late_phone_gets_the_latest() {
        let (ctx, mut sup) = with_supervisor();
        let mut a = logged_in(&ctx);
        let wait_for_live = || {
            let t = Instant::now();
            while lock(&ctx.host().shared.live).is_none() {
                assert!(t.elapsed() < Duration::from_secs(5));
                thread::sleep(Duration::from_millis(10));
            }
        };
        sup.send(&ToHost::Live { live: Live { cpu: Some(250), cpu_temp: Some(900), fps: Some(5000), power: Some("turbo".into()), brightness: 200, effect: "disco".into(), recording: true, ..Live::default() } });
        let want = json!({ "t": "live", "cpu": 100, "cpuTemp": 150, "gpu": null, "gpuTemp": null, "ram": null, "fps": 999, "recording": true, "replay": false,
            "micMuted": null, "overlay": false, "power": null, "scene": null, "brightness": 100, "effect": "" });
        assert_eq!(a.next("live"), want);
        wait_for_live();
        let mut b = logged_in(&ctx);
        assert_eq!(b.next("live"), want, "a phone that logs in gets the latest");
        // Old readings are not replayed: after the freshness window the slot is skipped.
        lock(&ctx.host().shared.live).as_mut().unwrap().0 = Instant::now() - Duration::from_secs(6);
        let mut c = logged_in(&ctx);
        for _ in 0..2 {
            c.send(json!({ "t": "ping" }));
            c.next("pong");
        }
        assert!(c.queue.iter().all(|m| m["t"] != "live"), "stale reading was not sent");
    }

    #[test]
    fn standalone_lumora_tiles_are_unavailable() {
        let ctx = setup();
        assert_eq!(ctx.host().shared.run_lumora(LumoraCmd::SaveReplay).unwrap_err().code, "unavailable");
    }

    #[test]
    fn dry_run_answers_lumora_commands_without_sending_them() {
        let (ctx, mut sup) = with_supervisor_opts(true);
        sup.send(&ToHost::Lumora { cmds: vec!["save-replay".into(), "next-effect".into()], scenes: vec![] });
        let t = Instant::now();
        while lock(&ctx.host().shared.lumora).cmds.is_empty() {
            assert!(t.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(10));
        }
        assert!(ctx.host().shared.run_lumora(LumoraCmd::SaveReplay).is_ok());
        assert!(ctx.host().shared.run_lumora(LumoraCmd::NextEffect).is_ok());
        assert!(lock(&LOGS).iter().any(|l| l == "dry run: lumora next-effect"));
        assert!(lock(&LOGS).iter().any(|l| l == "dry run: lumora save-replay"));
        sup.w.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        let mut line = String::new();
        while sup.r.read_line(&mut line).is_ok_and(|n| n > 0) {
            assert!(!matches!(serde_json::from_str(&line), Ok(FromHost::Run { .. })), "{line}");
            line.clear();
        }
    }

    #[test]
    fn a_logged_in_socket_still_counts_against_the_connection_cap() {
        let ctx = setup();
        let p = logged_in(&ctx);
        let sh = &ctx.host().shared;
        assert_eq!(sh.conns.load(Ordering::Relaxed), 1);
        {
            let a = lock(&sh.admission);
            assert!(a.per_ip.is_empty() && a.pending_logins == 0 && a.logins_per_ip.is_empty(), "pre-login counters released");
        }
        p.close();
        let t = Instant::now();
        while sh.conns.load(Ordering::Relaxed) != 0 {
            assert!(t.elapsed() < Duration::from_secs(5), "released when the socket closes");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_pre_login_socket_is_cut_at_the_hard_deadline_while_a_frame_trickles_in() {
        let ctx = setup();
        let mut p = connect(&ctx);
        let s = p.ws.get_mut();
        // A masked text frame announcing 60000 bytes, fed one byte at a time faster than the 50 ms read tick.
        s.write_all(&[0x81, 0xFE, 0xEA, 0x60, 0, 0, 0, 0]).unwrap();
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(10) && s.write_all(b"a").is_ok() {
            thread::sleep(Duration::from_millis(20));
        }
        // LOGIN_TIMEOUT (2 s under test) + CLOSE_GRACE (2 s), plus slack.
        assert!(t.elapsed() < Duration::from_secs(6), "{:?}", t.elapsed());
    }

    #[test]
    fn a_new_interface_with_the_same_address_rebinds_and_closes_every_socket() {
        let ctx = setup();
        let mut p = logged_in(&ctx);
        ctx.host().auth().open_pairing();
        ctx.adapter.network.lock().unwrap().iface = "eth9".into();
        ctx.host().shared.check_network();
        assert_eq!(p.closed(), 1001);
        assert!(ctx.host().auth().pairing().is_none());
        assert_eq!(get(&ctx, "/", &[]).status, 200, "serving again on the same port");
    }

    #[test]
    fn a_port_still_held_by_the_old_host_is_retried() {
        let held = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = held.local_addr().unwrap().port();
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(600));
            drop(held);
        });
        let dir = temp_dir("host");
        let host = Host::start(HostOptions { port, ..opts(&dir, None) }, deps(Arc::new(FakeAdapter::default()), &dir)).unwrap();
        t.join().unwrap();
        assert_eq!(host.url(), Some(format!("http://127.0.0.1:{port}")));
        host.stop();
    }

    struct SlowWeather(AtomicUsize);
    impl crate::services::WeatherSource for SlowWeather {
        fn get(&self, _city: &str, _units: &str) -> Option<Value> {
            self.0.fetch_add(1, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(300));
            Some(json!({ "place": "Here" }))
        }
    }

    #[test]
    fn weather_requests_during_a_fetch_share_it() {
        let dir = temp_dir("host");
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::write(dir.join("data").join("config.json"), json!({ "revision": 1, "weather": { "city": "Here" }, "buttons": [] }).to_string()).unwrap();
        let weather = Arc::new(SlowWeather(AtomicUsize::new(0)));
        let d = HostDeps { weather: weather.clone(), ..deps(Arc::new(FakeAdapter::default()), &dir) };
        let host = Host::start(opts(&dir, None), d).unwrap();
        let (tx, rx) = mpsc::sync_channel(8);
        let gone = Arc::new(AtomicBool::new(false));
        for _ in 0..5 {
            ws::push_weather(&host.shared, Some((tx.clone(), gone.clone())));
        }
        for _ in 0..5 {
            assert!(rx.recv_timeout(Duration::from_secs(3)).unwrap().contains("Here"));
        }
        assert_eq!(weather.0.load(Ordering::SeqCst), 1, "one fetch for all five");
        host.stop();
    }

    #[test]
    fn logins_during_saves_get_revisions_in_order_and_end_on_the_latest() {
        let ctx = setup();
        let sh = ctx.host().shared.clone();
        let saver = thread::spawn(move || {
            for _ in 0..20 {
                let cur = sh.store.get();
                sh.store.save(&serde_json::to_value(&*cur).unwrap(), cur.revision).unwrap();
                sh.broadcast_config();
            }
        });
        let phones: Vec<Phone> = (0..4).map(|_| logged_in(&ctx)).collect();
        saver.join().unwrap();
        let last = ctx.host().shared.store.get().revision;
        for mut p in phones {
            let mut seen = 0;
            while seen != last {
                let rev = p.next("config")["config"]["revision"].as_u64().unwrap();
                assert!(rev >= seen, "{rev} after {seen}");
                seen = rev;
            }
        }
    }

    #[test]
    fn untrusted_or_unknown_networks_are_blocked() {
        let dir = temp_dir("host");
        let net = || FakeAdapter::default().network.into_inner().unwrap();
        let unknown = FakeAdapter { network: Mutex::new(NetworkStatus { prefix_len: 0, ..net() }), ..FakeAdapter::default() };
        let public = FakeAdapter {
            network: Mutex::new(NetworkStatus { ok: false, reason: Some("This network is set to Public in Windows.".into()), ..net() }),
            ..FakeAdapter::default()
        };
        for (adapter, reason) in [(unknown, "address range"), (public, "Public")] {
            let mut o = opts(&dir, None);
            o.bind = None;
            let host = Host::start(o, deps(Arc::new(adapter), &dir)).unwrap();
            assert_eq!(host.url(), None);
            let s = host.shared.status();
            assert_eq!(s.state, "blocked");
            assert!(s.reason.unwrap().contains(reason));
            host.stop();
        }
        // A trusted network with a known prefix is served on the adapter's address.
        let mut o = opts(&dir, None);
        o.bind = None;
        let host = Host::start(o, deps(Arc::new(FakeAdapter::default()), &dir)).unwrap();
        assert!(host.url().unwrap().starts_with("http://127.0.0.1:"));
        host.stop();
    }

    #[test]
    fn mdns_names_are_plain_labels() {
        assert_eq!(mdns_label("Gaming-PC\n").as_deref(), Some("gaming-pc"));
        assert_eq!(mdns_label("bazzite.lan").as_deref(), Some("bazzite"));
        for bad in ["", "-pc", "pc-", "my pc", "pc_1", "localhost", "zoë"] {
            assert_eq!(mdns_label(bad), None, "{bad}");
        }
    }

    #[test]
    fn peer_check_never_treats_prefix_0_as_everyone() {
        let l = |ip: [u8; 4], prefix| Listen { host_header: String::new(), origin: String::new(), name_host: None, ip: ip.into(), port: 1, prefix, iface: String::new(), generation: 0, stop: AtomicBool::new(false) };
        let lan = l([192, 168, 1, 20], 24);
        assert!(lan.peer_allowed("192.168.1.99".parse().unwrap()));
        assert!(lan.peer_allowed("127.0.0.1".parse().unwrap()) && lan.peer_allowed("::1".parse().unwrap()));
        assert!(!lan.peer_allowed("192.168.2.1".parse().unwrap()));
        assert!(!lan.peer_allowed("fe80::1".parse().unwrap()));
        assert!(!l([192, 168, 1, 20], 0).peer_allowed("10.0.0.1".parse().unwrap()));
        assert!(!l([127, 0, 0, 1], 8).peer_allowed("10.0.0.1".parse().unwrap()));
    }

    #[test]
    fn a_failed_start_tells_the_app_why() {
        let dir = temp_dir("host");
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::write(dir.join("data").join("tokens.json"), "{ nope").unwrap();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let host_side = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let app_side = l.accept().unwrap().0;
        // The app's usual opening, left unread by the failing host: closing over it must not lose the status.
        let lumora = ToHost::Lumora { cmds: vec!["scene".into(); 50], scenes: vec!["Evening".into(); 50] };
        for msg in [ToHost::Settings { settings: Default::default(), proof: String::new() }, lumora, ToHost::Live { live: Live::default() }] {
            let mut line = serde_json::to_vec(&msg).unwrap();
            line.push(b'\n');
            (&app_side).write_all(&line).unwrap();
        }
        assert_eq!(run_host_with(opts(&dir, None), deps(Arc::new(FakeAdapter::default()), &dir), host_side), 1);
        let mut line = String::new();
        BufReader::new(app_side).read_line(&mut line).unwrap();
        let FromHost::Status { status } = serde_json::from_str(&line).unwrap() else { panic!("{line}") };
        assert_eq!(status.state, "blocked");
        assert_eq!(status.reason.as_deref(), Some("Deck could not start. Could not read the device list."));
    }

    #[test]
    fn a_started_host_disarms_the_watchdog() {
        let dir = temp_dir("host");
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let host_side = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let app_side = l.accept().unwrap().0;
        let run = thread::spawn(move || run_host_with(opts(&dir, None), deps(Arc::new(FakeAdapter::default()), &dir), host_side));
        // Only run's success path marks the start done in tests (the failure path leaves it armed), so this fails if it stops doing so.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !crate::START_DONE.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "a started host disarms the watchdog");
            thread::sleep(Duration::from_millis(10));
        }
        // The app closing the connection stops the host.
        drop(app_side);
        assert_eq!(run.join().unwrap(), 0);
    }

    #[test]
    fn a_slow_app_scan_falls_back_to_an_empty_starter() {
        struct Slow;
        impl crate::services::Catalog for Slow {
            fn list(&self, _refresh: bool) -> Result<Vec<AppEntry>, ActionError> {
                thread::sleep(Duration::from_secs(2));
                panic!("a late scan must not take the host down");
            }
            fn get(&self, _: &str) -> Option<AppEntry> {
                None
            }
            fn has(&self, _: &str) -> bool {
                false
            }
            fn icon(&self, _: &str, _: u32) -> Option<Vec<u8>> {
                None
            }
        }
        let slow: Arc<dyn crate::services::Catalog> = Arc::new(Slow);
        let t = Instant::now();
        assert!(starter_apps(&slow, Duration::from_millis(50)).is_empty());
        assert!(t.elapsed() < Duration::from_secs(1), "the start does not wait for the scan");
        let fast: Arc<dyn crate::services::Catalog> = Arc::new(fake::Apps(vec![AppEntry { app_id: APP.into(), name: "Thing".into(), launch: String::new(), icon: String::new() }]));
        assert_eq!(starter_apps(&fast, Duration::from_secs(5)).len(), 1);
    }

    #[test]
    fn only_addr_in_use_is_reported_as_port_in_use() {
        let ip = Ipv4Addr::new(192, 168, 1, 20);
        let busy = bind_failure(&std::io::Error::from(ErrorKind::AddrInUse), ip, 7777);
        assert!(busy.0.contains("in use"), "{busy:?}");
        let gone = bind_failure(&std::io::Error::from(ErrorKind::AddrNotAvailable), ip, 7777);
        assert!(!gone.0.contains("in use") && gone.0.contains("192.168.1.20:7777"), "{gone:?}");
    }
}
