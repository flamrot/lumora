//! "Set up device access" (Linux): installs Lumora's udev rules so the logged-in user can open
//! its lighting devices and the chipset SMBus without OpenRGB's rules. Only the Lighting view's
//! button calls `start`. What runs as root is fixed: one pkexec prompt for a script built from
//! the rules embedded at build time and absolute tool paths.

use crate::shared::Handle;
use std::sync::Mutex;

const RULES: &str = include_str!("../assets/linux/60-lumora.rules");
const DEST: &str = "/etc/udev/rules.d/60-lumora.rules";

/// A scan warning that means a device or the SMBus is there but can't be opened. Matched on
/// the io::Error code, which is in every such message whatever the language.
pub fn needed(warnings: &[String]) -> bool {
    warnings.iter().any(|w| w.contains("(os error 13)"))
}

/// Write the rules to `dest`, reload udev and re-run the rules for the devices they cover.
fn script(dest: &str, udevadm: &str) -> String {
    format!(
        "umask 022 && cat > {dest} <<'LUMORA_RULES' && {udevadm} control --reload && {udevadm} trigger --subsystem-match=hidraw --subsystem-match=i2c-dev && {udevadm} settle --timeout=10\n{RULES}LUMORA_RULES\n"
    )
}

/// What the Lighting view shows after a run, from pkexec's exit code (126: dialog dismissed).
fn message(code: Option<i32>) -> Option<&'static str> {
    match code {
        Some(0) => None,
        Some(126) => Some("Setup was cancelled."),
        _ => Some("Setup did not finish. See the Linux notes in Lumora's README to do it by hand."),
    }
}

#[derive(Clone, Copy, Default)]
pub struct State {
    pub running: bool,
    pub message: Option<&'static str>,
}

static STATE: Mutex<State> = Mutex::new(State {
    running: false,
    message: None,
});

pub fn state() -> State {
    *STATE.lock().unwrap_or_else(|p| p.into_inner())
}

/// Run the setup on a short-lived thread, then rescan; the UI shows `state()` meanwhile.
pub fn start(shared: Handle) {
    {
        let mut s = STATE.lock().unwrap_or_else(|p| p.into_inner());
        if s.running {
            return;
        }
        *s = State { running: true, message: None };
    }
    let spawned = std::thread::Builder::new().name("device-access".into()).spawn(move || {
        let code = run();
        *STATE.lock().unwrap_or_else(|p| p.into_inner()) = State { running: false, message: message(code) };
        if code == Some(0) {
            shared.lock().rescan();
        }
    });
    if spawned.is_err() {
        *STATE.lock().unwrap_or_else(|p| p.into_inner()) = State { running: false, message: message(None) };
    }
}

fn run() -> Option<i32> {
    use crate::deck_sup::{linux_tool, run_limited};
    let (pkexec, sh, udevadm) = (linux_tool("pkexec")?, linux_tool("sh")?, linux_tool("udevadm")?);
    let mut cmd = std::process::Command::new(pkexec);
    cmd.args([sh.as_str(), "-c", &script(DEST, &udevadm)]);
    run_limited(&mut cmd, std::time::Duration::from_secs(120)).map(|r| r.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The script really writes the rules byte for byte and then runs udevadm (here `true`).
    #[test]
    fn script_writes_the_rules() {
        let dir = std::env::temp_dir().join(format!("lumora-udev-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("60-lumora.rules");
        let out = std::process::Command::new("sh")
            .args(["-c", &script(dest.to_str().unwrap(), "true")])
            .status()
            .unwrap();
        assert!(out.success());
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), RULES);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn needed_only_for_permission_errors() {
        let w = |s: &str| vec![s.to_string()];
        assert!(needed(&w("MSI peripherals: MSI Clutch GM11: Permission denied (os error 13) (Linux needs ...)")));
        assert!(needed(&w("RAM: can't open /dev/i2c-8 (Permission denied (os error 13)); ...")));
        assert!(!needed(&w("Razer: Basilisk V3: no answer")));
        assert_eq!(message(Some(0)), None);
        assert_eq!(message(Some(126)), Some("Setup was cancelled."));
    }
}
