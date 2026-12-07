//! GPU sensors on macOS: usage and memory in use from the GPU driver's
//! IOAccelerator "PerformanceStatistics", temperature from the SMC.
//! Memory is shared with the CPU, so there is no separate VRAM total.

use super::iokit::{self, IoObject};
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

/// The GPU's IOAccelerator registry entry.
pub struct Adlx(IoObject);

/// Current GPU temperature (°C), for fan curves.
pub fn temperature() -> Option<f32> {
    iokit::gpu_temp()
}

impl Adlx {
    pub fn open() -> Result<Self> {
        let mut found = None;
        for s in iokit::services(c"IOAccelerator") {
            if found.is_none() && iokit::dict_property(s, "PerformanceStatistics").is_some() {
                found = Some(s);
            } else {
                unsafe { iokit::IOObjectRelease(s) };
            }
        }
        match found {
            Some(s) => Ok(Self(s)),
            None => bail!("no GPU statistics found"),
        }
    }

    pub fn sample(&mut self) -> GpuReading {
        let stats = iokit::dict_property(self.0, "PerformanceStatistics");
        let get = |key| stats.as_deref().and_then(|d| iokit::number(d, key));
        GpuReading {
            usage: get("Device Utilization %").map(|v| v as f32),
            temp: iokit::gpu_temp(),
            vram_used_mb: get("In use system memory").map(|b| (b / 1048576.0) as i32),
            ..Default::default()
        }
    }
}

impl Drop for Adlx {
    fn drop(&mut self) {
        unsafe { iokit::IOObjectRelease(self.0) };
    }
}
