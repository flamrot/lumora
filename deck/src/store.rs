//! Config storage: validated load with backup recovery, serialized durable
//! saves, revision numbers, and the first-run starter deck. Port of the
//! prototype's store.js.

use crate::adapter::AppEntry;
use crate::validate::{Config, ConfigError};
use serde_json::{json, Value};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Phones read the revision as a JS number.
const MAX_REVISION: u64 = (1 << 53) - 1;

pub type Validate = Box<dyn Fn(&Value, bool, Option<&Config>) -> Result<Config, ConfigError> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved(u64),
    /// Someone saved first; carries the current revision.
    Stale(u64),
}

pub struct Store {
    dir: PathBuf,
    validate: Validate,
    current: Mutex<Arc<Config>>,
    /// Held for a whole save so saves run one at a time; `current` is only locked briefly.
    saving: Mutex<()>,
    recovered: bool,
}

impl Store {
    /// Loads the live file, else the backup (and reports `recovered`), else
    /// writes the starter deck at revision 1. Only a missing file or invalid
    /// content counts as "no config"; any other read error fails the open, so a
    /// locked file is never replaced.
    pub fn open(dir: &Path, validate: Validate, starter: &dyn Fn() -> Value) -> io::Result<Store> {
        make_private_dir(dir)?;
        let live = dir.join("config.json");
        let backup = dir.join("config.backup.json");
        let read = |file: &Path| -> io::Result<Option<Config>> {
            let bytes = match fs::read(file) {
                Ok(b) => b,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e),
            };
            let Ok(raw) = serde_json::from_slice::<Value>(&bytes) else { return Ok(None) };
            let rev = raw.get("revision").and_then(Value::as_u64).filter(|r| *r <= MAX_REVISION).unwrap_or(0);
            Ok(validate(&raw, true, None).ok().map(|c| Config { revision: rev, ..c }))
        };
        let mut recovered = false;
        let config = if let Some(c) = read(&live)? {
            c
        } else if let Some(c) = read(&backup)? {
            recovered = true;
            // Put the recovered copy back so recovery is reported once, not on every start.
            let _ = write_durable(dir, &live, &c);
            c
        } else {
            // Keep whatever was there for the user to rescue before the starter replaces it.
            // Written whole or not at all, so a half copy never passes for the archive; no archive, no replace.
            match fs::read(&live) {
                Ok(bytes) => {
                    let broken = archive_path(dir);
                    write_file_durable(dir, &broken, &bytes).map_err(|e| io::Error::new(e.kind(), format!("{ARCHIVE_FAILED}: {}: {e}", broken.display())))?
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            let c = validate(&starter(), true, None).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.0))?;
            let c = Config { revision: 1, ..c };
            write_durable(dir, &live, &c)?;
            c
        };
        Ok(Store { dir: dir.to_path_buf(), validate, current: Mutex::new(Arc::new(config)), saving: Mutex::new(()), recovered })
    }

    pub fn get(&self) -> Arc<Config> {
        self.current.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Validates against the current config (its apps and scenes stay valid),
    /// then writes the backup of the current revision and the new live file.
    /// The new config is only published after the live file is committed.
    pub fn save(&self, raw: &Value, expected_rev: u64) -> Result<SaveOutcome, ConfigError> {
        self.save_if(raw, expected_rev, &|| true)
    }

    /// As `save`; `still_ok` is asked right before writing, under the save lock,
    /// so a save queued behind another one cannot commit for a device that is gone.
    pub fn save_if(&self, raw: &Value, expected_rev: u64, still_ok: &dyn Fn() -> bool) -> Result<SaveOutcome, ConfigError> {
        let _serial = self.saving.lock().unwrap_or_else(|p| p.into_inner());
        let cur = self.get();
        if expected_rev != cur.revision {
            return Ok(SaveOutcome::Stale(cur.revision));
        }
        // A revision that cannot grow would let a stale press match a changed tile.
        if cur.revision >= MAX_REVISION {
            return Err(ConfigError("Your deck has reached its last revision number, so it cannot be saved again.".into()));
        }
        let clean = (self.validate)(raw, false, Some(&cur))?;
        if !still_ok() {
            return Err(ConfigError("This device is no longer connected.".into()));
        }
        let next = Config { revision: cur.revision + 1, ..clean };
        let written = write_durable(&self.dir, &self.dir.join("config.backup.json"), &cur)
            .and_then(|_| write_durable(&self.dir, &self.dir.join("config.json"), &next));
        if written.is_err() {
            return Err(ConfigError("Your deck could not be saved on the PC.".into()));
        }
        let rev = next.revision;
        *self.current.lock().unwrap_or_else(|p| p.into_inner()) = Arc::new(next);
        Ok(SaveOutcome::Saved(rev))
    }

    pub fn recovered(&self) -> bool {
        self.recovered
    }
}

