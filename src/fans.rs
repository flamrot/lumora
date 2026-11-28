//! Motherboard fan control with safeguards.
//!
//! Every fan stays on its BIOS curve unless the user picks a profile for it.
//! When Lumora controls a fan:
//! - one owner machine-wide (mutex `Global\Lumora.FanControl`), so two
//!   Lumora copies or a test never fight over the fans;
//! - its BIOS settings are read and committed atomically to disk
//!   (fan-defaults.json) BEFORE the first manual write; if that commit
//!   fails, the fan is not taken over;
//! - restores that fail (e.g. bus busy) keep their saved settings and are
//!   retried; the backup is only removed once the hardware is restored;
//! - duty never goes below MIN_DUTY;
//! - CPU >= 85 °C or GPU >= 90 °C forces every controlled fan to 100 %,
//!   even if that fan's own sensor is missing;
//! - if a temperature a fan follows can't be read for WATCHDOG, all fans go
//!   back to the BIOS and stay there until the readings return;
//! - a fan that was spinning and reports 0 RPM for STALL goes back to the
//!   BIOS (missing readings are not treated as 0 RPM);
//! - `shutdown()` blocks any further manual writes, then restores.

use crate::pawnio::wide;
use crate::sensors::superio::{SuperIo, FAN_HEADERS};
use crate::sensors::{FpsMode, Sampler};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const MIN_DUTY: u8 = 30;
const CRITICAL_CPU: f32 = 85.0;
const CRITICAL_GPU: f32 = 90.0;
const WATCHDOG: Duration = Duration::from_secs(3);
const STALL: Duration = Duration::from_secs(6);
/// A fan that hasn't spun this long after takeover (at 100 % kick-start)
/// goes back to the BIOS.
const SPINUP: Duration = Duration::from_secs(10);
/// No speed reading for this long while controlled: back to the BIOS.
const TACH_LOSS: Duration = Duration::from_secs(10);
const TICK: Duration = Duration::from_secs(1);
/// Ramp down at most this many % per tick (ramping up is immediate).
const RAMP_DOWN: u8 = 3;
const OWNER_MUTEX: &str = r"Global\Lumora.FanControl";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FanProfile {
    /// Leave the fan on its BIOS curve (default).
    #[default]
    Bios,
    Quiet,
    Balanced,
    Performance,
    Full,
}

impl FanProfile {
    pub const ALL: [FanProfile; 5] =
        [FanProfile::Bios, FanProfile::Quiet, FanProfile::Balanced, FanProfile::Performance, FanProfile::Full];

