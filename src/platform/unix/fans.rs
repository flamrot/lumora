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
/// Fans we switched to manual: enable file -> (original pwmN_enable value, stable key).
static TAKEN: Mutex<BTreeMap<PathBuf, (String, String)>> = Mutex::new(BTreeMap::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// What a crash or kill leaves behind: the fans we took and how to give them back.
fn journal_path() -> Option<PathBuf> {
    #[cfg(test)]
    return Some(std::env::temp_dir().join(format!("lumora-fans-test-{}", std::process::id())).join("fans-journal"));
    #[cfg(not(test))]
    Some(dirs::data_local_dir()?.join("Lumora").join("fans-journal"))
}

/// Was this file last written after the current boot began? (btime in /proc/stat.)
fn written_this_boot(p: &Path) -> bool {
    let btime = fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("btime ")?.trim().parse::<u64>().ok()));
    let mtime = fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
    matches!((btime, mtime), (Some(b), Some(m)) if m >= b)
}

/// This boot's id: fan modes don't survive a reboot, so neither may the journal.
fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id").map(|s| s.trim().to_string()).unwrap_or_default()
}

/// Write the journal in one step (temp file, then rename). Returns false if
/// it couldn't be saved: then no fan may be taken.
fn save_journal(taken: &BTreeMap<PathBuf, (String, String)>) -> bool {
    let Some(p) = journal_path() else { return false };
    if taken.is_empty() {
        return fs::remove_file(&p).is_ok() || !p.exists();
    }
    // Recovery trusts only a journal from this boot.
    let boot = boot_id();
    if boot.is_empty() {
        return false;
    }
    if let Some(dir) = p.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let mut text = format!("boot\t{boot}\n");
    for (enable, (orig, key)) in taken {
        text.push_str(&format!("{}\t{orig}\t{key}\n", enable.display()));
    }
    let tmp = p.with_extension("tmp");
    let ok = fs::File::create(&tmp).and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes()).and_then(|_| f.sync_all())).is_ok() && fs::rename(&tmp, &p).is_ok();
    if !ok {
        let _ = fs::remove_file(&tmp);
    }
    ok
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
    channels_in(Path::new("/sys/class/hwmon"))
}

