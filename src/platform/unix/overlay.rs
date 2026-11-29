//! The in-game performance overlay: not yet on Linux/macOS (Linux/macOS
//! support: planned; Linux will hand off to MangoHud / gamescope).

pub use crate::overlay_types::*;

pub const HOTKEY_LABEL: &str = "Ctrl+Shift+F9";

pub fn hotkey_registered() -> bool {
    false
}

pub fn spawn(_cfg: OverlayConfig) {}

pub fn apply(_cfg: OverlayConfig) {}

pub fn shutdown() {}

pub fn on_hotkey_toggle(_cb: fn(bool)) {}

/// Re-evaluate visibility after another setting changed. Linux/macOS
/// support: planned (no overlay yet).
pub fn recheck() {}
