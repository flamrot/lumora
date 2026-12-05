//! `AppCatalog`: the installed-app list and app icons, cached in memory and on
//! disk over any `Adapter`. Port of `agent/apps.js`.

use crate::adapter::{Adapter, AppEntry};
use crate::errors::ActionError;
use crate::services::Catalog;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

const TTL_MS: u64 = 10 * 60 * 1000;
const PNG_SIG: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
const MAX_ICON: usize = 512 * 1024;
const MAX_APPS: usize = 2000;
const MAX_FIELD: usize = 4096;
/// Icons cached on disk are extracted again after this.
const ICON_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);

/// A clock that went backwards counts as fresh.
fn icon_stale(modified: std::time::SystemTime, now: std::time::SystemTime) -> bool {
    now.duration_since(modified).is_ok_and(|age| age > ICON_MAX_AGE)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn system_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn valid_id(id: &str) -> bool {
    id.len() == 28 && id.starts_with("app_") && id[4..].bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Drops bad entries, trims and bounds the strings, sorts by name. Used for
/// adapter output and for catalog.json alike, since both are untrusted.
fn clean(list: Vec<AppEntry>) -> Vec<AppEntry> {
    let mut out: Vec<AppEntry> = list
        .into_iter()
        .filter_map(|mut a| {
            a.name = a.name.trim().chars().take(80).collect();
            let ok = valid_id(&a.app_id) && !a.name.is_empty() && a.launch.len() <= MAX_FIELD && a.icon.len() <= MAX_FIELD;
            ok.then_some(a)
        })
        .collect();
    out.sort_by_cached_key(|a| a.name.to_lowercase());
    out.truncate(MAX_APPS);
    out
}

fn write_atomic(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, file).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

fn is_icon(b: &[u8]) -> bool {
    b.len() > PNG_SIG.len() && b.len() < MAX_ICON && b.starts_with(&PNG_SIG)
}

#[derive(Default)]
struct State {
    apps: Option<Vec<AppEntry>>,
    scanned_at: Option<u64>,
    /// Counts finished scans, so a caller that waited for another thread's scan can skip its own.
    scans: u64,
    loaded: bool,
    misses: HashMap<String, u64>,
}

type Slot = Arc<(Mutex<Option<Option<Vec<u8>>>>, Condvar)>;

pub struct AppCatalog {
    adapter: Arc<dyn Adapter>,
    cache_dir: PathBuf,
    now: Box<dyn Fn() -> u64 + Send + Sync>,
    state: Mutex<State>,
    scan_lock: Mutex<()>,
    icons: Mutex<HashMap<String, Slot>>,
}

impl AppCatalog {
    pub fn new(adapter: Arc<dyn Adapter>, cache_dir: PathBuf) -> Self {
        Self::with_clock(adapter, cache_dir, Box::new(system_ms))
    }

    fn with_clock(adapter: Arc<dyn Adapter>, cache_dir: PathBuf, now: Box<dyn Fn() -> u64 + Send + Sync>) -> Self {
        Self { adapter, cache_dir, now, state: Mutex::default(), scan_lock: Mutex::new(()), icons: Mutex::default() }
    }

    /// Loads catalog.json once, so `has` and `get` work right after a restart.
    fn load<'a>(&'a self) -> MutexGuard<'a, State> {
        let mut st = lock(&self.state);
        if !st.loaded {
            st.loaded = true;
            let read = std::fs::read(self.cache_dir.join("catalog.json")).ok();
            let doc = read.and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
            if let Some(items) = doc.as_ref().and_then(|d| d.get("apps")).and_then(|a| a.as_array()) {
                let list = items.iter().filter_map(|v| serde_json::from_value::<AppEntry>(v.clone()).ok()).collect();
                st.apps = Some(clean(list));
            }
        }
        st
    }

    fn fresh(&self, st: &State) -> bool {
        st.apps.is_some() && st.scanned_at.is_some_and(|t| (self.now)().saturating_sub(t) < TTL_MS)
    }

    fn scan(&self, refresh: bool) -> Result<(), ActionError> {
        let seen = self.load().scans;
        let _one_at_a_time = lock(&self.scan_lock);
        {
            let st = lock(&self.state);
            if st.scans != seen || (!refresh && self.fresh(&st)) {
                return Ok(()); // another thread just did the work
            }
        }
        let list = clean(self.adapter.discover_apps()?);
        if let Ok(json) = serde_json::to_vec(&serde_json::json!({ "apps": &list })) {
            let _ = write_atomic(&self.cache_dir.join("catalog.json"), &json); // cache only
        }
        let mut st = lock(&self.state);
        st.apps = Some(list);
        st.scanned_at = Some((self.now)());
        st.scans += 1;
        Ok(())
    }

    fn fetch_icon(&self, app_id: &str, size: u32) -> Option<Vec<u8>> {
        let app = self.get(app_id)?;
        let key = format!("{app_id}-{size}");
        let file = self.cache_dir.join("icons").join(format!("{key}.png"));
        let old = std::fs::read(&file).ok().filter(|b| is_icon(b));
        let stale = std::fs::metadata(&file).and_then(|m| m.modified()).is_ok_and(|m| icon_stale(m, std::time::SystemTime::now()));
        if old.is_some() && !stale {
            return old;
        }
        if lock(&self.state).misses.get(&key).is_some_and(|&t| t > (self.now)()) {
            return old;
        }
        // An app update may change its icon; if extraction fails the old one is kept (rewritten: tried again in a week).
        let bytes = self.adapter.app_icon(&app, size).filter(|b| is_icon(b)).or(old);
        match &bytes {
            Some(b) => {
                let _ = write_atomic(&file, b); // cache only
            }
            None => {
                lock(&self.state).misses.insert(key, (self.now)() + TTL_MS);
            }
        }
        bytes
    }
}

