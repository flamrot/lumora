//! CPU usage (all users, no admin) plus Ryzen temperature and clocks
//! through PawnIO's signed AMDFamily17 module (admin).

use crate::pawnio::{GlobalMutex, PawnIo};
use anyhow::{bail, Result};
use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadAffinityMask};

static AMD_MODULE: &[u8] = include_bytes!("../../assets/pawnio/AMDFamily17.bin");

// ---------------------------------------------------------------- usage

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcessorPerf {
    idle: i64,
    kernel: i64, // includes idle
    user: i64,
    dpc: i64,
    interrupt: i64,
    interrupt_count: u32,
    _pad: u32,
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQuerySystemInformation(class: u32, info: *mut core::ffi::c_void, len: u32, ret: *mut u32) -> i32;
}
const SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION: u32 = 8;

fn core_times() -> Vec<(i64, i64)> {
    let mut buf = vec![ProcessorPerf::default(); 256];
    let mut ret = 0u32;
    let st = unsafe {
        NtQuerySystemInformation(
            SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION,
            buf.as_mut_ptr().cast(),
            (buf.len() * std::mem::size_of::<ProcessorPerf>()) as u32,
            &mut ret,
        )
    };
    if st < 0 {
        return Vec::new();
    }
    buf.truncate(ret as usize / std::mem::size_of::<ProcessorPerf>());
    buf.iter().map(|p| (p.idle, p.kernel + p.user)).collect()
}

// ---------------------------------------------------------------- Ryzen

const SMN_THM_TCON_CUR_TMP: u64 = 0x0005_9800;
// AMD's read-only aliases of MPERF/APERF: the only ones the PawnIO
// AMDFamily17 module allows reading.
const MSR_MPERF: u64 = 0xC000_00E7;
const MSR_APERF: u64 = 0xC000_00E8;
const MSR_PSTATE_DEF0: u64 = 0xC001_0064;

struct Ryzen {
    io: PawnIo,
    pci_lock: GlobalMutex,
    p0_mhz: f32,
    prev: Vec<Option<(u64, u64)>>,
}

impl Ryzen {
    fn open(threads: usize) -> Result<Self> {
        let io = PawnIo::open(AMD_MODULE, "CPU temperature")?;
        let pci_lock = GlobalMutex::new(r"Global\Access_PCI")?;
        let mut r = Self { io, pci_lock, p0_mhz: 0.0, prev: vec![None; threads] };
        // P0 frequency: CoreCOF = CpuFid / CpuDfsId * 200 MHz.
        let p0 = r.read_msr(MSR_PSTATE_DEF0)?;
        let fid = (p0 & 0xFF) as f32;
        let did = ((p0 >> 8) & 0x3F) as f32;
        if did == 0.0 || p0 >> 63 == 0 {
            bail!("unexpected P-state definition 0x{p0:016X}");
        }
        r.p0_mhz = fid / did * 200.0;
        Ok(r)
    }

    fn read_msr(&self, msr: u64) -> Result<u64> {
        let mut out = [0u64; 1];
        self.io.exec("ioctl_read_msr", &[msr], &mut out)?;
        Ok(out[0])
    }

    /// Tctl/Tdie in °C (Zen 3 desktop parts have no Tctl offset).
    fn temperature(&self) -> Result<f32> {
        let _g = self.pci_lock.lock(500)?;
        let mut out = [0u64; 1];
        self.io.exec("ioctl_read_smn", &[SMN_THM_TCON_CUR_TMP], &mut out)?;
        let v = out[0] as u32;
        let mut t = ((v >> 21) & 0x7FF) as f32 * 0.125;
        if v & (1 << 19) != 0 {
            t -= 49.0;
        }
        Ok(t)
    }

    /// Average and max active clock (GHz) from APERF/MPERF deltas per
    /// logical CPU. The calling thread is pinned to each CPU in turn.
    fn clocks(&mut self) -> Option<(f32, f32)> {
        let thread = unsafe { GetCurrentThread() };
        let mut freqs = Vec::new();
        // The first successful pin returns the thread's original mask.
        let mut original = 0usize;
        for i in 0..self.prev.len().min(64) {
            let prev_mask = unsafe { SetThreadAffinityMask(thread, 1usize << i) };
            if prev_mask == 0 {
                continue;
            }
            if original == 0 {
                original = prev_mask;
            }
            let (Ok(a), Ok(m)) = (self.read_msr(MSR_APERF), self.read_msr(MSR_MPERF)) else { continue };
            if let Some((pa, pm)) = self.prev[i] {
                let (da, dm) = (a.wrapping_sub(pa), m.wrapping_sub(pm));
                if dm > 0 {
                    freqs.push(self.p0_mhz * da as f32 / dm as f32 / 1000.0);
                }
            }
            self.prev[i] = Some((a, m));
        }
        if original != 0 {
            unsafe { SetThreadAffinityMask(thread, original) };
        }
        if freqs.is_empty() {
            return None;
        }
        let avg = freqs.iter().sum::<f32>() / freqs.len() as f32;
        let max = freqs.iter().cloned().fold(0.0, f32::max);
        Some((avg, max))
    }
}

// ---------------------------------------------------------------- sampler

pub struct CpuReading {
    pub usage: f32,
    pub usage_max_core: f32,
    pub temp: Option<f32>,
    pub clock_avg_ghz: Option<f32>,
    pub clock_max_ghz: Option<f32>,
}

pub struct CpuSampler {
    prev: Vec<(i64, i64)>,
    ryzen: Option<Ryzen>,
}

impl CpuSampler {
    /// Returns the sampler and, if temperature/clocks are unavailable, why.
    pub fn new() -> (Self, Option<String>) {
        let prev = core_times();
        let (ryzen, warn) = match Ryzen::open(prev.len()) {
            Ok(r) => (Some(r), None),
            Err(e) => (None, Some(format!("CPU temperature/clock unavailable: {e:#}"))),
        };
        (Self { prev, ryzen }, warn)
    }

    pub fn sample(&mut self) -> CpuReading {
        let now = core_times();
        let mut per_core = Vec::new();
        for (i, &(idle, total)) in now.iter().enumerate() {
            if let Some(&(pi, pt)) = self.prev.get(i) {
                let dt = (total - pt) as f32;
                if dt > 0.0 {
                    per_core.push((1.0 - (idle - pi) as f32 / dt).clamp(0.0, 1.0) * 100.0);
                }
            }
        }
        self.prev = now;
        let usage = if per_core.is_empty() { 0.0 } else { per_core.iter().sum::<f32>() / per_core.len() as f32 };
        let usage_max_core = per_core.iter().cloned().fold(0.0, f32::max);

        let (temp, clocks) = match self.ryzen.as_mut() {
            Some(r) => (r.temperature().ok(), r.clocks()),
            None => (None, None),
        };
        CpuReading {
            usage,
            usage_max_core,
            temp,
            clock_avg_ghz: clocks.map(|c| c.0),
            clock_max_ghz: clocks.map(|c| c.1),
        }
    }
}
