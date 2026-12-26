//! On-screen notices: not yet on Linux. The mic hotkey is in hotkeys.rs.

pub const MIC_HOTKEY_LABEL: &str = "Ctrl+Shift+F10";

pub fn mic_hotkey_registered() -> bool {
    #[cfg(target_os = "linux")]
    return crate::hotkeys::mic_ok();
    #[cfg(not(target_os = "linux"))]
    false
}

pub fn spawn() {}

pub fn show(_text: &str, _accent: (u8, u8, u8)) {}
