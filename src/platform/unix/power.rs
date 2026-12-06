//! Power modes on Linux through power-profiles-daemon (`powerprofilesctl`).
//! "Performance while gaming" switches up while a game runs and restores the
//! previous profile afterwards.

pub use crate::power_types::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

static GAME_SWITCH: AtomicBool = AtomicBool::new(false);
static WATCHER: AtomicBool = AtomicBool::new(false);
/// The profile to go back to after a game-triggered boost.
static BOOST: Mutex<Option<String>> = Mutex::new(None);

fn ctl(args: &[&str]) -> Option<String> {
    crate::platform::output_timeout("powerprofilesctl", args, Duration::from_secs(4))
}

fn name(mode: Mode) -> &'static str {
    match mode {
        Mode::Saver => "power-saver",
        Mode::Balanced => "balanced",
        Mode::Performance => "performance",
    }
}

pub fn current() -> State {
    let plan = ctl(&["get"]).unwrap_or_default();
    let mode = Mode::ALL.into_iter().find(|m| name(*m) == plan);
    State { mode, plan_name: plan, game_boost: BOOST.lock().unwrap_or_else(|p| p.into_inner()).is_some() }
}

pub fn set(mode: Mode) -> bool {
    *BOOST.lock().unwrap_or_else(|p| p.into_inner()) = None;
    ctl(&["set", name(mode)]).is_some()
}

fn ensure_watcher() {
    if WATCHER.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_secs(3));
        let want = GAME_SWITCH.load(Ordering::SeqCst) && crate::gaming::fullscreen_app_in_front();
        // Never hold the lock across powerprofilesctl: the UI reads it too.
        let boosted = BOOST.lock().unwrap_or_else(|p| p.into_inner()).is_some();
        if want && !boosted {
            if let Some(prev) = ctl(&["get"]).filter(|p| p != "performance") {
                if ctl(&["set", "performance"]).is_some() {
                    *BOOST.lock().unwrap_or_else(|p| p.into_inner()) = Some(prev);
                }
            }
        } else if !want && boosted {
            let prev = BOOST.lock().unwrap_or_else(|p| p.into_inner()).take();
            if let Some(prev) = prev {
                ctl(&["set", &prev]);
            }
        }
    });
}

pub fn set_game_switch(on: bool) {
    GAME_SWITCH.store(on, Ordering::SeqCst);
    if on {
        ensure_watcher();
    }
}

pub fn recover() {
    // A crash while boosted would leave Performance on; nothing to restore
    // without state, so just leave the user's profile alone.
}

pub fn shutdown() {
    GAME_SWITCH.store(false, Ordering::SeqCst);
    if let Some(prev) = BOOST.lock().unwrap_or_else(|p| p.into_inner()).take() {
        ctl(&["set", &prev]);
    }
}