/// Start of the error when a broken config could not be archived (the live file is then left as it was).
pub const ARCHIVE_FAILED: &str = "Could not save a copy of the broken deck config";
/// Broken configs kept at most: config.broken.json, then config.broken.1.json up to .4.
const MAX_BROKEN: usize = 5;

/// The first free archive name; at the cap the newest slot is reused, so the first copy always survives.
fn archive_path(dir: &Path) -> PathBuf {
    let name = |n: usize| dir.join(if n == 0 { "config.broken.json".to_string() } else { format!("config.broken.{n}.json") });
    let free = |p: &PathBuf| matches!(fs::symlink_metadata(p), Err(e) if e.kind() == io::ErrorKind::NotFound);
    (0..MAX_BROKEN).map(name).find(free).unwrap_or_else(|| name(MAX_BROKEN - 1))
}

/// Creates `dir` (owner-only on Unix).
pub(crate) fn make_private_dir(dir: &Path) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
}

/// Random lower-case hex, `bytes` bytes long.
pub(crate) fn random_hex(bytes: usize) -> io::Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::getrandom(&mut buf).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Writes `data` to a fresh owner-only temp file in `dir`, syncs it, and
/// moves it over `dest`. The temp file never outlives a failure.
pub(crate) fn write_file_durable(dir: &Path, dest: &Path, data: &[u8]) -> io::Result<()> {
    let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let temp = dir.join(format!(".{name}.{}.{}.tmp", std::process::id(), random_hex(6)?));
    let mut o = fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let result = o.open(&temp).and_then(|mut f| {
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        replace_file(&temp, dest)
    });
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn write_durable(dir: &Path, dest: &Path, config: &Config) -> io::Result<()> {
    let mut json = serde_json::to_vec_pretty(config).map_err(io::Error::other)?;
    json.push(b'\n');
    write_file_durable(dir, dest, &json)
}

/// Durable atomic replace. Retries briefly when the file is held open, which
/// Windows antivirus and indexers do for a moment after a write.
pub fn replace_file(temp: &Path, dest: &Path) -> io::Result<()> {
    let transient = |e: &io::Error| {
        e.kind() == io::ErrorKind::PermissionDenied
            || matches!(e.raw_os_error(), Some(n) if if cfg!(windows) { n == 32 || n == 33 } else { n == 16 })
    };
    let mut i = 0;
    loop {
        match replace_once(temp, dest) {
            Ok(()) => return Ok(()),
            Err(e) if i < 4 && transient(&e) => {
                i += 1;
                std::thread::sleep(Duration::from_millis(40 * i));
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(windows)]
fn replace_once(temp: &Path, dest: &Path) -> io::Result<()> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};
    // SAFETY: both arguments are valid, NUL-terminated wide strings that outlive the call.
    unsafe { MoveFileExW(&HSTRING::from(temp), &HSTRING::from(dest), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) }
        .map_err(|_| io::Error::last_os_error())
}

#[cfg(not(windows))]
fn replace_once(temp: &Path, dest: &Path) -> io::Result<()> {
    fs::rename(temp, dest)?;
    // The rename is only durable once the directory entry is on disk.
    if let Some(parent) = dest.parent() {
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

const MEDIA_ROW: [(&str, &str, &str); 6] = [
    ("prev", "Previous", "prev"),
    ("playpause", "Play", "play"),
    ("next", "Next", "next"),
    ("mute", "Mute", "mute"),
    ("voldown", "Vol -", "vdown"),
    ("volup", "Vol +", "vup"),
];

fn has_word(name: &str, word: &str) -> bool {
    name.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).any(|w| w == word)
}

/// The prototype's common-app patterns, in pick order (names are lower-cased first).
const COMMON_APPS: [fn(&str) -> bool; 10] = [
    |n| n.contains("chrome"),
    |n| has_word(n, "edge"),
    |n| n.contains("firefox"),
    |n| n.contains("spotify"),
    |n| n.contains("discord"),
    |n| has_word(n, "obs"),
    |n| n.contains("steam"),
    |n| n.contains("visual studio code") || n == "code",
    |n| n.contains("explorer") || n == "files",
    |n| n.contains("terminal"),
];

/// First-run deck: media row, Lock, Photo mode, up to 8 common apps.
pub fn starter_config(apps: &[AppEntry]) -> Value {
    let bid = || format!("b_{}", random_hex(6).unwrap_or_else(|_| format!("{:012x}", next_fallback_id())));
    let mut picked: Vec<&AppEntry> = Vec::new();
    for matches in COMMON_APPS {
        let hit = apps.iter().find(|a| matches(&a.name.to_lowercase()) && !picked.iter().any(|p| p.app_id == a.app_id));
        if let Some(a) = hit.filter(|_| picked.len() < 8) {
            picked.push(a);
        }
    }
    let mut buttons: Vec<Value> =
        MEDIA_ROW.iter().map(|(key, label, icon)| json!({ "id": bid(), "label": label, "icon": icon, "action": { "type": "media", "key": key } })).collect();
    buttons.push(json!({ "id": bid(), "label": "Lock PC", "icon": "lock", "action": { "type": "system", "cmd": "lock" } }));
    buttons.push(json!({ "id": bid(), "label": "Photo mode", "icon": "image", "action": { "type": "photo" } }));
    for a in picked {
        // An odd app name must not make the whole starter deck invalid.
        let mut label = String::new();
        for c in a.name.chars().filter(|c| !c.is_control()) {
            if label.encode_utf16().count() + c.len_utf16() > 24 {
                break;
            }
            label.push(c);
        }
        buttons.push(json!({ "id": bid(), "label": label, "action": { "type": "app", "appId": a.app_id } }));
    }
    json!({ "version": 1, "buttons": buttons })
}

/// Button ids only need to be unique, so a counter will do if the OS random source fails.
fn next_fallback_id() -> u64 {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::validate::{validate_config, ValidateOpts};

    pub(crate) fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lumora-deck-{tag}-{}", random_hex(6).unwrap()));
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn validator() -> Validate {
        Box::new(|raw, allow, prev| validate_config(raw, &ValidateOpts { has_app: &|_| false, allow_missing_apps: allow, previous: prev, lumora_scenes: None }))
    }
    fn open(dir: &Path) -> io::Result<Store> {
        Store::open(dir, validator(), &|| starter_config(&[]))
    }
    fn deck(label: &str) -> Value {
        json!({ "buttons": [{ "id": "b_aaaaaaaa", "label": label, "action": { "type": "photo" } }] })
    }
    fn read_json(p: PathBuf) -> Value {
        serde_json::from_slice(&fs::read(p).unwrap()).unwrap()
    }
    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir).unwrap().filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| n.ends_with(".tmp")).collect()
    }

    #[test]
    fn first_load_creates_the_starter_at_revision_1() {
        let dir = temp_dir("store");
        let s = open(&dir).unwrap();
        assert_eq!(s.get().revision, 1);
        assert!(!s.recovered());
        assert_eq!(read_json(dir.join("config.json"))["revision"], 1);
    }

    #[test]
    fn save_bumps_revision_rejects_stale_and_writes_backup() {
        let dir = temp_dir("store");
        let s = open(&dir).unwrap();
        assert_eq!(s.save(&deck("one"), 1), Ok(SaveOutcome::Saved(2)));
        assert_eq!(s.save(&deck("stale"), 1), Ok(SaveOutcome::Stale(2)));
        assert_eq!(s.get().buttons[0].label, "one");
        let mut two = deck("two");
        two["revision"] = json!(500);
        assert_eq!(s.save(&two, 2), Ok(SaveOutcome::Saved(3)));
        assert_eq!(s.get().revision, 3);
        assert_eq!(read_json(dir.join("config.backup.json"))["buttons"][0]["label"], "one");
        assert!(s.save(&json!({ "buttons": "nope" }), 3).is_err());
        assert_eq!(s.get().revision, 3);
        assert!(leftovers(&dir).is_empty());
    }

    #[test]
    fn concurrent_saves_at_the_same_revision_one_wins() {
        let dir = temp_dir("store");
        let s = Arc::new(open(&dir).unwrap());
        let t: Vec<_> = ["a", "b"].iter().map(|l| { let s = s.clone(); let d = deck(l); std::thread::spawn(move || s.save(&d, 1).unwrap()) }).collect();
        let mut r: Vec<SaveOutcome> = t.into_iter().map(|h| h.join().unwrap()).collect();
        r.sort_by_key(|o| matches!(o, SaveOutcome::Stale(_)));
        assert_eq!(r, [SaveOutcome::Saved(2), SaveOutcome::Stale(2)]);
    }

    #[test]
    fn corrupt_primary_recovers_from_backup() {
        let dir = temp_dir("store");
        let s = open(&dir).unwrap();
        s.save(&deck("one"), 1).unwrap();
        s.save(&deck("two"), 2).unwrap();
        fs::write(dir.join("config.json"), "{ broken").unwrap();
        let s2 = open(&dir).unwrap();
        assert!(s2.recovered());
        assert_eq!(s2.get().buttons[0].label, "one");
        assert_eq!(s2.get().revision, 2);
        assert!(!open(&dir).unwrap().recovered(), "reported once");
    }

    #[test]
    fn a_failing_replace_leaves_the_old_config_intact() {
        let dir = temp_dir("store");
        let s = open(&dir).unwrap();
        s.save(&deck("one"), 1).unwrap();
        // A non-empty folder in the live file's place makes the replace fail on every OS.
        fs::remove_file(dir.join("config.json")).unwrap();
        fs::create_dir(dir.join("config.json")).unwrap();
        fs::write(dir.join("config.json").join("x"), "").unwrap();
        let err = s.save(&deck("two"), 2).unwrap_err();
        assert!(err.0.contains("could not be saved"));
        assert_eq!(s.get().revision, 2);
        assert_eq!(s.get().buttons[0].label, "one");
        assert!(leftovers(&dir).is_empty());
        fs::remove_dir_all(dir.join("config.json")).unwrap();
        assert_eq!(s.save(&deck("three"), 2), Ok(SaveOutcome::Saved(3)));
    }

    #[test]
    fn an_unreadable_live_file_stops_the_load() {
        let dir = temp_dir("store");
        fs::create_dir(dir.join("config.json")).unwrap();
        assert!(open(&dir).is_err());
        assert!(dir.join("config.json").is_dir());
    }

    #[test]
    fn a_broken_live_file_with_no_backup_is_kept() {
        let dir = temp_dir("store");
        fs::write(dir.join("config.json"), "{ not json").unwrap();
        assert_eq!(open(&dir).unwrap().get().revision, 1);
        assert_eq!(fs::read_to_string(dir.join("config.broken.json")).unwrap(), "{ not json");
        let _ = fs::remove_file(dir.join("config.backup.json"));
        fs::write(dir.join("config.json"), "{ again").unwrap();
        open(&dir).unwrap();
        assert_eq!(fs::read_to_string(dir.join("config.broken.json")).unwrap(), "{ not json", "the first copy is kept");
        assert_eq!(fs::read_to_string(dir.join("config.broken.1.json")).unwrap(), "{ again", "and the new break is kept too");
        for n in 0..6 {
            let _ = fs::remove_file(dir.join("config.backup.json"));
            fs::write(dir.join("config.json"), format!("{{ break {n}")).unwrap();
            open(&dir).unwrap();
        }
        let kept = fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("config.broken")).count();
        assert_eq!(kept, MAX_BROKEN, "capped");
        assert_eq!(fs::read_to_string(dir.join("config.broken.json")).unwrap(), "{ not json");
        assert_eq!(fs::read_to_string(dir.join("config.broken.4.json")).unwrap(), "{ break 5", "the newest replaces the newest");
        let temps = fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".tmp")).count();
        assert_eq!(temps, 0, "the archive goes through a temp file that is renamed into place");
    }

    #[test]
    fn a_failing_archive_stops_the_load_and_keeps_the_live_bytes() {
        let dir = temp_dir("store");
        // Every archive slot taken, the newest by a non-empty folder: writing over it fails on every OS.
        fs::create_dir(dir.join("config.broken.json")).unwrap();
        for n in 1..4 {
            fs::write(dir.join(format!("config.broken.{n}.json")), "old").unwrap();
        }
        fs::create_dir(dir.join("config.broken.4.json")).unwrap();
        fs::write(dir.join("config.broken.4.json").join("x"), "").unwrap();
        fs::write(dir.join("config.json"), "{ precious").unwrap();
        let err = open(&dir).err().expect("no archive, no replace");
        assert!(err.to_string().starts_with(ARCHIVE_FAILED), "{err}");
        assert_eq!(fs::read_to_string(dir.join("config.json")).unwrap(), "{ precious");
        assert!(leftovers(&dir).is_empty());
    }

    #[test]
    fn revision_beyond_js_safe_integers_is_reset() {
        let dir = temp_dir("store");
        fs::write(dir.join("config.json"), r#"{"revision": 18446744073709551615, "buttons": []}"#).unwrap();
        assert_eq!(open(&dir).unwrap().get().revision, 0);
    }

    #[test]
    fn save_refuses_at_the_max_revision_and_when_no_longer_allowed() {
        let dir = temp_dir("store");
        fs::write(dir.join("config.json"), format!(r#"{{"revision": {MAX_REVISION}, "buttons": []}}"#)).unwrap();
        let s = open(&dir).unwrap();
        assert!(s.save(&deck("one"), MAX_REVISION).is_err());
        assert_eq!(s.get().revision, MAX_REVISION);
        assert!(!dir.join("config.backup.json").exists(), "refused before writing");

        let dir = temp_dir("store");
        let s = open(&dir).unwrap();
        assert!(s.save_if(&deck("one"), 1, &|| false).is_err());
        assert_eq!(s.get().revision, 1);
        assert!(!dir.join("config.backup.json").exists());
    }
}
