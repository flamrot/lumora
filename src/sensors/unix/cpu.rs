//! CPU sensors on Linux and macOS.
//!
//! Linux: usage per core from /proc/stat, clocks from /proc/cpuinfo,
//! temperature from hwmon (k10temp Tctl/Tdie, coretemp Package, zenpower).
//! macOS: not yet (Linux/macOS support: planned).

pub struct CpuReading {
    pub usage: f32,
    pub usage_max_core: f32,
    pub temp: Option<f32>,
    pub clock_avg_ghz: Option<f32>,
    pub clock_max_ghz: Option<f32>,
}

pub struct CpuSampler {
    /// Per core: (busy, total) jiffies at the last sample.
    prev: Vec<(u64, u64)>,
}

/// Per-core (busy, total) jiffies from /proc/stat.
fn core_times() -> Vec<(u64, u64)> {
    let Ok(stat) = std::fs::read_to_string("/proc/stat") else { return Vec::new() };
    stat.lines()
        .filter(|l| l.starts_with("cpu") && l.as_bytes().get(3).is_some_and(|b| b.is_ascii_digit()))
        .map(|l| {
            let v: Vec<u64> = l.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
            let total: u64 = v.iter().sum();
            // idle + iowait
            let idle = v.get(3).copied().unwrap_or(0) + v.get(4).copied().unwrap_or(0);
            (total.saturating_sub(idle), total)
        })
        .collect()
}

/// Average and highest core clock in GHz from /proc/cpuinfo.
fn clocks() -> Option<(f32, f32)> {
    let info = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    let mhz: Vec<f32> = info
        .lines()
        .filter(|l| l.starts_with("cpu MHz"))
        .filter_map(|l| l.split(':').nth(1)?.trim().parse().ok())
        .collect();
    if mhz.is_empty() {
        return None;
    }
    let avg = mhz.iter().sum::<f32>() / mhz.len() as f32 / 1000.0;
    let max = mhz.iter().cloned().fold(0.0, f32::max) / 1000.0;
    Some((avg, max))
}

/// CPU temperature from hwmon (°C).
fn temperature() -> Option<f32> {
    let dir = std::fs::read_dir("/sys/class/hwmon").ok()?;
    for entry in dir.flatten() {
        let path = entry.path();
        let name = std::fs::read_to_string(path.join("name")).unwrap_or_default();
        let name = name.trim();
        if !matches!(name, "k10temp" | "zenpower" | "coretemp" | "cpu_thermal") {
            continue;
        }
        // Prefer the labelled package/die sensor; fall back to temp1.
        let mut best: Option<f32> = None;
        for i in 1..=16 {
            let Ok(raw) = std::fs::read_to_string(path.join(format!("temp{i}_input"))) else { continue };
            let Ok(milli) = raw.trim().parse::<f32>() else { continue };
            let label = std::fs::read_to_string(path.join(format!("temp{i}_label"))).unwrap_or_default();
            let label = label.trim();
            if matches!(label, "Tctl" | "Tdie" | "Package id 0") {
                return Some(milli / 1000.0);
            }
            best.get_or_insert(milli / 1000.0);
        }
        if best.is_some() {
            return best;
        }
    }
    None
}

impl CpuSampler {
    pub fn new() -> (Self, Option<String>) {
        let warn = if cfg!(target_os = "macos") {
            Some("CPU sensors aren't available on macOS yet".to_string())
        } else {
            None
        };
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
        let (clock_avg_ghz, clock_max_ghz) = match clocks() {
            Some((a, m)) => (Some(a), Some(m)),
            None => (None, None),
        };
        CpuReading { usage: avg, usage_max_core: max, temp: temperature(), clock_avg_ghz, clock_max_ghz }
    }
}
