//! Start the deck host (Linux/macOS). Lumora runs as the user here, so a
//! plain child process is enough; refuse outright if we are root.

use std::process::{Child, Command, Stdio};

/// Running as root?
pub fn elevated() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

/// Start `<this exe> --deck-host --control <addr>` with the key in `LUMORA_DECK_KEY`:
/// the environment, unlike the command line, isn't visible to other users.
/// Returns the child for the supervisor to reap or kill.
pub fn launch(addr: &str, key: &str) -> Result<Option<Child>, String> {
    if elevated() {
        return Err("Deck can't run as root.".into());
    }
    let exe = std::env::current_exe()
        .map_err(|e| format!("Could not find Lumora's program file ({e})."))?;
    let child = Command::new(exe)
        .args(["--deck-host", "--control", addr])
        .env("LUMORA_DECK_KEY", key)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not start Deck ({e})."))?;
    Ok(Some(child))
}
