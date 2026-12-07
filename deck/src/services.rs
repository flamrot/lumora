//! The three slow, cache-backed services the host uses, as traits, so the
//! server can be built and tested against fakes. Real ones live in `apps.rs`,
//! `photos.rs` and `weather.rs`. All methods block and are thread-safe.

use crate::adapter::AppEntry;
use crate::errors::ActionError;
use std::path::PathBuf;

/// Installed apps, cached.
pub trait Catalog: Send + Sync {
    /// Sorted by name. Rescans when `refresh` is set or the cache is older than 10 minutes.
    fn list(&self, refresh: bool) -> Result<Vec<AppEntry>, ActionError>;
    fn get(&self, app_id: &str) -> Option<AppEntry>;
    /// Against the last loaded list; never scans.
    fn has(&self, app_id: &str) -> bool;
    /// PNG bytes, from the disk cache or the adapter. `size` is 64, 128 or 256.
    fn icon(&self, app_id: &str, size: u32) -> Option<Vec<u8>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhotoRef {
    /// 32 hex chars: HMAC-SHA256(secret, relative path + "\n" + mtime ms), truncated. Never a path.
    pub id: String,
    /// Modified time, milliseconds since the Unix epoch.
    pub mtime: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhotoFile {
    pub path: PathBuf,
    /// e.g. "image/jpeg".
    pub content_type: &'static str,
    pub size: u64,
}

/// The photo folder, indexed.
pub trait PhotoIndex: Send + Sync {
    /// Rescans at most every 30 seconds. `heic` includes .heic files (iOS can show them).
    fn list(&self, heic: bool) -> Vec<PhotoRef>;
    /// None for an unknown id, or a file that no longer resolves to inside the folder.
    fn open(&self, id: &str) -> Option<PhotoFile>;
    fn dir(&self) -> PathBuf;
}

/// Weather for the widget. The value is the JSON object sent to phones as-is
/// (shape in docs/DECK.md), or None when there is nothing to show.
pub trait WeatherSource: Send + Sync {
    /// `units` is "C" or "F". Cached 15 minutes; on failure the last value with `"stale": true`.
    fn get(&self, city: &str, units: &str) -> Option<serde_json::Value>;
}

/// Fakes for tests.
pub mod fake {
    use super::*;

    #[derive(Default)]
    pub struct Apps(pub Vec<AppEntry>);
    impl Catalog for Apps {
        fn list(&self, _refresh: bool) -> Result<Vec<AppEntry>, ActionError> {
            Ok(self.0.clone())
        }
        fn get(&self, app_id: &str) -> Option<AppEntry> {
            self.0.iter().find(|a| a.app_id == app_id).cloned()
        }
        fn has(&self, app_id: &str) -> bool {
            self.0.iter().any(|a| a.app_id == app_id)
        }
        fn icon(&self, app_id: &str, _size: u32) -> Option<Vec<u8>> {
            self.has(app_id).then(|| b"\x89PNG\r\n\x1a\nfake".to_vec())
        }
    }

    /// Serves the given (id, file) pairs.
    #[derive(Default)]
    pub struct Photos(pub Vec<(String, PhotoFile)>);
    impl PhotoIndex for Photos {
        fn list(&self, _heic: bool) -> Vec<PhotoRef> {
            self.0.iter().map(|(id, _)| PhotoRef { id: id.clone(), mtime: 1 }).collect()
        }
        fn open(&self, id: &str) -> Option<PhotoFile> {
            self.0.iter().find(|(i, _)| i == id).map(|(_, f)| f.clone())
        }
        fn dir(&self) -> PathBuf {
            PathBuf::from("pics")
        }
    }

    pub struct Weather(pub Option<serde_json::Value>);
    impl WeatherSource for Weather {
        fn get(&self, city: &str, _units: &str) -> Option<serde_json::Value> {
            if city.is_empty() { None } else { self.0.clone() }
        }
    }
}
