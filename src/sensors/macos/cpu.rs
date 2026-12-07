//! CPU sensors on macOS: usage per core from host_processor_info (tick
//! deltas between samples), temperature from the SMC (no root needed).
//! Clocks: none (Apple silicon only exposes them through the private
//! IOReport API).

pub struct CpuReading {
    pub usage: f32,
    pub usage_max_core: f32,
    pub temp: Option<f32>,
    pub clock_avg_ghz: Option<f32>,
    pub clock_max_ghz: Option<f32>,
}

pub struct CpuSampler {
    /// Per core: (busy, total) ticks at the last sample.
    prev: Vec<(u64, u64)>,
}

/// Per-core (busy, total) ticks since boot.
fn core_times() -> Vec<(u64, u64)> {
    use libc::{host_processor_info, natural_t, processor_cpu_load_info, vm_deallocate, PROCESSOR_CPU_LOAD_INFO};
    let mut count: natural_t = 0;
    let mut info: libc::processor_info_array_t = std::ptr::null_mut();
    let mut info_count = 0;
    #[allow(deprecated)]
    unsafe {
        if host_processor_info(crate::sensors::iokit::host(), PROCESSOR_CPU_LOAD_INFO, &mut count, &mut info, &mut info_count) != 0 {
            return Vec::new();
        }
        let loads = std::slice::from_raw_parts(info as *const processor_cpu_load_info, count as usize);
        let out = loads
            .iter()
            .map(|l| {
                // user, system, idle, nice
                let t = l.cpu_ticks.map(u64::from);
                (t[0] + t[1] + t[3], t.iter().sum())
            })
            .collect();
        vm_deallocate(libc::mach_task_self(), info as libc::vm_address_t, info_count as usize * std::mem::size_of::<libc::integer_t>());
        out
    }
}

impl CpuSampler {
    pub fn new() -> (Self, Option<String>) {
        let warn = crate::sensors::iokit::cpu_temp().is_none().then(|| "CPU temperature isn't available on this Mac".to_string());
        (Self { prev: core_times() }, warn)
    }

    pub fn sample(&mut self) -> CpuReading {
        let now = core_times();
        let usage: Vec<f32> = now
            .iter()
            .zip(&self.prev)
            .map(|(n, p)| {
                let total = n.1.saturating_sub(p.1);
                if total == 0 {
                    0.0
                } else {
                    n.0.saturating_sub(p.0) as f32 / total as f32 * 100.0
                }
            })
            .collect();
        self.prev = now;
        let avg = if usage.is_empty() { 0.0 } else { usage.iter().sum::<f32>() / usage.len() as f32 };
        let max = usage.iter().cloned().fold(0.0, f32::max);
        CpuReading { usage: avg, usage_max_core: max, temp: crate::sensors::iokit::cpu_temp(), clock_avg_ghz: None, clock_max_ghz: None }
    }
}
