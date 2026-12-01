//! The saved clips: listing, length (read from the MP4 header), Windows'
//! own thumbnails, play, show in folder and delete (to the Recycle Bin).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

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
    /// Windows file id (volume + index): tells a replaced file apart even
    /// when its name, size and time match.
    pub file_id: Option<FileId>,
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
        // A " (2)" suffix marks a second clip saved in the same second.
        // A clip restored from the Recycle Bin keeps the " (deleting 1a2b3c4d)"
        // tag it was recycled under: show and group it without the tag.
        let mut name = name;
        while strip_staging_tag(&name) != name {
            name = strip_staging_tag(&name).to_string();
        }
        let base = match name.rsplit_once(" (") {
            Some((b, n)) if n.ends_with(')') && n[..n.len() - 1].chars().all(|c| c.is_ascii_digit()) => b,
            _ => name.as_str(),
        };
        // Only names Lumora gave ("Game 2026-11-30 21-04-55") tell the game.
        let mut parts = base.rsplitn(3, ' ');
        let (time, date, rest) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next());
        // Exactly what the recorder writes: YYYY-MM-DD and HH-MM-SS.
        let stamp = |s: &str, widths: [usize; 3]| {
            let f: Vec<&str> = s.split('-').collect();
            f.len() == 3 && f.iter().zip(widths).all(|(x, w)| x.len() == w && x.chars().all(|c| c.is_ascii_digit()))
        };
        // Files Lumora didn't name get no game (an empty key, shown as
        // "Other files"), so they never mix with a real game's clips.
        let game = match rest {
            Some(g) if stamp(date, [4, 2, 2]) && stamp(time, [2, 2, 2]) => g.to_string(),
            _ => String::new(),
        };
        let info = file_info(&path);
        out.push(Clip {
            seconds: mp4_seconds(&path),
            file_id: info.map(|i| i.2),
            size: info.map_or(meta.len(), |i| i.0),
            modified: info.map_or_else(|| meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), |i| i.1),
            path,
            name,
            game,
        });
    }
    out.sort_by(|a, b| b.modified.cmp(&a.modified));
    out
}

/// Calendar date in the local time zone, including the offset in effect at `time`.
pub fn local_date(time: SystemTime) -> Option<(u16, u16, u16)> {
    use windows_sys::Win32::Foundation::{BOOL, FILETIME, SYSTEMTIME};

    #[link(name = "kernel32")]
    extern "system" {
        fn FileTimeToSystemTime(file_time: *const FILETIME, system_time: *mut SYSTEMTIME) -> BOOL;
        fn SystemTimeToTzSpecificLocalTimeEx(
            time_zone: *const std::ffi::c_void,
            utc: *const SYSTEMTIME,
            local: *mut SYSTEMTIME,
        ) -> BOOL;
    }

    let file_epoch = SystemTime::UNIX_EPOCH - Duration::from_secs(11_644_473_600);
    let ticks = u64::try_from(time.duration_since(file_epoch).ok()?.as_nanos() / 100).ok()?;
    let file_time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // A null time zone asks Windows to use the system's current time zone.
    unsafe {
        let mut utc = std::mem::zeroed();
        let mut local = std::mem::zeroed();
        if FileTimeToSystemTime(&file_time, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut local) == 0
        {
            return None;
        }
        Some((local.wYear, local.wMonth, local.wDay))
    }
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

/// Volume serial + full 128-bit file id (unique on NTFS and ReFS).
/// The third field is false for ids from the classic fallback (FAT/exFAT):
/// good enough to tell rows apart, but FAT can hand the same id to a
/// recreated file, so such ids never authorize a bulk delete.
pub type FileId = (u64, u128, bool);

/// Is this id strong enough to authorize deleting a file the user didn't
/// look at individually (bulk delete)?
pub fn strong_id(id: &FileId) -> bool {
    id.2
}

/// Size, last-write time and identity of a file, all read through one open
/// handle (so they always describe the same file).
pub fn file_info(path: &Path) -> Option<(u64, SystemTime, FileId)> {
    use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
    let (h, info) = open_with_info(path, FILE_READ_ATTRIBUTES)?;
    unsafe { windows_sys::Win32::Foundation::CloseHandle(h) };
    Some(info)
}

/// Reads the attribute/reparse-tag info; true if the file is a reparse point.
unsafe fn old_attr_is_reparse(h: windows_sys::Win32::Foundation::HANDLE, tag: &mut windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_TAG_INFO) -> bool {
    use windows_sys::Win32::Storage::FileSystem::{FileAttributeTagInfo, GetFileInformationByHandleEx, FILE_ATTRIBUTE_REPARSE_POINT};
    GetFileInformationByHandleEx(h, FileAttributeTagInfo, tag as *mut _ as *mut core::ffi::c_void, std::mem::size_of_val(tag) as u32) != 0
        && tag.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Opens `path` with `access` and reads its size, time and identity through
/// that handle. The handle stays open (the caller closes it).
fn open_with_info(path: &Path, access: u32) -> Option<(windows_sys::Win32::Foundation::HANDLE, (u64, SystemTime, FileId))> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        OPEN_EXISTING,
    };
    let w: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    unsafe {
        let h = CreateFileW(
            w.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            // The directory entry itself, never what a link points to.
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        );
        if h == INVALID_HANDLE_VALUE {
            return None;
        }
        match read_info(h) {
            Some(info) => Some((h, info)),
            None => {
                CloseHandle(h);
                None
            }
        }
    }
}

