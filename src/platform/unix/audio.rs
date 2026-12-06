//! Per-app audio on Linux: talks to PulseAudio / PipeWire (pipewire-pulse)
//! through `pactl`, so there is no extra library to link.

pub use crate::audio_types::*;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;

static SNAP: Mutex<Option<Arc<Snapshot>>> = Mutex::new(None);
static WATCH: AtomicBool = AtomicBool::new(false);
static TX: OnceLock<mpsc::Sender<Command>> = OnceLock::new();
static MIC_CB: Mutex<Option<fn(bool, bool)>> = Mutex::new(None);
/// App key -> (sink-input indexes, source-output indexes) from the last poll.
static INDEX: Mutex<BTreeMap<String, (Vec<u32>, Vec<u32>)>> = Mutex::new(BTreeMap::new());

fn pactl(args: &[&str]) -> Option<String> {
    crate::platform::output_timeout("pactl", args, Duration::from_secs(3))
}

fn pactl_json(what: &str) -> Option<Vec<Value>> {
    let s = pactl(&["-f", "json", "list", what])?;
    match serde_json::from_str::<Value>(&s).ok()? {
        Value::Array(a) => Some(a),
        _ => None,
    }
}

fn vol_of(v: &Value) -> f32 {
    let Some(map) = v.get("volume").and_then(Value::as_object) else { return 0.0 };
    let best = map
        .values()
        .filter_map(|c| c.get("value_percent").and_then(Value::as_str))
        .filter_map(|p| p.trim_end_matches('%').trim().parse::<f32>().ok())
        .fold(0.0f32, f32::max);
    (best / 100.0).clamp(0.0, 1.5)
}

fn devices(list: Vec<Value>, default: &str, monitors: bool) -> Vec<Device> {
    list.iter()
        .filter(|d| monitors || d.get("monitor_of_sink").map_or(true, Value::is_null))
        .map(|d| {
            let id = d.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
            Device {
                name: d.get("description").and_then(Value::as_str).unwrap_or(&id).to_string(),
                is_default: id == default,
                volume: vol_of(d),
                muted: d.get("mute").and_then(Value::as_bool).unwrap_or(false),
                id,
            }
        })
        .collect()
}

fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get("properties")?.get(key)?.as_str()
}

fn app_key(v: &Value) -> Option<(String, String)> {
    let binary = prop(v, "application.process.binary").or_else(|| prop(v, "application.name"))?;
    // Skip PipeWire/Pulse internals (level meters, volume-control apps).
    let lower = binary.to_lowercase();
    if lower.contains("pavucontrol") || lower.contains("pactl") || lower == "pipewire" {
        return None;
    }
    let name = prop(v, "application.name").unwrap_or(binary).to_string();
    Some((lower, name))
}