    pub fn label(self) -> &'static str {
        match self {
            FanProfile::Bios => "BIOS (default)",
            FanProfile::Quiet => "Quiet",
            FanProfile::Balanced => "Balanced",
            FanProfile::Performance => "Performance",
            FanProfile::Full => "Full speed",
        }
    }

    /// Temperature (°C) -> duty (%) points; linear in between.
    fn curve(self) -> &'static [(f32, u8)] {
        match self {
            FanProfile::Bios => &[],
            FanProfile::Quiet => &[(40.0, 30), (60.0, 40), (70.0, 55), (80.0, 80), (85.0, 100)],
            FanProfile::Balanced => &[(40.0, 35), (55.0, 45), (65.0, 60), (75.0, 80), (82.0, 100)],
            FanProfile::Performance => &[(35.0, 50), (50.0, 65), (60.0, 80), (70.0, 100)],
            FanProfile::Full => &[(0.0, 100)],
        }
    }

    pub fn duty_for(self, temp: f32) -> u8 {
        let pts = self.curve();
        let duty = match (pts.first(), pts.last()) {
            (None, _) | (_, None) => 100,
            (Some(&(t0, d0)), _) if temp <= t0 => d0,
            (_, Some(&(t1, d1))) if temp >= t1 => d1,
            _ => pts
                .windows(2)
                .find(|w| temp >= w[0].0 && temp <= w[1].0)
                .map(|w| {
                    let f = (temp - w[0].0) / (w[1].0 - w[0].0);
                    (w[0].1 as f32 + f * (w[1].1 as f32 - w[0].1 as f32)).round() as u8
                })
                .unwrap_or(100),
        };
        duty.clamp(MIN_DUTY, 100)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TempSource {
    #[default]
    Cpu,
    Gpu,
    /// Whichever of CPU/GPU is hotter.
    Hottest,
}

impl TempSource {
    pub const ALL: [TempSource; 3] = [TempSource::Cpu, TempSource::Gpu, TempSource::Hottest];
    pub fn label(self) -> &'static str {
        match self {
            TempSource::Cpu => "CPU",
            TempSource::Gpu => "GPU",
            TempSource::Hottest => "Hottest",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FanSetting {
    pub profile: FanProfile,
    pub source: TempSource,
}

/// Fan header index -> setting. Missing = BIOS.
pub type FanSettings = BTreeMap<usize, FanSetting>;

/// What the controller is doing, for the UI.
#[derive(Clone, Debug, Default)]
pub struct FanStatus {
    /// Fans under Lumora's control -> current duty %.
    pub controlled: BTreeMap<usize, u8>,
    /// Fans handed back to the BIOS by a safeguard, with the reason.
    pub safeguards: BTreeMap<usize, String>,
    /// True while the overheat override forces 100 %.
    pub critical: bool,
    /// Why control isn't possible right now.
    pub error: Option<String>,
}

// ---------------------------------------------------------------- backup

/// Machine-wide recovery journal in %ProgramFiles%\Lumora (writable only by
/// administrators), the same scope as the machine-wide ownership mutex, so
/// any account's elevated Lumora can recover fans another one left behind.
fn defaults_path() -> Option<std::path::PathBuf> {
    Some(crate::autostart::install_dir().ok()?.join("fan-defaults.json"))
}

/// The journal on disk: BIOS settings per fan, stamped with the boot it was
/// written in. After a reboot the firmware has re-initialised the fan
/// controller (and the user may have changed BIOS settings), so an old
/// journal must not be replayed.
#[derive(Serialize, Deserialize)]
struct Journal {
    boot_minute: u64,
    fans: BTreeMap<usize, (u8, u8)>,
}

/// Minutes since the Unix epoch at which Windows booted (stable within one
/// boot, to within a minute).
fn boot_minute() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let uptime = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() } / 1000;
    now.saturating_sub(uptime) / 60
}

/// Commit the BIOS settings of every fan we control, atomically (temp file
/// + rename). An empty map removes the file.
fn persist(saved: &BTreeMap<usize, (u8, u8)>) -> anyhow::Result<()> {
    let p = defaults_path().ok_or_else(|| anyhow::anyhow!("no settings folder"))?;
    if saved.is_empty() {
        match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => return Ok(()),
        }
    }
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = p.with_extension("json.tmp");
    let journal = Journal { boot_minute: boot_minute(), fans: saved.clone() };
    std::fs::write(&tmp, serde_json::to_vec(&journal)?)?;
    std::fs::rename(&tmp, &p)?;
    Ok(())
}

/// The recovery journal. Only a missing file means "nothing to recover"; a
/// file that can't be read or parsed is an error, so callers never take a
/// fan over (and overwrite the only record of its BIOS settings). A journal
/// from an earlier boot is discarded (the firmware has reset the fans).
fn load_backup() -> anyhow::Result<BTreeMap<usize, (u8, u8)>> {
    let p = defaults_path().ok_or_else(|| anyhow::anyhow!("no install folder for the fan journal"))?;
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(anyhow::anyhow!("couldn't read fan journal {}: {e}", p.display())),
    };
    let journal: Journal = serde_json::from_str(&text)
        .map_err(|e| anyhow::anyhow!("fan journal {} is unreadable ({e}); leaving it untouched", p.display()))?;
    if journal.boot_minute.abs_diff(boot_minute()) > 2 {
        crate::log::line("fans: journal is from an earlier boot; firmware has reset the fans, discarding it");
        let _ = std::fs::remove_file(&p);
        return Ok(BTreeMap::new());
    }
    Ok(journal.fans)
}

/// Restore each saved fan; returns the ones that couldn't be restored.
fn restore_each(sio: &SuperIo, saved: &BTreeMap<usize, (u8, u8)>) -> BTreeMap<usize, (u8, u8)> {
    let mut failed = BTreeMap::new();
    for (&fan, &s) in saved {
        let ok = (0..3).any(|attempt| {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(200));
            }
            sio.restore(fan, s).is_ok()
        });
        if !ok {
            failed.insert(fan, s);
        }
    }
    failed
}

