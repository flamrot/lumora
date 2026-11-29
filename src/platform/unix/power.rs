//! Power modes: not yet on Linux/macOS (Linux/macOS support: planned; Linux
//! will use power-profiles-daemon over D-Bus).

pub use crate::power_types::*;

pub fn current() -> State {
    State::default()
}

pub fn set(_mode: Mode) -> bool {
    false
}

pub fn set_game_switch(_on: bool) {}

pub fn recover() {}

pub fn shutdown() {}
