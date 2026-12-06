//! GPU sensors on Linux: amdgpu through sysfs/hwmon, NVIDIA through
//! `nvidia-smi`. macOS: not yet.

use anyhow::{bail, Result};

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

use std::path::PathBuf;

enum Backend {
    Amd { dev: PathBuf, hwmon: PathBuf },
    Nvidia,
}

pub struct Adlx(Backend);

fn num(p: &std::path::Path) -> Option<f64> {
    std::fs::read_to_string(p).ok()?.trim().parse().ok()
}

/// The first amdgpu card: (device dir, hwmon dir).
pub fn find_amd() -> Option<(PathBuf, PathBuf)> {
    for e in std::fs::read_dir("/sys/class/hwmon").ok()?.flatten() {
        let p = e.path();
        if std::fs::read_to_string(p.join("name")).is_ok_and(|n| n.trim() == "amdgpu") && p.join("device/mem_info_vram_total").exists() {
            return Some((p.join("device"), p));
        }
    }
    None
}

fn nvidia_query() -> Option<GpuReading> {
    // nvidia-smi is slow and can wedge with the driver: ask at most every 1.5 s.
    static CACHE: std::sync::Mutex<Option<(std::time::Instant, Option<GpuReading>)>> = std::sync::Mutex::new(None);
    let mut c = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, r)) = *c {
        if at.elapsed() < std::time::Duration::from_millis(1500) {
            return r;
        }
    }
    let r = nvidia_run();
    *c = Some((std::time::Instant::now(), r));
    r
}

fn nvidia_run() -> Option<GpuReading> {
    let text = crate::platform::output_timeout(
        "nvidia-smi",
        &["--query-gpu=utilization.gpu,clocks.gr,temperature.gpu,power.draw,memory.used,memory.total", "--format=csv,noheader,nounits"],
        std::time::Duration::from_secs(3),
    )?;
    let f: Vec<f32> = text.lines().next()?.split(',').filter_map(|x| x.trim().parse().ok()).collect();
    if f.len() < 6 {
        return None;
    }
    Some(GpuReading {
        usage: Some(f[0]),
        clock_mhz: Some(f[1] as i32),
        temp: Some(f[2]),
        power_w: Some(f[3]),
        vram_used_mb: Some(f[4] as i32),
        vram_total_mb: Some(f[5] as u32),
        ..Default::default()
    })
}

/// Current GPU temperature (°C), for fan curves.
pub fn temperature() -> Option<f32> {
    if let Some((_, hw)) = find_amd() {
        return num(&hw.join("temp1_input")).map(|m| m as f32 / 1000.0);
    }
    nvidia_query().and_then(|g| g.temp)
}

impl Adlx {
    pub fn open() -> Result<Self> {
        if let Some((dev, hwmon)) = find_amd() {
            return Ok(Self(Backend::Amd { dev, hwmon }));
        }
        if nvidia_query().is_some() {
            return Ok(Self(Backend::Nvidia));
        }
        bail!("no amdgpu or NVIDIA (nvidia-smi) GPU found")
    }

    pub fn sample(&mut self) -> GpuReading {
        match &self.0 {
            Backend::Nvidia => nvidia_query().unwrap_or_default(),
            Backend::Amd { dev, hwmon } => GpuReading {
                usage: num(&dev.join("gpu_busy_percent")).map(|v| v as f32),
                clock_mhz: num(&hwmon.join("freq1_input")).map(|hz| (hz / 1e6) as i32),
                temp: num(&hwmon.join("temp1_input")).map(|m| m as f32 / 1000.0),
                hotspot: num(&hwmon.join("temp2_input")).map(|m| m as f32 / 1000.0),
                power_w: num(&hwmon.join("power1_average")).or(num(&hwmon.join("power1_input"))).map(|uw| uw as f32 / 1e6),
                vram_used_mb: num(&dev.join("mem_info_vram_used")).map(|b| (b / 1048576.0) as i32),
                vram_total_mb: num(&dev.join("mem_info_vram_total")).map(|b| (b / 1048576.0) as u32),
                fps: None,
            },
        }
    }
}