// ---------------------------------------------------------------- ownership

/// Exclusive machine-wide ownership of fan control (named mutex). Held by
/// the thread that created it; released on drop.
pub struct FanOwner(windows_sys::Win32::Foundation::HANDLE);

impl FanOwner {
    /// Take ownership if nobody else has it.
    pub fn acquire() -> Option<Self> {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 0, wide(OWNER_MUTEX).as_ptr());
            if h.is_null() {
                return None;
            }
            let r = WaitForSingleObject(h, 0);
            // Abandoned = the previous owner died; its leftovers get recovered.
            if r == WAIT_OBJECT_0 || r == WAIT_ABANDONED {
                Some(Self(h))
            } else {
                CloseHandle(h);
                None
            }
        }
    }
}

impl Drop for FanOwner {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Threading::ReleaseMutex(self.0);
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

// ---------------------------------------------------------------- controller

struct Controller {
    sio: SuperIo,
    /// BIOS (mode, command) per fan we've taken over.
    saved: BTreeMap<usize, (u8, u8)>,
    /// Journal entries from an earlier run that couldn't be restored yet.
    /// Those fans aren't controlled until their restore succeeds.
    pending: BTreeMap<usize, (u8, u8)>,
    /// Last time each controlled fan reported a speed reading.
    last_rpm_at: BTreeMap<usize, Instant>,
    duty: BTreeMap<usize, u8>,
    /// Fans seen spinning (RPM > 0) at any point since we took them over;
    /// only those can "stall". Until then they're kick-started at 100 %.
    spun: BTreeMap<usize, bool>,
    /// When each fan was taken over (for the spin-up timeout).
    taken_at: BTreeMap<usize, Instant>,
    stalled_since: BTreeMap<usize, Instant>,
}

impl Controller {
    /// Everything that must stay in the journal: taken-over fans plus
    /// unresolved leftovers.
    fn journal_with(&self, extra: Option<(usize, (u8, u8))>) -> BTreeMap<usize, (u8, u8)> {
        let mut all = self.pending.clone();
        all.extend(self.saved.iter().map(|(&f, &s)| (f, s)));
        if let Some((f, s)) = extra {
            all.insert(f, s);
        }
        all
    }

    fn commit(&self) -> anyhow::Result<()> {
        persist(&self.journal_with(None))
    }

    /// Retry restoring leftovers from an earlier run.
    fn retry_pending(&mut self) {
        if !self.pending.is_empty() {
            self.pending = restore_each(&self.sio, &self.pending);
            let _ = self.commit();
        }
    }

    /// Hand every fan back (taken-over and leftovers); keeps the ones that
    /// failed, and their journal entries, for a retry. True if all restored.
    fn release_all(&mut self) -> bool {
        self.saved = restore_each(&self.sio, &self.saved);
        self.pending = restore_each(&self.sio, &self.pending);
        self.duty.retain(|f, _| self.saved.contains_key(f));
        let _ = self.commit();
        self.saved.is_empty() && self.pending.is_empty()
    }

    fn release(&mut self, fan: usize) {
        if let Some(&s) = self.saved.get(&fan) {
            if self.sio.restore(fan, s).is_ok() {
                self.saved.remove(&fan);
                self.duty.remove(&fan);
                let _ = self.commit();
            }
        }
    }
}

static PENDING: Mutex<Option<FanSettings>> = Mutex::new(None);
static CONTROLLER: Mutex<Option<Controller>> = Mutex::new(None);
static STATUS: Mutex<Option<FanStatus>> = Mutex::new(None);
/// Once set, no manual writes may happen again (app is quitting).
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

fn set_status(f: impl FnOnce(&mut FanStatus)) {
    let mut g = STATUS.lock().unwrap_or_else(|p| p.into_inner());
    f(g.get_or_insert_with(FanStatus::default));
}

/// Current status for the UI.
pub fn status() -> FanStatus {
    STATUS.lock().ok().and_then(|g| g.clone()).unwrap_or_default()
}

/// Send new fan settings to the controller.
pub fn apply(settings: FanSettings) {
    *PENDING.lock().unwrap_or_else(|p| p.into_inner()) = Some(settings);
}

/// Quitting / signing out: block any further manual writes, then hand every
/// controlled fan back to the BIOS, retrying for up to ~5 s if the bus is
/// busy. Returns false if a fan is still in manual mode (its journal entry
/// is kept, so the next start restores it). Safe to call more than once.
pub fn shutdown() -> bool {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    for attempt in 0..10 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(500));
        }
        let mut g = CONTROLLER.lock().unwrap_or_else(|p| p.into_inner());
        let done = match g.as_mut() {
            None => true,
            Some(c) => c.release_all(),
        };
        if done {
            return true;
        }
    }
    crate::log::line("fans: couldn't hand every fan back to the BIOS at shutdown; journal kept");
    false
}

