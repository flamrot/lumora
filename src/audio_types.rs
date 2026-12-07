//! Audio types (shared by every platform; the Windows audio engine lives in
//! audio.rs).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    Output,
    Input,
}


#[derive(Clone, Debug, Default)]
pub struct Device {
    /// Windows endpoint id (stable across restarts).
    pub id: String,
    pub name: String,
    /// The Windows default device for this direction.
    pub is_default: bool,
    /// 0.0 ..= 1.0
    pub volume: f32,
    pub muted: bool,
}

#[derive(Clone, Debug, Default)]
pub struct App {
    /// Grouping key: lower-case full exe path, or "system".
    pub key: String,
    /// Friendly name (the exe's description, e.g. "Google Chrome").
    pub name: String,
    pub pids: Vec<u32>,
    /// 0.0 ..= 1.0 (of the device volume)
    pub volume: f32,
    pub muted: bool,
    /// Current output level 0.0 ..= 1.0, for a meter.
    pub peak: f32,
    /// Playing sound right now (others played earlier and are idle).
    pub active: bool,
    /// Has an open microphone stream.
    pub uses_mic: bool,
    /// Has a playback session (volume and mute work); false for mic-only apps.
    pub has_output: bool,
    /// Output / mic chosen for this app; None = Windows default.
    pub output: Option<String>,
    pub input: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub outputs: Vec<Device>,
    pub inputs: Vec<Device>,
    pub apps: Vec<App>,
    /// Per-app device choice works on this Windows version.
    pub routing_available: bool,
    pub error: Option<String>,
}

impl Snapshot {
    pub fn default_input(&self) -> Option<&Device> {
        self.inputs.iter().find(|d| d.is_default)
    }
    pub fn default_output(&self) -> Option<&Device> {
        self.outputs.iter().find(|d| d.is_default)
    }
}

/// Who wants fresh snapshots, one bit each, so the Audio tab closing never
/// stops the deck's updates (or the other way round).
static WATCHERS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
const TAB: u8 = 1;
const DECK: u8 = 2;

fn set_watcher(bit: u8, on: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    if on {
        WATCHERS.fetch_or(bit, Relaxed);
    } else {
        WATCHERS.fetch_and(!bit, Relaxed);
    }
}

/// The audio thread keeps snapshots fresh while this is true.
pub(crate) fn watched() -> bool {
    WATCHERS.load(std::sync::atomic::Ordering::Relaxed) != 0
}

/// The Audio tab (and `lumora --audio`) is showing audio.
pub(crate) fn watch_tab(on: bool) {
    set_watcher(TAB, on);
}

/// A deck phone shows a volume widget.
pub fn watch_deck(on: bool) {
    set_watcher(DECK, on);
}

#[derive(Debug, PartialEq)]
pub enum Command {
    DeviceVolume { id: String, volume: f32 },
    DeviceMute { id: String, muted: bool },
    AppVolume { key: String, volume: f32 },
    AppMute { key: String, muted: bool },
    /// Choose the output or mic for an app (None = back to the default).
    AppDevice { key: String, flow: Flow, device: Option<String> },
    /// Mute/unmute the default microphone (the mic hotkey).
    ToggleMicMute,
}

