//! Fans on macOS: read-only. Speeds come from the SMC (F<n>Ac) on Macs that
//! have fans; Lumora never writes fan speeds on a Mac (the firmware owns
//! them). Macs without fans (MacBook Air) report none.

pub use crate::fan_types::*;

/// Fans for the System view and the CLI (index, rpm, % of the fan's maximum).
pub fn read_fans() -> Vec<crate::sensors::superio::Fan> {
    crate::sensors::iokit::fans()
        .into_iter()
        .enumerate()
        .map(|(index, (rpm, duty))| crate::sensors::superio::Fan { index, rpm, duty })
        .collect()
}

pub fn status() -> FanStatus {
    FanStatus { error: Some("Fan control isn't available on a Mac".into()), ..Default::default() }
}

/// Fan settings are kept in the config but never applied on a Mac.
pub fn apply(_settings: FanSettings) {}

/// Nothing to give back: no fan is ever taken.
pub fn shutdown() -> bool {
    true
}

pub fn shutdown_from_panic() {}

pub fn recover_leftovers() {}

pub fn spawn(_initial: FanSettings) {}
