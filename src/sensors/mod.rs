//! System sensors for the performance overlay. The overlay thread owns a
//! `Sampler` and calls `sample()` about twice a second while it's visible.

mod cpu;
mod gpu_adlx;

use std::collections::VecDeque;
use std::time::{Duration, Instant};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

pub const INTERVAL: Duration = Duration::from_millis(500);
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

    /// Why some values are missing (e.g. not running as administrator).
    pub warnings: Vec<String>,
}

fn memory() -> Option<(f32, f32)> {
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return None;
    }
    let gb = |b: u64| b as f32 / (1024.0 * 1024.0 * 1024.0);
    Some((gb(m.ullTotalPhys - m.ullAvailPhys), gb(m.ullTotalPhys)))
}

pub struct Sampler {
    cpu: cpu::CpuSampler,
    gpu: Option<gpu_adlx::Adlx>,
    warnings: Vec<String>,
    fps_history: VecDeque<(Instant, f32)>,
}

impl Sampler {
    pub fn new() -> Self {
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
        Self { cpu, gpu, warnings, fps_history: VecDeque::new() }
    }

    pub fn sample(&mut self) -> Snapshot {
        let c = self.cpu.sample();
        let g = self.gpu.as_mut().map(|g| g.sample()).unwrap_or_default();
        let mem = memory();

        let now = Instant::now();
        if let Some(f) = g.fps {
            self.fps_history.push_back((now, f as f32));
        }
        while self.fps_history.front().is_some_and(|(t, _)| now - *t > FPS_WINDOW) {
            self.fps_history.pop_front();
        }
        let (low, high) = if g.fps.is_some() && !self.fps_history.is_empty() {
            let it = self.fps_history.iter().map(|(_, f)| *f);
            (Some(it.clone().fold(f32::MAX, f32::min)), Some(it.fold(0.0, f32::max)))
        } else {
            self.fps_history.clear();
            (None, None)
        };

        Snapshot {
            fps: g.fps.map(|f| f as f32),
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
            warnings: self.warnings.clone(),
        }
    }
}
