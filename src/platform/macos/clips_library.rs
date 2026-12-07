//! The clip library on macOS: list, thumbnails, open, reveal in Finder, and
//! move to the Trash.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, SystemTime};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2_av_foundation::{AVAssetImageGenerator, AVURLAsset};
use objc2_core_foundation::CGSize;
use objc2_core_graphics::CGImage;
use objc2_core_media::CMTime;
use objc2_foundation::{NSError, NSFileManager, NSString, NSURL};

use crate::clip_files::{strip_staging_tag, STAGING_TAG};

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

/// (device, inode, is-reliable)
pub type FileId = (u64, u128, bool);

pub fn strong_id(id: &FileId) -> bool {
    id.2
}

pub fn file_info(path: &Path) -> Option<(u64, SystemTime, FileId)> {
    let m = std::fs::symlink_metadata(path).ok()?;
    if !m.is_file() {
        return None;
    }
    Some((m.len(), m.modified().ok()?, (m.dev() as u64, u128::from(m.ino()), true)))
}

/// Clips in `dir`, newest first.
pub fn list(dir: &Path) -> Vec<Clip> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let path = e.path();
        let fname = e.file_name().to_string_lossy().into_owned();
        if fname.starts_with('.') || path.extension().and_then(|x| x.to_str()).map(|x| x.eq_ignore_ascii_case("mp4")) != Some(true) {
            continue;
        }
        let Some((size, modified, id)) = file_info(&path) else { continue };
        let (name, game) = crate::clip_files::parse_name(path.file_stem().and_then(|s| s.to_str()).unwrap_or_default());
        out.push(Clip { seconds: crate::clip_files::mp4_seconds(&path), file_id: Some(id), size, modified, path, name, game });
    }
    out.sort_by_key(|c| std::cmp::Reverse(c.modified));
    out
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

fn file_url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

/// A frame near the start as RGBA, at most `width` wide (AVFoundation).
pub fn thumbnail(path: &Path, width: i32) -> Option<(usize, usize, Vec<u8>)> {
    let asset = unsafe { AVURLAsset::URLAssetWithURL_options(&file_url(path), None) };
    let generator = unsafe { AVAssetImageGenerator::assetImageGeneratorWithAsset(&asset) };
    let side = f64::from(width.max(16));
    unsafe {
        generator.setAppliesPreferredTrackTransform(true);
        generator.setMaximumSize(CGSize { width: side, height: side });
    }
    for seconds in [1, 0] {
        let (tx, rx) = channel();
        let block = RcBlock::new(move |img: *mut CGImage, _at: CMTime, _e: *mut NSError| {
            let _ = tx.send(unsafe { img.as_ref() }.and_then(rgba));
        });
        unsafe { generator.generateCGImageAsynchronouslyForTime_completionHandler(CMTime::new(seconds, 1), &block) };
        if let Ok(Some(img)) = rx.recv_timeout(Duration::from_secs(10)) {
            return Some(img);
        }
    }
    None
}

extern "C" {
    fn CGBitmapContextCreate(data: *mut u8, w: usize, h: usize, bits: usize, row: usize, space: *const std::ffi::c_void, info: u32) -> *mut std::ffi::c_void;
    fn CGContextDrawImage(c: *mut std::ffi::c_void, rect: objc2_core_foundation::CGRect, image: *const CGImage);
    fn CGContextRelease(c: *mut std::ffi::c_void);
}

/// Draw a CGImage into RGBA bytes.
fn rgba(img: &CGImage) -> Option<(usize, usize, Vec<u8>)> {
    let (w, h) = (CGImage::width(Some(img)), CGImage::height(Some(img)));
    if w == 0 || h == 0 {
        return None;
    }
    let mut buf = vec![0u8; w * h * 4];
    let space = objc2_core_graphics::CGColorSpace::new_device_rgb()?;
    unsafe {
        // Premultiplied alpha last (opaque video, so it's plain RGBA).
        let ctx = CGBitmapContextCreate(buf.as_mut_ptr(), w, h, 8, w * 4, objc2_core_foundation::CFRetained::as_ptr(&space).as_ptr().cast(), 1);
        if ctx.is_null() {
            return None;
        }
        let rect = objc2_core_foundation::CGRect::new(objc2_core_foundation::CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64));
        CGContextDrawImage(ctx, rect, img);
        CGContextRelease(ctx);
    }
    Some((w, h, buf))
}