/// For the panic hook: never blocks (the panicking thread may be the fan
/// worker holding the lock; it restores itself after unwinding). Whatever
/// can't be restored here is recovered from the journal on the next start.
pub fn shutdown_from_panic() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    if let Ok(mut g) = CONTROLLER.try_lock() {
        if let Some(c) = g.as_mut() {
            c.release_all();
        }
    }
}

/// Restore fans an earlier run left in manual mode (it was killed before it
/// could hand them back). Needs ownership, so it never touches fans another
/// Lumora is controlling right now. Returns true if nothing is left over.
fn recover_leftovers_with(sio: &SuperIo) -> bool {
    let Ok(backup) = load_backup() else { return false };
    if backup.is_empty() {
        return true;
    }
    let failed = restore_each(sio, &backup);
    let _ = persist(&failed);
    failed.is_empty()
}

/// At startup: hand back fans left in manual mode by a killed run, even if
/// fan control is now off.
pub fn recover_leftovers() {
    if load_backup().is_ok_and(|b| b.is_empty()) {
        return;
    }
    if let Some(_owner) = FanOwner::acquire() {
        if let Ok(sio) = SuperIo::open() {
            recover_leftovers_with(&sio);
        }
    }
}

/// Start the fan controller thread. If it ever panics, the fans are handed
/// back once the panic has unwound (and released its locks).
pub fn spawn(initial: FanSettings) {
    apply(initial);
    std::thread::Builder::new()
        .name("fans".into())
        .spawn(|| {
            // Ownership lives out here so it outlasts `run`, including a
            // panic: fans are restored first, ownership is released last.
            let mut owner: Option<FanOwner> = None;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut owner)));
            if result.is_err() {
                shutdown();
            }
            drop(owner);
        })
        .expect("failed to start fan thread");
}

fn temp_for(src: TempSource, cpu: Option<f32>, gpu: Option<f32>) -> Option<f32> {
    match src {
        TempSource::Cpu => cpu,
        TempSource::Gpu => gpu,
        TempSource::Hottest => match (cpu, gpu) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        },
    }
}

/// On shutdown: wait for (or do) the restore under the controller lock, so
/// ownership is only released after the hardware is back on the BIOS.
fn finish_shutdown() {
    let mut g = CONTROLLER.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(c) = g.as_mut() {
        c.release_all();
    }
}

