//! AMD GPU metrics and FPS through ADLX (amdadlx64.dll, shipped with the
//! Radeon driver). Uses the C interface: every ADLX object is a pointer to
//! a struct whose first field is its vtable. Vtable indices below come from
//! the ADLX SDK v2.0 headers (ISystem.h, IPerformanceMonitoring.h); the
//! interfaces used here are unchanged since ADLX 1.0. NVIDIA: gpu_nvml.rs.

use anyhow::{anyhow, bail, Result};
use std::ffi::c_void;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

type Obj = *mut c_void;

// IADLXSystem (no IADLXInterface base)
const SYS_GET_GPUS: usize = 1;
const SYS_GET_PERF_SERVICES: usize = 9;
// IADLXInterface
const RELEASE: usize = 1;
// IADLXGPUList
const LIST_SIZE: usize = 3;
const LIST_AT_GPU: usize = 11;
// IADLXGPU
const GPU_TYPE: usize = 5;
const GPU_TOTAL_VRAM: usize = 11;
/// ADLX_GPU_TYPE: 0 undefined, 1 integrated, 2 discrete.
const GPU_TYPE_DISCRETE: i32 = 2;
// IADLXPerformanceMonitoringServices
const PERF_CURRENT_GPU_METRICS: usize = 18;
const PERF_CURRENT_FPS: usize = 20;
// IADLXGPUMetrics
const M_USAGE: usize = 4;
const M_CLOCK: usize = 5;
const M_TEMP: usize = 7;
const M_HOTSPOT: usize = 8;
const M_POWER: usize = 9;
const M_VRAM: usize = 12;
// IADLXFPS
const FPS_VALUE: usize = 4;

const ADLX_OK: i32 = 0;

/// Fetch vtable entry `idx` of `obj` as function type `F`.
unsafe fn vfn<F: Copy>(obj: Obj, idx: usize) -> F {
    let vtbl = *(obj as *const *const *const c_void);
    std::mem::transmute_copy(&*vtbl.add(idx))
}

unsafe fn release(obj: Obj) {
    if !obj.is_null() {
        // adlx_long is a Windows C `long`: 32-bit even on x64.
        let f: unsafe extern "system" fn(Obj) -> std::ffi::c_long = vfn(obj, RELEASE);
        f(obj);
    }
}

unsafe fn get_f64(obj: Obj, idx: usize) -> Option<f64> {
    let f: unsafe extern "system" fn(Obj, *mut f64) -> i32 = vfn(obj, idx);
    let mut v = 0.0;
    (f(obj, &mut v) == ADLX_OK).then_some(v)
}

unsafe fn get_i32(obj: Obj, idx: usize) -> Option<i32> {
    let f: unsafe extern "system" fn(Obj, *mut i32) -> i32 = vfn(obj, idx);
    let mut v = 0;
    (f(obj, &mut v) == ADLX_OK).then_some(v)
}

#[derive(Default, Clone, Copy)]
pub struct GpuReading {
    pub usage: Option<f32>,
    pub clock_mhz: Option<i32>,
    pub temp: Option<f32>,
    pub hotspot: Option<f32>,
    pub power_w: Option<f32>,
    pub vram_used_mb: Option<i32>,
    pub vram_total_mb: Option<u32>,
    pub fps: Option<i32>,
}

struct AdlxSession {
    terminate: unsafe extern "C" fn() -> i32,
    gpu: Obj,
    perf: Obj,
    vram_total_mb: Option<u32>,
    /// Freed after Drop::drop has terminated ADLX.
    _lib: crate::pawnio::Lib,
}

// Owned and used by the sensor thread only.
unsafe impl Send for AdlxSession {}