/// Releases the waiting threads even if the adapter panics.
struct Leader<'a> {
    cat: &'a AppCatalog,
    key: String,
    slot: Slot,
    result: Option<Vec<u8>>,
}

impl Drop for Leader<'_> {
    fn drop(&mut self) {
        lock(&self.cat.icons).remove(&self.key);
        *lock(&self.slot.0) = Some(self.result.take());
        self.slot.1.notify_all();
    }
}

impl Catalog for AppCatalog {
    fn list(&self, refresh: bool) -> Result<Vec<AppEntry>, ActionError> {
        let need = {
            let st = self.load();
            refresh || !self.fresh(&st)
        };
        if need {
            // A failed rescan keeps serving the previous list.
            if let Err(e) = self.scan(refresh) {
                if lock(&self.state).apps.is_none() {
                    return Err(e);
                }
            }
        }
        Ok(lock(&self.state).apps.clone().unwrap_or_default())
    }

    fn get(&self, app_id: &str) -> Option<AppEntry> {
        self.load().apps.as_ref()?.iter().find(|a| a.app_id == app_id).cloned()
    }

    fn has(&self, app_id: &str) -> bool {
        self.get(app_id).is_some()
    }

    fn icon(&self, app_id: &str, size: u32) -> Option<Vec<u8>> {
        let size = if matches!(size, 64 | 128 | 256) { size } else { 128 };
        let key = format!("{app_id}-{size}");
        let (slot, leader) = {
            let mut map = lock(&self.icons);
            match map.get(&key) {
                Some(s) => (s.clone(), false),
                None => {
                    let s: Slot = Arc::new((Mutex::new(None), Condvar::new()));
                    map.insert(key.clone(), s.clone());
                    (s, true)
                }
            }
        };
        if leader {
            let mut l = Leader { cat: self, key, slot, result: None };
            l.result = self.fetch_icon(app_id, size);
            return l.result.clone();
        }
        let mut done = lock(&slot.0);
        while done.is_none() {
            done = slot.1.wait(done).unwrap_or_else(|p| p.into_inner());
        }
        done.clone().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::{Capabilities, MediaKey, NetworkStatus};
    use crate::errors::ActionResult;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
    use std::time::Duration;

    fn id(c: char) -> String {
        format!("app_{}", c.to_string().repeat(24))
    }
    fn app(c: char, name: &str, launch: &str) -> AppEntry {
        AppEntry { app_id: id(c), name: name.into(), launch: launch.into(), icon: String::new() }
    }
    fn sample() -> Vec<AppEntry> {
        vec![app('b', "zed", "1"), app('a', "Alpha", "2"), app('c', "beta", "3")]
    }
    fn png(tail: &str) -> Vec<u8> {
        let mut v = PNG_SIG.to_vec();
        v.extend_from_slice(tail.as_bytes());
        v
    }

    /// Counts scans and icon calls; touches nothing.
    struct Counting {
        apps: Mutex<Vec<AppEntry>>,
        icon: Option<Vec<u8>>,
        scans: AtomicUsize,
        icon_calls: AtomicUsize,
        fail_scan: Mutex<bool>,
        slow: bool,
    }
    impl Counting {
        fn new(apps: Vec<AppEntry>, icon: Option<Vec<u8>>) -> Arc<Self> {
            Arc::new(Self { apps: Mutex::new(apps), icon, scans: 0.into(), icon_calls: 0.into(), fail_scan: Mutex::new(false), slow: false })
        }
    }
    impl Adapter for Counting {
        fn platform(&self) -> &'static str {
            "windows"
        }
        fn pc_name(&self) -> String {
            String::new()
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::all()
        }
        fn discover_apps(&self) -> Result<Vec<AppEntry>, ActionError> {
            self.scans.fetch_add(1, SeqCst);
            std::thread::sleep(Duration::from_millis(if self.slow { 100 } else { 0 }));
            if *lock(&self.fail_scan) {
                return Err(ActionError::failed("scan failed"));
            }
            Ok(lock(&self.apps).clone())
        }
        fn app_icon(&self, _: &AppEntry, _: u32) -> Option<Vec<u8>> {
            self.icon_calls.fetch_add(1, SeqCst);
            std::thread::sleep(Duration::from_millis(if self.slow { 100 } else { 0 }));
            self.icon.clone()
        }
        fn launch_app(&self, _: &AppEntry) -> ActionResult {
            Ok(())
        }
        fn open_url(&self, _: &str) -> ActionResult {
            Ok(())
        }
        fn send_hotkey(&self, _: &[String]) -> ActionResult {
            Ok(())
        }
        fn type_text(&self, _: &str) -> ActionResult {
            Ok(())
        }
        fn media(&self, _: MediaKey) -> ActionResult {
            Ok(())
        }
        fn lock(&self) -> ActionResult {
            Ok(())
        }
        fn network_status(&self) -> NetworkStatus {
            crate::adapter::FakeAdapter::default().network.into_inner().unwrap()
        }
        fn pictures_dir(&self) -> Option<PathBuf> {
            None
        }
    }

