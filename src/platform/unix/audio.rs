//! Per-app audio: not yet on Linux/macOS (Linux/macOS support: planned;
//! Linux will use PipeWire / PulseAudio).

pub use crate::audio_types::*;
use std::sync::Arc;

pub fn spawn() {}

pub fn send(_cmd: Command) {}

pub fn watch(_on: bool) {}

pub fn latest() -> Option<Arc<Snapshot>> {
    None
}

pub fn on_mic_toggled(_f: fn(bool, bool)) {}
