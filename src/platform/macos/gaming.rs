//! Game detection on macOS: is the frontmost app showing a window that
//! covers a whole display (native fullscreen or borderless)? Like Windows,
//! fullscreen video counts too. Finder, the lock screen and Lumora itself
//! never count. Exe names are the lower-case executable file name (e.g.
//! "factorio"). Thread-safe: NSWorkspace's frontmost app, CGWindowList,
//! CGDisplay and libproc may be used off the main thread.

use objc2_app_kit::NSWorkspace;
use objc2_core_foundation::{CFArray, CFDictionary, CFRetained, CFNumber, CFString, CFType, CGRect};
use objc2_core_graphics::{
    kCGNullWindowID, kCGWindowAlpha, kCGWindowBounds, kCGWindowLayer, kCGWindowOwnerPID, CGDisplayBounds,
    CGGetActiveDisplayList, CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo, CGWindowListOption,
};

/// Programs that cover the screen without being games.
const NOT_APPS: &[&str] = &["finder", "loginwindow", "screensaverengine", "dock"];

/// The frontmost app's pid, if it is someone else's.
fn frontmost_pid() -> Option<u32> {
    let pid = objc2::rc::autoreleasepool(|_| NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier()))?;
    (pid > 0 && pid as u32 != std::process::id()).then_some(pid as u32)
}

fn displays() -> Vec<CGRect> {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    if unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) }.0 != 0 {
        return Vec::new();
    }
    ids[..n as usize].iter().map(|d| CGDisplayBounds(*d)).collect()
}

/// Does a visible window of this process cover a whole display?
fn covers_display(pid: u32) -> bool {
    let screens = displays();
    let Some(windows) = CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements, kCGNullWindowID) else {
        return false;
    };
    // An array of window dictionaries.
    let windows: CFRetained<CFArray<CFDictionary<CFString, CFType>>> = unsafe { CFRetained::cast_unchecked(windows) };
    let num = |d: &CFDictionary<CFString, CFType>, k: &CFString| d.get(k).and_then(|v| v.downcast::<CFNumber>().ok()).and_then(|n| n.as_f64());
    windows.iter().any(|w| {
        let (owner, layer, alpha) = unsafe { (num(&w, kCGWindowOwnerPID), num(&w, kCGWindowLayer), num(&w, kCGWindowAlpha)) };
        if owner != Some(pid as f64) || layer.is_some_and(|l| l < 0.0) || alpha.is_some_and(|a| a <= 0.0) {
            return false;
        }
        let Some(bounds) = (unsafe { w.get(kCGWindowBounds) }).and_then(|b| b.downcast::<CFDictionary>().ok()) else { return false };
        let mut r = CGRect::default();
        if !unsafe { CGRectMakeWithDictionaryRepresentation(Some(&bounds), &mut r) } {
            return false;
        }
        screens.iter().any(|s| {
            r.origin.x <= s.origin.x
                && r.origin.y <= s.origin.y
                && r.origin.x + r.size.width >= s.origin.x + s.size.width
                && r.origin.y + r.size.height >= s.origin.y + s.size.height
        })
    })
}

/// (pid, exe) of the fullscreen app in front.
fn fullscreen_app() -> Option<(u32, String)> {
    let pid = frontmost_pid()?;
    let exe = exe_of(pid)?;
    (!NOT_APPS.contains(&exe.as_str()) && covers_display(pid)).then_some((pid, exe))
}

pub fn fullscreen_app_in_front() -> bool {
    fullscreen_app().is_some()
}

/// The program file name (lower case) of the fullscreen app in front.
pub fn foreground_game_exe() -> Option<String> {
    fullscreen_app().map(|a| a.1)
}

pub fn foreground_game_pid() -> Option<u32> {
    fullscreen_app().map(|a| a.0)
}

fn all_pids() -> Vec<i32> {
    unsafe {
        let n = libc::proc_listallpids(std::ptr::null_mut(), 0);
        if n <= 0 {
            return Vec::new();
        }
        // Room for processes started in between.
        let mut pids = vec![0i32; n as usize + 64];
        let n = libc::proc_listallpids(pids.as_mut_ptr().cast(), (pids.len() * 4) as i32);
        pids.truncate(n.max(0) as usize);
        pids.retain(|p| *p > 0);
        pids
    }
}

/// Lower-case executable file name of a process.
fn exe_of(pid: u32) -> Option<String> {
    let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe { libc::proc_pidpath(pid as i32, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    let path = String::from_utf8_lossy(&buf[..n as usize]);
    Some(path.rsplit('/').next()?.to_lowercase())
}

fn ppid(pid: u32) -> Option<u32> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let n = unsafe { libc::proc_pidinfo(pid as i32, libc::PROC_PIDTBSDINFO, 0, (&mut info as *mut libc::proc_bsdinfo).cast(), size) };
    (n == size).then_some(info.pbi_ppid)
}

pub fn process_running(exe: &str) -> bool {
    find_process(exe).is_some()
}

pub fn pid_running(pid: u32) -> bool {
    // EPERM: it exists but belongs to someone else.
    pid > 0 && (unsafe { libc::kill(pid as i32, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

/// The main process of a running program (lower-case exe name): the one
/// not started by another copy of itself.
pub fn find_process(exe: &str) -> Option<u32> {
    let want = exe.to_lowercase();
    let matches: Vec<u32> = all_pids().into_iter().map(|p| p as u32).filter(|p| exe_of(*p).as_deref() == Some(want.as_str())).collect();
    matches.iter().copied().find(|p| ppid(*p).is_none_or(|pp| !matches.contains(&pp))).or(matches.first().copied())
}

pub fn pid_exe(pid: u32) -> Option<String> {
    exe_of(pid)
}

#[cfg(test)]
mod tests {
    #[test]
    fn frontmost_app() {
        let t = std::time::Instant::now();
        let fs = super::fullscreen_app_in_front();
        let took = t.elapsed();
        let pid = super::frontmost_pid();
        println!("frontmost pid {pid:?} exe {:?}, covers a display: {}", pid.and_then(super::exe_of), pid.is_some_and(super::covers_display));
        println!("fullscreen_app_in_front {fs} ({took:?}), game exe {:?}", super::foreground_game_exe());
        let me = std::process::id();
        let exe = super::pid_exe(me).unwrap();
        println!("self {me} = {exe}, find_process -> {:?}", super::find_process(&exe));
        assert!(super::pid_running(me) && super::pid_running(1) && !super::pid_running(999_999));
        assert_eq!(super::find_process("launchd"), Some(1));
        assert!(!super::process_running("no-such-program"));
    }
}
