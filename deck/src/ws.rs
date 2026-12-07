//! WebSocket sessions and the phone protocol (`docs/DECK_NODE_CONTRACTS.md`
//! plus the Lumora additions in `docs/DECK.md`), and the single action worker.
//!
//! Each socket has one I/O thread. It reads with a 50 ms timeout and, between
//! reads, writes whatever other threads queued for it, so a push reaches the
//! phone within about 50 ms and an idle socket only wakes 20 times a second.
//! Slow work (saves, app and photo lists, weather, actions) runs elsewhere and
//! answers through that queue.

use crate::actions::run_action;
use crate::auth::{DeviceInfo, PairError};
use crate::errors::{ActionError, ActionResult};
use crate::host::{live_is_fresh, lock, AdmitGuard, Listen, Shared};
use crate::store::SaveOutcome;
use crate::control::{valid_app_id, VolumeSet, VolumeTarget};
use crate::validate::{Action, Widget};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::{IpAddr, Shutdown, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tungstenite::protocol::{frame::coding::CloseCode, CloseFrame, Message, Role, WebSocket, WebSocketConfig};

/// The largest valid config (200 buttons of long URLs or text) is about 450 KB.
const MAX_MESSAGE: usize = 1024 * 1024;
const TICK: Duration = Duration::from_millis(50);
#[cfg(not(test))]
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(test)]
const LOGIN_TIMEOUT: Duration = Duration::from_secs(2);
const PING_EVERY: Duration = Duration::from_secs(30);
const CLOSE_GRACE: Duration = Duration::from_secs(2);
/// A phone that cannot take this many queued messages is too slow and is dropped.
const OUT_QUEUE: usize = 256;
const SLOW_QUEUE: usize = 4;
const MAX_PRESSES_PER_DEVICE: usize = 10;
const MAX_PRESSES: usize = 32;
const QUEUE_WAIT: Duration = Duration::from_secs(3);
const ACTION_TIMEOUT: Duration = Duration::from_secs(5);
/// How long after its timeout a stuck action may hold the worker before the host gives up and exits.
const STUCK_LIMIT: Duration = Duration::from_secs(30);
/// Least time between two volume changes sent to the app, for all phones together (a phone sends at most 10 a second).
const VOLUME_GAP: Duration = Duration::from_millis(60);

/// A logged-in socket, as other threads see it.
pub(crate) struct SessionRef {
    pub device_id: String,
    conn: u64,
    tx: SyncSender<String>,
    /// Set when the socket is gone or must close (too slow); its queued presses are dropped.
    gone: Arc<AtomicBool>,
    /// Newest `live` not yet written. One slot, overwritten: a slow phone skips readings instead of queueing them.
    live: Arc<Mutex<Option<String>>>,
    /// Newest `audio`, kept the same way.
    audio: Arc<Mutex<Option<String>>>,
}

impl SessionRef {
    pub fn push(&self, msg: String) {
        push(&self.tx, &self.gone, msg);
    }
    pub fn push_live(&self, msg: String) {
        *lock(&self.live) = Some(msg);
    }
    pub fn push_audio(&self, msg: String) {
        *lock(&self.audio) = Some(msg);
    }
    /// Makes the socket close and drops its queued presses.
    pub fn close(&self) {
        self.gone.store(true, Ordering::SeqCst);
    }
}

fn push(tx: &SyncSender<String>, gone: &AtomicBool, msg: String) {
    if let Err(TrySendError::Full(_)) = tx.try_send(msg) {
        gone.store(true, Ordering::SeqCst);
    }
}

pub(crate) enum Job {
    Press(Press),
    Stop,
}

pub(crate) struct Press {
    device_id: String,
    tx: SyncSender<String>,
    gone: Arc<AtomicBool>,
    req: Value,
    id: String,
    rev: Option<u64>,
    queued: Instant,
    generation: u64,
}

struct Session<'a> {
    shared: &'a Arc<Shared>,
    conn: u64,
    /// The peer; pairing tries count per address.
    ip: IpAddr,
    /// Of the listener this socket came through; presses carry it, so none outlives a network change.
    generation: u64,
    /// Dropped at login, which stops the hard login deadline.
    login_watch: Option<Sender<()>>,
    tx: SyncSender<String>,
    gone: Arc<AtomicBool>,
    live: Arc<Mutex<Option<String>>>,
    audio: Arc<Mutex<Option<String>>>,
    guard: Option<AdmitGuard>,
    device: Option<DeviceInfo>,
    slow: Option<SyncSender<Value>>,
}