/// Size, time and identity of the file behind an open handle (None for
/// folders and links).
unsafe fn read_info(h: windows_sys::Win32::Foundation::HANDLE) -> Option<(u64, SystemTime, FileId)> {
    use windows_sys::Win32::System::SystemServices::{IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK};
    use windows_sys::Win32::Storage::FileSystem::{
        FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_TAG_INFO, FILE_ID_INFO,
    };
    {
        let mut old: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        // Folders and links (symlinks, junctions) are never treated as clips.
        // OneDrive / cloud files are reparse points too, but ordinary files.
        let mut tag: FILE_ATTRIBUTE_TAG_INFO = std::mem::zeroed();
        let is_link = old_attr_is_reparse(h, &mut tag)
            && matches!(tag.ReparseTag, IO_REPARSE_TAG_SYMLINK | IO_REPARSE_TAG_MOUNT_POINT);
        if GetFileInformationByHandle(h, &mut old) == 0 || old.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 || is_link {
            return None;
        }
        let size = ((old.nFileSizeHigh as u64) << 32) | old.nFileSizeLow as u64;
        let ft = ((old.ftLastWriteTime.dwHighDateTime as u64) << 32) | old.ftLastWriteTime.dwLowDateTime as u64;
        // FILETIME (100 ns ticks since 1601) -> SystemTime, any date.
        const UNIX_TICKS: u64 = 116_444_736_000_000_000;
        let ticks = |t: u64| std::time::Duration::new(t / 10_000_000, (t % 10_000_000) as u32 * 100);
        let modified = if ft >= UNIX_TICKS {
            SystemTime::UNIX_EPOCH.checked_add(ticks(ft - UNIX_TICKS))
        } else {
            SystemTime::UNIX_EPOCH.checked_sub(ticks(UNIX_TICKS - ft))
        }
        .unwrap_or(SystemTime::UNIX_EPOCH);
        let mut info: FILE_ID_INFO = std::mem::zeroed();
        let id;
        if GetFileInformationByHandleEx(h, FileIdInfo, (&mut info as *mut FILE_ID_INFO).cast(), std::mem::size_of::<FILE_ID_INFO>() as u32) != 0 {
            id = Some((info.VolumeSerialNumber, u128::from_le_bytes(info.FileId.Identifier), true));
        } else {
            // Volumes without the full id (FAT/exFAT, some NTFS setups): the
            // classic 64-bit index plus the creation time, since FAT reuses an
            // index when a file is deleted and recreated.
            let index = ((old.nFileIndexHigh as u128) << 32) | old.nFileIndexLow as u128;
            let created = ((old.ftCreationTime.dwHighDateTime as u128) << 32) | old.ftCreationTime.dwLowDateTime as u128;
            id = Some((old.dwVolumeSerialNumber as u64, (index << 64) | created, false));
        }
        id.map(|id| (size, modified, id))
    }
}

