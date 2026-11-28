//! Tiny diagnostic log. Elevated runs write to %ProgramFiles%\Lumora\
//! lumora.log (only administrators can change that folder, so an elevated
//! write can't be redirected through a user-controlled path); normal runs
//! write to the user's %TEMP%\lumora.log. Trimmed at startup.

use std::io::Write;
use std::sync::OnceLock;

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

/// Log hard crashes (access violations and the like) with where they
/// happened, so a crash leaves more than a Windows event entry.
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
