//! System sensors for the performance overlay. The overlay thread owns a
//! `Sampler` and calls `sample()` about twice a second while it's visible.

#[cfg_attr(target_os = "macos", path = "macos/cpu.rs")]
#[cfg_attr(all(unix, not(target_os = "macos")), path = "unix/cpu.rs")]
mod cpu;
#[cfg_attr(not(windows), path = "unix/fps_etw.rs")]
mod fps_etw;
#[cfg_attr(target_os = "macos", path = "macos/gpu.rs")]
#[cfg_attr(all(unix, not(target_os = "macos")), path = "unix/gpu_adlx.rs")]
mod gpu_adlx;
#[cfg(windows)]
mod gpu_nvml;
#[cfg(target_os = "macos")]
#[path = "macos/iokit.rs"]
pub mod iokit;
pub mod live;
pub mod superio;

/// Current GPU temperature (Linux; for fan curves).
#[cfg(not(windows))]
pub fn gpu_temperature() -> Option<f32> {
    gpu_adlx::temperature()
}

use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub const INTERVAL: Duration = Duration::from_millis(500);

/// ETW session name used by the app's overlay (the CLI uses its own).
/// ETW names are machine-wide while the single-instance mutex is per logon
/// session, so the name includes the Windows session id.
pub fn overlay_session() -> String {
    fps_session("FPS")
}

#[cfg(windows)]
fn fps_session(stream: &str) -> String {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let mut sid = 0u32;
    unsafe { ProcessIdToSessionId(std::process::id(), &mut sid) };
    format!("Lumora-{stream}-s{sid}")
}

#[cfg(not(windows))]
fn fps_session(stream: &str) -> String {
    format!("Lumora-{stream}")
}

/// Stop the app's frame traces. Call before process::exit: ETW sessions
/// outlive their process and exit() skips destructors.
pub fn stop_overlay_trace() {
    // First make sure no start is pending or can begin, then stop by name.
    fps_etw::forbid_new_sessions();
    fps_etw::stop_session(&overlay_session());
    fps_etw::stop_session(&fps_session("Scorebug"));
    fps_etw::stop_session(&fps_session("Deck"));
}

/// FPS low/high are computed over this window.
const FPS_WINDOW: Duration = Duration::from_secs(10);

#[derive(Clone, Default, Debug)]
pub struct Snapshot {
    pub fps: Option<f32>,
    pub fps_low: Option<f32>,
    pub fps_high: Option<f32>,

    pub cpu_usage: Option<f32>,
    pub cpu_usage_max_core: Option<f32>,
    pub cpu_temp: Option<f32>,
    pub cpu_clock_avg_ghz: Option<f32>,
    pub cpu_clock_max_ghz: Option<f32>,

    pub gpu_usage: Option<f32>,
    pub gpu_temp: Option<f32>,
    pub gpu_hotspot: Option<f32>,
    pub gpu_clock_mhz: Option<i32>,
    pub gpu_power_w: Option<f32>,
    pub vram_used_gb: Option<f32>,
    pub vram_total_gb: Option<f32>,

    pub ram_used_gb: Option<f32>,
    pub ram_total_gb: Option<f32>,

    /// Motherboard fans (Super I/O), empty if unavailable.
    pub fans: Vec<superio::Fan>,

    /// Why some values are missing (e.g. not running as administrator).
    pub warnings: Vec<String>,

    /// When this snapshot was taken (None for an empty default). Lets
    /// consumers record each reading once, at the time it was measured.
    pub taken_at: Option<Instant>,
}

#[cfg(windows)]
fn memory() -> Option<(f32, f32)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return None;
    }
    let gb = |b: u64| b as f32 / (1024.0 * 1024.0 * 1024.0);
    Some((gb(m.ullTotalPhys - m.ullAvailPhys), gb(m.ullTotalPhys)))
}

/// (used, total) RAM in GB from /proc/meminfo.
#[cfg(target_os = "linux")]
fn memory() -> Option<(f32, f32)> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kb = |key: &str| -> Option<f32> {
        info.lines().find(|l| l.starts_with(key))?.split_whitespace().nth(1)?.parse().ok()
    };
    let total = kb("MemTotal:")?;
    let avail = kb("MemAvailable:")?;
    let gb = |k: f32| k / (1024.0 * 1024.0);
    Some((gb(total - avail), gb(total)))
}

/// (used, total) RAM in GB. Used is Activity Monitor's "Memory Used":
/// app memory (anonymous minus purgeable) + wired + compressed.
#[cfg(target_os = "macos")]
fn memory() -> Option<(f32, f32)> {
    let mut total: u64 = 0;
    let mut len = std::mem::size_of::<u64>();
    let mut vm: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    let ok = unsafe {
        libc::sysctlbyname(c"hw.memsize".as_ptr(), (&mut total as *mut u64).cast(), &mut len, std::ptr::null_mut(), 0) == 0
            && libc::host_statistics64(iokit::host(), libc::HOST_VM_INFO64, (&mut vm as *mut libc::vm_statistics64).cast(), &mut count) == 0
    };
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if !ok || page <= 0 {
        return None;
    }
    let pages = (vm.internal_page_count as u64).saturating_sub(vm.purgeable_count as u64) + vm.wire_count as u64 + vm.compressor_page_count as u64;
    let gb = |b: u64| b as f32 / (1024.0 * 1024.0 * 1024.0);
    Some((gb(pages * page as u64), gb(total)))
}

