//! Game FPS on Linux and macOS: not yet (Linux/macOS support: planned;
//! Linux will integrate with MangoHud / gamescope).

use anyhow::{bail, Result};

pub struct EtwFps;

impl EtwFps {
    pub fn start(_session: &str, _stop_stale: bool) -> Result<Self> {
        bail!("FPS measurement isn't available on this system yet")
    }
    pub fn measured(&self, _pid: u32) -> bool {
        false
    }
    pub fn fps(&self, _pid: u32) -> Option<f32> {
        None
    }
}

pub fn forbid_new_sessions() {}

pub fn stop_session(_session: &str) {}

pub fn foreground_pid() -> Option<u32> {
    None
}
