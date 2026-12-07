//! Audio on macOS through Core Audio: output and input devices (volume,
//! mute), the apps that use sound, and per-app volume, mute and output.
//!
//! macOS has no per-app volume, so Lumora makes one from a process tap: the
//! app is silenced except through the tap, and our callback plays it to the
//! chosen output at the chosen volume. A tap exists only while an app is set
//! away from the default (or, while the Audio tab is open and the permission
//! is already granted, to show its level), so idle cost is zero. Unlike
//! Windows, macOS doesn't remember per-app settings, so Lumora keeps them in
//! audio-apps.json in its settings folder and applies them when the app
//! appears again. Per-app mic choice isn't possible on macOS.

pub use crate::audio_types::*;
use crate::platform::macos::coreaudio::{self as ca, ObjectId, INPUT, OUTPUT};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

static TX: OnceLock<Mutex<Sender<Command>>> = OnceLock::new();
static LATEST: Mutex<Option<Arc<Snapshot>>> = Mutex::new(None);
/// Called (on the audio thread) after the mic hotkey toggled the mic.
static ON_MIC_TOGGLED: OnceLock<fn(bool, bool)> = OnceLock::new();
/// Live taps by app key. A static so they can be destroyed at exit.
static TAPS: Mutex<BTreeMap<String, AppTap>> = Mutex::new(BTreeMap::new());

const DENIED: &str = "Allow Lumora under System Settings > Privacy & Security > Screen & System Audio Recording to change app volumes.";

/// Start the audio thread (once).
pub fn spawn() {
    if TX.get().is_some() {
        return;
    }
    let (tx, rx) = mpsc::channel::<Command>();
    if TX.set(Mutex::new(tx)).is_err() {
        return;
    }
    extern "C" fn destroy_taps() {
        // The audio thread may hold the lock at exit; the private taps then
        // end with the process anyway.
        if let Ok(mut taps) = TAPS.try_lock() {
            taps.clear();
        }
    }
    unsafe { libc::atexit(destroy_taps) };
    let _ = std::thread::Builder::new().name("lumora-audio".into()).spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut audio = Audio::new();
            audio.tick(true);
            loop {
                let wait = if watched() { Duration::from_millis(150) } else { Duration::from_secs(1) };
                let first = match rx.recv_timeout(wait) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                for cmd in first.into_iter().chain(rx.try_iter()) {
                    objc2::rc::autoreleasepool(|_| audio.run(cmd));
                }
                audio.tick(watched());
            }
        }));
        if result.is_err() {
            crate::log::line("audio: thread panicked; audio controls unavailable");
        }
    });
}

pub fn send(cmd: Command) {
    if let Some(tx) = TX.get() {
        let _ = tx.lock().unwrap().send(cmd);
    }
}

/// Keep snapshots fresh while the UI shows audio (cheap otherwise).
pub fn watch(on: bool) {
    watch_tab(on);
}

pub fn latest() -> Option<Arc<Snapshot>> {
    LATEST.lock().unwrap().clone()
}

/// Feedback for the mic hotkey (e.g. an on-screen "Mic muted").
pub fn on_mic_toggled(f: fn(bool, bool)) {
    let _ = ON_MIC_TOGGLED.set(f);
}

/// An app's remembered settings (only stored while not the defaults).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    volume: f32,
    muted: bool,
    output: Option<String>,
}

impl Default for Saved {
    fn default() -> Self {
        Saved { volume: 1.0, muted: false, output: None }
    }
}

fn saved_path() -> Option<std::path::PathBuf> {
    Some(crate::config::app_dir()?.join("audio-apps.json"))
}

fn mic_path() -> Option<std::path::PathBuf> {
    Some(crate::config::app_dir()?.join("mic-before-mute.json"))
}

struct AppTap {
    tap: ca::Tap,
    processes: Vec<ObjectId>,
    muting: bool,
    output: String,
}

/// A Core Audio process object.
struct Proc {
    obj: ObjectId,
    pid: i32,
    key: String,
    output: bool,
    input: bool,
}

struct Audio {
    saved: BTreeMap<String, Saved>,
    /// Process object -> (pid, key), read once.
    known: HashMap<ObjectId, (i32, String)>,
    /// Key -> friendly name.
    names: HashMap<String, String>,
    /// Process objects that played (.0) or recorded (.1) since we saw them.
    seen: HashMap<ObjectId, (bool, bool)>,
    /// Input volumes before a mute on mics without a mute control, by device
    /// UID. Saved, so unmuting after a restart restores the right level.
    mic_volume: HashMap<String, f32>,
    /// The user just changed an app: a tap may ask for the permission now.
    user_changed: bool,
    /// Don't retry a failed tap for a while.
    failed: HashMap<String, Instant>,
    /// Shown for a few seconds after a change that couldn't be made.
    error: Option<(String, Instant)>,
}