pub struct Sampler {
    cpu: cpu::CpuSampler,
    gpu: Option<gpu_adlx::Adlx>,
    etw: Option<fps_etw::EtwFps>,
    superio: Option<superio::SuperIo>,
    warnings: Vec<String>,
    fps_history: VecDeque<(Instant, f32)>,
    /// Which game and source the history belongs to: (pid, from ETW).
    fps_key: Option<(u32, bool)>,
    /// Measure this process instead of the foreground window's.
    target_pid: Option<u32>,
}

/// How the sampler should measure game FPS.
pub enum FpsMode<'a> {
    /// Don't trace frames (FPS widget off).
    Off,
    /// Trace with this ETW session name; `stop_stale` replaces a leftover
    /// session of the same name (only the single-instance app does this).
    Trace { session: &'a str, stop_stale: bool },
}

impl Sampler {
    /// `with_fans`: poll the motherboard fans too. Only for consumers that
    /// show them (the app's System view, the CLI); not the overlay, whose
    /// window thread mustn't wait on the shared ISA-bus lock.
    pub fn new(fps_mode: FpsMode<'_>, with_fans: bool) -> Self {
        let mut warnings = Vec::new();
        let (cpu, w) = cpu::CpuSampler::new();
        warnings.extend(w);
        let gpu = match gpu_adlx::Adlx::open() {
            Ok(g) => Some(g),
            Err(e) => {
                warnings.push(format!("GPU sensors unavailable: {e:#}"));
                None
            }
        };
        let superio = if !with_fans || cfg!(not(windows)) {
            None
        } else {
            match superio::SuperIo::open() {
                Ok(s) => Some(s),
                Err(e) => {
                    warnings.push(format!("Fan sensors unavailable: {e:#}"));
                    None
                }
            }
        };
        let etw = match fps_mode {
            FpsMode::Off => None,
            FpsMode::Trace { session, stop_stale } => match fps_etw::EtwFps::start(session, stop_stale) {
                Ok(e) => Some(e),
                Err(e) => {
                    warnings.push(format!("Frame tracing unavailable, so game FPS can't be measured per game: {e:#}"));
                    None
                }
            },
        };
        Self { cpu, gpu, etw, superio, warnings, fps_history: VecDeque::new(), fps_key: None, target_pid: None }
    }

    #[cfg(windows)]
    fn read_fans(&self) -> Vec<superio::Fan> {
        self.superio.as_ref().map(|s| s.fans()).unwrap_or_default()
    }

    #[cfg(not(windows))]
    fn read_fans(&self) -> Vec<superio::Fan> {
        crate::fans::read_fans()
    }

    /// Measure FPS for a specific process (e.g. from the CLI, where the
    /// terminal, not the game, has focus).
    pub fn set_target_pid(&mut self, pid: Option<u32>) {
        self.target_pid = pid;
    }

    pub fn sample(&mut self) -> Snapshot {
        self.sample_with_fans(true)
    }

    fn sample_with_fans(&mut self, with_fans: bool) -> Snapshot {
        let c = self.cpu.sample();
        let g = self.gpu.as_mut().map(|g| g.sample()).unwrap_or_default();
        let mem = memory();

        // Prefer frames the foreground game itself presents (matches Steam);
        // the AMD driver's count can include generated frames (AFMF).
        let pid = self.target_pid.or_else(fps_etw::foreground_pid).unwrap_or(0);
        let etw_fps = self.etw.as_ref().and_then(|e| e.fps(pid));
        // The driver's count isn't tied to a process, so never use it for an
        // explicitly requested PID.
        // Likewise once ETW has measured this game: if it's idle now, the
        // driver's count would really be some other app's FPS.
        let etw_knows_game = self.etw.as_ref().is_some_and(|e| e.measured(pid));
        let fps = if self.target_pid.is_some() || etw_knows_game {
            etw_fps
        } else {
            etw_fps.or(g.fps.map(|f| f as f32))
        };

        // Low/high must not mix games or sources (ETW vs driver count).
        let key = fps.map(|_| (pid, etw_fps.is_some()));
        if key != self.fps_key {
            self.fps_history.clear();
            self.fps_key = key;
        }

        let now = Instant::now();
        if let Some(f) = fps {
            self.fps_history.push_back((now, f));
        }
        while self.fps_history.front().is_some_and(|(t, _)| now - *t > FPS_WINDOW) {
            self.fps_history.pop_front();
        }
        let (low, high) = if fps.is_some() && !self.fps_history.is_empty() {
            let it = self.fps_history.iter().map(|(_, f)| *f);
            (Some(it.clone().fold(f32::MAX, f32::min)), Some(it.fold(0.0, f32::max)))
        } else {
            self.fps_history.clear();
            (None, None)
        };

        Snapshot {
            fps,
            fps_low: low,
            fps_high: high,
            cpu_usage: Some(c.usage),
            cpu_usage_max_core: Some(c.usage_max_core),
            cpu_temp: c.temp,
            cpu_clock_avg_ghz: c.clock_avg_ghz,
            cpu_clock_max_ghz: c.clock_max_ghz,
            gpu_usage: g.usage,
            gpu_temp: g.temp,
            gpu_hotspot: g.hotspot,
            gpu_clock_mhz: g.clock_mhz,
            gpu_power_w: g.power_w,
            vram_used_gb: g.vram_used_mb.map(|v| v as f32 / 1024.0),
            vram_total_gb: g.vram_total_mb.map(|v| v as f32 / 1024.0),
            ram_used_gb: mem.map(|m| m.0),
            ram_total_gb: mem.map(|m| m.1),
            fans: if with_fans {
                self.read_fans()
            } else {
                Vec::new()
            },
            warnings: self.warnings.clone(),
            taken_at: Some(Instant::now()),
        }
    }
}
