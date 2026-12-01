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
        pub file_id: Option<FileId>,
    }
    pub type FileId = (u64, u128, bool);
    pub fn strong_id(_id: &FileId) -> bool {
        false
    }
    pub fn recycle_verified(_path: &Path, _size: u64, _modified: SystemTime, _id: FileId, _bulk: bool) -> Deleted {
        Deleted::Failed
    }
    pub fn file_info(_path: &Path) -> Option<(u64, SystemTime, FileId)> {
        None
    }
    pub fn list(_dir: &Path) -> Vec<Clip> {
        Vec::new()
    }
    pub fn local_date(time: SystemTime) -> Option<(u16, u16, u16)> {
        let seconds = match time.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(elapsed) => i128::from(elapsed.as_secs()),
            Err(before) => {
                let before = before.duration();
                -i128::from(before.as_secs()) - i128::from(before.subsec_nanos() > 0)
            }
        };
        let seconds = libc::time_t::try_from(seconds).ok()?;
        let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
        let local = unsafe { libc::localtime_r(&seconds, local.as_mut_ptr()).as_ref()? };
        Some(((local.tm_year + 1900).try_into().ok()?, (local.tm_mon + 1) as u16, local.tm_mday as u16))
    }
    pub fn thumbnail(_path: &Path, _width: i32) -> Option<(usize, usize, Vec<u8>)> {
        None
    }
    pub fn play(_path: &Path) {}
    pub fn reveal(_path: &Path) {}
    pub fn open_folder(_dir: &Path) {}
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Deleted {
        Yes,
        Failed,
        Cancelled,
        OneAtATime,
        KeptRenamed,
    }
    pub fn delete(_path: &Path) -> Deleted {
        Deleted::Failed
    }
}
