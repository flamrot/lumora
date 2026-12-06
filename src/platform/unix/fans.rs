//! Fan control on Linux through hwmon `pwmN` / `pwmN_enable` (kernel drivers
//! such as nct6775, it87, amdgpu). Same safeguards as Windows: duty never
//! below MIN_DUTY, 100 % when the chosen sensor is critical, and every fan
//! goes back to automatic control when we stop.
//!
//! Writing needs permission on the pwm files (root or a udev rule); without
//! it the Fans view says so instead of pretending.

pub use crate::fan_types::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

const CRITICAL_C: f32 = 90.0;

static SETTINGS: Mutex<FanSettings> = Mutex::new(BTreeMap::new());
static STATUS: Mutex<Option<FanStatus>> = Mutex::new(None);
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Fans we switched to manual: index -> original pwmN_enable value.
static TAKEN: Mutex<BTreeMap<usize, String>> = Mutex::new(BTreeMap::new());

/// Every hwmon fan channel in a stable order: (pwm file, fan input file, enable file).
fn channels() -> Vec<(PathBuf, PathBuf, PathBuf)> {
    let mut hw: Vec<PathBuf> = fs::read_dir("/sys/class/hwmon").map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    hw.sort();
    let mut out = Vec::new();
    for h in hw {
        for n in 1..=8 {
            let pwm = h.join(format!("pwm{n}"));
            if pwm.exists() {
                out.push((pwm, h.join(format!("fan{n}_input")), h.join(format!("pwm{n}_enable"))));
            }
        }
    }
    out
}

fn read_num(p: &Path) -> Option<u32> {
    fs::read_to_string(p).ok()?.trim().parse().ok()
}

/// Fans for the System view and the CLI (index, rpm, duty %).
pub fn read_fans() -> Vec<crate::sensors::superio::Fan> {
    channels()
        .iter()
        .enumerate()
        .map(|(i, (pwm, input, _))| crate::sensors::superio::Fan {
            index: i,
            rpm: read_num(input).unwrap_or(0),
            duty: read_num(pwm).map(|v| ((v * 100 + 127) / 255).min(100) as u8),
        })
        .collect()
}

fn temp_of(source: TempSource, cpu: Option<f32>, gpu: Option<f32>) -> Option<f32> {
    match source {
        TempSource::Cpu => cpu,
        TempSource::Gpu => gpu,
        TempSource::Hottest => match (cpu, gpu) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        },
    }
}

fn cpu_temp() -> Option<f32> {
    for e in fs::read_dir("/sys/class/hwmon").ok()?.flatten() {
        let p = e.path();
        let name = fs::read_to_string(p.join("name")).unwrap_or_default();
        if matches!(name.trim(), "k10temp" | "zenpower" | "coretemp") {
            for i in 1..=8 {
                if let Some(v) = read_num(&p.join(format!("temp{i}_input"))) {
                    return Some(v as f32 / 1000.0);
                }
            }
        }
    }
    None
}

fn give_back(index: usize) {
    if let Some(orig) = TAKEN.lock().unwrap().remove(&index) {
        if let Some((_, _, en)) = channels().get(index) {
            let _ = fs::write(en, orig);
        }
    }
}

fn tick() {
    let chans = channels();
    let settings = SETTINGS.lock().unwrap().clone();
    let (cpu, gpu) = (cpu_temp(), crate::sensors::gpu_temperature());
    let mut st = FanStatus::default();
    if chans.is_empty() {
        st.error = Some("No controllable fans found (no hwmon pwm channels; a motherboard driver like nct6775 or it87 may be needed)".into());
    }
    for (i, (pwm, _, en)) in chans.iter().enumerate() {
        let setting = settings.get(&i).copied().unwrap_or_default();
        if setting.profile == FanProfile::Bios {
            give_back(i);
            continue;
        }
        let Some(t) = temp_of(setting.source, cpu, gpu) else {
            give_back(i);
            st.safeguards.insert(i, "No temperature reading, fan handed back".into());
            continue;
        };
        let critical = t >= CRITICAL_C;
        let duty = if critical { 100 } else { setting.profile.duty_for(t) };
        if !TAKEN.lock().unwrap().contains_key(&i) {
            let orig = fs::read_to_string(en).map(|s| s.trim().to_string()).unwrap_or_else(|_| "2".into());
            if fs::write(en, "1").is_err() {
                st.error = Some("Not allowed to change fan speed. Run Lumora as root or add a udev rule that makes /sys/class/hwmon/*/pwm* writable".into());
                continue;
            }
            TAKEN.lock().unwrap().insert(i, orig);
        }
        if fs::write(pwm, ((duty as u32 * 255 + 50) / 100).to_string()).is_ok() {
            st.controlled.insert(i, duty);
        }
        st.critical |= critical;
    }
    // Fans no longer configured (or removed).
    let stale: Vec<usize> = TAKEN.lock().unwrap().keys().copied().filter(|i| !settings.contains_key(i)).collect();
    for i in stale {
        give_back(i);
    }
    *STATUS.lock().unwrap() = Some(st);
}

pub fn status() -> FanStatus {
    STATUS.lock().unwrap().clone().unwrap_or_default()
}

pub fn apply(settings: FanSettings) {
    *SETTINGS.lock().unwrap() = settings;
}

pub fn shutdown() -> bool {
    let idx: Vec<usize> = TAKEN.lock().unwrap().keys().copied().collect();
    for i in idx {
        give_back(i);
    }
    true
}

pub fn shutdown_from_panic() {
    shutdown();
}

pub fn recover_leftovers() {}

pub fn spawn(initial: FanSettings) {
    *SETTINGS.lock().unwrap() = initial;
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| loop {
        tick();
        std::thread::sleep(Duration::from_secs(2));
    });
}
