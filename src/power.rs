//! Simple power modes (Saver / Balanced / Performance) on top of Windows'
//! power plans and the Windows 11 "power mode" (overlay), plus switching to
//! Performance while a fullscreen game is in front.
//!
//! Saver uses the "Power saver" plan and Performance the "High performance"
//! plan when they exist; otherwise the Balanced plan with the matching power
//! mode (that's all many newer PCs have). Balanced goes back to the user's
//! own balanced plan (e.g. a vendor's "AMD Ryzen Balanced").

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use windows_sys::core::GUID;

pub use crate::power_types::*;

const BALANCED: GUID = GUID::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);
const HIGH_PERFORMANCE: GUID = GUID::from_u128(0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c);
const POWER_SAVER: GUID = GUID::from_u128(0xa1841308_3541_4fab_bc81_f71556f20b4a);
/// Windows 11 power modes (overlays on a balanced plan).
const OVERLAY_EFFICIENCY: GUID = GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a);
const OVERLAY_DEFAULT: GUID = GUID::from_u128(0);
const OVERLAY_PERFORMANCE: GUID = GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238);

fn same(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

/// All installed power plans.
fn plans() -> Vec<GUID> {
    use windows_sys::Win32::System::Power::{PowerEnumerate, ACCESS_SCHEME};
    let mut out = Vec::new();
    for i in 0.. {
        let mut g: GUID = GUID::from_u128(0);
        let mut size = std::mem::size_of::<GUID>() as u32;
        let r = unsafe {
            PowerEnumerate(
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                ACCESS_SCHEME,
                i,
                (&mut g as *mut GUID).cast(),
                &mut size,
            )
        };
        if r != 0 {
            break;
        }
        out.push(g);
    }
    out
}

fn active_plan() -> Option<GUID> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::System::Power::PowerGetActiveScheme;
    unsafe {
        let mut p: *mut GUID = std::ptr::null_mut();
        if PowerGetActiveScheme(std::ptr::null_mut(), &mut p) != 0 || p.is_null() {
            return None;
        }
        let g = *p;
        LocalFree(p.cast());
        Some(g)
    }
}

fn set_plan(g: &GUID) -> bool {
    unsafe { windows_sys::Win32::System::Power::PowerSetActiveScheme(std::ptr::null_mut(), g) == 0 }
}