impl AdlxSession {
    pub fn open() -> Result<Self> {
        unsafe {
            // Only from System32 (where the Radeon driver installs it), never
            // the default DLL search path: Lumora may run elevated.
            let name: Vec<u16> = "amdadlx64.dll\0".encode_utf16().collect();
            // Owned from here on, so every early return below frees it.
            let lib = crate::pawnio::Lib(LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32));
            if lib.0.is_null() {
                bail!("AMD ADLX not found (amdadlx64.dll); is the Radeon driver installed?");
            }
            let sym = |n: &[u8]| GetProcAddress(lib.0, n.as_ptr()).ok_or_else(|| anyhow!("ADLX export missing"));
            let query: unsafe extern "C" fn(*mut u64) -> i32 = std::mem::transmute(sym(b"ADLXQueryFullVersion\0")?);
            let init: unsafe extern "C" fn(u64, *mut Obj) -> i32 = std::mem::transmute(sym(b"ADLXInitialize\0")?);
            let terminate: unsafe extern "C" fn() -> i32 = std::mem::transmute(sym(b"ADLXTerminate\0")?);

            // Ask for exactly the version the installed driver provides.
            let mut version = 0u64;
            if query(&mut version) != ADLX_OK {
                bail!("ADLXQueryFullVersion failed");
            }
            let mut system: Obj = std::ptr::null_mut();
            let r = init(version, &mut system);
            if r != ADLX_OK || system.is_null() {
                bail!("ADLXInitialize failed ({r})");
            }

            let get_gpus: unsafe extern "system" fn(Obj, *mut Obj) -> i32 = vfn(system, SYS_GET_GPUS);
            let mut list: Obj = std::ptr::null_mut();
            if get_gpus(system, &mut list) != ADLX_OK || list.is_null() {
                terminate();
                bail!("ADLX: no GPUs");
            }
            let size: unsafe extern "system" fn(Obj) -> u32 = vfn(list, LIST_SIZE);
            let at: unsafe extern "system" fn(Obj, u32, *mut Obj) -> i32 = vfn(list, LIST_AT_GPU);
            // Prefer a discrete GPU (games render there on iGPU+dGPU systems);
            // otherwise take the first one.
            let mut gpu: Obj = std::ptr::null_mut();
            for i in 0..size(list) {
                let mut g: Obj = std::ptr::null_mut();
                if at(list, i, &mut g) != ADLX_OK || g.is_null() {
                    continue;
                }
                let ty: unsafe extern "system" fn(Obj, *mut i32) -> i32 = vfn(g, GPU_TYPE);
                let mut t = 0;
                let discrete = ty(g, &mut t) == ADLX_OK && t == GPU_TYPE_DISCRETE;
                if gpu.is_null() || discrete {
                    if !gpu.is_null() {
                        release(gpu);
                    }
                    gpu = g;
                    if discrete {
                        break;
                    }
                } else {
                    release(g);
                }
            }
            release(list);
            let ok = !gpu.is_null();
            if !ok {
                terminate();
                bail!("ADLX: no GPUs");
            }

            let get_perf: unsafe extern "system" fn(Obj, *mut Obj) -> i32 = vfn(system, SYS_GET_PERF_SERVICES);
            let mut perf: Obj = std::ptr::null_mut();
            if get_perf(system, &mut perf) != ADLX_OK || perf.is_null() {
                release(gpu);
                terminate();
                bail!("ADLX: performance monitoring not available");
            }

            let total: unsafe extern "system" fn(Obj, *mut u32) -> i32 = vfn(gpu, GPU_TOTAL_VRAM);
            let mut mb = 0u32;
            let vram_total_mb = (total(gpu, &mut mb) == ADLX_OK).then_some(mb);

            Ok(Self { terminate, gpu, perf, vram_total_mb, _lib: lib })
        }
    }

    pub fn sample(&mut self) -> GpuReading {
        let mut r = GpuReading { vram_total_mb: self.vram_total_mb, ..Default::default() };
        unsafe {
            let cur: unsafe extern "system" fn(Obj, Obj, *mut Obj) -> i32 = vfn(self.perf, PERF_CURRENT_GPU_METRICS);
            let mut m: Obj = std::ptr::null_mut();
            if cur(self.perf, self.gpu, &mut m) == ADLX_OK && !m.is_null() {
                r.usage = get_f64(m, M_USAGE).map(|v| v as f32);
                r.clock_mhz = get_i32(m, M_CLOCK);
                r.temp = get_f64(m, M_TEMP).map(|v| v as f32);
                r.hotspot = get_f64(m, M_HOTSPOT).map(|v| v as f32);
                r.power_w = get_f64(m, M_POWER).map(|v| v as f32);
                r.vram_used_mb = get_i32(m, M_VRAM);
                release(m);
            }
            let fps: unsafe extern "system" fn(Obj, *mut Obj) -> i32 = vfn(self.perf, PERF_CURRENT_FPS);
            let mut f: Obj = std::ptr::null_mut();
            if fps(self.perf, &mut f) == ADLX_OK && !f.is_null() {
                r.fps = get_i32(f, FPS_VALUE).filter(|&v| v > 0);
                release(f);
            }
        }
        r
    }
}

impl Drop for AdlxSession {
    fn drop(&mut self) {
        unsafe {
            release(self.perf);
            release(self.gpu);
            (self.terminate)();
            // `_lib` (the DLL) is freed right after this, when fields drop.
        }
    }
}

/// ADLX may only be initialised once per process, but several consumers
/// sample the GPU (the overlay and the app's System view). They share one
/// session, which terminates when the last one is dropped.
static SHARED: std::sync::Mutex<std::sync::Weak<std::sync::Mutex<AdlxSession>>> =
    std::sync::Mutex::new(std::sync::Weak::new());

/// AMD through ADLX or NVIDIA through NVML (the name predates NVIDIA).
pub struct Adlx(Option<std::sync::Arc<std::sync::Mutex<AdlxSession>>>, Option<super::gpu_nvml::Nvml>);

impl Adlx {
    pub fn open() -> Result<Self> {
        // NVML first: nvml.dll only works with an NVIDIA GPU present, while
        // ADLX also loads for the Radeon iGPU next to an NVIDIA card.
        let nv_err = match super::gpu_nvml::Nvml::open() {
            Ok(n) => return Ok(Self(None, Some(n))),
            Err(e) => e,
        };
        Self::open_amd().map_err(|e| anyhow!("{e:#}; {nv_err:#}"))
    }

    fn open_amd() -> Result<Self> {
        let mut slot = SHARED.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = slot.upgrade() {
            return Ok(Self(Some(existing), None));
        }
        let session = std::sync::Arc::new(std::sync::Mutex::new(AdlxSession::open()?));
        *slot = std::sync::Arc::downgrade(&session);
        Ok(Self(Some(session), None))
    }

    pub fn sample(&mut self) -> GpuReading {
        if let Some(n) = self.1.as_mut() {
            return n.sample();
        }
        self.0.as_ref().and_then(|s| s.lock().ok().map(|mut s| s.sample())).unwrap_or_default()
    }
}

impl Drop for Adlx {
    fn drop(&mut self) {
        // Release under the same lock `open` uses, so if this is the last
        // handle, ADLXTerminate finishes before anyone can initialise again.
        let _slot = SHARED.lock().unwrap_or_else(|p| p.into_inner());
        drop(self.0.take());
    }
}