/// Recycle exactly the clip the user chose. The file is checked and then
/// renamed to a unique name through the same open handle, and only that
/// renamed file is recycled, so a different file that takes the clip's path
/// at the same moment is never touched. If recycling doesn't happen, the
/// name is put back.
/// `bulk`: part of a multi-clip delete (the user didn't pick this file on its
/// own), so it is never recycled without the handle-bound staging step.
pub fn recycle_verified(path: &Path, size: u64, modified: SystemTime, id: FileId, bulk: bool) -> Deleted {
    // Absolute (the Recycle Bin only takes full paths).
    let full_path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let path = full_path.as_path();
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_READ_ATTRIBUTES};
    let Some((h, info)) = open_with_info(path, DELETE | FILE_READ_ATTRIBUTES) else { return Deleted::Failed };
    if info != (size, modified, id) {
        unsafe { CloseHandle(h) };
        return Deleted::Failed;
    }
    // Unguessable tag (a fresh GUID from the system), so no other program can
    // put a file at the staged name in the moment before it is recycled.
    let nonce: u128 = windows::core::GUID::new().map_or(0, |g| g.to_u128());
    // Keep the name (so a restore from the Recycle Bin is recognisable).
    // Windows counts names in UTF-16 units: 255 per name, ~259 per path for
    // the Recycle Bin. Drop an older tag (a clip restored before).
    let full = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut base = full.as_str();
    while strip_staging_tag(base) != base {
        base = strip_staging_tag(base);
    }
    let suffix = format!("{STAGING_TAG}{nonce:032x}).mp4");
    let dir_units = path.parent().map_or(0, |d| d.as_os_str().encode_wide().count() + 1);
    let budget = 255usize.min(259usize.saturating_sub(dir_units)).saturating_sub(suffix.encode_utf16().count());
    if base.encode_utf16().count() > budget {
        // No room for the tag (the name is never cut short). A clip the user
        // picked on its own is recycled under its own name, checked just
        // before; in a bulk delete it is skipped (delete it on its own).
        unsafe { CloseHandle(h) };
        if bulk {
            return Deleted::OneAtATime;
        }
        return if file_info(path) == Some((size, modified, id)) { delete(path) } else { Deleted::Failed };
    }
    let temp = path.with_file_name(format!("{base}{suffix}"));
    // Rename through the verified handle (this is what binds the delete to
    // the chosen file), then confirm the staged name holds it while the
    // handle is still open, so a failed check can be undone the same way.
    let staged_ok = unsafe {
        if !rename_handle(h, &temp) {
            CloseHandle(h);
            // No permission to rename here (deleting may still be allowed):
            // a clip picked on its own is recycled directly after a fresh
            // check; a bulk delete stays fail-closed.
            if bulk {
                return Deleted::Failed;
            }
            return if file_info(path) == Some((size, modified, id)) { delete(path) } else { Deleted::Failed };
        }
        // Its identity after the move (a rename can change a FAT file id).
        let moved = read_info(h);
        let ok = moved.is_some() && file_info(&temp) == moved;
        if !ok && !rename_handle(h, path) {
            CloseHandle(h);
            crate::log::line(&format!("clips: kept as {}", temp.display()));
            return Deleted::KeptRenamed;
        }
        CloseHandle(h);
        ok.then_some(moved).flatten()
    };
    let Some(staged) = staged_ok else { return Deleted::Failed };
    let result = delete(&temp);
    // Not recycled: put the name back, through a handle on the staged file,
    // if it is still the same file (by identity: it may have been written to
    // meanwhile), never over a file that has appeared at the old name.
    if result != Deleted::Yes {
        if let Some((h2, now)) = open_with_info(&temp, DELETE | FILE_READ_ATTRIBUTES) {
            let same = now.2 == staged.2;
            let back = same && unsafe { rename_handle(h2, path) };
            unsafe { CloseHandle(h2) };
            if same && !back {
                crate::log::line(&format!("clips: kept as {}", temp.display()));
                return Deleted::KeptRenamed;
            }
        }
    }
    result
}