fn plan_name(g: &GUID) -> String {
    use windows_sys::Win32::System::Power::PowerReadFriendlyName;
    unsafe {
        let mut size = 0u32;
        PowerReadFriendlyName(std::ptr::null_mut(), g, std::ptr::null(), std::ptr::null(), std::ptr::null_mut(), &mut size);
        if size == 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        if PowerReadFriendlyName(std::ptr::null_mut(), g, std::ptr::null(), std::ptr::null(), buf.as_mut_ptr().cast(), &mut size) != 0 {
            return String::new();
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }
}

/// The Windows 11 power mode functions (exported by powrprof.dll but not in
/// the SDK headers); None on Windows versions without them.
struct Overlay {
    get: unsafe extern "system" fn(*mut GUID) -> u32,
    set: unsafe extern "system" fn(GUID) -> u32,
}

fn overlay() -> Option<&'static Overlay> {
    static O: std::sync::OnceLock<Option<Overlay>> = std::sync::OnceLock::new();
    O.get_or_init(|| unsafe {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
        let lib = LoadLibraryExW(crate::pawnio::wide("powrprof.dll").as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if lib.is_null() {
            return None;
        }
        let get = GetProcAddress(lib, c"PowerGetEffectiveOverlayScheme".as_ptr().cast())?;
        let set = GetProcAddress(lib, c"PowerSetActiveOverlayScheme".as_ptr().cast())?;
        Some(Overlay { get: std::mem::transmute(get), set: std::mem::transmute(set) })
    })
    .as_ref()
}

fn current_overlay() -> Option<GUID> {
    let o = overlay()?;
    let mut g = GUID::from_u128(0);
    (unsafe { (o.get)(&mut g) } == 0).then_some(g)
}

/// Set the Windows 11 power mode. False if unavailable or refused.
fn set_overlay(g: GUID) -> bool {
    overlay().is_some_and(|o| unsafe { (o.set)(g) } == 0)
}

/// The user's balanced plan: remembered when it's active (so a vendor plan
/// like "AMD Ryzen Balanced" is kept).
static BALANCED_PLAN: Mutex<Option<GUID>> = Mutex::new(None);

fn is_saver_or_performance(g: &GUID) -> bool {
    same(g, &POWER_SAVER) || same(g, &HIGH_PERFORMANCE)
}

/// The plan Balanced goes back to: the remembered one if still installed,
/// else a vendor balanced plan (e.g. "AMD Ryzen Balanced"), else Windows'
/// own Balanced. Works across restarts without storing anything.
fn balanced_plan() -> GUID {
    let installed = plans();
    let has = |g: &GUID| installed.iter().any(|p| same(p, g));
    if let Some(g) = *BALANCED_PLAN.lock().unwrap_or_else(|p| p.into_inner()) {
        if has(&g) {
            return g;
        }
    }
    installed
        .iter()
        .find(|g| !same(g, &BALANCED) && plan_name(g).to_lowercase().contains("balanced"))
        .copied()
        .unwrap_or(BALANCED)
}

pub fn current() -> State {
    let Some(active) = active_plan() else { return State::default() };
    let name = plan_name(&active);
    let mode = if same(&active, &POWER_SAVER) {
        Some(Mode::Saver)
    } else if same(&active, &HIGH_PERFORMANCE) {
        Some(Mode::Performance)
    } else if same(&active, &BALANCED) || name.to_lowercase().contains("balanced") {
        // A balanced plan: the Windows 11 power mode decides.
        *BALANCED_PLAN.lock().unwrap_or_else(|p| p.into_inner()) = Some(active);
        match current_overlay() {
            Some(o) if same(&o, &OVERLAY_EFFICIENCY) => Some(Mode::Saver),
            Some(o) if same(&o, &OVERLAY_PERFORMANCE) => Some(Mode::Performance),
            _ => Some(Mode::Balanced),
        }
    } else {
        None // e.g. "Ultimate Performance" or a custom plan
    };
    State { mode, plan_name: name, game_boost: BOOST.lock().unwrap_or_else(|p| p.into_inner()).is_some() }
}

/// Switch to a mode. Returns false if Windows refused.
pub fn set(mode: Mode) -> bool {
    let _t = TRANSITION.lock().unwrap_or_else(|p| p.into_inner());
    set_locked(mode)
}

fn set_locked(mode: Mode) -> bool {
    // Remember the user's balanced plan before leaving it.
    if let Some(a) = active_plan() {
        if !is_saver_or_performance(&a) && plan_name(&a).to_lowercase().contains("balanced") {
            *BALANCED_PLAN.lock().unwrap_or_else(|p| p.into_inner()) = Some(a);
        }
    }
    let installed = plans();
    let has = |g: &GUID| installed.iter().any(|p| same(p, g));
    let ok = match mode {
        Mode::Saver if has(&POWER_SAVER) => set_plan(&POWER_SAVER),
        Mode::Performance if has(&HIGH_PERFORMANCE) => set_plan(&HIGH_PERFORMANCE),
        _ => {
            let overlay = match mode {
                Mode::Saver => OVERLAY_EFFICIENCY,
                Mode::Balanced => OVERLAY_DEFAULT,
                Mode::Performance => OVERLAY_PERFORMANCE,
            };
            // The power mode is what makes Saver/Performance here, so it
            // must succeed (else put the previous plan back); for Balanced
            // the plan alone is enough.
            let before = active_plan();
            set_plan(&balanced_plan())
                && (set_overlay(overlay) || mode == Mode::Balanced || {
                    if let Some(b) = before {
                        set_plan(&b);
                    }
                    false
                })
        }
    };
    crate::log::line(&format!("power: set {mode:?} -> {}", if ok { "ok" } else { "refused" }));
    ok
}

/// What to put back after a game: the plan and power mode from before, and
/// what Lumora switched to (to tell whether the user changed it since).
#[derive(Clone, Copy)]
struct Saved {
    plan: GUID,
    overlay: Option<GUID>,
    boosted_plan: Option<GUID>,
    boosted_overlay: Option<GUID>,
}

static BOOST: Mutex<Option<Saved>> = Mutex::new(None);
/// Held for every mode change, so a boost starting and Quit can't interleave.
static TRANSITION: Mutex<()> = Mutex::new(());
static GAME_SWITCH: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);

/// The mode the current boost switched to (with BOOST set).
static BOOST_MODE: Mutex<Option<Mode>> = Mutex::new(None);
/// Set by shutdown(): no more game switches after that.
static STOPPED: AtomicBool = AtomicBool::new(false);

