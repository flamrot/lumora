//! Tiny diagnostic log. Elevated runs write to %ProgramFiles%\Lumora\
//! lumora.log (only administrators can change that folder, so an elevated
//! write can't be redirected through a user-controlled path); normal runs
//! write to the user's %TEMP%\lumora.log. Trimmed at startup.

use std::io::Write;
use std::sync::OnceLock;

fn path() -> Option<&'static std::path::PathBuf> {
    static PATH: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        if crate::autostart::is_elevated() {
            // Only if the protected install folder exists; never fall back to
            // a user-writable location while elevated.
            crate::autostart::install_dir().ok().filter(|d| d.is_dir()).map(|d| d.join("lumora.log"))
        } else {
            Some(std::env::temp_dir().join("lumora.log"))
        }
    })
    .as_ref()
}

/// Trim the log at startup so it can't grow without bound.
pub fn init() {
    if let Some(p) = path() {
        if std::fs::metadata(p).is_ok_and(|m| m.len() > 200_000) {
            let _ = std::fs::remove_file(p);
        }
    }
    line(&format!(
        "--- Lumora {} start, pid {}, elevated {}, args {:?}",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        crate::autostart::is_elevated(),
        std::env::args().skip(1).collect::<Vec<_>>()
    ));
}

pub fn line(msg: &str) {
    let Some(p) = path() else { return };
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "[{secs}] {msg}");
    }
}
