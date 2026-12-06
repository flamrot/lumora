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
/// Set while shutting down: the loop must not take fans again.
static STOP: AtomicBool = AtomicBool::new(false);
/// Held for a whole tick and for shutdown, so they never interleave.
static CTL: Mutex<()> = Mutex::new(());
/// Fans we switched to manual: enable file -> original pwmN_enable value.
static TAKEN: Mutex<BTreeMap<PathBuf, String>> = Mutex::new(BTreeMap::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// What a crash or kill leaves behind: the fans we took and how to give them back.
fn journal_path() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join("Lumora").join("fans-journal"))
}

fn save_journal(taken: &BTreeMap<PathBuf, String>) {
    let Some(p) = journal_path() else { return };
    if taken.is_empty() {
        let _ = fs::remove_file(p);
        return;
    }
    if let Some(dir) = p.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let text: String = taken.iter().map(|(k, v)| format!("{}\t{}\n", k.display(), v)).collect();
    let _ = fs::write(p, text);
}

/// One fan channel. `key` identifies the fan across reboots (chip name, the
/// device it hangs off, channel number), unlike the `hwmonN` number.
struct Chan {
    key: String,
    pwm: PathBuf,
    input: PathBuf,
    enable: PathBuf,
}

/// Every hwmon fan channel, ordered by stable key.
fn channels() -> Vec<Chan> {
    let mut out = Vec::new();
    for e in fs::read_dir("/sys/class/hwmon").into_iter().flatten().flatten() {
        let h = e.path();
        let name = fs::read_to_string(h.join("name")).map(|s| s.trim().to_string()).unwrap_or_default();
        let dev = fs::canonicalize(h.join("device")).map(|p| p.display().to_string()).unwrap_or_default();
        for n in 1..=8 {
            let pwm = h.join(format!("pwm{n}"));
            if pwm.exists() {
                out.push(Chan {
                    key: format!("{name}|{dev}|{n}"),
                    pwm,
                    input: h.join(format!("fan{n}_input")),
                    enable: h.join(format!("pwm{n}_enable")),
                });
            }
        }
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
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
        .map(|(i, c)| crate::sensors::superio::Fan {
            index: i,
            rpm: read_num(&c.input).unwrap_or(0),
            duty: read_num(&c.pwm).map(|v| ((v * 100 + 127) / 255).min(100) as u8),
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

/// Hand one fan back to its original mode; it stays on the list until that works.
fn give_back_path(enable: &Path) -> bool {
    let mut taken = lock(&TAKEN);
    let Some(orig) = taken.get(enable).cloned() else { return true };
    if fs::write(enable, &orig).is_ok() {
        taken.remove(enable);
        save_journal(&taken);
        true
    } else {
        false
    }
}

fn tick() {
    let _guard = lock(&CTL);
    if STOP.load(Ordering::SeqCst) {
        return;
    }
    let chans = channels();
    let settings = lock(&SETTINGS).clone();
    let (cpu, gpu) = (cpu_temp(), crate::sensors::gpu_temperature());
    let mut st = FanStatus::default();
    if chans.is_empty() {
        st.error = Some("No controllable fans found (no hwmon pwm channels; a motherboard driver like nct6775 or it87 may be needed)".into());
    }
    let mut wanted: Vec<PathBuf> = Vec::new();
    for (i, c) in chans.iter().enumerate() {
        let setting = settings.get(&i).copied().unwrap_or_default();
        if setting.profile == FanProfile::Bios {
            give_back_path(&c.enable);
            continue;
        }
        let Some(t) = temp_of(setting.source, cpu, gpu) else {
            give_back_path(&c.enable);
            st.safeguards.insert(i, "No temperature reading, fan handed back".into());
            continue;
        };
        let critical = t >= CRITICAL_C;
        let duty = if critical { 100 } else { setting.profile.duty_for(t) };
        wanted.push(c.enable.clone());
        if !lock(&TAKEN).contains_key(&c.enable) {
            let orig = fs::read_to_string(&c.enable).map(|s| s.trim().to_string()).unwrap_or_else(|_| "2".into());
            // Record before writing so a crash in between still gets restored.
            {
                let mut taken = lock(&TAKEN);
                taken.insert(c.enable.clone(), orig);
                save_journal(&taken);
            }
            if fs::write(&c.enable, "1").is_err() {
                give_back_path(&c.enable);
                st.error = Some("Not allowed to change fan speed. Run Lumora as root or add a udev rule that makes /sys/class/hwmon/*/pwm* writable".into());
                continue;
            }
        }
        if fs::write(&c.pwm, ((duty as u32 * 255 + 50) / 100).to_string()).is_ok() {
            st.controlled.insert(i, duty);
        } else {
            // Manual mode without a duty we can set: don't leave it that way.
            give_back_path(&c.enable);
            st.safeguards.insert(i, "Couldn't set the fan speed, fan handed back".into());
        }
        st.critical |= critical;
    }
    // Fans no longer configured (or gone).
    let stale: Vec<PathBuf> = lock(&TAKEN).keys().filter(|k| !wanted.contains(k)).cloned().collect();
    for k in stale {
        give_back_path(&k);
    }
    *lock(&STATUS) = Some(st);
}

pub fn status() -> FanStatus {
    lock(&STATUS).clone().unwrap_or_default()
}

pub fn apply(settings: FanSettings) {
    *lock(&SETTINGS) = settings;
}

/// Give every fan back and keep the loop from taking any again.
pub fn shutdown() -> bool {
    STOP.store(true, Ordering::SeqCst);
    let _guard = lock(&CTL);
    lock(&SETTINGS).clear();
    let all: Vec<PathBuf> = lock(&TAKEN).keys().cloned().collect();
    let mut ok = true;
    for k in all {
        ok &= give_back_path(&k);
    }
    ok
}

pub fn shutdown_from_panic() {
    STOP.store(true, Ordering::SeqCst);
    // Don't wait on a tick that may be what panicked.
    let all: Vec<PathBuf> = lock(&TAKEN).keys().cloned().collect();
    for k in all {
        give_back_path(&k);
    }
}

/// After a crash or kill: fans the last run took go back to how they were.
pub fn recover_leftovers() {
    let Some(p) = journal_path() else { return };
    let Ok(text) = fs::read_to_string(&p) else { return };
    let mut failed = false;
    for line in text.lines() {
        if let Some((path, orig)) = line.split_once('\t') {
            // Only ever write into hwmon files.
            if path.starts_with("/sys/class/hwmon/") && path.ends_with("_enable") && fs::write(path, orig).is_err() {
                failed = true;
            }
        }
    }
    if !failed {
        let _ = fs::remove_file(p);
    }
}

pub fn spawn(initial: FanSettings) {
    if !cfg!(target_os = "linux") {
        return;
    }
    *lock(&SETTINGS) = initial;
    STOP.store(false, Ordering::SeqCst);
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| loop {
        tick();
        std::thread::sleep(Duration::from_secs(2));
    });
}