    struct Env {
        dir: PathBuf,
        adapter: Arc<Counting>,
        clock: Arc<AtomicU64>,
    }
    impl Env {
        fn new(adapter: Arc<Counting>) -> Env {
            static N: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!("deck-apps-{}-{}", std::process::id(), N.fetch_add(1, SeqCst)));
            let _ = std::fs::remove_dir_all(&dir);
            Env { dir, adapter, clock: Arc::new(AtomicU64::new(1000)) }
        }
        fn make(&self) -> AppCatalog {
            let c = self.clock.clone();
            AppCatalog::with_clock(self.adapter.clone(), self.dir.clone(), Box::new(move || c.load(SeqCst)))
        }
        fn advance(&self, ms: u64) {
            self.clock.fetch_add(ms, SeqCst);
        }
        fn scans(&self) -> usize {
            self.adapter.scans.load(SeqCst)
        }
        fn icon_file(&self, name: &str) -> PathBuf {
            self.dir.join("icons").join(name)
        }
    }
    impl Drop for Env {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn disk_icons_go_stale_after_a_week() {
        use std::time::{Duration, SystemTime};
        let now = SystemTime::now();
        assert!(!super::icon_stale(now - Duration::from_secs(6 * 24 * 3600), now));
        assert!(super::icon_stale(now - Duration::from_secs(8 * 24 * 3600), now));
        assert!(!super::icon_stale(now + Duration::from_secs(60), now), "a future time is not stale");
    }

    #[test]
    fn sorted_list_bad_entries_dropped() {
        let mut apps = sample();
        apps.push(AppEntry { app_id: "nope".into(), ..app('d', "Bad", "") });
        apps.push(app('d', "  ", ""));
        apps.push(app('e', &"x".repeat(200), ""));
        apps.push(app('f', "Upper", &"l".repeat(MAX_FIELD + 1)));
        let env = Env::new(Counting::new(apps, None));
        let list = env.make().list(false).unwrap();
        let names: Vec<String> = list.iter().map(|a| a.name.chars().take(5).collect()).collect();
        assert_eq!(names, ["Alpha", "beta", "xxxxx", "zed"]);
        assert_eq!(list[2].name.len(), 80);
    }

    #[test]
    fn ten_minute_cache_and_refresh() {
        let env = Env::new(Counting::new(sample(), None));
        let c = env.make();
        c.list(false).unwrap();
        c.list(false).unwrap();
        assert_eq!(env.scans(), 1);
        env.advance(9 * 60 * 1000);
        c.list(false).unwrap();
        assert_eq!(env.scans(), 1);
        env.advance(61 * 1000);
        c.list(false).unwrap();
        assert_eq!(env.scans(), 2);
        c.list(true).unwrap();
        assert_eq!(env.scans(), 3);
    }

    #[test]
    fn concurrent_list_calls_share_one_scan() {
        let mut a = Counting::new(sample(), None);
        Arc::get_mut(&mut a).unwrap().slow = true;
        let env = Env::new(a);
        let c = Arc::new(env.make());
        let hs: Vec<_> = [false, false, true]
            .into_iter()
            .map(|r| {
                let c = c.clone();
                std::thread::spawn(move || c.list(r).unwrap().len())
            })
            .collect();
        for h in hs {
            assert_eq!(h.join().unwrap(), 3);
        }
        assert_eq!(env.scans(), 1);
    }

    #[test]
    fn catalog_json_survives_a_restart() {
        let env = Env::new(Counting::new(sample(), None));
        env.make().list(false).unwrap();
        let c2 = env.make();
        assert!(c2.has(&id('a')));
        assert!(!c2.has(&id('z')));
        assert_eq!(c2.get(&id('a')).unwrap().launch, "2");
        assert!(c2.get(&id('z')).is_none());
        assert_eq!(env.scans(), 1);
    }

    #[test]
    fn corrupt_or_hostile_catalog_json_is_tolerated() {
        let env = Env::new(Counting::new(sample(), None));
        std::fs::create_dir_all(&env.dir).unwrap();
        let file = env.dir.join("catalog.json");
        std::fs::write(&file, "{not json").unwrap();
        let c = env.make();
        assert!(!c.has(&id('a')));
        assert_eq!(c.list(false).unwrap().len(), 3);

        let good = serde_json::to_value(app('a', "Ok", "x")).unwrap();
        let bad_id = serde_json::to_value(AppEntry { app_id: "app_../../etc".into(), ..app('b', "Evil", "x") }).unwrap();
        let wrong_type = serde_json::json!({ "app_id": 5 });
        std::fs::write(&file, serde_json::json!({ "apps": [good, bad_id, wrong_type, "str"] }).to_string()).unwrap();
        let c = env.make();
        assert!(c.has(&id('a')));
        assert!(!c.has("app_../../etc"));
        assert!(!c.has(&id('b')));
    }

    #[test]
    fn failed_rescan_keeps_the_previous_list() {
        let env = Env::new(Counting::new(sample(), None));
        let c = env.make();
        assert_eq!(c.list(false).unwrap().len(), 3);
        *lock(&env.adapter.fail_scan) = true;
        assert_eq!(c.list(true).unwrap().len(), 3);
        assert!(env.make().list(false).is_ok(), "restart still has catalog.json");
        let empty = Env::new(Counting::new(sample(), None));
        *lock(&empty.adapter.fail_scan) = true;
        assert!(empty.make().list(false).is_err());
    }

    #[test]
    fn icon_cached_on_disk_and_size_clamped() {
        let env = Env::new(Counting::new(sample(), Some(png("data"))));
        let c = env.make();
        c.list(false).unwrap();
        assert_eq!(c.icon(&id('a'), 64), Some(png("data")));
        assert!(env.icon_file(&format!("{}-64.png", id('a'))).exists());
        c.icon(&id('a'), 64);
        assert_eq!(env.adapter.icon_calls.load(SeqCst), 1);
        c.icon(&id('a'), 999);
        assert!(env.icon_file(&format!("{}-128.png", id('a'))).exists());
        assert_eq!(c.icon(&id('z'), 128), None);
        // a new instance reads the disk cache without asking the adapter
        let before = env.adapter.icon_calls.load(SeqCst);
        assert_eq!(env.make().icon(&id('a'), 64), Some(png("data")));
        assert_eq!(env.adapter.icon_calls.load(SeqCst), before);
    }

    #[test]
    fn bad_icons_are_rejected_and_remembered_as_a_miss() {
        let mut big = png("");
        big.resize(MAX_ICON, 0);
        for bytes in [b"<svg></svg>".to_vec(), big, PNG_SIG.to_vec()] {
            let env = Env::new(Counting::new(sample(), Some(bytes)));
            let c = env.make();
            c.list(false).unwrap();
            assert_eq!(c.icon(&id('a'), 128), None);
            assert_eq!(c.icon(&id('a'), 128), None);
            assert_eq!(env.adapter.icon_calls.load(SeqCst), 1);
            assert!(!env.icon_file(&format!("{}-128.png", id('a'))).exists());
            env.advance(TTL_MS + 1);
            c.icon(&id('a'), 128);
            assert_eq!(env.adapter.icon_calls.load(SeqCst), 2, "asked again after the miss expired");
        }
    }

    #[test]
    fn concurrent_icon_requests_ask_the_adapter_once() {
        let mut a = Counting::new(sample(), Some(png("data")));
        Arc::get_mut(&mut a).unwrap().slow = true;
        let env = Env::new(a);
        let c = Arc::new(env.make());
        c.list(false).unwrap();
        let hs: Vec<_> = (0..4)
            .map(|_| {
                let c = c.clone();
                std::thread::spawn(move || c.icon(&id('a'), 128))
            })
            .collect();
        for h in hs {
            assert_eq!(h.join().unwrap(), Some(png("data")));
        }
        assert_eq!(env.adapter.icon_calls.load(SeqCst), 1);
    }
}