impl Session<'_> {
    fn out(&self, v: Value) {
        push(&self.tx, &self.gone, v.to_string());
    }

    fn login(&mut self, device: DeviceInfo, extra: Option<Value>) {
        // The guard stays for the life of the socket so it still counts against the connection cap.
        if let Some(g) = self.guard.as_mut() {
            g.done();
        }
        self.login_watch = None;
        let shared = self.shared;
        shared.auth.touch(&device.id);
        if let Some(m) = extra {
            self.out(m);
        }
        let a = &shared.deps.adapter;
        self.out(json!({
            "t": "ready",
            "device": { "id": device.id, "name": device.name },
            "pc": { "name": a.pc_name(), "platform": a.platform() },
            // Folder name only: the full path would tell every phone the PC's user name.
            "photosDir": shared.deps.photos.dir().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            "app": "lumora",
        }));
        {
            // Snapshot and registration under the lock `broadcast_config` takes: no save falls between them.
            let mut sessions = lock(&shared.sessions);
            self.out(json!({ "t": "config", "config": *shared.store.get() }));
            sessions.push(SessionRef { device_id: device.id.clone(), conn: self.conn, tx: self.tx.clone(), gone: self.gone.clone(), live: self.live.clone(), audio: self.audio.clone() });
        }
        self.out(json!({ "t": "capabilities", "caps": a.capabilities() }));
        self.out(lock(&shared.lumora).message());
        let latest = lock(&shared.live).clone();
        if let Some((_, m)) = latest.filter(|(at, _)| live_is_fresh(at.elapsed())) {
            lock(&self.live).get_or_insert(m); // not over a newer reading that arrived since registering
        }
        let latest = lock(&shared.audio).as_ref().filter(|(at, ..)| live_is_fresh(at.elapsed())).map(|(_, _, m)| m.clone());
        if let Some(m) = latest {
            lock(&self.audio).get_or_insert(m);
        }
        push_weather(shared, Some((self.tx.clone(), self.gone.clone())));
        let (slow_tx, slow_rx) = mpsc::sync_channel(SLOW_QUEUE);
        let (s, tx, gone, id) = (shared.clone(), self.tx.clone(), self.gone.clone(), device.id.clone());
        if thread::Builder::new().name("deck-slow".into()).spawn(move || slow_worker(s, id, tx, gone, slow_rx)).is_ok() {
            self.slow = Some(slow_tx);
        }
        self.device = Some(device);
    }

    /// Handles one text frame. Some((code, reason)) asks for the socket to close.
    fn on_text(&mut self, text: &str) -> Option<(u16, &'static str)> {
        let msg = serde_json::from_str::<Value>(text).ok().filter(|m| m.get("t").is_some_and(Value::is_string));
        let Some(msg) = msg else {
            if self.device.is_none() {
                return Some((1008, "bad message"));
            }
            self.out(json!({ "t": "error", "error": "bad-message" }));
            return None;
        };
        let str_of = |k: &str| msg.get(k).and_then(Value::as_str).unwrap_or("");
        let t = str_of("t");
        let Some(device) = self.device.clone() else {
            return match t {
                "hello" => match self.shared.auth.verify(str_of("token")) {
                    Some(d) => {
                        self.login(d, None);
                        None
                    }
                    None => {
                        self.out(json!({ "t": "error", "error": "unauthorized" }));
                        Some((4001, "unauthorized"))
                    }
                },
                // A pin that is not text simply counts as a wrong guess.
                "pair" => match self.shared.auth.pair(self.ip, str_of("pin"), str_of("name")) {
                    Ok((token, d)) => {
                        (self.shared.log)(&format!("paired device {}", d.id));
                        self.login(d, Some(json!({ "t": "paired", "token": token })));
                        None
                    }
                    Err(PairError::Closed) => {
                        self.out(json!({ "t": "error", "error": "pairing-closed" }));
                        None
                    }
                    Err(PairError::BadPin { tries_left }) => {
                        self.out(json!({ "t": "error", "error": "bad-pin", "triesLeft": tries_left }));
                        // One guess per socket: guessing again costs a new connection, which the admission caps limit.
                        Some((1008, "bad pin"))
                    }
                    Err(PairError::Failed) => {
                        self.out(json!({ "t": "error", "error": "failed" }));
                        Some((1011, "failed"))
                    }
                },
                _ => Some((1008, "not authenticated")),
            };
        };
        if !self.shared.auth.is_paired(&device.id) {
            return Some((4003, "revoked"));
        }
        self.shared.auth.touch(&device.id);
        let req = msg.get("req").filter(|r| r.is_number()).cloned().unwrap_or(Value::Null);
        match t {
            "ping" => self.out(json!({ "t": "pong" })),
            "press" => self.press(&device, req, &msg),
            "set" => self.set(&device, req, &msg),
            "saveConfig" | "listApps" | "listPhotos" => {
                let queued = self.slow.as_ref().is_some_and(|s| s.try_send(msg.clone()).is_ok());
                if !queued {
                    self.out(json!({ "t": "error", "req": req, "error": "failed", "message": "The PC is busy. Try again in a moment." }));
                }
            }
            _ => self.out(json!({ "t": "error", "req": req, "error": "unknown-message" })),
        }
        None
    }

    fn press(&self, device: &DeviceInfo, req: Value, msg: &Value) {
        let id = msg.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        {
            let mut p = lock(&self.shared.presses);
            let n = p.per_device.get(&device.id).copied().unwrap_or(0);
            if n >= MAX_PRESSES_PER_DEVICE || p.total >= MAX_PRESSES {
                drop(p);
                let e = ActionError::failed("Too many presses at once.").hint("Wait a moment and try again.");
                return self.out(json!({ "t": "result", "req": req, "id": id, "ok": false, "error": e }));
            }
            p.per_device.insert(device.id.clone(), n + 1);
            p.total += 1;
        }
        let job = Press {
            device_id: device.id.clone(),
            tx: self.tx.clone(),
            gone: self.gone.clone(),
            req,
            id,
            rev: msg.get("rev").and_then(Value::as_u64),
            queued: Instant::now(),
            generation: self.generation,
        };
        if let Err(mpsc::SendError(Job::Press(p))) = self.shared.jobs.send(Job::Press(job)) {
            release(self.shared, &p.device_id);
        }
    }
}

impl Session<'_> {
    /// A volume widget change: checked here against the tile's own config and the latest sound
    /// state, then queued for the app with any earlier change to the same target folded in.
    fn set(&self, device: &DeviceInfo, req: Value, msg: &Value) {
        let id = msg.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        let refuse = |code: &'static str, message: &str| {
            let e = ActionError::new(code, message);
            self.out(json!({ "t": "setResult", "req": req, "id": id, "ok": false, "error": e }));
        };
        let cfg = self.shared.store.get();
        if msg.get("rev").and_then(Value::as_u64) != Some(cfg.revision) {
            self.out(json!({ "t": "stale", "req": req, "rev": cfg.revision }));
            self.out(json!({ "t": "config", "config": *cfg }));
            return;
        }
        let set = match check_set(&cfg, msg, self.shared.fresh_audio().as_ref()) {
            Ok(s) => s,
            Err((code, message)) => return refuse(code, message),
        };
        let pending = PendingSet { set, device_id: device.id.clone(), tx: self.tx.clone(), gone: self.gone.clone(), req, id, rev: cfg.revision, generation: self.generation };
        if let Some(old) = lock(&self.shared.volume.0).put(pending) {
            // Folded into the newer change, which carries its value on.
            push(&old.tx, &old.gone, json!({ "t": "setResult", "req": old.req, "id": old.id, "ok": true }).to_string());
        }
        self.shared.volume.1.notify_all();
    }
}

