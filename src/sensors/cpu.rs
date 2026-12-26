//! CPU usage (all users, no admin) plus temperature and clocks through
//! PawnIO's signed AMDFamily17 (Ryzen) or IntelMSR module (admin).

use crate::pawnio::{GlobalMutex, PawnIo};
use anyhow::{bail, Result};
use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadAffinityMask};

static AMD_MODULE: &[u8] = include_bytes!("../../assets/pawnio/AMDFamily17.bin");
static INTEL_MODULE: &[u8] = include_bytes!("../../assets/pawnio/IntelMSR.bin");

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

// ---------------------------------------------------------------- Intel

const MSR_IA32_MPERF: u64 = 0xE7;
const MSR_IA32_APERF: u64 = 0xE8;
const MSR_PLATFORM_INFO: u64 = 0xCE;
const MSR_IA32_TEMPERATURE_TARGET: u64 = 0x1A2;
const MSR_IA32_PACKAGE_THERM_STATUS: u64 = 0x1B1;

/// Package temperature in °C: TjMax (TEMPERATURE_TARGET bits 23:16) minus
/// the digital readout below it (PACKAGE_THERM_STATUS bits 22:16).
fn intel_temp(target: u64, status: u64) -> f32 {
    ((target >> 16) & 0xFF) as f32 - ((status >> 16) & 0x7F) as f32
}

/// Base (non-turbo) clock: PLATFORM_INFO bits 15:8 times 100 MHz.
fn intel_base_mhz(platform_info: u64) -> f32 {
    ((platform_info >> 8) & 0xFF) as f32 * 100.0
}

fn is_intel() -> bool {
    let r = std::arch::x86_64::__cpuid(0);
    [r.ebx, r.edx, r.ecx] == [0x756E_6547, 0x4965_6E69, 0x6C65_746E] // "GenuineIntel"
}

/// Ryzen or Intel CPU sensors through one PawnIO module.
struct CpuMsr {
    io: PawnIo,
    /// Ryzen only: SMN reads go through the PCI config space.
    pci_lock: Option<GlobalMutex>,
    intel: bool,
    /// APERF/MPERF reference clock: P0 on Ryzen, base clock on Intel.
    p0_mhz: f32,
    mperf: u64,
    aperf: u64,
    prev: Vec<Option<(u64, u64)>>,
}

impl CpuMsr {
    fn open(threads: usize) -> Result<Self> {
        if is_intel() {
            let io = PawnIo::open(INTEL_MODULE, "CPU temperature")?;
            let mut r = Self { io, pci_lock: None, intel: true, p0_mhz: 0.0, mperf: MSR_IA32_MPERF, aperf: MSR_IA32_APERF, prev: vec![None; threads] };
            r.p0_mhz = intel_base_mhz(r.read_msr(MSR_PLATFORM_INFO)?);
            if r.p0_mhz == 0.0 {
                bail!("unexpected platform info");
            }
            return Ok(r);
        }
        let io = PawnIo::open(AMD_MODULE, "CPU temperature")?;
        let pci_lock = Some(GlobalMutex::new(r"Global\Access_PCI")?);
        let mut r = Self { io, pci_lock, intel: false, p0_mhz: 0.0, mperf: MSR_MPERF, aperf: MSR_APERF, prev: vec![None; threads] };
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

    /// Tctl/Tdie in °C (Zen 3 desktop parts have no Tctl offset), or the
    /// Intel package temperature.
    fn temperature(&self) -> Result<f32> {
        if self.intel {
            return Ok(intel_temp(self.read_msr(MSR_IA32_TEMPERATURE_TARGET)?, self.read_msr(MSR_IA32_PACKAGE_THERM_STATUS)?));
        }
        let _g = self.pci_lock.as_ref().map(|l| l.lock(500)).transpose()?;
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
            let (Ok(a), Ok(m)) = (self.read_msr(self.aperf), self.read_msr(self.mperf)) else { continue };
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
    msr: Option<CpuMsr>,
}

impl CpuSampler {
    /// Returns the sampler and, if temperature/clocks are unavailable, why.
    pub fn new() -> (Self, Option<String>) {
        let prev = core_times();
        let (msr, warn) = match CpuMsr::open(prev.len()) {
            Ok(r) => (Some(r), None),
            Err(e) => (None, Some(format!("CPU temperature/clock unavailable: {e:#}"))),
        };
        (Self { prev, msr }, warn)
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

        let (temp, clocks) = match self.msr.as_mut() {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intel_msr_decoding() {
        // TjMax 100 (with a TCC offset in bits 29:24 that must be ignored),
        // readout 35 below it, plus status flags around the readout field.
        assert_eq!(intel_temp(0x0564_0000, 0x8823_0003), 65.0);
        assert_eq!(intel_temp(0x0069_0000, 0x0000_0000), 105.0);
        assert_eq!(intel_base_mhz(0x0000_2400), 3600.0);
    }
}