/// Turn "Performance while gaming" on or off, and (re)check whether game
/// profiles choose power modes; starts the watcher once when needed.
pub fn set_game_switch(on: bool) {
    GAME_SWITCH.store(on, Ordering::SeqCst);
    let needed = on || crate::profiles::any_power_choice();
    if needed && !STARTED.swap(true, Ordering::SeqCst) {
        let _ = std::thread::Builder::new().name("lumora-power".into()).spawn(|| loop {
            let gaming = crate::gaming::fullscreen_app_in_front();
            // The game's profile decides; otherwise "Performance while gaming".
            let profile_mode = if gaming { crate::profiles::active().and_then(|p| p.power) } else { None };
            {
                let _t = TRANSITION.lock().unwrap_or_else(|p| p.into_inner());
                // Checked under the lock: after shutdown() nothing switches.
                let want = if STOPPED.load(Ordering::SeqCst) || !gaming {
                    None
                } else {
                    profile_mode.or(GAME_SWITCH.load(Ordering::SeqCst).then_some(Mode::Performance))
                };
                // A boost restored from disk at startup has no recorded mode.
                let boosted = if BOOST.lock().unwrap_or_else(|p| p.into_inner()).is_some() {
                    BOOST_MODE.lock().unwrap_or_else(|p| p.into_inner()).or(Some(Mode::Performance))
                } else {
                    None
                };
                if want != boosted {
                    if boosted.is_some() {
                        end_boost();
                    }
                    if let Some(mode) = want {
                        start_boost(mode);
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        });
    }
}

/// Caller holds TRANSITION.
fn start_boost(mode: Mode) {
    let Some(plan) = active_plan() else { return };
    if current().mode == Some(mode) {
        return; // already there; nothing to undo later
    }
    let overlay = current_overlay();
    if set_locked(mode) {
        let saved = Saved { plan, overlay, boosted_plan: active_plan(), boosted_overlay: current_overlay() };
        // On disk too: if Lumora is killed mid-game, the next start puts it back.
        persist(Some(&saved));
        *BOOST.lock().unwrap_or_else(|p| p.into_inner()) = Some(saved);
        *BOOST_MODE.lock().unwrap_or_else(|p| p.into_inner()) = Some(mode);
        crate::log::line(&format!("power: game in front, switched to {mode:?}"));
    }
}

/// %ProgramFiles%\Lumora\power-boost.txt when elevated (as the installed
/// copy runs), else next to the settings.
fn boost_file() -> Option<std::path::PathBuf> {
    let dir = if crate::autostart::is_elevated() {
        crate::autostart::install_dir().ok()
    } else {
        crate::config::app_dir()
    }?;
    Some(dir.join("power-boost.txt"))
}

fn hex(g: &Option<GUID>) -> String {
    g.map_or("-".into(), |g| {
        let v = (g.data1 as u128) << 96
            | (g.data2 as u128) << 80
            | (g.data3 as u128) << 64
            | u64::from_be_bytes(g.data4) as u128;
        format!("{v:032x}")
    })
}

fn unhex(s: &str) -> Option<Option<GUID>> {
    if s == "-" {
        return Some(None);
    }
    u128::from_str_radix(s, 16).ok().map(|v| Some(GUID::from_u128(v)))
}

fn persist(saved: Option<&Saved>) {
    let Some(path) = boost_file() else { return };
    match saved {
        Some(s) => {
            let text = [hex(&Some(s.plan)), hex(&s.overlay), hex(&s.boosted_plan), hex(&s.boosted_overlay)].join(" ");
            let _ = std::fs::write(&path, text);
        }
        None => {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// At startup: a boost left behind by a killed run is undone (if the user
/// hasn't changed the power mode since).
pub fn recover() {
    // The killed run may have had other elevation (so another boost_file()); an
    // unelevated run can't remove the elevated copy, so only elevated checks both.
    let install = crate::autostart::is_elevated().then(|| crate::autostart::install_dir().ok()).flatten();
    for dir in [install, crate::config::app_dir()].into_iter().flatten() {
        let path = dir.join("power-boost.txt");
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let parts: Vec<Option<GUID>> = text.split_whitespace().filter_map(unhex).collect();
        if let [Some(plan), overlay, boosted_plan, boosted_overlay] = parts[..] {
            let _t = TRANSITION.lock().unwrap_or_else(|p| p.into_inner());
            *BOOST.lock().unwrap_or_else(|p| p.into_inner()) = Some(Saved { plan, overlay, boosted_plan, boosted_overlay });
            end_boost();
            crate::log::line("power: undid a game boost left by an earlier run");
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// Caller holds TRANSITION.
fn end_boost() {
    *BOOST_MODE.lock().unwrap_or_else(|p| p.into_inner()) = None;
    let Some(saved) = BOOST.lock().unwrap_or_else(|p| p.into_inner()).take() else { return };
    persist(None);
    // Only undo it if the user hasn't changed the plan or the power mode
    // (e.g. in Windows Settings) meanwhile.
    let plan_same = matches!((active_plan(), saved.boosted_plan), (Some(a), Some(b)) if same(&a, &b));
    let overlay_same = match (current_overlay(), saved.boosted_overlay) {
        (Some(a), Some(b)) => same(&a, &b),
        (None, None) => true,
        _ => false,
    };
    if plan_same && overlay_same {
        set_plan(&saved.plan);
        if let Some(o) = saved.overlay {
            set_overlay(o);
        }
        crate::log::line("power: game closed, restored the previous power mode");
    }
}

/// On exit: put back the mode from before a game boost.
pub fn shutdown() {
    let _t = TRANSITION.lock().unwrap_or_else(|p| p.into_inner());
    GAME_SWITCH.store(false, Ordering::SeqCst);
    STOPPED.store(true, Ordering::SeqCst);
    end_boost();
}
