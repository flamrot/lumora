//! GPU sensors on Linux and macOS: not yet (Linux/macOS support: planned;
//! Linux will read amdgpu/nvidia hwmon and sysfs).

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

pub struct Adlx;

impl Adlx {
    pub fn open() -> Result<Self> {
        bail!("not available on this system yet")
    }
    pub fn sample(&mut self) -> GpuReading {
        GpuReading::default()
    }
}
