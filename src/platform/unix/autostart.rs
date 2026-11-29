//! Start at login on Linux and macOS.
//!
//! Linux: an XDG autostart entry (~/.config/autostart/lumora.desktop),
//! which every desktop (KDE, GNOME, SteamOS desktop mode) honours.
//! macOS: a LaunchAgent (~/Library/LaunchAgents/app.lumora.plist).
//! No elevated copy or scheduled task here: Lumora runs as the user.

use anyhow::{bail, Context, Result};
use std::path::PathBuf;

pub fn is_elevated() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

/// The user id, standing in for Windows' SID in the few places that pass it.
pub fn current_user_sid() -> Result<String> {
    // SAFETY: getuid has no preconditions.
    Ok(unsafe { libc::getuid() }.to_string())
}

/// No protected install folder on Linux/macOS.
pub fn install_dir() -> Result<PathBuf> {
    bail!("not used on this system")
}

fn entry_path() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        Some(dirs::home_dir()?.join("Library/LaunchAgents/app.lumora.plist"))
    } else {
        Some(dirs::config_dir()?.join("autostart/lumora.desktop"))
    }
}

pub fn is_enabled() -> bool {
    entry_path().is_some_and(|p| p.exists())
}

pub fn any_enabled() -> bool {
    is_enabled()
}

pub fn migrate_legacy() {}

pub fn apply_elevated(_enable: bool, _sid: &str) -> Result<()> {
    bail!("not used on this system")
}

pub fn run_task_now() -> Result<()> {
    bail!("not used on this system")
}

/// Turn start-at-login on or off for the current user.
pub fn set(enable: bool) -> Result<()> {
    let path = entry_path().context("no home folder")?;
    if !enable {
        match std::fs::remove_file(&path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
    let exe = std::env::current_exe()?;
    let exe = exe.display().to_string();
    let text = if cfg!(target_os = "macos") {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\"><dict>\n\
             <key>Label</key><string>app.lumora</string>\n\
             <key>ProgramArguments</key><array><string>{exe}</string><string>--tray</string></array>\n\
             <key>RunAtLoad</key><true/>\n\
             </dict></plist>\n"
        )
    } else {
        // Quote the path for the Exec key (spaces in AppImage/Flatpak paths).
        let quoted = format!("\"{}\"", exe.replace('\\', "\\\\").replace('"', "\\\""));
        format!(
            "[Desktop Entry]\nType=Application\nName=Lumora\nComment=Lighting, overlay, fans, audio and power\n\
             Exec={quoted} --tray\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
        )
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, text)?;
    Ok(())
}
