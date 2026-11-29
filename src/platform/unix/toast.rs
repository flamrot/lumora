//! On-screen notices and the mic hotkey: not yet on Linux/macOS
//! (Linux/macOS support: planned).

pub const MIC_HOTKEY_LABEL: &str = "Ctrl+Shift+F10";

pub fn mic_hotkey_registered() -> bool {
    false
}

pub fn spawn() {}

pub fn show(_text: &str, _accent: (u8, u8, u8)) {}