/// The change a `set` message asks for, if the tile allows it: a volume widget, a level of 0..=100
/// and/or a mute state, and for a mixer's app strip an app in the latest sound state. Err: (code, message).
fn check_set(cfg: &crate::validate::Config, msg: &Value, audio: Option<&crate::control::Audio>) -> Result<VolumeSet, (&'static str, &'static str)> {
    let id = msg.get("id").and_then(Value::as_str).unwrap_or("");
    let Some(button) = cfg.find_button(id) else { return Err(("not-found", "That button no longer exists.")) };
    let Action::Widget { widget: Widget::Volume { target } } = &button.action else { return Err(("failed", "This button has no volume control.")) };
    let level = match msg.get("level") {
        None => None,
        Some(v) => match v.as_u64() {
            Some(n) if n <= 100 => Some(n as u8),
            _ => return Err(("failed", "That volume is out of range.")),
        },
    };
    let muted = match msg.get("muted") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(("failed", "That mute setting is not valid.")),
    };
    if level.is_none() && muted.is_none() {
        return Err(("failed", "Nothing to change."));
    }
    let app = match msg.get("app") {
        None => None,
        Some(Value::String(a)) if target == "mixer" && valid_app_id(a) => Some(a.clone()),
        Some(_) => return Err(("failed", "This button can't change that app.")),
    };
    let Some(audio) = audio else { return Err(("unavailable", "No sound data from the PC yet.")) };
    let target = match (target.as_str(), &app) {
        (_, Some(a)) if !audio.per_app || !audio.apps.iter().any(|x| &x.id == a) => return Err(("unavailable", "That app isn't playing sound any more.")),
        (_, Some(_)) => VolumeTarget::App,
        ("mic", _) if audio.mic.is_none() => return Err(("unavailable", "No microphone found on the PC.")),
        ("mic", _) => VolumeTarget::Mic,
        _ if audio.output.is_none() => return Err(("unavailable", "No speakers or headphones found on the PC.")),
        _ => VolumeTarget::Output,
    };
    Ok(VolumeSet { target, app, level, muted })
}

/// A checked volume change and who to answer.
pub(crate) struct PendingSet {
    set: VolumeSet,
    device_id: String,
    tx: SyncSender<String>,
    gone: Arc<AtomicBool>,
    req: Value,
    id: String,
    rev: u64,
    generation: u64,
}

/// Changes waiting for the app: at most one per target, oldest first. A fast drag on a phone
/// therefore never builds a backlog, only replaces the value still waiting.
#[derive(Default)]
pub(crate) struct VolumeQueue {
    waiting: VecDeque<PendingSet>,
    pub stop: bool,
}

impl VolumeQueue {
    /// Queues `p`, folding in (and returning) a change for the same target still waiting.
    fn put(&mut self, mut p: PendingSet) -> Option<PendingSet> {
        let same = |q: &PendingSet| q.set.target == p.set.target && q.set.app == p.set.app;
        let old = self.waiting.iter().position(same).and_then(|i| self.waiting.remove(i));
        if let Some(o) = &old {
            p.set.level = p.set.level.or(o.set.level);
            p.set.muted = p.set.muted.or(o.set.muted);
        }
        self.waiting.push_back(p);
        old
    }
}

/// Sends queued volume changes to the app one at a time, at most one per `VOLUME_GAP`.
pub(crate) fn volume_worker(shared: Arc<Shared>) {
    loop {
        let p = {
            let q = lock(&shared.volume.0);
            let mut q = shared.volume.1.wait_while(q, |q| q.waiting.is_empty() && !q.stop).unwrap_or_else(|e| e.into_inner());
            if q.stop {
                return;
            }
            match q.waiting.pop_front() {
                Some(p) => p,
                None => continue,
            }
        };
        // Re-checked right before sending, like a press: revoked, disconnected, a new network or a new config means nothing is sent.
        if p.gone.load(Ordering::SeqCst) || !shared.auth.is_paired(&p.device_id) || p.generation != shared.generation.load(Ordering::SeqCst) {
            continue;
        }
        let rev = shared.store.get().revision;
        let v = if rev != p.rev {
            json!({ "t": "stale", "req": p.req, "rev": rev })
        } else {
            match catch_unwind(AssertUnwindSafe(|| shared.run_volume(p.set.clone()))).unwrap_or_else(|_| Err(ActionError::failed("Something went wrong on the PC."))) {
                Ok(()) => json!({ "t": "setResult", "req": p.req, "id": p.id, "ok": true }),
                Err(e) => json!({ "t": "setResult", "req": p.req, "id": p.id, "ok": false, "error": e }),
            }
        };
        push(&p.tx, &p.gone, v.to_string());
        thread::sleep(VOLUME_GAP);
    }
}

