//! Minimal PawnIO executor: loads PawnIOLib.dll at runtime and runs one
//! signed module (SmbusPIIX4, AMDFamily17, ...). Each `PawnIo` owns its
//! own driver handle with one module loaded.

use anyhow::{anyhow, bail, Result};
use std::ffi::{c_void, CString};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

type FnOpen = unsafe extern "system" fn(*mut HANDLE) -> i32;
type FnLoad = unsafe extern "system" fn(HANDLE, *const u8, usize) -> i32;
type FnExecute =
    unsafe extern "system" fn(HANDLE, *const i8, *const u64, usize, *mut u64, usize, *mut usize) -> i32;
type FnClose = unsafe extern "system" fn(HANDLE) -> i32;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Owns a loaded DLL and frees it on drop, on every path (including when
/// initialisation fails after the load).
pub struct Lib(pub HMODULE);
unsafe impl Send for Lib {}
impl Drop for Lib {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0) };
        }
    }
}

/// The real Program Files folder (FOLDERID_ProgramFiles).
pub fn program_files() -> Option<String> {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath};
    unsafe {
        let mut p: *mut u16 = std::ptr::null_mut();
        let hr = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, std::ptr::null_mut(), &mut p);
        if hr < 0 || p.is_null() {
            return None;
        }
        let len = (0..).take_while(|&i| *p.add(i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
        CoTaskMemFree(p.cast());
        Some(s)
    }
}

pub struct PawnIo {
    handle: HANDLE,
    execute: FnExecute,
    close: FnClose,
    /// Freed after Drop::drop has closed the driver handle.
    _lib: Lib,
}

// The driver handle can be used from whichever thread owns the PawnIo.
unsafe impl Send for PawnIo {}

impl PawnIo {
    /// Open the PawnIO driver and load `module`. Needs administrator rights.
    pub fn open(module: &[u8], what: &str) -> Result<Self> {
        unsafe {
            // Resolve Program Files through the Known Folder API, not the
            // (inheritable, spoofable) %ProgramFiles% variable, and only let
            // the DLL's own dependencies come from its folder and System32:
            // Lumora loads this while elevated.
            let dir = program_files().ok_or_else(|| anyhow!("could not locate Program Files"))?;
            let path = format!(r"{dir}\PawnIO\PawnIOLib.dll");
            // Owned from here on, so every early return below frees it.
            let lib = Lib(LoadLibraryExW(
                wide(&path).as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            ));
            if lib.0.is_null() {
                bail!("PawnIO is not installed (could not load {path})");
            }
            let sym = |name: &str| -> Result<*const c_void> {
                let c = CString::new(name).unwrap();
                GetProcAddress(lib.0, c.as_ptr() as *const u8)
                    .map(|f| f as *const c_void)
                    .ok_or_else(|| anyhow!("PawnIOLib is missing {name}"))
            };
            let open: FnOpen = std::mem::transmute(sym("pawnio_open")?);
            let load: FnLoad = std::mem::transmute(sym("pawnio_load")?);
            let execute: FnExecute = std::mem::transmute(sym("pawnio_execute")?);
            let close: FnClose = std::mem::transmute(sym("pawnio_close")?);

            let mut handle: HANDLE = null_mut();
            let hr = open(&mut handle);
            if hr < 0 {
                bail!("could not open the PawnIO driver (HRESULT 0x{hr:08X}); {what} needs administrator rights");
            }
            let hr = load(handle, module.as_ptr(), module.len());
            if hr < 0 {
                close(handle);
                bail!("{what}: PawnIO module not supported on this system (HRESULT 0x{hr:08X})");
            }
            Ok(Self { handle, execute, close, _lib: lib })
        }
    }

    pub fn exec(&self, name: &str, input: &[u64], out: &mut [u64]) -> Result<usize> {
        let c = CString::new(name).unwrap();
        let mut ret = 0usize;
        let hr = unsafe {
            (self.execute)(self.handle, c.as_ptr(), input.as_ptr(), input.len(), out.as_mut_ptr(), out.len(), &mut ret)
        };
        if hr < 0 {
            bail!("{name} failed (HRESULT 0x{hr:08X})");
        }
        Ok(ret)
    }
}

impl Drop for PawnIo {
    fn drop(&mut self) {
        unsafe {
            (self.close)(self.handle);
            // `_lib` (the DLL) is freed right after this, when fields drop.
        }
    }
}

/// A system-wide named mutex shared with other hardware tools
/// (e.g. `Global\Access_SMBUS.HTP.Method`, `Global\Access_PCI`).
pub struct GlobalMutex(HANDLE);
unsafe impl Send for GlobalMutex {}

pub struct MutexGuard<'a>(&'a GlobalMutex);

impl GlobalMutex {
    pub fn new(name: &str) -> Result<Self> {
        let h = unsafe { CreateMutexW(std::ptr::null(), 0, wide(name).as_ptr()) };
        if h.is_null() {
            bail!("could not create mutex {name}");
        }
        Ok(Self(h))
    }

    pub fn lock(&self, timeout_ms: u32) -> Result<MutexGuard<'_>> {
        let r = unsafe { WaitForSingleObject(self.0, timeout_ms) };
        if r == WAIT_OBJECT_0 || r == WAIT_ABANDONED {
            Ok(MutexGuard(self))
        } else {
            bail!("timed out waiting for another program to release the hardware lock")
        }
    }
}

impl Drop for MutexGuard<'_> {
    fn drop(&mut self) {
        unsafe { ReleaseMutex(self.0 .0) };
    }
}

impl Drop for GlobalMutex {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}
