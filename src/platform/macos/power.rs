//! Power modes on macOS: Saver = Low Power Mode, Balanced = Automatic,
//! Performance = High Power Mode on Macs that have it (`pmset powermode`),
//! else Low Power Mode off (the same as Balanced).
//!
//! Reading needs no rights. Changing needs an administrator: macOS shows
//! its password prompt on every change. So modes change only on an explicit
//! click, and "Performance while gaming" (and game profiles' power modes)
//! never switch on macOS: a password prompt must never appear by itself
//! when a game starts.
//! ponytail: a prompt per change; a privileged helper (SMAppService
//! daemon) would remove it and allow the game switch.

pub use crate::power_types::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Set while the password prompt is up, so clicks don't stack prompts.
static PROMPTING: AtomicBool = AtomicBool::new(false);

/// The active power source's value of a `pmset -g` setting.
fn setting(text: &str, key: &str) -> Option<u8> {
    text.lines().find_map(|l| {
        let mut words = l.split_whitespace();
        (words.next() == Some(key)).then(|| words.next()?.parse().ok()).flatten()
    })
}

/// (`powermode` if this Mac has High Power Mode, `lowpowermode`).
fn read() -> (Option<u8>, Option<u8>) {
    let text = crate::platform::output_timeout("pmset", &["-g"], Duration::from_secs(4)).unwrap_or_default();
    (setting(&text, "powermode"), setting(&text, "lowpowermode"))
}

pub fn current() -> State {
    let (mode, plan) = match read() {
        (Some(1), _) | (None, Some(1)) => (Some(Mode::Saver), "Low Power Mode"),
        (Some(0), _) => (Some(Mode::Balanced), "Automatic"),
        (Some(2), _) => (Some(Mode::Performance), "High Power Mode"),
        (None, Some(0)) => (Some(Mode::Balanced), "Low Power Mode off"),
        _ => (None, ""),
    };
    State { mode, plan_name: plan.to_string(), game_boost: false }
}

/// The pmset setting and value for a mode, or None if already there.
fn change_for(mode: Mode) -> Option<(&'static str, u8)> {
    let (power, low) = read();
    let (key, now, want) = match power {
        Some(p) => ("powermode", Some(p), [1, 0, 2][mode as usize]),
        // No High Power Mode: Performance = Low Power Mode off.
        None => ("lowpowermode", low, u8::from(mode == Mode::Saver)),
    };
    (now != Some(want)).then_some((key, want))
}

/// Run pmset as root behind macOS's administrator prompt. False if the user
/// cancelled or it failed.
fn pmset_as_admin(key: &str, value: u8) -> bool {
    // Every power source (battery and adapter), like the Battery settings' "Always".
    let script = format!("do shell script \"/usr/bin/pmset -a {key} {value}\" with administrator privileges");
    let ok = crate::platform::output_timeout("osascript", &["-e", &script], Duration::from_secs(120)).is_some();
    crate::log::line(&format!("power: pmset {key} {value} -> {}", if ok { "ok" } else { "cancelled or refused" }));
    ok
}

/// Is this the app's main thread with its run loop going (the UI)? The CLI
/// runs on the main thread too, but there is no app to freeze.
fn on_ui_thread() -> bool {
    use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication};
    (unsafe { libc::pthread_main_np() } == 1)
        && objc2::rc::autoreleasepool(|_| {
            let policy = NSRunningApplication::currentApplication().activationPolicy();
            policy == NSApplicationActivationPolicy::Regular || policy == NSApplicationActivationPolicy::Accessory
        })
}

/// Switch to a mode; asks for an administrator password. Only call this
/// for an explicit user action. From the UI thread the prompt runs in the
/// background (true = asked; the panel's refresh shows the outcome), so
/// the window doesn't freeze while it waits for the password.
pub fn set(mode: Mode) -> bool {
    let Some((key, value)) = change_for(mode) else { return true };
    if PROMPTING.swap(true, Ordering::SeqCst) {
        return false;
    }
    if on_ui_thread() {
        let started = std::thread::Builder::new()
            .name("lumora-power".into())
            .spawn(move || {
                pmset_as_admin(key, value);
                PROMPTING.store(false, Ordering::SeqCst);
            })
            .is_ok();
        if !started {
            PROMPTING.store(false, Ordering::SeqCst);
        }
        return started;
    }
    let ok = pmset_as_admin(key, value);
    PROMPTING.store(false, Ordering::SeqCst);
    ok
}

/// No automatic switching on macOS (it would need a password prompt).
pub fn set_game_switch(_on: bool) {}

/// Nothing to undo: Lumora never switches by itself on macOS.
pub fn recover() {}

pub fn shutdown() {}

#[cfg(test)]
mod tests {
    #[test]
    fn parse_pmset() {
        let text = "System-wide power settings:\nCurrently in use:\n standby              1\n lowpowermode         0\n powermode            2\n";
        assert_eq!(super::setting(text, "lowpowermode"), Some(0));
        assert_eq!(super::setting(text, "powermode"), Some(2));
        assert_eq!(super::setting(" lowpowermode 1\n", "powermode"), None);
        let s = super::current();
        println!("now: {:?} ({}), change to each: {:?}", s.mode, s.plan_name, super::Mode::ALL.map(super::change_for));
    }
}
