//! Tiny diagnostic log. Elevated runs write to %ProgramFiles%\Lumora\
//! lumora.log (only administrators can change that folder, so an elevated
//! write can't be redirected through a user-controlled path); normal runs
//! write to the user's %TEMP%\lumora.log. Trimmed at startup.

use std::io::Write;
use std::sync::OnceLock;

#[cfg(windows)]
fn path() -> Option<&'static std::path::PathBuf> {
    static PATH: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        if crate::autostart::is_elevated() {
            // Only if the protected install folder exists; never fall back to
            // a user-writable location while elevated.
            crate::autostart::install_dir().ok().filter(|d| d.is_dir()).map(|d| d.join("lumora.log"))
        } else {
            Some(std::env::temp_dir().join("lumora.log"))
        }
    })
    .as_ref()
}

/// Linux: $XDG_STATE_HOME/lumora/lumora.log (~/.local/state/...);
/// macOS: ~/Library/Logs/Lumora/lumora.log.
#[cfg(not(windows))]
fn path() -> Option<&'static std::path::PathBuf> {
    static PATH: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        let dir = if cfg!(target_os = "macos") {
            dirs::home_dir()?.join("Library/Logs/Lumora")
        } else {
            dirs::state_dir().or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))?.join("lumora")
        };
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir.join("lumora.log"))
    })
    .as_ref()
}

/// Linux/macOS: not yet (Linux/macOS support: planned).
#[cfg(not(windows))]
pub fn start_cpu_profiler() {}

/// Linux/macOS: Rust's panic hook still logs panics; hard-crash capture is
/// planned.
#[cfg(not(windows))]
pub fn install_crash_handler() {}

/// Trim the log at startup so it can't grow without bound.
pub fn init() {
    if let Some(p) = path() {
        if std::fs::metadata(p).is_ok_and(|m| m.len() > 200_000) {
            let _ = std::fs::remove_file(p);
        }
    }
    line(&format!(
        "--- Lumora {} start, pid {}, elevated {}, args {:?}",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        crate::autostart::is_elevated(),
        std::env::args().skip(1).collect::<Vec<_>>()
    ));
}

pub fn line(msg: &str) {
    let Some(p) = path() else { return };
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "[{secs}] {msg}");
    }
}

/// Background CPU profiler: every 15 s, if Lumora used more than 1% of the
/// PC, log which of its threads used it (by thread name). Cheap: one
/// thread snapshot per interval.
#[cfg(windows)]
pub fn start_cpu_profiler() {
    use std::collections::HashMap;
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::Threading::{
        GetThreadDescription, GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
    };
    const INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);

    fn ft(f: FILETIME) -> u64 {
        (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
    }

    /// (thread id -> (name, kernel+user time in 100 ns)) for this process.
    fn sample() -> HashMap<u32, (String, u64)> {
        let mut out = HashMap::new();
        let pid = std::process::id();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snap.is_null() || snap as isize == -1 {
                return out;
            }
            let mut e: THREADENTRY32 = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            let mut ok = Thread32First(snap, &mut e) != 0;
            while ok {
                if e.th32OwnerProcessID == pid {
                    let h = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, e.th32ThreadID);
                    if !h.is_null() {
                        let (mut c, mut x, mut k, mut u) = std::mem::zeroed::<(FILETIME, FILETIME, FILETIME, FILETIME)>();
                        if GetThreadTimes(h, &mut c, &mut x, &mut k, &mut u) != 0 {
                            let mut name = String::new();
                            let mut p: windows_sys::core::PWSTR = std::ptr::null_mut();
                            if GetThreadDescription(h, &mut p) >= 0 && !p.is_null() {
                                let len = (0..).take_while(|&i| *p.add(i) != 0).count();
                                name = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
                                windows_sys::Win32::Foundation::LocalFree(p as _);
                            }
                            out.insert(e.th32ThreadID, (name, ft(k) + ft(u)));
                        }
                        CloseHandle(h);
                    }
                }
                ok = Thread32Next(snap, &mut e) != 0;
            }
            CloseHandle(snap);
        }
        out
    }

    let _ = std::thread::Builder::new().name("lumora-profiler".into()).spawn(|| {
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
        let mut prev = sample();
        loop {
            std::thread::sleep(INTERVAL);
            let now = sample();
            let window = INTERVAL.as_nanos() as f64 / 100.0; // in 100 ns units
            let mut used: Vec<(String, f64)> = now
                .iter()
                .map(|(id, (name, t))| {
                    let before = prev.get(id).map_or(0, |p| p.1);
                    let label = if name.is_empty() { format!("thread {id}") } else { name.clone() };
                    // Percent of one core.
                    (label, t.saturating_sub(before) as f64 / window * 100.0)
                })
                .collect();
            prev = now;
            let total_core: f64 = used.iter().map(|u| u.1).sum();
            let total_pc = total_core / cpus;
            if total_pc >= 1.0 {
                used.sort_by(|a, b| b.1.total_cmp(&a.1));
                let top: Vec<String> = used
                    .iter()
                    .take(5)
                    .filter(|u| u.1 >= 0.5)
                    .map(|(n, p)| format!("{n} {p:.1}%"))
                    .collect();
                line(&format!(
                    "cpu: {total_pc:.1}% of the PC over 15 s (game in front: {}); per thread, % of one core: {}",
                    crate::gaming::fullscreen_app_in_front(),
                    top.join(", ")
                ));
            }
        }
    });
}

/// Log hard crashes (access violations and the like) with where they
/// happened, so a crash leaves more than a Windows event entry.
#[cfg(windows)]
pub fn install_crash_handler() {
    use windows_sys::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_POINTERS};
    unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
        static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let rec = (*info).ExceptionRecord;
        if !rec.is_null() {
            let code = (*rec).ExceptionCode as u32;
            // Only fatal error codes (not C++/debug-output exceptions).
            let fatal = matches!(code, 0xC0000005 | 0xC000001D | 0xC0000094 | 0xC00000FD | 0xC0000409);
            if fatal && !ONCE.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let thread = std::thread::current();
                let base = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) as usize;
                let ctx = (*info).ContextRecord;
                // Return addresses into this exe found on the faulting stack.
                let mut frames = String::new();
                if !ctx.is_null() {
                    let rsp = (*ctx).Rsp as *const usize;
                    let (mut lo, mut hi) = (0usize, 0usize);
                    windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits(&mut lo, &mut hi);
                    let count = (hi.saturating_sub(rsp as usize) / 8).min(4000);
                    let u32base = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(crate::pawnio::wide("user32.dll").as_ptr()) as usize;
                    for i in 0..count {
                        let v = *rsp.add(i);
                        if v >= u32base && v < u32base + 0x1d0000 {
                            frames.push_str(&format!(" u{:x}", v - u32base));
                        }
                        if v >= base && v < base + 0x4000000 {
                            frames.push_str(&format!(" +{:x}", v - base));
                        }
                    }
                }
                line(&format!(
                    "CRASH: code 0x{code:08X} at {:p} on thread {:?}; access {:x} of address {:x}; frames:{frames}",
                    (*rec).ExceptionAddress,
                    thread.name().unwrap_or("?"),
                    (*rec).ExceptionInformation[0],
                    (*rec).ExceptionInformation[1],
                ));
            }
        }
        0 // EXCEPTION_CONTINUE_SEARCH
    }
    unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
}
