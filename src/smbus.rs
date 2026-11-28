//! SMBus access on AMD chipsets through the PawnIO driver and its signed
//! `SmbusPIIX4` module (LGPL-2.1, see assets/pawnio/COPYING).
//!
//! PawnIOLib.dll is loaded at runtime from the PawnIO install folder, so the
//! app still starts (without RAM support) when PawnIO isn't installed.
//! Every transfer holds the system-wide `Access_SMBUS.HTP.Method` mutex,
//! the same lock used by OpenRGB, HWiNFO, LibreHardwareMonitor, etc., so we
//! never collide with other SMBus users.

use anyhow::{anyhow, bail, Context, Result};
use std::ffi::{c_void, CString};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

static PIIX4_MODULE: &[u8] = include_bytes!("../assets/pawnio/SmbusPIIX4.bin");

const SMBUS_READ: u64 = 1;
const SMBUS_WRITE: u64 = 0;
const PROTO_QUICK: u64 = 0;
const PROTO_BYTE_DATA: u64 = 2;
const PROTO_WORD_DATA: u64 = 3;
const PROTO_BLOCK_DATA: u64 = 5;

type FnOpen = unsafe extern "system" fn(*mut HANDLE) -> i32;
type FnLoad = unsafe extern "system" fn(HANDLE, *const u8, usize) -> i32;
type FnExecute =
    unsafe extern "system" fn(HANDLE, *const i8, *const u64, usize, *mut u64, usize, *mut usize) -> i32;
type FnClose = unsafe extern "system" fn(HANDLE) -> i32;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Addresses that must never be touched: SPD EEPROMs (timings!) and the
/// SPD write-protect / page-select range.
pub fn is_forbidden(addr: u8) -> bool {
    (0x30..=0x37).contains(&addr) || (0x50..=0x57).contains(&addr)
}

pub struct Smbus {
    _lib: HMODULE,
    handle: HANDLE,
    execute: FnExecute,
    close: FnClose,
    mutex: HANDLE,
}

// The PawnIO handle may be used from the worker thread.
unsafe impl Send for Smbus {}

struct Lock(HANDLE);
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe { ReleaseMutex(self.0) };
    }
}

impl Smbus {
    pub fn open() -> Result<Self> {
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
                bail!(
                    "could not open the PawnIO driver (HRESULT 0x{hr:08X}). \
                     RAM lighting needs LightSync to run as administrator."
                );
            }
            let hr = load(handle, PIIX4_MODULE.as_ptr(), PIIX4_MODULE.len());
            if hr < 0 {
                close(handle);
                bail!("this chipset's SMBus is not supported by SmbusPIIX4 (HRESULT 0x{hr:08X})");
            }

            let mutex = CreateMutexW(null_mut(), 0, wide(r"Global\Access_SMBUS.HTP.Method").as_ptr());
            if mutex.is_null() {
                close(handle);
                bail!("could not create the SMBus mutex");
            }

            Ok(Self { _lib: lib, handle, execute, close, mutex })
        }
    }

    fn lock(&self) -> Result<Lock> {
        let r = unsafe { WaitForSingleObject(self.mutex, 2000) };
        if r == WAIT_OBJECT_0 || r == WAIT_ABANDONED {
            Ok(Lock(self.mutex))
        } else {
            bail!("timed out waiting for another program to release the SMBus")
        }
    }

    fn exec(&self, name: &str, input: &[u64], out: &mut [u64]) -> Result<usize> {
        let c = CString::new(name).unwrap();
        let mut ret = 0usize;
        let hr = unsafe {
            (self.execute)(
                self.handle,
                c.as_ptr(),
                input.as_ptr(),
                input.len(),
                out.as_mut_ptr(),
                out.len(),
                &mut ret,
            )
        };
        if hr < 0 {
            bail!("{name} failed (HRESULT 0x{hr:08X})");
        }
        Ok(ret)
    }

    fn xfer(&self, addr: u8, rw: u64, cmd: u8, proto: u64, data: &[u64], out: &mut [u64]) -> Result<()> {
        if is_forbidden(addr) {
            bail!("refusing to access protected SMBus address 0x{addr:02X}");
        }
        let mut input = vec![addr as u64, rw, cmd as u64, proto];
        input.extend_from_slice(data);
        let _g = self.lock()?;
        self.exec("ioctl_smbus_xfer", &input, out)
            .with_context(|| format!("SMBus 0x{addr:02X} cmd 0x{cmd:02X}"))?;
        Ok(())
    }

    /// Returns (controller name, I/O base).
    pub fn identity(&self) -> Result<(String, u64)> {
        let mut out = [0u64; 3];
        self.exec("ioctl_identity", &[], &mut out)?;
        let name: String = out[0].to_le_bytes().iter().take_while(|&&b| b != 0).map(|&b| b as char).collect();
        Ok((name, out[1]))
    }

    /// Select chipset SMBus port (0 = primary, 1 = aux). Returns the old port.
    /// Ports 2..4 are deliberately not allowed: other software expects port 0.
    pub fn select_port(&self, port: u8) -> Result<u8> {
        if port > 1 {
            bail!("only SMBus ports 0 and 1 are allowed");
        }
        let _g = self.lock()?;
        let mut out = [0u64; 1];
        self.exec("ioctl_piix4_port_sel", &[port as u64], &mut out)?;
        Ok(out[0] as u8)
    }

    /// SMBus quick command (write direction): does a device ACK this address?
    #[allow(dead_code)]
    pub fn probe(&self, addr: u8) -> bool {
        self.xfer(addr, SMBUS_WRITE, 0, PROTO_QUICK, &[], &mut []).is_ok()
    }

    pub fn read_byte_data(&self, addr: u8, cmd: u8) -> Result<u8> {
        let mut out = [0u64; 1];
        self.xfer(addr, SMBUS_READ, cmd, PROTO_BYTE_DATA, &[], &mut out)?;
        Ok(out[0] as u8)
    }

    pub fn write_byte_data(&self, addr: u8, cmd: u8, val: u8) -> Result<()> {
        self.xfer(addr, SMBUS_WRITE, cmd, PROTO_BYTE_DATA, &[val as u64], &mut [])
    }

    pub fn write_word_data(&self, addr: u8, cmd: u8, val: u16) -> Result<()> {
        self.xfer(addr, SMBUS_WRITE, cmd, PROTO_WORD_DATA, &[val as u64], &mut [])
    }

    pub fn write_block_data(&self, addr: u8, cmd: u8, data: &[u8]) -> Result<()> {
        if data.is_empty() || data.len() > 32 {
            bail!("SMBus block must be 1..=32 bytes");
        }
        // The module unpacks 33 bytes (length + data) from 5 little-endian u64s.
        let mut bytes = [0u8; 40];
        bytes[0] = data.len() as u8;
        bytes[1..=data.len()].copy_from_slice(data);
        let words: Vec<u64> =
            bytes.chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
        self.xfer(addr, SMBUS_WRITE, cmd, PROTO_BLOCK_DATA, &words, &mut [])
    }
}

impl Drop for Smbus {
    fn drop(&mut self) {
        unsafe {
            (self.close)(self.handle);
            CloseHandle(self.mutex);
        }
    }
}