fn run(owner: &mut Option<FanOwner>) {
    let mut settings = FanSettings::new();
    let mut sampler: Option<Sampler> = None;
    // Last time every needed temperature was readable, and whether the
    // watchdog has handed fans back (stays latched until readings return).
    let mut temps_ok_at = Instant::now();
    let mut watchdog_tripped = false;

    loop {
        if SHUTTING_DOWN.load(Ordering::SeqCst) {
            finish_shutdown();
            return;
        }
        if let Some(s) = PENDING.lock().unwrap_or_else(|p| p.into_inner()).take() {
            // Changing a fan's setting clears its safeguard lock-out.
            set_status(|st| st.safeguards.retain(|f, _| s.get(f) == settings.get(f)));
            settings = s;
        }
        let wanted: BTreeMap<usize, FanSetting> = settings
            .iter()
            .filter(|(&f, s)| f < FAN_HEADERS && s.profile != FanProfile::Bios)
            .map(|(&f, &s)| (f, s))
            .collect();

        if wanted.is_empty() {
            // Nothing to control: hand everything back, then let go of the
            // hardware and ownership once nothing is left in manual mode.
            let mut g = CONTROLLER.lock().unwrap_or_else(|p| p.into_inner());
            let mut all_back = g.as_mut().map_or(true, |c| c.release_all());
            let mut error = None;
            // A journal left by an earlier run (whose recovery failed, e.g. bus
            // busy) is retried here too, even with no active profiles.
            if g.is_none() {
                match load_backup() {
                    Ok(b) if b.is_empty() => {}
                    Ok(_) => {
                        if owner.is_none() {
                            *owner = FanOwner::acquire();
                        }
                        all_back = owner.is_some()
                            && SuperIo::open().map(|sio| recover_leftovers_with(&sio)).unwrap_or(false);
                        if !all_back {
                            error = Some("Fans left in manual mode by an earlier run: retrying the BIOS restore".to_string());
                        }
                    }
                    Err(e) => error = Some(format!("{e:#}")),
                }
            } else if !all_back {
                error = Some("Couldn't hand every fan back to the BIOS yet: retrying".to_string());
            }
            let still_manual = g.as_ref().map(|c| c.duty.clone()).unwrap_or_default();
            if all_back {
                *g = None;
                drop(g);
                *owner = None;
                sampler = None;
            } else {
                drop(g);
            }
            set_status(|st| {
                st.controlled = still_manual;
                st.critical = false;
                st.error = error;
            });
            std::thread::sleep(TICK);
            continue;
        }

        // Ownership and hardware access.
        if owner.is_none() {
            *owner = FanOwner::acquire();
            if owner.is_none() {
                set_status(|st| st.error = Some("Another program (or Lumora copy) is controlling the fans".into()));
                std::thread::sleep(TICK * 5);
                continue;
            }
        }
        {
            let mut g = CONTROLLER.lock().unwrap_or_else(|p| p.into_inner());
            if g.is_none() {
                let opened = SuperIo::open().map_err(|e| format!("Fan control unavailable: {e:#}")).and_then(|sio| {
                    recover_leftovers_with(&sio);
                    // Whatever recovery couldn't restore yet stays saved; an
                    // unreadable journal blocks control entirely.
                    load_backup().map(|journal| (sio, journal)).map_err(|e| format!("{e:#}"))
                });
                match opened {
                    Ok((sio, journal)) => {
                        *g = Some(Controller {
                            sio,
                            saved: BTreeMap::new(),
                            // Unresolved leftovers stay separate: retried every
                            // tick, and those fans aren't taken over meanwhile.
                            pending: journal,
                            last_rpm_at: BTreeMap::new(),
                            duty: BTreeMap::new(),
                            spun: BTreeMap::new(),
                            taken_at: BTreeMap::new(),
                            stalled_since: BTreeMap::new(),
                        });
                        set_status(|st| st.error = None);
                    }
                    Err(e) => {
                        set_status(|st| st.error = Some(e));
                        drop(g);
                        // Never touched the hardware: let another (e.g.
                        // elevated) Lumora have the fans meanwhile.
                        *owner = None;
                        std::thread::sleep(TICK * 5);
                        continue;
                    }
                }
            }
        }

        let s = sampler.get_or_insert_with(|| Sampler::new(FpsMode::Off, false));
        let snap = s.sample();
        let (cpu, gpu) = (snap.cpu_temp, snap.gpu_temp);
        let critical = cpu.is_some_and(|t| t >= CRITICAL_CPU) || gpu.is_some_and(|t| t >= CRITICAL_GPU);
        let locked_out: Vec<usize> = status().safeguards.keys().copied().collect();

        // Watchdog, latched: once tripped, fans stay on the BIOS until every
        // temperature that an *eligible* (not locked-out) fan follows is back.
        let all_temps = wanted
            .iter()
            .filter(|(f, _)| !locked_out.contains(f))
            .all(|(_, w)| temp_for(w.source, cpu, gpu).is_some());
        if all_temps {
            temps_ok_at = Instant::now();
            watchdog_tripped = false;
        } else if !watchdog_tripped && temps_ok_at.elapsed() > WATCHDOG {
            watchdog_tripped = true;
        }

        let mut g = CONTROLLER.lock().unwrap_or_else(|p| p.into_inner());
        let Some(c) = g.as_mut() else {
            drop(g);
            std::thread::sleep(TICK);
            continue;
        };
        if SHUTTING_DOWN.load(Ordering::SeqCst) {
            c.release_all(); // restore before ownership is released
            return;
        }

        if watchdog_tripped && !critical {
            let restored = c.release_all();
            let still_manual = c.duty.clone();
            drop(g);
            set_status(|st| {
                st.controlled = still_manual;
                st.critical = false;
                st.error = Some(if restored {
                    "Temperatures unavailable: fans handed back to the BIOS until they return".into()
                } else {
                    "Temperatures unavailable: handing fans back to the BIOS (restore pending, retrying)".into()
                });
            });
            std::thread::sleep(TICK);
            continue;
        }

        // Leftovers from an earlier run first; their fans wait until restored.
        c.retry_pending();
        let rpms: BTreeMap<usize, u32> = c.sio.fans().into_iter().map(|f| (f.index, f.rpm)).collect();
        let mut new_safeguards: Vec<(usize, String)> = Vec::new();
        // Errors from this tick; shown until a later tick succeeds.
        let mut tick_errors: Vec<String> = Vec::new();
        for &fan in c.pending.keys() {
            tick_errors.push(format!("Fan {}: restoring BIOS settings from an earlier run, retrying", fan + 1));
        }

        for (&fan, setting) in &wanted {
            if locked_out.contains(&fan) || c.pending.contains_key(&fan) {
                continue;
            }
            // Overheat first: 100 % even if this fan's own sensor is missing.
            let target = if critical {
                100
            } else {
                match temp_for(setting.source, cpu, gpu) {
                    Some(t) => setting.profile.duty_for(t),
                    None => continue, // watchdog grace period
                }
            };

            if !c.saved.contains_key(&fan) {
                let Ok(bios) = c.sio.read_control(fan) else { continue };
                // The backup must be on disk before the first manual write.
                if let Err(e) = persist(&c.journal_with(Some((fan, bios)))) {
                    tick_errors.push(format!("Couldn't save the fan backup, so not taking control: {e:#}"));
                    continue;
                }
                c.saved.insert(fan, bios);
                // Already turning: no kick-start needed.
                c.spun.insert(fan, rpms.get(&fan).is_some_and(|&r| r > 0));
                c.taken_at.insert(fan, Instant::now());
                c.last_rpm_at.insert(fan, Instant::now());
            }

            // Kick-start: until the fan has been seen spinning, run it at 100 %
            // so a low duty can't leave it stalled below its start threshold.
            let spun = c.spun.get(&fan).copied().unwrap_or(false);
            let duty = if !spun {
                100
            } else {
                match c.duty.get(&fan) {
                    Some(&cur) if target < cur && !critical => target.max(cur.saturating_sub(RAMP_DOWN)),
                    _ => target,
                }
            }
            .max(MIN_DUTY);

            let bios = c.saved[&fan];
            if c.duty.get(&fan) != Some(&duty) {
                match c.sio.set_manual(fan, duty, bios) {
                    Ok(()) => {
                        c.duty.insert(fan, duty);
                    }
                    Err(e) => {
                        // State unknown: don't claim any duty; retried next tick.
                        c.duty.remove(&fan);
                        tick_errors.push(format!("Couldn't set fan {} to {duty}%: {e:#}", fan + 1));
                    }
                }
            }

            // Spin-up and stall checks on real readings only (a missing
            // reading isn't 0 RPM), but a sustained loss of readings means we
            // can't watch the fan, so it goes back to the BIOS.
            if !rpms.contains_key(&fan) && c.last_rpm_at.get(&fan).is_some_and(|t| t.elapsed() > TACH_LOSS) {
                new_safeguards.push((fan, "Lost the fan's speed reading: handed back to the BIOS".into()));
            }
            if let Some(&rpm) = rpms.get(&fan) {
                c.last_rpm_at.insert(fan, Instant::now());
                if rpm > 0 {
                    c.spun.insert(fan, true);
                }
                let spun = c.spun.get(&fan).copied().unwrap_or(false);
                if !spun {
                    if c.taken_at.get(&fan).is_some_and(|t| t.elapsed() > SPINUP) {
                        new_safeguards.push((fan, "Didn't start spinning: handed back to the BIOS".into()));
                    }
                } else if rpm == 0 {
                    let since = *c.stalled_since.entry(fan).or_insert_with(Instant::now);
                    if since.elapsed() > STALL {
                        new_safeguards.push((fan, "Stopped spinning: handed back to the BIOS".into()));
                    }
                } else {
                    c.stalled_since.remove(&fan);
                }
            }
        }
        // Fans switched back to BIOS, or locked out by a safeguard: restore
        // them, retrying every tick until the restore actually succeeds.
        let release: Vec<usize> = c
            .saved
            .keys()
            .copied()
            .filter(|f| {
                !wanted.contains_key(f) || locked_out.contains(f) || new_safeguards.iter().any(|(s, _)| s == f)
            })
            .collect();
        for fan in release {
            c.release(fan);
            if c.saved.contains_key(&fan) {
                tick_errors.push(format!("Fan {}: BIOS restore pending, retrying", fan + 1));
            } else {
                c.spun.remove(&fan);
                c.taken_at.remove(&fan);
                c.stalled_since.remove(&fan);
                c.last_rpm_at.remove(&fan);
            }
        }
        let controlled = c.duty.clone();
        drop(g);
        set_status(|st| {
            st.controlled = controlled;
            st.critical = critical;
            if !watchdog_tripped {
                st.error = (!tick_errors.is_empty()).then(|| tick_errors.join(" · "));
            }
            for (fan, why) in new_safeguards {
                st.safeguards.insert(fan, why);
            }
        });
        std::thread::sleep(TICK);
    }
}

