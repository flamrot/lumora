//! Clip recording (Linux/macOS: planned; PipeWire screencast / ScreenCaptureKit).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::clips_types::ClipsConfig;

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub running: bool,
    pub starting: bool,
    pub encoder: String,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub buffered: f32,
    pub recording_since: Option<Instant>,
    pub saving: u32,
    pub error: Option<String>,
    pub last_clip: Option<PathBuf>,
    pub hotkeys_ok: bool,
    pub library_rev: u64,
}

pub fn status() -> Status {
    Status::default()
}
pub fn apply(_cfg: &ClipsConfig) {}
pub fn save_clip() {}
pub fn toggle_record() {}
pub fn shutdown(_timeout: Duration) {}
pub fn folder(cfg: &ClipsConfig) -> PathBuf {
    cfg.folder.clone().map(PathBuf::from).unwrap_or_else(|| dirs::video_dir().unwrap_or_default().join("Lumora"))
}
pub fn fmt_secs(s: f64) -> String {
    format!("{} s", s.round() as u64)
}

pub mod library {
    use std::path::{Path, PathBuf};
    use std::time::SystemTime;

    #[derive(Clone, Debug)]
    pub struct Clip {
        pub path: PathBuf,
        pub name: String,
        pub game: String,
        pub size: u64,
        pub modified: SystemTime,
        pub seconds: Option<f64>,
    }
    pub fn list(_dir: &Path) -> Vec<Clip> {
        Vec::new()
    }
    pub fn thumbnail(_path: &Path, _width: i32) -> Option<(usize, usize, Vec<u8>)> {
        None
    }
    pub fn play(_path: &Path) {}
    pub fn reveal(_path: &Path) {}
    pub fn open_folder(_dir: &Path) {}
    pub fn delete(_path: &Path) -> bool {
        false
    }
}