fn channels_in(root: &Path) -> Vec<Chan> {
    let mut out = Vec::new();
    for e in fs::read_dir(root).into_iter().flatten().flatten() {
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
    let Some((orig, _)) = taken.get(enable).cloned() else { return true };
    if fs::write(enable, &orig).is_ok() {
        taken.remove(enable);
        save_journal(&taken);
        true
    } else {
        false
    }
}

fn tick() {
    tick_with(channels(), cpu_temp(), crate::sensors::gpu_temperature());
}

fn tick_with(chans: Vec<Chan>, cpu: Option<f32>, gpu: Option<f32>) {
    let _guard = lock(&CTL);
    if STOP.load(Ordering::SeqCst) {
        return;
    }
    let settings = lock(&SETTINGS).clone();
    let mut st = FanStatus::default();
    // Fans that only report (like many GPUs' pwm1) don't count.
    if !chans.iter().any(|c| c.enable.exists()) {
        st.error = Some("No controllable fans found (a motherboard driver like nct6775 or it87 may be needed)".into());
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
            // Crash recovery finds a fan by its key: one it can't tell apart
            // from another is never taken.
            if chans.iter().filter(|o| o.key == c.key).count() > 1 {
                st.safeguards.insert(i, "This fan can't be told apart from another one, left on automatic".into());
                continue;
            }
            // Without the original mode there is nothing safe to give back.
            let Some(orig) = read_num(&c.enable) else {
                st.safeguards.insert(i, "Couldn't read the fan's mode, left on automatic".into());
                continue;
            };
            // No write access: say so, without writing the recovery file every tick.
            if fs::OpenOptions::new().write(true).open(&c.enable).is_err() {
                st.error = Some("Not allowed to change fan speed. Run Lumora as root or add a udev rule that makes /sys/class/hwmon/*/pwm* writable".into());
                continue;
            }
            // Record before writing so a crash in between still gets restored;
            // if the record can't be saved, don't take the fan at all.
            let saved = {
                let mut taken = lock(&TAKEN);
                taken.insert(c.enable.clone(), (orig.to_string(), c.key.clone()));
                let saved = save_journal(&taken);
                if !saved {
                    taken.remove(&c.enable);
                }
                saved
            };
            if !saved {
                st.error = Some("Couldn't save the fan recovery file in Lumora's data folder, so fans stay on automatic".into());
                continue;
            }
            if fs::write(&c.enable, "1").is_err() {
                // Nothing changed on the fan, so just forget it: giving it back
                // would repeat a write the driver refuses and keep it listed.
                let mut taken = lock(&TAKEN);
                taken.remove(&c.enable);
                save_journal(&taken);
                drop(taken);
                st.safeguards.insert(i, "The fan driver refused manual control, left on automatic".into());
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
/// Only in the same boot (a reboot resets the fans and may renumber hwmonN),
/// and each fan is found again by its stable key, not its old path.
pub fn recover_leftovers() {
    let Some(p) = journal_path() else { return };
    let Ok(text) = fs::read_to_string(&p) else { return };
    let mut lines = text.lines();
    let first = lines.clone().next().unwrap_or_default();
    let mut failed = false;
    if !first.starts_with("boot\t") {
        // Older Lumora: "path<TAB>mode" lines, no boot id. Trust the paths
        // only if the journal was written after this boot started.
        if written_this_boot(&p) {
            for line in text.lines() {
                if let Some((path, orig)) = line.split_once('\t') {
                    if path.starts_with("/sys/class/hwmon/") && path.ends_with("_enable") && orig.parse::<u32>().is_ok() && fs::write(path, orig).is_err() {
                        failed = true;
                    }
                }
            }
        }
    } else if lines.next().and_then(|l| l.strip_prefix("boot\t")).is_some_and(|b| !b.is_empty() && b == boot_id()) {
        let chans = channels();
        for line in lines {
            let mut f = line.split('\t');
            let (Some(_), Some(orig), Some(key)) = (f.next(), f.next(), f.next()) else { continue };
            if orig.parse::<u32>().is_err() {
                continue;
            }
            // Two fans with one key can't be told apart: keep the journal.
            let mut same = chans.iter().filter(|c| c.key == key);
            match (same.next(), same.next()) {
                (Some(c), None) => {
                    if fs::write(&c.enable, orig).is_err() {
                        failed = true;
                    }
                }
                (Some(_), Some(_)) => failed = true,
                _ => {}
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// One fake hwmon chip under its own root, with pwm1 and, if given, pwm1_enable (mode, permissions).
    fn chip(test: &str, enable: Option<(&str, u32)>) -> PathBuf {
        let root = std::env::temp_dir().join(format!("lumora-hwmon-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let h = root.join("hwmon0");
        fs::create_dir_all(&h).unwrap();
        fs::write(h.join("name"), "nct6775\n").unwrap();
        fs::write(h.join("pwm1"), "128\n").unwrap();
        fs::write(h.join("fan1_input"), "900\n").unwrap();
        if let Some((mode, perms)) = enable {
            fs::write(h.join("pwm1_enable"), mode).unwrap();
            fs::set_permissions(h.join("pwm1_enable"), fs::Permissions::from_mode(perms)).unwrap();
        }
        root
    }

    fn read(p: PathBuf) -> String {
        fs::read_to_string(p).unwrap().trim().to_string()
    }

    // One test: the controller's state (TAKEN, STOP) is process-wide.
    #[test]
    fn fan_loop_on_fake_hwmon() {
        let journal = journal_path().unwrap();
        lock(&SETTINGS).insert(0, FanSetting { profile: FanProfile::Balanced, source: TempSource::Cpu });

        // A fan that only reports (no pwm1_enable, like this AMD GPU): never taken, and the driver hint shows.
        let root = chip("readonly-gpu", None);
        tick_with(channels_in(&root), Some(50.0), None);
        let st = status();
        assert!(lock(&TAKEN).is_empty());
        assert!(st.safeguards.contains_key(&0), "{st:?}");
        assert!(st.error.as_deref().is_some_and(|e| e.contains("nct6775")), "{st:?}");

        // No permission (root can write anyway): said so on every tick, nothing recorded.
        if unsafe { libc::geteuid() } != 0 {
            let root = chip("no-permission", Some(("2", 0o444)));
            for _ in 0..2 {
                tick_with(channels_in(&root), Some(50.0), None);
                assert!(status().error.as_deref().is_some_and(|e| e.starts_with("Not allowed")), "{:?}", status());
                assert!(lock(&TAKEN).is_empty());
                assert!(!journal.exists());
            }
            assert_eq!(read(root.join("hwmon0/pwm1_enable")), "2");
        }

        // Allowed: taken to manual with the curve's duty and recorded; quitting gives it back.
        let root = chip("allowed", Some(("2", 0o644)));
        tick_with(channels_in(&root), Some(50.0), None);
        let duty = FanProfile::Balanced.duty_for(50.0);
        assert_eq!(status().controlled.get(&0), Some(&duty), "{:?}", status());
        assert_eq!(read(root.join("hwmon0/pwm1_enable")), "1");
        assert_eq!(read(root.join("hwmon0/pwm1")), ((duty as u32 * 255 + 50) / 100).to_string());
        assert!(journal.exists());
        assert!(shutdown());
        assert_eq!(read(root.join("hwmon0/pwm1_enable")), "2");
        assert!(lock(&TAKEN).is_empty());
        assert!(!journal.exists());
        for test in ["readonly-gpu", "no-permission", "allowed"] {
            let _ = fs::remove_dir_all(std::env::temp_dir().join(format!("lumora-hwmon-{test}-{}", std::process::id())));
        }
        let _ = fs::remove_dir_all(journal.parent().unwrap());
    }
}