impl Audio {
    fn new() -> Self {
        let saved = saved_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Audio {
            saved,
            known: HashMap::new(),
            names: HashMap::new(),
            seen: HashMap::new(),
            mic_volume: mic_path()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
            user_changed: false,
            failed: HashMap::new(),
            error: None,
        }
    }

    fn save(&self) {
        let Some(p) = saved_path() else { return };
        let r = serde_json::to_string_pretty(&self.saved)
            .map_err(anyhow::Error::from)
            .and_then(|s| Ok(std::fs::write(&p, s)?));
        if let Err(e) = r {
            crate::log::line(&format!("audio: couldn't save {p:?}: {e}"));
        }
    }

    fn tick(&mut self, watching: bool) {
        let tapping = !TAPS.lock().unwrap().is_empty();
        if !watching && self.saved.is_empty() && !tapping {
            return;
        }
        objc2::rc::autoreleasepool(|_| {
            let procs = self.processes();
            self.sync_taps(&procs, watching);
            if watching {
                let snap = self.snapshot(&procs);
                *LATEST.lock().unwrap() = Some(Arc::new(snap));
            }
        });
    }

    /// Output or input devices: (object, Device).
    fn devices(&self, scope: u32) -> Vec<(ObjectId, Device)> {
        let default = ca::get::<u32>(ca::SYSTEM, if scope == OUTPUT { ca::DEFAULT_OUTPUT } else { ca::DEFAULT_INPUT }, ca::GLOBAL, 0);
        ca::ids(ca::SYSTEM, ca::DEVICES, ca::GLOBAL)
            .into_iter()
            .filter(|&d| ca::get::<u32>(d, ca::HIDDEN, ca::GLOBAL, 0) != Some(1))
            .filter(|&d| !ca::ids(d, ca::STREAMS, scope).is_empty())
            .filter_map(|d| {
                let id = ca::string(d, ca::UID)?;
                if id.starts_with(ca::AGGREGATE_PREFIX) {
                    return None;
                }
                let volume = ca::volume(d, scope);
                let muted = ca::mute(d, scope).unwrap_or(volume.is_some_and(|v| v < 0.001));
                Some((
                    d,
                    Device {
                        name: ca::string(d, ca::NAME).unwrap_or_else(|| id.clone()),
                        is_default: default == Some(d),
                        volume: volume.unwrap_or(1.0),
                        muted,
                        id,
                    },
                ))
            })
            .collect()
    }

    fn processes(&mut self) -> Vec<Proc> {
        let me = std::process::id() as i32;
        let objs = ca::ids(ca::SYSTEM, ca::PROCESSES, ca::GLOBAL);
        self.known.retain(|o, _| objs.contains(o));
        self.seen.retain(|o, _| objs.contains(o));
        let mut out = Vec::new();
        for obj in objs {
            if !self.known.contains_key(&obj) {
                let Some(pid) = ca::get::<i32>(obj, ca::PROCESS_PID, ca::GLOBAL, 0) else { continue };
                let (key, name) = app_name(pid, ca::string(obj, ca::PROCESS_BUNDLE));
                self.names.entry(key.clone()).or_insert(name);
                self.known.insert(obj, (pid, key));
            }
            let (pid, key) = self.known[&obj].clone();
            if pid == me || key.is_empty() {
                continue;
            }
            let output = ca::get::<u32>(obj, ca::PROCESS_OUTPUT, ca::GLOBAL, 0) == Some(1);
            let input = ca::get::<u32>(obj, ca::PROCESS_INPUT, ca::GLOBAL, 0) == Some(1);
            let seen = self.seen.entry(obj).or_default();
            seen.0 |= output;
            seen.1 |= input;
            out.push(Proc { obj, pid, key, output, input });
        }
        out
    }

