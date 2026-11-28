//! Minimal PawnIO executor: loads PawnIOLib.dll at runtime and runs one
//! signed module (SmbusPIIX4, AMDFamily17, ...). Each `PawnIo` owns its
//! own driver handle with one module loaded.

use anyhow::{anyhow, bail, Result};
use std::ffi::{c_void, CString};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

type FnOpen = unsafe extern "system" fn(*mut HANDLE) -> i32;
type FnLoad = unsafe extern "system" fn(HANDLE, *const u8, usize) -> i32;
type FnExecute =
    unsafe extern "system" fn(HANDLE, *const i8, *const u64, usize, *mut u64, usize, *mut usize) -> i32;
type FnClose = unsafe extern "system" fn(HANDLE) -> i32;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub struct PawnIo {
    _lib: HMODULE,
    handle: HANDLE,
    execute: FnExecute,
    close: FnClose,
}

// The driver handle can be used from whichever thread owns the PawnIo.
unsafe impl Send for PawnIo {}

impl PawnIo {
    /// Open the PawnIO driver and load `module`. Needs administrator rights.
    pub fn open(module: &[u8], what: &str) -> Result<Self> {
        unsafe {
            let dir = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
            let path = format!(r"{dir}\PawnIO\PawnIOLib.dll");
            let lib = LoadLibraryW(wide(&path).as_ptr());
            if lib.is_null() {
                bail!("PawnIO is not installed (could not load {path})");
            }
            let sym = |name: &str| -> Result<*const c_void> {
                let c = CString::new(name).unwrap();
                GetProcAddress(lib, c.as_ptr() as *const u8)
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
            Ok(Self { _lib: lib, handle, execute, close })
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
        unsafe { (self.close)(self.handle) };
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
