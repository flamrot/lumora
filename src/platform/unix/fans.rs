//! Fan control: not yet on Linux/macOS (Linux/macOS support: planned; Linux
//! will use hwmon pwm controls with the same safeguards).

pub use crate::fan_types::*;

pub fn status() -> FanStatus {
    FanStatus { error: Some("Fan control isn't available on this system yet".into()), ..Default::default() }
}

pub fn apply(_settings: FanSettings) {}

pub fn shutdown() -> bool {
    true
}

pub fn shutdown_from_panic() {}

pub fn recover_leftovers() {}

pub fn spawn(_initial: FanSettings) {}