fn open(args: &[&std::ffi::OsStr]) {
    let _ = Command::new("/usr/bin/open").args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

pub fn play(path: &Path) {
    open(&["--".as_ref(), path.as_os_str()]);
}

/// Show the clip selected in Finder.
pub fn reveal(path: &Path) {
    open(&["-R".as_ref(), "--".as_ref(), path.as_os_str()]);
}

pub fn open_folder(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    open(&["--".as_ref(), dir.as_os_str()]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deleted {
    Yes,
    Failed,
    /// Not used on macOS (the Trash never asks).
    Cancelled,
    /// Not used on macOS (file ids are always reliable).
    OneAtATime,
    /// Not deleted, and left under its temporary " (deleting …)" name because
    /// another file had taken its old name.
    KeptRenamed,
}

/// Move to the Trash (can be put back from there).
pub fn delete(path: &Path) -> Deleted {
    if !path.is_file() {
        return Deleted::Failed;
    }
    match NSFileManager::defaultManager().trashItemAtURL_resultingItemURL_error(&file_url(path), None) {
        Ok(()) => Deleted::Yes,
        Err(e) => {
            crate::log::line(&format!("clips: couldn't move {} to the Trash: {}", path.display(), e.localizedDescription()));
            Deleted::Failed
        }
    }
}

/// Move to the Trash only if the file is still the one the list showed
/// (same size, time and inode). The file is first renamed to an unguessable
/// name, so no other file can take its place between the check and the
/// Trash; if the Trash refuses it, it gets its name back.
pub fn recycle_verified(path: &Path, size: u64, modified: SystemTime, id: FileId, _bulk: bool) -> Deleted {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if file_info(&path) != Some((size, modified, id)) {
        return Deleted::Failed;
    }
    let nonce = (0..4).fold(0u128, |a, _| (a << 32) | u128::from(unsafe { libc::arc4random() }));
    let full = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut base = full.as_str();
    while strip_staging_tag(base) != base {
        base = strip_staging_tag(base);
    }
    // Names are at most 255 bytes.
    let suffix = format!("{STAGING_TAG}{nonce:032x}).mp4");
    let mut cut = 255usize.saturating_sub(suffix.len()).min(base.len());
    while !base.is_char_boundary(cut) {
        cut -= 1;
    }
    let staged = path.with_file_name(format!("{}{suffix}", &base[..cut]));
    if staged.exists() || std::fs::rename(&path, &staged).is_err() {
        return Deleted::Failed;
    }
    // A rename keeps the inode: still the same file?
    if file_info(&staged).map(|i| i.2) != Some(id) {
        return put_back(&staged, &path, Deleted::Failed);
    }
    match delete(&staged) {
        Deleted::Yes => Deleted::Yes,
        _ => put_back(&staged, &path, Deleted::Failed),
    }
}

fn put_back(staged: &Path, path: &Path, result: Deleted) -> Deleted {
    // Never over another file that took the old name meanwhile.
    let ok = unsafe {
        use std::os::unix::ffi::OsStrExt;
        let (from, to) = match (std::ffi::CString::new(staged.as_os_str().as_bytes()), std::ffi::CString::new(path.as_os_str().as_bytes())) {
            (Ok(a), Ok(b)) => (a, b),
            _ => return Deleted::KeptRenamed,
        };
        libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) == 0
    };
    if ok {
        result
    } else {
        Deleted::KeptRenamed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_file_is_not_deleted() {
        let dir = std::env::temp_dir().join(format!("lumora-lib-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("Desktop 2026-01-01 00-00-00.mp4");
        std::fs::write(&p, b"abc").unwrap();
        let (size, m, id) = file_info(&p).unwrap();
        assert_eq!(recycle_verified(&p, size + 1, m, id, false), Deleted::Failed);
        assert!(p.exists());
        // Putting a staged file back never replaces a file that took its name.
        let staged = dir.join(format!("Desktop 2026-01-01 00-00-00{STAGING_TAG}{:032x}).mp4", 1));
        std::fs::write(&staged, b"x").unwrap();
        assert_eq!(put_back(&staged, &p, Deleted::Failed), Deleted::KeptRenamed);
        assert_eq!(std::fs::read(&p).unwrap(), b"abc");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `LUMORA_TEST_CLIP=<clip.mp4> cargo test -- --ignored clip_library`
    #[test]
    #[ignore]
    fn clip_library() {
        let p = PathBuf::from(std::env::var("LUMORA_TEST_CLIP").unwrap());
        let (w, h, px) = thumbnail(&p, 160).unwrap();
        assert!(w <= 160 && h > 0 && px.len() == w * h * 4);
        let clips = list(p.parent().unwrap());
        let c = clips.iter().find(|c| c.path == p).unwrap();
        assert_eq!(c.game, "Desktop");
        assert!(c.seconds.unwrap() > 1.0);
    }
}
