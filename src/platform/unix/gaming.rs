//! "Is a fullscreen game in front?" on Linux and macOS: not yet, always
//! false (Linux/macOS support: planned).

pub fn fullscreen_app_in_front() -> bool {
    false
}

/// The fullscreen game in front (lower-case program name). Linux/macOS
/// support: planned (no fullscreen detection yet).
pub fn foreground_game_exe() -> Option<String> {
    None
}

/// Is a program with this name still running? (Planned for Linux/macOS.)
pub fn process_running(_exe: &str) -> bool {
    false
}

pub fn foreground_game_pid() -> Option<u32> {
    None
}

pub fn pid_running(_pid: u32) -> bool {
    false
}

pub fn find_process(_exe: &str) -> Option<u32> {
    None
}

pub fn pid_exe(_pid: u32) -> Option<String> {
    None
}