/// Runs one socket until it closes. `rest` is whatever arrived behind the upgrade head.
pub(crate) fn run_session(shared: &Arc<Shared>, listen: &Arc<Listen>, stream: TcpStream, rest: Vec<u8>, guard: AdmitGuard) {
    static CONN: AtomicU64 = AtomicU64::new(1);
    if stream.set_read_timeout(Some(TICK)).is_err() || stream.set_write_timeout(Some(Duration::from_secs(5))).is_err() {
        return;
    }
    // The graceful close starts at LOGIN_TIMEOUT; this is the hard stop if the peer keeps read() busy.
    let Some(login_watch) = watchdog(&stream, LOGIN_TIMEOUT + CLOSE_GRACE) else { return };
    let config = WebSocketConfig { max_message_size: Some(MAX_MESSAGE), max_frame_size: Some(MAX_MESSAGE), ..WebSocketConfig::default() };
    let mut ws = WebSocket::from_partially_read(stream, rest, Role::Server, Some(config));
    let (tx, rx) = mpsc::sync_channel::<String>(OUT_QUEUE);
    let mut s = Session {
        shared,
        conn: CONN.fetch_add(1, Ordering::Relaxed),
        ip: guard.ip,
        generation: listen.generation,
        login_watch: Some(login_watch),
        tx,
        gone: Arc::new(AtomicBool::new(false)),
        live: Arc::default(),
        audio: Arc::default(),
        guard: Some(guard),
        device: None,
        slow: None,
    };
    let mut close_watch = None;
    let started = Instant::now();
    let mut pinged = Instant::now();
    let mut alive = true;
    let mut closing: Option<Instant> = None;
    // Set by a handler (bad token, bad message); sent after the replies it queued.
    let mut close_next: Option<(u16, &'static str)> = None;
    loop {
        if let Some(at) = closing {
            if at.elapsed() > CLOSE_GRACE {
                break; // the peer ignored our close frame
            }
        } else {
            let close = if let Some(c) = close_next.take() {
                Some(c)
            } else if listen.stop.load(Ordering::SeqCst) || shared.stopping.load(Ordering::SeqCst) {
                Some((1001, "going away"))
            } else if s.device.as_ref().is_some_and(|d| !shared.auth.is_paired(&d.id)) {
                Some((4003, "revoked"))
            } else if s.device.is_none() && started.elapsed() > LOGIN_TIMEOUT {
                Some((1008, "auth timeout"))
            } else if s.gone.load(Ordering::SeqCst) {
                Some((1008, "too slow"))
            } else {
                None
            };
            if pinged.elapsed() >= PING_EVERY {
                if !alive {
                    break;
                }
                alive = false;
                pinged = Instant::now();
                if ws.write(Message::Ping(Vec::new())).is_err() {
                    break;
                }
            }
            // Queued messages go out before anything else, a close frame included.
            let mut failed = false;
            while let Ok(m) = rx.try_recv() {
                if ws.write(Message::Text(m)).is_err() {
                    failed = true;
                    break;
                }
            }
            // Taken even when not sent, so a closing or revoked socket never writes it; checked now, not when `close` was decided.
            let allowed = close.is_none() && s.device.as_ref().is_none_or(|d| shared.auth.is_paired(&d.id)) && listen.generation == shared.generation.load(Ordering::SeqCst);
            for slot in [&s.live, &s.audio] {
                if let Some(m) = take_live(slot, allowed).filter(|_| !failed) {
                    failed = ws.write(Message::Text(m)).is_err();
                }
            }
            if failed || ws.flush().is_err() {
                break;
            }
            if let Some((code, why)) = close {
                let _ = ws.close(Some(CloseFrame { code: CloseCode::from(code), reason: why.into() }));
                let _ = ws.flush();
                closing = Some(Instant::now());
                close_watch = watchdog(ws.get_ref(), CLOSE_GRACE);
                if close_watch.is_none() {
                    break;
                }
            }
        }
        let frame = match ws.read() {
            Ok(Message::Text(t)) if closing.is_none() => Some(t),
            // Binary is not part of the protocol: handled like any unreadable message.
            Ok(Message::Binary(_)) if closing.is_none() => Some(String::new()),
            Ok(Message::Pong(_)) => {
                alive = true;
                None
            }
            Ok(_) => None,
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => None,
            Err(_) => break,
        };
        if let Some(text) = frame {
            close_next = s.on_text(&text);
        }
    }
    s.gone.store(true, Ordering::SeqCst);
    lock(&shared.sessions).retain(|r| r.conn != s.conn);
    let _ = ws.get_ref().shutdown(Shutdown::Both);
    drop(close_watch);
}

/// Empties the `live` slot; hands the reading back only when the socket may still be sent to.
fn take_live(slot: &Mutex<Option<String>>, allowed: bool) -> Option<String> {
    lock(slot).take().filter(|_| allowed)
}

/// Shuts the socket down after `after` unless the returned sender is dropped first. Runs beside the
/// socket thread because tungstenite's `read()` keeps looping while a fragmented message trickles in.
/// None (no clone or no thread): the caller must not go on without the deadline.
fn watchdog(stream: &TcpStream, after: Duration) -> Option<Sender<()>> {
    let s = stream.try_clone().ok()?;
    let (tx, rx) = mpsc::channel::<()>();
    thread::Builder::new()
        .name("deck-deadline".into())
        .spawn(move || {
            if rx.recv_timeout(after) == Err(RecvTimeoutError::Timeout) {
                let _ = s.shutdown(Shutdown::Both);
            }
        })
        .ok()?;
    Some(tx)
}

/// Saves and lists for one socket, off its I/O thread.
fn slow_worker(shared: Arc<Shared>, device_id: String, tx: SyncSender<String>, gone: Arc<AtomicBool>, rx: Receiver<Value>) {
    let out = |v: Value| push(&tx, &gone, v.to_string());
    while let Ok(msg) = rx.recv() {
        let req = msg.get("req").filter(|r| r.is_number()).cloned().unwrap_or(Value::Null);
        let done = catch_unwind(AssertUnwindSafe(|| match msg.get("t").and_then(Value::as_str) {
            Some("saveConfig") => {
                // So the catalog knows the installed apps before validating app tiles.
                let _ = shared.deps.catalog.list(false);
                if gone.load(Ordering::SeqCst) {
                    return true;
                }
                let before = shared.store.get().weather.clone();
                // A missing or odd rev can never match, so it is answered as stale.
                let rev = msg.get("rev").and_then(Value::as_u64).unwrap_or(u64::MAX);
                // Asked again under the save lock: a revoke or disconnect while queued behind another save wins.
                let still_ok = || !gone.load(Ordering::SeqCst) && shared.auth.is_paired(&device_id);
                match shared.store.save_if(msg.get("config").unwrap_or(&Value::Null), rev, &still_ok) {
                    Ok(SaveOutcome::Saved(rev)) => {
                        out(json!({ "t": "saved", "req": req, "rev": rev }));
                        let cfg = shared.broadcast_config();
                        if cfg.weather != before {
                            push_weather(&shared, None);
                        }
                    }
                    Ok(SaveOutcome::Stale(rev)) => {
                        out(json!({ "t": "stale", "req": req, "rev": rev }));
                        out(json!({ "t": "config", "config": *shared.store.get() }));
                    }
                    Err(e) => out(json!({ "t": "error", "req": req, "error": "invalid", "message": e.0 })),
                }
                true
            }
            Some("listApps") => match shared.deps.catalog.list(msg.get("refresh") == Some(&Value::Bool(true))) {
                Ok(apps) => {
                    let apps: Vec<Value> = apps.iter().map(|a| json!({ "appId": a.app_id, "name": a.name })).collect();
                    out(json!({ "t": "apps", "req": req, "apps": apps }));
                    true
                }
                Err(_) => false,
            },
            Some("listPhotos") => {
                let list: Vec<Value> = shared.deps.photos.list(msg.get("heic") == Some(&Value::Bool(true))).iter().map(|p| json!({ "id": p.id, "mtime": p.mtime })).collect();
                out(json!({ "t": "photos", "req": req, "photos": list }));
                true
            }
            _ => false,
        }));
        if !matches!(done, Ok(true)) {
            (shared.log)("a request from a phone failed");
            out(json!({ "t": "error", "req": req, "error": "failed", "message": "Something went wrong on the PC." }));
        }
    }
}

type Target = (SyncSender<String>, Arc<AtomicBool>);

/// Who is waiting for the weather fetch in flight.
#[derive(Default)]
pub(crate) struct WeatherWait {
    running: bool,
    targets: Vec<Target>,
    all: bool,
}

/// Fetches weather off the I/O threads and sends it to one socket, or to all.
/// One fetch at a time: a request while one is in flight gets that fetch's answer.
pub(crate) fn push_weather(shared: &Arc<Shared>, target: Option<Target>) {
    let mut w = lock(&shared.weather_wait);
    match target {
        Some(t) => w.targets.push(t),
        None => w.all = true,
    }
    if w.running {
        return;
    }
    w.running = true;
    drop(w);
    let s = shared.clone();
    let spawned = thread::Builder::new().name("deck-weather".into()).spawn(move || loop {
        let asked = s.store.get().weather.clone();
        let data = if asked.city.is_empty() { None } else { s.deps.weather.get(&asked.city, &asked.units) };
        let mut w = lock(&s.weather_wait);
        // Settings changed while fetching: fetch again for the new ones, for everyone waiting.
        if s.store.get().weather != asked {
            continue;
        }
        w.running = false;
        let (targets, all) = (std::mem::take(&mut w.targets), std::mem::take(&mut w.all));
        drop(w);
        let msg = json!({ "t": "weather", "data": data }).to_string();
        if all {
            s.broadcast(&msg);
        }
        for (tx, gone) in targets {
            push(&tx, &gone, msg.clone());
        }
        return;
    });
    if spawned.is_err() {
        *lock(&shared.weather_wait) = WeatherWait::default();
    }
}

fn release(shared: &Shared, device_id: &str) {
    let mut p = lock(&shared.presses);
    p.total = p.total.saturating_sub(1);
    if let Some(n) = p.per_device.get_mut(device_id) {
        *n -= 1;
        if *n == 0 {
            p.per_device.remove(device_id);
        }
    }
}

/// The one thread that runs actions, in arrival order, one at a time.
pub(crate) fn action_worker(shared: Arc<Shared>, rx: Receiver<Job>) {
    let mut backlog = VecDeque::new();
    loop {
        let p = match backlog.pop_front() {
            Some(p) => p,
            None => match rx.recv() {
                Ok(Job::Press(p)) => p,
                _ => return,
            },
        };
        let running = catch_unwind(AssertUnwindSafe(|| run_press(&shared, &p))).ok().flatten();
        release(&shared, &p.device_id);
        // One action at a time: a timed-out action is waited for (never retried) before the next starts.
        if let Some(t) = running {
            if !wait_for_action(&shared, &rx, &mut backlog, &t) {
                return;
            }
            let _ = t.join();
        }
    }
}

/// Waits for the action thread, meanwhile answering presses whose wait has run out with the busy
/// error and keeping the rest in order. False: the host is stopping.
fn wait_for_action(shared: &Arc<Shared>, rx: &Receiver<Job>, backlog: &mut VecDeque<Press>, t: &thread::JoinHandle<()>) -> bool {
    let limit = Instant::now() + STUCK_LIMIT;
    while !t.is_finished() {
        if Instant::now() >= limit {
            (shared.log)("An action has been stuck for 30 seconds after it timed out, so Lumora Deck is restarting.");
            // The stuck call cannot be cancelled and nothing else may run beside it; the app restarts the host.
            std::process::exit(1);
        }
        backlog.retain(|p| {
            if p.queued.elapsed() <= QUEUE_WAIT {
                return true;
            }
            // Past its wait, run_press only answers (busy, or nothing if the device is gone).
            let _ = catch_unwind(AssertUnwindSafe(|| run_press(shared, p)));
            release(shared, &p.device_id);
            false
        });
        match rx.recv_timeout(TICK) {
            Ok(Job::Press(p)) => backlog.push_back(p),
            Ok(Job::Stop) | Err(RecvTimeoutError::Disconnected) => return false,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    true
}

/// Answers one press. Some: its action thread, still running if the action timed out.
fn run_press(shared: &Arc<Shared>, p: &Press) -> Option<thread::JoinHandle<()>> {
    let reply = |result: ActionResult| {
        let v = match result {
            Ok(()) => json!({ "t": "result", "req": p.req, "id": p.id, "ok": true }),
            Err(e) => json!({ "t": "result", "req": p.req, "id": p.id, "ok": false, "error": e }),
        };
        push(&p.tx, &p.gone, v.to_string());
    };
    // Re-checked right before dispatch: revoked, disconnected or a new network means nothing runs.
    if p.gone.load(Ordering::SeqCst) || !shared.auth.is_paired(&p.device_id) || p.generation != shared.generation.load(Ordering::SeqCst) {
        return None;
    }
    if p.queued.elapsed() > QUEUE_WAIT {
        reply(Err(ActionError::new("timeout", "The PC was busy, so nothing was sent.")));
        return None;
    }
    let cfg = shared.store.get();
    if p.rev != Some(cfg.revision) {
        push(&p.tx, &p.gone, json!({ "t": "stale", "req": p.req, "rev": cfg.revision }).to_string());
        push(&p.tx, &p.gone, json!({ "t": "config", "config": *cfg }).to_string());
        return None;
    }
    let Some(button) = cfg.find_button(&p.id) else {
        reply(Err(ActionError::new("not-found", "That button no longer exists.")));
        return None;
    };
    let (result, running) = dispatch(shared, button.action.clone());
    // Never the raw id from the phone: it controls that string.
    (shared.log)(&format!("press {} {} {}", p.device_id, button.id, result.as_ref().err().map_or("ok", |e| e.code)));
    reply(result);
    running
}

/// Runs the action on its own thread so it can be timed out.
fn dispatch(shared: &Arc<Shared>, action: Action) -> (ActionResult, Option<thread::JoinHandle<()>>) {
    let (tx, rx) = mpsc::channel();
    let s = shared.clone();
    let spawned = thread::Builder::new().name("deck-action".into()).spawn(move || {
        let r = catch_unwind(AssertUnwindSafe(|| run_action(&action, &*s.deps.adapter, &*s.deps.catalog, &|c| s.run_lumora(c))));
        let _ = tx.send(r.unwrap_or_else(|_| Err(ActionError::failed("Something went wrong on the PC."))));
    });
    let Ok(handle) = spawned else { return (Err(ActionError::failed("Something went wrong on the PC.")), None) };
    let result = match rx.recv_timeout(ACTION_TIMEOUT) {
        Ok(r) => r,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let pc = shared.deps.adapter.pc_name();
            Err(ActionError::new("timeout", format!("{pc} took too long to respond.")).hint("Try again in a moment."))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(ActionError::failed("Something went wrong on the PC.")),
    };
    (result, Some(handle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::FakeAdapter;
    use crate::host::tests::*;

    fn widget_config() -> crate::validate::Config {
        let w = |id: &str, t: &str| json!({ "id": id, "size": "2x2", "action": { "type": "widget", "widget": "volume", "target": t } });
        let raw = json!({ "buttons": [w("b_voloutput", "output"), w("b_volmic0000", "mic"), w("b_volmixer00", "mixer"), { "id": "b_mediaplay", "action": { "type": "media", "key": "mute" } }] });
        crate::validate::validate_config(&raw, &crate::validate::ValidateOpts { has_app: &|_| true, allow_missing_apps: true, previous: None, lumora_scenes: None }).unwrap()
    }

    #[test]
    fn set_messages_are_bounded_by_the_tile_and_the_sound_state() {
        let cfg = widget_config();
        let audio = crate::host::fake_audio();
        let app = audio.apps[0].id.clone();
        let check = |m: Value| check_set(&cfg, &m, Some(&audio));
        let ok = |target, app: Option<&str>, level, muted| Ok(VolumeSet { target, app: app.map(String::from), level, muted });
        assert_eq!(check(json!({ "id": "b_voloutput", "level": 40 })), ok(VolumeTarget::Output, None, Some(40), None));
        assert_eq!(check(json!({ "id": "b_volmic0000", "muted": true })), ok(VolumeTarget::Mic, None, None, Some(true)));
        assert_eq!(check(json!({ "id": "b_volmixer00", "level": 0, "muted": false })), ok(VolumeTarget::Output, None, Some(0), Some(false)), "a mixer without an app is its master strip");
        assert_eq!(check(json!({ "id": "b_volmixer00", "app": app, "level": 100 })), ok(VolumeTarget::App, Some(&app), Some(100), None));
        let refused = [
            (json!({ "id": "b_voloutput", "level": 101 }), "failed"),
            (json!({ "id": "b_voloutput", "level": -1 }), "failed"),
            (json!({ "id": "b_voloutput", "level": 4.5 }), "failed"),
            (json!({ "id": "b_voloutput", "level": "50" }), "failed"),
            (json!({ "id": "b_voloutput", "muted": "yes" }), "failed"),
            (json!({ "id": "b_voloutput" }), "failed"),
            (json!({ "id": "b_voloutput", "app": app, "level": 5 }), "failed"),
            (json!({ "id": "b_volmixer00", "app": "../../x", "level": 5 }), "failed"),
            (json!({ "id": "b_volmixer00", "app": "ffffffffffffffff", "level": 5 }), "unavailable"),
            (json!({ "id": "b_mediaplay", "level": 5 }), "failed"),
            (json!({ "id": "b_nothere00", "level": 5 }), "not-found"),
        ];
        for (m, code) in refused {
            assert_eq!(check(m.clone()).unwrap_err().0, code, "{m}");
        }
        assert_eq!(check_set(&cfg, &json!({ "id": "b_voloutput", "level": 5 }), None).unwrap_err().0, "unavailable", "no sound data yet");
        let no_mic = crate::control::Audio { mic: None, per_app: false, ..audio.clone() };
        assert_eq!(check_set(&cfg, &json!({ "id": "b_volmic0000", "level": 5 }), Some(&no_mic)).unwrap_err().1, "No microphone found on the PC.");
        assert_eq!(check_set(&cfg, &json!({ "id": "b_volmixer00", "app": app, "level": 5 }), Some(&no_mic)).unwrap_err().0, "unavailable", "per-app off");
    }

    #[test]
    fn a_waiting_change_is_replaced_not_queued_behind() {
        let (tx, _rx) = mpsc::sync_channel(8);
        let p = |req: u64, target, level: Option<u8>, muted: Option<bool>| PendingSet {
            set: VolumeSet { target, app: None, level, muted },
            device_id: "d".into(), tx: tx.clone(), gone: Arc::default(), req: json!(req), id: "b".into(), rev: 1, generation: 0,
        };
        let mut q = VolumeQueue::default();
        assert!(q.put(p(1, VolumeTarget::Output, Some(10), None)).is_none());
        assert!(q.put(p(2, VolumeTarget::Mic, None, Some(true))).is_none());
        for (req, level) in (3..50).zip(11..) {
            assert!(q.put(p(req, VolumeTarget::Output, Some(level), None)).is_some());
        }
        assert_eq!(q.put(p(50, VolumeTarget::Output, None, Some(true))).unwrap().req, json!(49));
        assert_eq!(q.waiting.len(), 2, "one per target");
        let out = q.waiting.iter().find(|w| w.set.target == VolumeTarget::Output).unwrap();
        assert_eq!((out.set.level, out.set.muted, out.req.clone()), (Some(57), Some(true), json!(50)), "the newest value, with the earlier level folded in");
    }

    #[test]
    fn a_revoked_phone_gets_no_live_after_the_revoke() {
        let slot = Mutex::new(Some("x".to_string()));
        assert_eq!(take_live(&slot, false), None);
        assert!(lock(&slot).is_none(), "discarded, not kept for later");
        *lock(&slot) = Some("y".into());
        assert_eq!(take_live(&slot, true).as_deref(), Some("y"));
    }

    #[test]
    fn non_hello_messages_before_login_close_the_socket() {
        let ctx = setup();
        for msg in [r#"{"t":"press","req":1,"id":"b_mediaplay","rev":1}"#, r#"{"t":"listApps"}"#, r#"{"t":"ping"}"#, "not json", "[1]"] {
            let mut p = connect(&ctx);
            p.ws.send(Message::Text(msg.into())).unwrap();
            assert_eq!(p.closed(), 1008, "{msg}");
        }
        assert!(ctx.adapter.calls().is_empty());
    }

    #[test]
    fn bad_token_gets_unauthorized_and_close() {
        let ctx = setup();
        let mut p = connect(&ctx);
        p.send(json!({ "t": "hello", "token": "x".repeat(43) }));
        assert_eq!(p.next("error")["error"], "unauthorized");
        assert_eq!(p.closed(), 4001);
        let mut p = connect(&ctx);
        p.send(json!({ "t": "hello", "token": 5 }));
        assert_eq!(p.next("error")["error"], "unauthorized");
    }

    #[test]
    fn hello_sends_ready_config_caps_lumora_weather_and_press_runs_the_action() {
        let ctx = setup();
        let mut p = connect(&ctx);
        p.send(json!({ "t": "hello", "token": ctx.token }));
        let ready = p.next("ready");
        assert_eq!(ready["device"]["name"], "Phone");
        assert_eq!(ready["pc"], json!({ "name": "Test PC", "platform": "windows" }));
        assert_eq!(ready["app"], "lumora");
        let config = p.next("config")["config"].clone();
        assert_eq!(p.next("capabilities")["caps"]["media"]["ok"], true);
        assert_eq!(p.next("lumora"), json!({ "t": "lumora", "cmds": [], "scenes": [] }));
        assert_eq!(p.next("weather")["data"]["place"], "Here");
        p.send(json!({ "t": "press", "req": 7, "id": "b_mediaplay", "rev": config["revision"] }));
        assert_eq!(p.next("result"), json!({ "t": "result", "req": 7, "id": "b_mediaplay", "ok": true }));
        assert_eq!(ctx.adapter.calls(), ["media playpause"]);
        let logs = lock(&LOGS).clone();
        assert!(logs.iter().any(|l| l.contains("b_mediaplay") && l.contains(" ok")));
        assert!(!logs.iter().any(|l| l.contains(&ctx.token)));
        p.send(json!({ "t": "ping" }));
        p.next("pong");
        p.send(json!({ "t": "nonsense", "req": 3 }));
        assert_eq!(p.next("error"), json!({ "t": "error", "req": 3, "error": "unknown-message" }));
        p.ws.send(Message::Text("{oops".into())).unwrap();
        assert_eq!(p.next("error")["error"], "bad-message");
        p.send(json!({ "t": "listApps", "req": 4 }));
        assert_eq!(p.next("apps")["apps"], json!([{ "appId": APP, "name": "Thing" }]));
        p.send(json!({ "t": "listPhotos", "req": 5 }));
        assert_eq!(p.next("photos")["photos"], json!([{ "id": PHOTO_ID, "mtime": 1 }]));
        p.send(json!({ "t": "press", "req": 6, "id": "b_doesnotexist", "rev": config["revision"] }));
        assert_eq!(p.next("result")["error"]["code"], "not-found");
        p.close();
    }

    #[test]
    fn a_stale_press_runs_nothing_and_returns_stale_plus_config() {
        let ctx = setup();
        let mut p = logged_in(&ctx);
        let rev = p.next("config")["config"]["revision"].as_u64().unwrap();
        p.send(json!({ "t": "press", "req": 8, "id": "b_mediaplay", "rev": rev - 1 }));
        assert_eq!(p.next("stale"), json!({ "t": "stale", "req": 8, "rev": rev }));
        assert_eq!(p.next("config")["config"]["revision"], rev);
        p.send(json!({ "t": "press", "req": 9, "id": "b_mediaplay", "rev": "1" }));
        p.next("stale");
        assert!(ctx.adapter.calls().is_empty());
    }

    #[test]
    fn save_config_saves_broadcasts_and_rejects_stale_and_invalid() {
        let ctx = setup();
        let mut a = logged_in(&ctx);
        let mut b = logged_in(&ctx);
        let config = a.next("config")["config"].clone();
        b.next("config");
        let rev = config["revision"].as_u64().unwrap();
        let mut next = config.clone();
        next["buttons"].as_array_mut().unwrap().push(json!({ "id": "b_newbutton", "label": "Web", "action": { "type": "url", "url": "https://example.com" } }));
        a.send(json!({ "t": "saveConfig", "req": 1, "rev": rev, "config": next }));
        assert_eq!(a.next("saved"), json!({ "t": "saved", "req": 1, "rev": rev + 1 }));
        assert_eq!(b.next("config")["config"]["revision"], rev + 1);
        a.send(json!({ "t": "saveConfig", "req": 2, "rev": rev, "config": next }));
        assert_eq!(a.next("stale"), json!({ "t": "stale", "req": 2, "rev": rev + 1 }));
        let bad = json!({ "buttons": [{ "id": "b_badbutton", "action": { "type": "url", "url": "javascript:alert(1)" } }] });
        a.send(json!({ "t": "saveConfig", "req": 3, "rev": rev + 1, "config": bad }));
        let err = a.next("error");
        assert_eq!(err["error"], "invalid");
        assert!(err["message"].as_str().unwrap().contains("http"));
    }

    #[test]
    fn a_press_runs_a_button_in_a_folder_inside_another_deck() {
        let ctx = setup();
        let mut p = logged_in(&ctx);
        let mut config = p.next("config")["config"].clone();
        assert_eq!(config["decks"], json!([]));
        let rev = config["revision"].as_u64().unwrap();
        let inner = json!({ "id": "b_innermute", "action": { "type": "media", "key": "mute" } });
        config["decks"] = json!([{ "id": "d_gamingdeck", "name": "Gaming", "buttons": [{ "id": "b_gamefolder", "action": { "type": "folder", "children": [inner] } }] }]);
        p.send(json!({ "t": "saveConfig", "req": 1, "rev": rev, "config": config }));
        assert_eq!(p.next("saved")["rev"], rev + 1);
        p.send(json!({ "t": "press", "req": 2, "id": "b_innermute", "rev": rev + 1 }));
        assert_eq!(p.next("result"), json!({ "t": "result", "req": 2, "id": "b_innermute", "ok": true }));
        assert_eq!(ctx.adapter.calls(), ["media mute"]);
    }

    #[test]
    fn pairing_over_the_socket_including_a_non_string_pin() {
        let ctx = setup();
        let mut p = connect(&ctx);
        p.send(json!({ "t": "pair", "pin": "abc", "name": "Tablet" }));
        assert_eq!(p.next("error")["error"], "pairing-closed");
        let pin = ctx.host().auth().open_pairing().pin;
        p.send(json!({ "t": "pair", "pin": { "toString": 1 }, "name": "x" }));
        assert_eq!(p.next("error"), json!({ "t": "error", "error": "bad-pin", "triesLeft": 4 }));
        assert_eq!(p.closed(), 1008, "a bad PIN closes the socket");
        let mut p = connect(&ctx);
        p.send(json!({ "t": "pair", "pin": pin, "name": "Tablet" }));
        let token = p.next("paired")["token"].as_str().unwrap().to_string();
        assert_eq!(p.next("ready")["device"]["name"], "Tablet");
        assert_eq!(ctx.host().auth().verify(&token).unwrap().name, "Tablet");
        assert_eq!(get(&ctx, "/", &[]).status, 200, "still serving");
    }

    #[test]
    fn revoke_closes_the_socket_drops_queued_presses_and_ignores_later_messages() {
        let ctx = setup_with(FakeAdapter::default(), None);
        let mut p = logged_in(&ctx);
        let rev = p.next("config")["config"]["revision"].clone();
        p.send(json!({ "t": "press", "req": 1, "id": "b_mediaplay", "rev": rev }));
        assert_eq!(p.next("result")["ok"], true);
        *ctx.adapter.delay.lock().unwrap() = Some(Duration::from_millis(300));
        p.send(json!({ "t": "press", "req": 2, "id": "b_mediaplay", "rev": rev }));
        p.send(json!({ "t": "press", "req": 3, "id": "b_mediaplay", "rev": rev }));
        thread::sleep(Duration::from_millis(50));
        let id = ctx.host().auth().devices()[0].id.clone();
        assert_eq!(ctx.host().auth().revoke(&id), Ok(true));
        // A hostile client keeps sending after the close frame.
        let _ = p.ws.send(Message::Text(json!({ "t": "press", "req": 4, "id": "b_mediaplay", "rev": rev }).to_string()));
        assert_eq!(p.closed(), 4003);
        thread::sleep(Duration::from_millis(800));
        // Press 2 was already running when the device was cut off; 3 and 4 never ran.
        assert!(ctx.adapter.calls().len() <= 2, "{:?}", ctx.adapter.calls());
        assert!(ctx.host().auth().verify(&ctx.token).is_none());
    }

    #[test]
    fn queue_limits_busy_timeout_and_action_timeout() {
        let adapter = FakeAdapter::default();
        *adapter.delay.lock().unwrap() = Some(Duration::from_secs(9));
        let ctx = setup_with(adapter, None);
        let mut p = logged_in(&ctx);
        let rev = p.next("config")["config"]["revision"].clone();
        let sent = Instant::now();
        for req in 1..=12 {
            p.send(json!({ "t": "press", "req": req, "id": "b_mediaplay", "rev": rev }));
        }
        let mut results = std::collections::HashMap::new();
        for _ in 1..=12 {
            let r = p.next("result");
            let req = r["req"].as_u64().unwrap();
            if (2..=10).contains(&req) {
                // Answered right after the 5 s action timeout, not when the stuck 9 s call finally returns.
                assert!(sent.elapsed() < Duration::from_secs(7), "{req} answered after {:?}", sent.elapsed());
            }
            results.insert(req, r["error"].clone());
        }
        for req in [11, 12] {
            assert_eq!(results[&req]["message"], "Too many presses at once.");
        }
        assert_eq!(results[&1]["code"], "timeout");
        assert_eq!(results[&1]["message"], "Test PC took too long to respond.");
        for req in 2..=10 {
            assert_eq!(results[&req]["message"], "The PC was busy, so nothing was sent.", "{req}");
        }
    }

    #[test]
    fn frames_up_to_1_mb_are_fine_and_larger_ones_close_the_socket() {
        let ctx = setup();
        let mut p = logged_in(&ctx);
        p.send(json!({ "t": "ping", "pad": "x".repeat(900_000) }));
        p.next("pong");
        let _ = p.ws.send(Message::Text(json!({ "t": "ping", "pad": "x".repeat(1_100_000) }).to_string()));
        let code = p.closed();
        assert!(code == 0 || code == 1009, "{code}");
        assert_eq!(get(&ctx, "/", &[]).status, 200, "still serving");
    }

    #[test]
    fn pushes_arrive_quickly() {
        let ctx = setup();
        let mut a = logged_in(&ctx);
        let mut b = logged_in(&ctx);
        let config = a.next("config")["config"].clone();
        b.next("config");
        b.next("weather");
        a.send(json!({ "t": "saveConfig", "req": 1, "rev": config["revision"], "config": config }));
        a.next("saved");
        let t = Instant::now();
        b.next("config");
        assert!(t.elapsed() < Duration::from_millis(500));
    }
}
