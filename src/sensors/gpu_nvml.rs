//! NVIDIA GPU metrics through NVML (nvml.dll, shipped with the driver).
//! Function signatures and structs from nvml.h; every call returns an
//! nvmlReturn_t, 0 on success. NVML counts its own init/shutdown pairs, so
//! each consumer can hold its own `Nvml`.

use super::gpu_adlx::GpuReading;
use anyhow::{anyhow, bail, Result};
use std::ffi::c_void;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

type Device = *mut c_void;
type Get = unsafe extern "C" fn(Device, *mut u32) -> i32;
type GetBy = unsafe extern "C" fn(Device, u32, *mut u32) -> i32;

const NVML_TEMPERATURE_GPU: u32 = 0;
const NVML_CLOCK_GRAPHICS: u32 = 0;

#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: u32,
    _memory: u32,
}

/// nvmlMemory_t (v1), bytes.
#[repr(C)]
#[derive(Default)]
struct Memory {
    total: u64,
    _free: u64,
    used: u64,
}

pub struct Nvml {
    shutdown: unsafe extern "C" fn() -> i32,
    dev: Device,
    temperature: GetBy,
    clock: GetBy,
    power: Get,
    utilization: unsafe extern "C" fn(Device, *mut Utilization) -> i32,
    memory: unsafe extern "C" fn(Device, *mut Memory) -> i32,
    /// Freed after Drop::drop has shut NVML down.
    _lib: crate::pawnio::Lib,
}

// Owned and used by the sensor thread only.
unsafe impl Send for Nvml {}

impl Nvml {
    pub fn open() -> Result<Self> {
        unsafe {
            // System32 only (DCH drivers install it there), never the default
            // search path: Lumora may run elevated.
            let name = crate::pawnio::wide("nvml.dll");
            let lib = crate::pawnio::Lib(LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32));
            if lib.0.is_null() {
                bail!(r"NVIDIA NVML not found (nvml.dll in System32; drivers older than DCH kept it in C:\Program Files\NVIDIA Corporation\NVSMI)");
            }
            let sym = |n: &[u8]| GetProcAddress(lib.0, n.as_ptr()).ok_or_else(|| anyhow!("NVML export missing"));
            let init: unsafe extern "C" fn() -> i32 = std::mem::transmute(sym(b"nvmlInit_v2\0")?);
            let shutdown: unsafe extern "C" fn() -> i32 = std::mem::transmute(sym(b"nvmlShutdown\0")?);
            let by_index: unsafe extern "C" fn(u32, *mut Device) -> i32 = std::mem::transmute(sym(b"nvmlDeviceGetHandleByIndex_v2\0")?);
            let temperature: GetBy = std::mem::transmute(sym(b"nvmlDeviceGetTemperature\0")?);
            let clock: GetBy = std::mem::transmute(sym(b"nvmlDeviceGetClockInfo\0")?);
            let power: Get = std::mem::transmute(sym(b"nvmlDeviceGetPowerUsage\0")?);
            let utilization = std::mem::transmute(sym(b"nvmlDeviceGetUtilizationRates\0")?);
            let memory = std::mem::transmute(sym(b"nvmlDeviceGetMemoryInfo\0")?);

            let r = init();
            if r != 0 {
                bail!("nvmlInit failed ({r})");
            }
            // NVML lists NVIDIA GPUs only, so index 0 is the card games use.
            let mut dev: Device = std::ptr::null_mut();
            let r = by_index(0, &mut dev);
            if r != 0 || dev.is_null() {
                shutdown();
                bail!("NVML: no GPUs ({r})");
            }
            Ok(Self { shutdown, dev, temperature, clock, power, utilization, memory, _lib: lib })
        }
    }

    pub fn sample(&mut self) -> GpuReading {
        let mut r = GpuReading::default();
        unsafe {
            let mut v = 0u32;
            if (self.temperature)(self.dev, NVML_TEMPERATURE_GPU, &mut v) == 0 {
                r.temp = Some(v as f32);
            }
            if (self.clock)(self.dev, NVML_CLOCK_GRAPHICS, &mut v) == 0 {
                r.clock_mhz = Some(v as i32);
            }
            if (self.power)(self.dev, &mut v) == 0 {
                r.power_w = Some(v as f32 / 1000.0);
            }
            let mut u = Utilization::default();
            if (self.utilization)(self.dev, &mut u) == 0 {
                r.usage = Some(u.gpu as f32);
            }
            let mut m = Memory::default();
            if (self.memory)(self.dev, &mut m) == 0 {
                r.vram_used_mb = Some((m.used >> 20) as i32);
                r.vram_total_mb = Some((m.total >> 20) as u32);
            }
        }
        r
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe { (self.shutdown)() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_layouts_match_nvml_h() {
        assert_eq!(std::mem::size_of::<Utilization>(), 8);
        assert_eq!(std::mem::size_of::<Memory>(), 24);
        assert_eq!(std::mem::offset_of!(Memory, used), 16);
    }
}