/// Rename the file behind `h` to `to` (never replacing an existing file).
unsafe fn rename_handle(h: windows_sys::Win32::Foundation::HANDLE, to: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{FileRenameInfo, SetFileInformationByHandle, FILE_RENAME_INFO};
    let name: Vec<u16> = to.as_os_str().encode_wide().collect();
    // FILE_RENAME_INFO with the new name inline, in u64 storage so the
    // header is properly aligned (a byte buffer may not be).
    let bytes = std::mem::size_of::<FILE_RENAME_INFO>() + name.len() * 2;
    let mut buf = vec![0u64; bytes.div_ceil(8)];
    let ri = buf.as_mut_ptr() as *mut FILE_RENAME_INFO;
    (*ri).Anonymous.Flags = 0;
    (*ri).RootDirectory = std::ptr::null_mut();
    (*ri).FileNameLength = (name.len() * 2) as u32;
    std::ptr::copy_nonoverlapping(name.as_ptr(), std::ptr::addr_of_mut!((*ri).FileName) as *mut u16, name.len());
    SetFileInformationByHandle(h, FileRenameInfo, buf.as_ptr().cast(), bytes as u32) != 0
}

const STAGING_TAG: &str = " (deleting ";

/// "Game 2026-12-01 06-10-00 (deleting 1a2b3c4d)" -> "Game 2026-12-01 06-10-00"
pub fn strip_staging_tag(name: &str) -> &str {
    match name.rsplit_once(STAGING_TAG) {
        Some((base, tag))
            if (tag.len() == 9 || tag.len() == 33) && tag.ends_with(')') && tag[..tag.len() - 1].chars().all(|c| c.is_ascii_hexdigit()) =>
        {
            base
        }
        _ => name,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deleted {
    Yes,
    Failed,
    /// The user said no when Windows asked (e.g. to delete for good).
    Cancelled,
    /// Skipped in a bulk delete; can be deleted on its own.
    OneAtATime,
    /// Not deleted, and left under its temporary " (deleting …)" name because
    /// another file had taken its old name.
    KeptRenamed,
}

/// Move to the Recycle Bin (can be restored).
pub fn delete(path: &Path) -> Deleted {
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE, SHFILEOPSTRUCTW,
    };
    // Absolute: the Recycle Bin ignores "undo" for relative paths.
    let full_path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let path = full_path.as_path();
    if !path.is_file() {
        return Deleted::Failed;
    }
    // The exact path that was verified (no lossy text conversion).
    let mut from: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str()).collect();
    from.extend([0, 0]);
    unsafe {
        let mut op: SHFILEOPSTRUCTW = std::mem::zeroed();
        op.wFunc = FO_DELETE;
        op.pFrom = from.as_ptr();
        // WANTNUKEWARNING: Windows asks first if the file can't go to the
        // Recycle Bin (it is never deleted for good silently).
        op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_SILENT | FOF_NOERRORUI) as u16;
        let r = SHFileOperationW(&mut op);
        // Aborted (with or without an error code) and the file is still
        // there: Windows skipped it or the user declined its prompt. That
        // clip stays; a bulk delete carries on with the others and reports
        // how many were not deleted.
        //
        // Known limit: the Recycle Bin API works by path, so the identity
        // check before this call can't be bound to the operation itself;
        // a file swapped in at that exact moment by another program could be
        // recycled instead (it stays restorable in the Recycle Bin).
        if op.fAnyOperationsAborted != 0 && path.exists() {
            Deleted::Cancelled
        } else if r == 0 && !path.exists() {
            Deleted::Yes
        } else {
            Deleted::Failed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Uses the real Recycle Bin (Windows may show a prompt on drives without
    // one), so it only runs when asked: `cargo test -- --ignored`.
    #[test]
    #[ignore = "uses the real Recycle Bin; run with --ignored"]
    fn recycle_verified_deletes_only_the_checked_file() {
        let dir = std::env::temp_dir().join(format!("lumora-recycle-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Test 2026-12-01 06-00-00.mp4");
        std::fs::write(&path, b"clip one").unwrap();
        let (size, modified, id) = file_info(&path).unwrap();

        // A different identity must leave the file alone.
        let mut other = id;
        other.1 ^= 1;
        assert_eq!(recycle_verified(&path, size, modified, other, true), Deleted::Failed);
        assert!(path.exists());

        // The checked file goes to the Recycle Bin, with no temp name left.
        assert_eq!(recycle_verified(&path, size, modified, id, true), Deleted::Yes);
        assert!(!path.exists());
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert!(left.is_empty(), "left behind: {:?}", left.iter().map(|e| e.path()).collect::<Vec<_>>());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
