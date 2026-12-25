//! Power modes on Linux through power-profiles-daemon, or tuned-ppd on Fedora
//! and Bazzite, which serves the same D-Bus API (but no `powerprofilesctl`).
//! Talked to with `busctl`; `powerprofilesctl` where there's no busctl.
//! While a game runs, its own power choice (Games tab) or else "Performance
//! while gaming" switches the profile, and the previous one comes back afterwards.

pub use crate::power_types::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

static GAME_SWITCH: AtomicBool = AtomicBool::new(false);
static WATCHER: AtomicBool = AtomicBool::new(false);
/// Set by shutdown(): no more game switches after that.
static STOPPED: AtomicBool = AtomicBool::new(false);
/// Held for each switch and by shutdown(), so quitting never lands mid-switch.
static TRANSITION: Mutex<()> = Mutex::new(());
/// The profile to go back to after a game-triggered switch, and the mode switched to.
static BOOST: Mutex<Option<(String, Mode)>> = Mutex::new(None);

const DAEMON: &str = "net.hadess.PowerProfiles";
const OBJECT: &str = "/net/hadess/PowerProfiles";
const TIMEOUT: Duration = Duration::from_secs(4);

/// The active profile ("balanced"), if a daemon answers.
fn get() -> Option<String> {
    match crate::platform::output_timeout("busctl", &["--system", "get-property", DAEMON, OBJECT, DAEMON, "ActiveProfile"], TIMEOUT) {
        Some(out) => profile_of(&out),
        None => crate::platform::output_timeout("powerprofilesctl", &["get"], TIMEOUT),
    }
}

/// busctl prints a string property as `s "balanced"`.
fn profile_of(busctl: &str) -> Option<String> {
    busctl.trim().strip_prefix("s \"")?.strip_suffix('"').map(str::to_string)
}

fn put(profile: &str) -> bool {
    crate::platform::output_timeout("busctl", &["--system", "set-property", DAEMON, OBJECT, DAEMON, "ActiveProfile", "s", profile], TIMEOUT).is_some()
        || crate::platform::output_timeout("powerprofilesctl", &["set", profile], TIMEOUT).is_some()
}

/// Is there a power profiles daemon to talk to? Asked once.
pub fn available() -> bool {
    static ANSWERS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ANSWERS.get_or_init(|| get().is_some())
}

fn name(mode: Mode) -> &'static str {
    match mode {
        Mode::Saver => "power-saver",
        Mode::Balanced => "balanced",
        Mode::Performance => "performance",
    }
}

pub fn current() -> State {
    let plan = get().unwrap_or_default();
    let mode = Mode::ALL.into_iter().find(|m| name(*m) == plan);
    State { mode, plan_name: plan, game_boost: BOOST.lock().unwrap_or_else(|p| p.into_inner()).is_some() }
}

pub fn set(mode: Mode) -> bool {
    *BOOST.lock().unwrap_or_else(|p| p.into_inner()) = None;
    put(name(mode))
}

fn ensure_watcher() {
    if WATCHER.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_secs(3));
        let gaming = crate::gaming::fullscreen_app_in_front();
        // The game's profile decides; otherwise "Performance while gaming".
        let want = if gaming {
            crate::profiles::active().and_then(|p| p.power).or(GAME_SWITCH.load(Ordering::SeqCst).then_some(Mode::Performance))
        } else {
            None
        };
        let _t = TRANSITION.lock().unwrap_or_else(|p| p.into_inner());
        if STOPPED.load(Ordering::SeqCst) {
            continue;
        }
        // Never hold BOOST across a daemon call: the UI reads it too.
        let boost = BOOST.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if want == boost.as_ref().map(|b| b.1) {
            continue;
        }
        // The user's own profile from before the first game switch; it stays
        // the one to go back to when one game's choice follows another.
        let base = boost.as_ref().map(|b| b.0.clone()).or_else(get);
        let Some(base) = base else { continue };
        match want {
            Some(mode) if base != name(mode) => {
                if put(name(mode)) {
                    *BOOST.lock().unwrap_or_else(|p| p.into_inner()) = Some((base, mode));
                }
            }
            // Back to the user's profile (no game, or the game wants it);
            // forgotten only once that worked.
            _ => {
                if boost.is_none() || put(&base) {
                    *BOOST.lock().unwrap_or_else(|p| p.into_inner()) = None;
                }
            }
        }
    });
}

/// Also called when game profiles change: the watcher runs once anything needs it.
pub fn set_game_switch(on: bool) {
    GAME_SWITCH.store(on, Ordering::SeqCst);
    if on || crate::profiles::any_power_choice() {
        ensure_watcher();
    }
}

pub fn recover() {
    // A crash while boosted would leave Performance on; nothing to restore
    // without state, so just leave the user's profile alone.
}

pub fn shutdown() {
    let _t = TRANSITION.lock().unwrap_or_else(|p| p.into_inner());
    STOPPED.store(true, Ordering::SeqCst);
    GAME_SWITCH.store(false, Ordering::SeqCst);
    let prev = BOOST.lock().unwrap_or_else(|p| p.into_inner()).take();
    if let Some((prev, _)) = prev {
        put(&prev);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn busctl_profile() {
        assert_eq!(super::profile_of("s \"balanced\"\n").as_deref(), Some("balanced"));
        assert_eq!(super::profile_of("s \"power-saver\"").as_deref(), Some("power-saver"));
        assert_eq!(super::profile_of("u 3"), None);
        assert_eq!(super::profile_of(""), None);
    }
}
