//! Game profiles: per-game lighting scene, power mode and overlay, applied
//! while that game is the fullscreen app in front.
//!
//! The lighting worker, the power watcher and the overlay each ask
//! `active()`; the foreground game is looked up at most twice a second and
//! shared between them. Games seen in front are remembered in `recent()`
//! so the Games tab can offer them as new profiles.

use crate::config::GameProfile;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

static PROFILES: RwLock<Vec<GameProfile>> = RwLock::new(Vec::new());
/// (when checked, foreground game exe).
static FOREGROUND: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);
static RECENT: Mutex<Vec<RecentGame>> = Mutex::new(Vec::new());
const CACHE: Duration = Duration::from_millis(500);
const RECENT_MAX: usize = 12;

/// A game recently seen in front (for "make a profile").
#[derive(Clone, Debug)]
pub struct RecentGame {
    pub exe: String,
    pub name: String,
}

/// Replace the profile list (called whenever settings change). The first
/// call also starts a light background check (every 3 s) so games played
/// while Lumora is in the tray still show up under Recent games.
pub fn set(profiles: &[GameProfile]) {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if crate::platform::caps().game_profiles && !STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        let _ = std::thread::Builder::new().name("lumora-games".into()).spawn(|| loop {
            let _ = foreground();
            std::thread::sleep(Duration::from_secs(3));
        });
    }
    if let Ok(mut p) = PROFILES.write() {
        if p.as_slice() != profiles {
            *p = profiles.to_vec();
        }
    }
}

/// The fullscreen game in front (lower-case exe name), cached briefly.
pub fn foreground() -> Option<String> {
    let mut f = FOREGROUND.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, exe)) = f.as_ref() {
        if at.elapsed() < CACHE {
            return exe.clone();
        }
    }
    let exe = crate::gaming::foreground_game_exe();
    if let Some(e) = &exe {
        remember(e);
    }
    *f = Some((Instant::now(), exe.clone()));
    exe
}

/// The profile of the game in front, if it has one.
pub fn active() -> Option<GameProfile> {
    let exe = foreground()?;
    PROFILES.read().ok()?.iter().find(|p| p.exe == exe).cloned()
}

/// Does any profile ask for the overlay to be shown or hidden? (The
/// overlay then keeps checking for games even when it's otherwise off.)
pub fn any_overlay_choice() -> bool {
    PROFILES.read().is_ok_and(|p| p.iter().any(|p| p.overlay.is_some()))
}

/// Does any profile set a power mode? (The power watcher then runs.)
pub fn any_power_choice() -> bool {
    PROFILES.read().is_ok_and(|p| p.iter().any(|p| p.power.is_some()))
}

/// Games seen in front recently, newest first.
pub fn recent() -> Vec<RecentGame> {
    RECENT.lock().map(|r| r.clone()).unwrap_or_default()
}

/// A readable name from an exe name: "riskofrain2.exe" -> "riskofrain2".
pub fn display_name(exe: &str) -> String {
    exe.strip_suffix(".exe").unwrap_or(exe).to_string()
}

fn remember(exe: &str) {
    if let Ok(mut r) = RECENT.lock() {
        r.retain(|g| g.exe != exe);
        r.insert(0, RecentGame { exe: exe.to_string(), name: display_name(exe) });
        r.truncate(RECENT_MAX);
    }
}