    /// Make the taps match the settings: a muting tap for each app set away
    /// from the default, a level-only tap for playing apps while watched.
    fn sync_taps(&mut self, procs: &[Proc], watching: bool) {
        let permission = ca::capture_permission();
        let outputs = self.devices(OUTPUT);
        let Some(default_out) = outputs.iter().find(|(_, d)| d.is_default).map(|(_, d)| d.id.clone()) else { return };
        let mut groups: BTreeMap<&str, (Vec<ObjectId>, bool)> = BTreeMap::new();
        for p in procs {
            let g = groups.entry(&p.key).or_default();
            g.0.push(p.obj);
            g.1 |= p.output;
        }
        let mut taps = TAPS.lock().unwrap();
        // Unknown permission: only a user's change (or a tap that already
        // exists) may tap, so the prompt never appears by itself.
        let user_changed = std::mem::take(&mut self.user_changed);
        let mut want: BTreeMap<String, (Vec<ObjectId>, bool, f32, String)> = BTreeMap::new();
        for (key, (objs, playing)) in groups {
            if let Some(s) = self.saved.get(key) {
                let allowed = match permission {
                    Some(granted) => granted,
                    None => user_changed || taps.contains_key(key),
                };
                if !allowed {
                    continue;
                }
                let out = s.output.clone().filter(|o| outputs.iter().any(|(_, d)| &d.id == o)).unwrap_or(default_out.clone());
                want.insert(key.into(), (objs, true, if s.muted { 0.0 } else { s.volume }, out));
            } else if watching && playing && permission == Some(true) {
                want.insert(key.into(), (objs, false, 0.0, default_out.clone()));
            }
        }
        if permission == Some(false) && taps.values().any(|t| t.muting) {
            // Denied at the prompt: the taps would only silence the apps.
            self.error = Some((DENIED.into(), Instant::now()));
        }
        // Drop taps no longer wanted; a changed one is replaced below only once
        // its successor exists, so a quieted app never blips to full volume.
        taps.retain(|k, _| want.contains_key(k));
        let now = Instant::now();
        self.failed.retain(|_, t| now.duration_since(*t) < Duration::from_secs(10));
        for (key, (objs, muting, gain, out)) in want {
            if let Some(t) = taps.get(&key).filter(|t| t.processes == objs && t.muting == muting && t.output == out) {
                t.tap.state.gain.store(gain.to_bits(), Ordering::Relaxed);
                continue;
            }
            if self.failed.contains_key(&key) {
                continue;
            }
            match ca::Tap::new(&objs, muting, gain, &out) {
                Ok(tap) => {
                    taps.insert(key, AppTap { tap, processes: objs, muting, output: out });
                }
                Err(e) => {
                    crate::log::line(&format!("audio: no tap for {key}: {e}"));
                    if muting {
                        self.error = Some((format!("Couldn't change this app's sound: {e}"), now));
                    }
                    self.failed.insert(key, now);
                }
            }
        }
    }