// ---------------------------------------------------------------- test helper

/// `--fan-test`: hold one fan at `duty` with the same ownership and on-disk
/// backup as normal control, calling `tick` once per second until it returns
/// false; always restores the fan afterwards.
pub fn test_fan(fan: usize, duty: u8, mut tick: impl FnMut(u32, Option<u32>) -> bool) -> anyhow::Result<()> {
    anyhow::ensure!(fan < FAN_HEADERS, "no fan header {}", fan + 1);
    anyhow::ensure!(duty >= MIN_DUTY, "duty must be at least {MIN_DUTY}%");
    let _owner = FanOwner::acquire().ok_or_else(|| anyhow::anyhow!("another program is controlling the fans"))?;
    let sio = SuperIo::open()?;
    // Never overwrite an unrecovered journal: its settings may be the only
    // record of a fan's real BIOS setup.
    anyhow::ensure!(
        recover_leftovers_with(&sio),
        "fans left in manual mode by an earlier run couldn't be restored yet; try again"
    );
    let bios = sio.read_control(fan)?;
    let saved = BTreeMap::from([(fan, bios)]);
    persist(&saved)?; // on disk before the manual write

    /// Restores the fan when dropped, including while unwinding a panic.
    struct Restore<'a> {
        sio: &'a SuperIo,
        saved: &'a BTreeMap<usize, (u8, u8)>,
        failed: Option<BTreeMap<usize, (u8, u8)>>,
    }
    impl Restore<'_> {
        fn now(&mut self) -> bool {
            let failed = restore_each(self.sio, self.saved);
            let _ = persist(&failed); // journal removed only if restored
            let ok = failed.is_empty();
            self.failed = Some(failed);
            ok
        }
    }
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            if self.failed.is_none() {
                self.now();
            }
        }
    }
    let mut guard = Restore { sio: &sio, saved: &saved, failed: None };

    let rpm = |s: &SuperIo| s.fans().into_iter().find(|f| f.index == fan).map(|f| f.rpm);
    let result = (|| -> anyhow::Result<()> {
        sio.set_manual(fan, duty, bios)?;
        let mut second = 0;
        loop {
            std::thread::sleep(Duration::from_secs(1));
            second += 1;
            if !tick(second, rpm(&sio)) {
                return Ok(());
            }
        }
    })();
    anyhow::ensure!(guard.now(), "couldn't hand fan {} back to the BIOS (backup kept for the next start)", fan + 1);
    result
}
