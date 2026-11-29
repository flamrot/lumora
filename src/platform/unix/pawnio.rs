//! PawnIO (the signed Windows driver Lumora uses for SMBus, Super I/O and
//! CPU sensors) doesn't exist on Linux or macOS. These stubs keep the code
//! that uses it compiling; every open fails, so those devices aren't found.
//! (Linux support for SMBus/hwmon: planned, through i2c-dev and hwmon.)

use anyhow::{bail, Result};

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub struct PawnIo;

impl PawnIo {
    pub fn open(_module: &[u8], what: &str) -> Result<Self> {
        bail!("{what} isn't available on this system yet")
    }
    pub fn exec(&self, _name: &str, _input: &[u64], _out: &mut [u64]) -> Result<usize> {
        bail!("not available on this system")
    }
}

pub struct GlobalMutex;
pub struct MutexGuard<'a>(&'a GlobalMutex);

impl GlobalMutex {
    pub fn new(_name: &str) -> Result<Self> {
        Ok(Self)
    }
    pub fn lock(&self, _timeout_ms: u32) -> Result<MutexGuard<'_>> {
        Ok(MutexGuard(self))
    }
}
