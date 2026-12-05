//! What this system supports, so the UI only shows controls that work.
//! (Per-OS implementations live next to the Windows modules; the Linux and
//! macOS ones are in platform/unix/.)

#[derive(Clone, Copy, Debug)]
pub struct Caps {
    /// Motherboard fan control.
    pub fans: bool,
    /// Power modes (Saver / Balanced / Performance).
    pub power: bool,
    /// Per-app volume, mute and device choice.
    pub audio_per_app: bool,
    /// The in-game performance overlay and its hotkey.
    pub overlay: bool,
    /// Start at login.
    pub autostart: bool,
    /// RAM lighting (needs SMBus access).
    pub ram_lighting: bool,
    /// Game profiles (needs fullscreen game detection).
    pub game_profiles: bool,
    /// Instant replay and recording.
    pub clips: bool,
    /// Phone and tablet button deck.
    pub deck: bool,
}

pub fn caps() -> Caps {
    if cfg!(windows) {
        Caps { fans: true, power: true, audio_per_app: true, overlay: true, autostart: true, ram_lighting: true, game_profiles: true, clips: true, deck: true }
    } else {
        // Linux/macOS: start at login works; the rest is planned.
        Caps { fans: false, power: false, audio_per_app: false, overlay: false, autostart: true, ram_lighting: false, game_profiles: false, clips: false, deck: !cfg!(target_os = "macos") }
    }
}

/// What "start with the computer" is called on this system.
pub fn autostart_label() -> &'static str {
    if cfg!(windows) {
        "Start with Windows"
    } else {
        "Start at login"
    }
}
