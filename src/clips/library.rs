//! The saved clips: listing, length (read from the MP4 header), Windows'
//! own thumbnails, play, show in folder and delete (to the Recycle Bin).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use windows::core::{Interface, HSTRING};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ};
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_THUMBNAILONLY};

#[derive(Clone, Debug)]
pub struct Clip {
    pub path: PathBuf,
    pub name: String,
    pub game: String,
    pub size: u64,
    pub modified: SystemTime,
    pub seconds: Option<f64>,
}

/// Clips in `dir`, newest first.
pub fn list(dir: &Path) -> Vec<Clip> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()).map(|x| x.eq_ignore_ascii_case("mp4")) != Some(true) {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
        // "Game 2026-11-30 21-04-55" -> "Game"
        let game = name.rsplitn(3, ' ').nth(2).unwrap_or(&name).to_string();
        out.push(Clip {
            seconds: mp4_seconds(&path),
            path,
            name,
            game,
            size: meta.len(),
            modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        });
    }
    out.sort_by(|a, b| b.modified.cmp(&a.modified));
    out
}

/// Length from the MP4's movie header (moov/mvhd).
fn mp4_seconds(path: &Path) -> Option<f64> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut pos = 0u64;
    while pos + 8 <= len {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h[..8]).ok()?;
        let mut size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
        let kind = [h[4], h[5], h[6], h[7]];
        let mut header = 8;
        if size == 1 {
            f.read_exact(&mut h[8..16]).ok()?;
            size = u64::from_be_bytes(h[8..16].try_into().ok()?);
            header = 16;
        } else if size == 0 {
            size = len - pos;
        }
        if size < header || size > len - pos {
            return None;
        }
        if &kind == b"moov" {
            // Find mvhd inside.
            let mut p = pos + header;
            while p + 8 <= pos + size {
                f.seek(SeekFrom::Start(p)).ok()?;
                let mut b = [0u8; 8];
                f.read_exact(&mut b).ok()?;
                let s = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as u64;
                if &b[4..8] == b"mvhd" {
                    let mut v = [0u8; 32];
                    f.read_exact(&mut v).ok()?;
                    let (scale, dur) = if v[0] == 1 {
                        (u32::from_be_bytes(v[20..24].try_into().ok()?) as f64, u64::from_be_bytes(v[24..32].try_into().ok()?) as f64)
                    } else {
                        (u32::from_be_bytes(v[12..16].try_into().ok()?) as f64, u32::from_be_bytes(v[16..20].try_into().ok()?) as f64)
                    };
                    return (scale > 0.0).then(|| dur / scale);
                }
                if s < 8 || s > pos + size - p {
                    return None;
                }
                p += s;
            }
            return None;
        }
        pos += size;
    }
    None
}

/// Windows' thumbnail for a video, as RGBA pixels (width, height, data).
pub fn thumbnail(path: &Path, width: i32) -> Option<(usize, usize, Vec<u8>)> {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
        let hbm = item
            .GetImage(SIZE { cx: width, cy: width * 9 / 16 }, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK)
            .ok()?;
        let obj = HGDIOBJ(hbm.0);
        let mut bm = BITMAP::default();
        if GetObjectW(obj, std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
            let _ = DeleteObject(obj);
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = windows::Win32::Graphics::Gdi::GetDC(None);
        let n = GetDIBits(dc, hbm, 0, h as u32, Some(px.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
        windows::Win32::Graphics::Gdi::ReleaseDC(None, dc);
        let _ = DeleteObject(obj);
        if n == 0 {
            return None;
        }
        for p in px.chunks_exact_mut(4) {
            p.swap(0, 2);
            p[3] = 255;
        }
        let _ = item.cast::<windows::core::IUnknown>();
        Some((w as usize, h as usize, px))
    }
}

fn shell(verb: &str, file: &str, params: Option<&str>) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let w = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (v, f) = (w(verb), w(file));
    let p = params.map(w);
    unsafe {
        ShellExecuteW(std::ptr::null_mut(), v.as_ptr(), f.as_ptr(), p.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()), std::ptr::null(), SW_SHOWNORMAL);
    }
}

/// Play in the default video player.
pub fn play(path: &Path) {
    shell("open", &path.to_string_lossy(), None);
}

/// Open Explorer with the clip selected.
pub fn reveal(path: &Path) {
    shell("open", "explorer.exe", Some(&format!("/select,\"{}\"", path.display())));
}

pub fn open_folder(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    shell("open", &dir.to_string_lossy(), None);
}

/// Move to the Recycle Bin (can be restored).
pub fn delete(path: &Path) -> bool {
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE, SHFILEOPSTRUCTW,
    };
    if !path.is_file() {
        return false;
    }
    let mut from: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().collect();
    from.extend([0, 0]);
    unsafe {
        let mut op: SHFILEOPSTRUCTW = std::mem::zeroed();
        op.wFunc = FO_DELETE;
        op.pFrom = from.as_ptr();
        // WANTNUKEWARNING: Windows asks first if the file can't go to the
        // Recycle Bin (it is never deleted for good silently).
        op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_SILENT | FOF_NOERRORUI) as u16;
        SHFileOperationW(&mut op) == 0 && !path.exists()
    }
}