    fn snapshot(&mut self, procs: &[Proc]) -> Snapshot {
        let mut snap = Snapshot {
            outputs: self.devices(OUTPUT).into_iter().map(|(_, d)| d).collect(),
            inputs: self.devices(INPUT).into_iter().map(|(_, d)| d).collect(),
            routing_available: true,
            ..Default::default()
        };
        if snap.outputs.is_empty() && snap.inputs.is_empty() {
            snap.error = Some("Core Audio reported no devices.".into());
        }
        if let Some((e, at)) = &self.error {
            if at.elapsed() < Duration::from_secs(8) {
                snap.error = Some(e.clone());
            }
        }
        let taps = TAPS.lock().unwrap();
        let mut apps: BTreeMap<&str, App> = BTreeMap::new();
        for p in procs {
            let (played, recorded) = self.seen.get(&p.obj).copied().unwrap_or_default();
            if !played && !recorded {
                continue;
            }
            let app = apps.entry(&p.key).or_insert_with(|| {
                let s = self.saved.get(&p.key).cloned().unwrap_or_default();
                App {
                    key: p.key.clone(),
                    name: self.names.get(&p.key).cloned().unwrap_or_else(|| p.key.clone()),
                    volume: s.volume,
                    muted: s.muted,
                    output: s.output,
                    peak: taps.get(&p.key).map_or(0.0, |t| t.tap.state.take_peak()),
                    ..Default::default()
                }
            });
            if !app.pids.contains(&(p.pid as u32)) {
                app.pids.push(p.pid as u32);
            }
            app.active |= p.output;
            app.uses_mic |= p.input;
            app.has_output |= played;
        }
        let mut apps: Vec<App> = apps.into_values().collect();
        apps.sort_by(|a, b| b.active.cmp(&a.active).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        snap.apps = apps;
        snap
    }

    /// The device with this UID and the direction a command for it means:
    /// the UI only changes the default output and the default input.
    fn find(&self, uid: &str) -> Option<(ObjectId, u32)> {
        let obj = ca::ids(ca::SYSTEM, ca::DEVICES, ca::GLOBAL).into_iter().find(|&d| ca::string(d, ca::UID).as_deref() == Some(uid))?;
        let is_default = |sel| ca::get::<u32>(ca::SYSTEM, sel, ca::GLOBAL, 0) == Some(obj);
        // ponytail: a device that is both the default output and input (a
        // USB headset) gets the output; split the ids by direction if needed.
        let input = (is_default(ca::DEFAULT_INPUT) && !is_default(ca::DEFAULT_OUTPUT)) || ca::ids(obj, ca::STREAMS, OUTPUT).is_empty();
        Some((obj, if input { INPUT } else { OUTPUT }))
    }

    fn set_device_mute(&mut self, dev: ObjectId, scope: u32, muted: bool) -> bool {
        if ca::set_mute(dev, scope, muted) {
            return true;
        }
        // No mute control (some mics): mute by volume.
        let Some(uid) = ca::string(dev, ca::UID) else { return false };
        let done = if muted {
            if let Some(v) = ca::volume(dev, scope).filter(|v| *v > 0.001) {
                self.mic_volume.insert(uid, v);
            }
            ca::set_volume(dev, scope, 0.0)
        } else {
            // Unknown level before the mute: leave it rather than guess.
            let Some(v) = self.mic_volume.remove(&uid) else { return false };
            ca::set_volume(dev, scope, v)
        };
        if let Some(p) = mic_path() {
            let _ = serde_json::to_string(&self.mic_volume).map(|text| std::fs::write(p, text));
        }
        done
    }

    fn change_app(&mut self, key: String, f: impl FnOnce(&mut Saved)) {
        if ca::capture_permission() == Some(false) {
            self.error = Some((DENIED.into(), Instant::now()));
            return;
        }
        let s = self.saved.entry(key.clone()).or_default();
        f(s);
        if *s == Saved::default() {
            self.saved.remove(&key);
        }
        self.failed.remove(&key);
        self.user_changed = true;
        self.save();
    }

    fn run(&mut self, cmd: Command) {
        match cmd {
            Command::DeviceVolume { id, volume } => {
                if let Some((dev, scope)) = self.find(&id) {
                    if !ca::set_volume(dev, scope, volume) {
                        crate::log::line(&format!("audio: {id} has no volume control"));
                    }
                }
            }
            Command::DeviceMute { id, muted } => {
                if let Some((dev, scope)) = self.find(&id) {
                    if !self.set_device_mute(dev, scope, muted) {
                        crate::log::line(&format!("audio: {id} can't be muted"));
                    }
                }
            }
            Command::AppVolume { key, volume } => self.change_app(key, |s| s.volume = volume.clamp(0.0, 1.0)),
            Command::AppMute { key, muted } => self.change_app(key, |s| s.muted = muted),
            Command::AppDevice { key, flow: Flow::Output, device } => self.change_app(key, |s| s.output = device),
            Command::AppDevice { flow: Flow::Input, .. } => {
                crate::log::line("audio: macOS can't choose a mic per app");
            }
            Command::ToggleMicMute => {
                // "Mic muted" must mean no mic is live: the default mic
                // decides the new state and every mic follows it.
                let default = ca::get::<u32>(ca::SYSTEM, ca::DEFAULT_INPUT, ca::GLOBAL, 0);
                let mut mics: Vec<(ObjectId, Device)> = self.devices(INPUT);
                mics.sort_by_key(|(d, _)| Some(*d) != default);
                // Mics with no mute or volume control at all (an iPhone's
                // Continuity mic) can't follow; leaving them out keeps the
                // hotkey from always reporting a failure.
                mics.retain(|(d, dev)| {
                    let control = ca::mute(*d, INPUT).is_some() || ca::volume(*d, INPUT).is_some();
                    if !control && !dev.is_default {
                        crate::log::line(&format!("audio: {} has no mute or volume control", dev.name));
                    }
                    control || dev.is_default
                });
                let Some(target) = mics.first().map(|(_, d)| !d.muted) else { return };
                let failed = mics.iter().filter(|(d, _)| !self.set_device_mute(*d, INPUT, target)).count();
                if failed > 0 {
                    crate::log::line(&format!("audio: couldn't (un)mute {failed} mic(s)"));
                }
                if let Some(f) = ON_MIC_TOGGLED.get() {
                    f(target, failed == 0);
                }
            }
        }
    }
}

/// (key, friendly name) for a process: key is the lower-case bundle id, or
/// the lower-case executable path for processes without one.
fn app_name(pid: i32, bundle: Option<String>) -> (String, String) {
    use objc2_app_kit::NSRunningApplication;
    let path = {
        let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
    };
    let key = match bundle.as_deref().filter(|b| !b.is_empty()) {
        Some(b) => b.to_lowercase(),
        None => path.clone().unwrap_or_default().to_lowercase(),
    };
    let name = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|a| a.localizedName())
        .map(|n| n.to_string())
        .or_else(|| path.as_deref().and_then(|p| p.rsplit('/').next()).map(String::from))
        .unwrap_or_else(|| key.clone());
    (key, name)
}

