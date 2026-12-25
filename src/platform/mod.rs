//! What this system supports, so the UI only shows controls that work.
//! (Per-OS implementations live next to the Windows modules; the Linux and
//! macOS ones are in platform/unix/ and platform/macos/.)

#[cfg(target_os = "macos")]
pub mod macos;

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
    } else if cfg!(target_os = "macos") {
        // No motherboard fan control or SMBus RAM on a Mac.
        Caps { fans: false, power: true, audio_per_app: true, overlay: true, autostart: true, ram_lighting: false, game_profiles: true, clips: true, deck: true }
    } else {
        // Linux: sound, power, fans, games, clips; the overlay is MangoHud; RAM lighting via i2c-dev.
        let linux = cfg!(target_os = "linux");
        Caps { fans: linux, power: linux && have("powerprofilesctl"), audio_per_app: linux, overlay: mangohud(), autostart: true, ram_lighting: linux, game_profiles: linux, clips: linux, deck: true }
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

/// The Linux overlay is MangoHud's (see platform/unix/overlay.rs).
fn mangohud() -> bool {
    #[cfg(not(windows))]
    return crate::overlay::available();
    #[cfg(windows)]
    false
}

/// Is this program on PATH?
fn have(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}

/// Run a helper program and return its stdout, killing it if it takes longer
/// than `limit` (a wedged driver or D-Bus call must not hang a worker or the UI).
#[cfg(not(windows))]
pub fn output_timeout(program: &str, args: &[&str], limit: std::time::Duration) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut child = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    // Read on a thread so a large output can't fill the pipe and stall the child.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        let _ = tx.send(s);
    });
    match rx.recv_timeout(limit) {
        Ok(text) => child.wait().ok()?.success().then(|| text.trim().to_string()),
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            None
        }
    }
}