fn poll() -> Snapshot {
    let mut snap = Snapshot { routing_available: true, ..Default::default() };
    let (Some(sinks), Some(sources)) = (pactl_json("sinks"), pactl_json("sources")) else {
        snap.error = Some("Couldn't talk to PulseAudio/PipeWire (is `pactl` installed?)".into());
        return snap;
    };
    let def_sink = pactl(&["get-default-sink"]).unwrap_or_default();
    let def_src = pactl(&["get-default-source"]).unwrap_or_default();
    snap.outputs = devices(sinks.clone(), &def_sink, true);
    snap.inputs = devices(sources.clone(), &def_src, false);

    let sink_name = |idx: u64, list: &[Value]| -> Option<String> {
        list.iter().find(|s| s.get("index").and_then(Value::as_u64) == Some(idx)).and_then(|s| s.get("name")?.as_str().map(String::from))
    };
    let (raw_sinks, raw_sources) = (sinks, sources);

    let mut apps: BTreeMap<String, App> = BTreeMap::new();
    let mut idx: BTreeMap<String, (Vec<u32>, Vec<u32>)> = BTreeMap::new();
    for si in pactl_json("sink-inputs").unwrap_or_default() {
        let Some((key, name)) = app_key(&si) else { continue };
        let i = si.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
        let app = apps.entry(key.clone()).or_insert_with(|| App { key: key.clone(), name, ..Default::default() });
        app.has_output = true;
        app.active = !si.get("corked").and_then(Value::as_bool).unwrap_or(false);
        app.volume = app.volume.max(vol_of(&si));
        app.muted = si.get("mute").and_then(Value::as_bool).unwrap_or(false);
        if let Some(pid) = prop(&si, "application.process.id").and_then(|p| p.parse().ok()) {
            if !app.pids.contains(&pid) {
                app.pids.push(pid);
            }
        }
        app.output = si.get("sink").and_then(Value::as_u64).and_then(|s| sink_name(s, &raw_sinks)).filter(|n| *n != def_sink);
        idx.entry(key).or_default().0.push(i);
    }
    for so in pactl_json("source-outputs").unwrap_or_default() {
        let Some((key, name)) = app_key(&so) else { continue };
        let i = so.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
        let app = apps.entry(key.clone()).or_insert_with(|| App { key: key.clone(), name, ..Default::default() });
        app.uses_mic = true;
        app.input = so.get("source").and_then(Value::as_u64).and_then(|s| sink_name(s, &raw_sources)).filter(|n| *n != def_src);
        idx.entry(key).or_default().1.push(i);
    }
    let mut list: Vec<App> = apps.into_values().collect();
    list.sort_by(|a, b| b.active.cmp(&a.active).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    snap.apps = list;
    *INDEX.lock().unwrap() = idx;
    snap
}

fn pct(v: f32) -> String {
    format!("{}%", (v.clamp(0.0, 1.5) * 100.0).round() as u32)
}

fn run(cmd: Command) {
    let ids = |key: &str| INDEX.lock().unwrap().get(key).cloned().unwrap_or_default();
    match cmd {
        Command::DeviceVolume { id, volume } => {
            let kind = if sink_exists(&id) { "sink" } else { "source" };
            pactl(&[&format!("set-{kind}-volume"), "--", &id, &pct(volume)]);
        }
        Command::DeviceMute { id, muted } => {
            let kind = if sink_exists(&id) { "sink" } else { "source" };
            pactl(&[&format!("set-{kind}-mute"), "--", &id, if muted { "1" } else { "0" }]);
        }
        Command::AppVolume { key, volume } => {
            for i in ids(&key).0 {
                pactl(&["set-sink-input-volume", &i.to_string(), &pct(volume)]);
            }
        }
        Command::AppMute { key, muted } => {
            for i in ids(&key).0 {
                pactl(&["set-sink-input-mute", &i.to_string(), if muted { "1" } else { "0" }]);
            }
        }
        Command::AppDevice { key, flow, device } => {
            let (outs, ins) = ids(&key);
            match flow {
                Flow::Output => {
                    let dev = device.or_else(|| pactl(&["get-default-sink"])).unwrap_or_default();
                    for i in outs {
                        pactl(&["move-sink-input", &i.to_string(), &dev]);
                    }
                }
                Flow::Input => {
                    let dev = device.or_else(|| pactl(&["get-default-source"])).unwrap_or_default();
                    for i in ins {
                        pactl(&["move-source-output", &i.to_string(), &dev]);
                    }
                }
            }
        }
        Command::ToggleMicMute => {
            let ok = pactl(&["set-source-mute", "@DEFAULT_SOURCE@", "toggle"]).is_some();
            let muted = pactl(&["get-source-mute", "@DEFAULT_SOURCE@"]).map_or(false, |s| s.contains("yes"));
            if let Some(cb) = *MIC_CB.lock().unwrap() {
                cb(muted, ok);
            }
        }
    }
}

/// Slider drags send many volume commands: only the last one per target matters.
fn coalesce(cmds: Vec<Command>) -> Vec<Command> {
    let mut out: Vec<Command> = Vec::new();
    for c in cmds {
        let same = |o: &Command| match (o, &c) {
            (Command::DeviceVolume { id: a, .. }, Command::DeviceVolume { id: b, .. }) => a == b,
            (Command::AppVolume { key: a, .. }, Command::AppVolume { key: b, .. }) => a == b,
            _ => false,
        };
        out.retain(|o| !same(o));
        out.push(c);
    }
    out
}

fn sink_exists(id: &str) -> bool {
    pactl(&["get-sink-volume", "--", id]).is_some()
}

pub fn spawn() {
    if TX.get().is_some() {
        return;
    }
    let (tx, rx) = mpsc::channel();
    let _ = TX.set(tx);
    std::thread::spawn(move || {
        *SNAP.lock().unwrap() = Some(Arc::new(poll()));
        loop {
            let wait = if WATCH.load(Ordering::Relaxed) { Duration::from_millis(700) } else { Duration::from_secs(5) };
            match rx.recv_timeout(wait) {
                Ok(first) => {
                    let mut batch = vec![first];
                    while let Ok(more) = rx.try_recv() {
                        batch.push(more);
                    }
                    for cmd in coalesce(batch) {
                        run(cmd);
                    }
                    // Refresh once so the sliders don't snap back.
                    *SNAP.lock().unwrap() = Some(Arc::new(poll()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if WATCH.load(Ordering::Relaxed) {
                        *SNAP.lock().unwrap() = Some(Arc::new(poll()));
                    }
                }
                Err(_) => break,
            }
        }
    });
}

pub fn send(cmd: Command) {
    spawn();
    if let Some(tx) = TX.get() {
        let _ = tx.send(cmd);
    }
}

pub fn watch(on: bool) {
    WATCH.store(on, Ordering::Relaxed);
}

pub fn latest() -> Option<Arc<Snapshot>> {
    SNAP.lock().unwrap().clone()
}

pub fn on_mic_toggled(f: fn(bool, bool)) {
    *MIC_CB.lock().unwrap() = Some(f);
}
