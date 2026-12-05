//! `Photos`: the photo-mode folder, indexed. Port of `agent/photos.js`.
//! Ids are keyed HMACs of the relative path and mtime, so a phone can never
//! name a file by path, and `open` re-checks the file at call time.

use crate::services::{PhotoFile, PhotoIndex, PhotoRef};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

const RESCAN_MS: u64 = 30_000;
const MAX_DEPTH: u32 = 4;
const MAX_FILES: usize = 5000;

fn mime(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "avif" => "image/avif",
        "heic" => "image/heic",
        _ => return None,
    })
}

fn mime_of(p: &Path) -> Option<&'static str> {
    mime(&p.extension()?.to_str()?.to_ascii_lowercase())
}

/// Symlinks everywhere; on Windows also junctions and any other reparse point.
fn is_link(md: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if md.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    md.file_type().is_symlink()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

struct Entry {
    id: String,
    mtime: u64,
    abs: PathBuf,
    heic: bool,
}

#[derive(Default)]
struct State {
    index: Option<Vec<Entry>>,
    scanned_at: u64,
}

pub struct Photos {
    dir: PathBuf,
    secret: [u8; 32],
    now: Box<dyn Fn() -> u64 + Send + Sync>,
    state: Mutex<State>,
}

impl Photos {
    pub fn new(dir: PathBuf, secret: [u8; 32]) -> Self {
        Self { dir, secret, now: Box::new(now_ms), state: Mutex::default() }
    }

    fn id(&self, rel: &str, mtime: u64) -> Option<String> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.secret).ok()?;
        mac.update(format!("{rel}\n{mtime}").as_bytes());
        Some(mac.finalize().into_bytes().iter().take(16).map(|b| format!("{b:02x}")).collect())
    }

    fn walk(&self, abs: &Path, rel: &str, depth: u32, out: &mut Vec<(String, Entry)>) {
        let Ok(rd) = std::fs::read_dir(abs) else { return };
        let mut ents: Vec<_> = rd.flatten().collect();
        ents.sort_by_key(|e| e.file_name());
        for e in ents {
            if out.len() >= MAX_FILES {
                return;
            }
            let Some(name) = e.file_name().to_str().map(str::to_owned) else { continue };
            // shortcut: a linked-in photo or folder is not indexed at all, so it must be copied into the folder.
            let Ok(md) = e.metadata() else { continue };
            if name.starts_with('.') || is_link(&md) {
                continue;
            }
            let r = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            if md.is_dir() {
                if depth < MAX_DEPTH {
                    self.walk(&e.path(), &r, depth + 1, out);
                }
                continue;
            }
            let Some(ct) = md.is_file().then(|| mime_of(&e.path())).flatten() else { continue };
            let Some(mtime) = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()) else { continue };
            let mtime = mtime.as_millis() as u64;
            let Some(id) = self.id(&r, mtime) else { continue };
            out.push((r, Entry { id, mtime, abs: e.path(), heic: ct == "image/heic" }));
        }
    }

    /// The index, rescanned when older than 30 s. Holding the lock through the scan makes concurrent callers share it.
    fn index(&self) -> MutexGuard<'_, State> {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let t = (self.now)();
        if st.index.is_none() || t.saturating_sub(st.scanned_at) >= RESCAN_MS {
            let mut found = Vec::new();
            self.walk(&self.dir, "", 0, &mut found);
            found.sort_by(|a, b| a.0.cmp(&b.0));
            st.index = Some(found.into_iter().map(|(_, e)| e).collect());
            st.scanned_at = t;
        }
        st
    }
}

impl PhotoIndex for Photos {
    fn list(&self, heic: bool) -> Vec<PhotoRef> {
        let st = self.index();
        st.index.iter().flatten().filter(|e| heic || !e.heic).map(|e| PhotoRef { id: e.id.clone(), mtime: e.mtime }).collect()
    }

    fn open(&self, id: &str) -> Option<PhotoFile> {
        if id.len() != 32 || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        let abs = self.index().index.iter().flatten().find(|e| e.id == id)?.abs.clone();
        if is_link(&std::fs::symlink_metadata(&abs).ok()?) {
            return None;
        }
        let real = std::fs::canonicalize(&abs).ok()?;
        let root = std::fs::canonicalize(&self.dir).ok()?;
        if real == root || !real.starts_with(&root) {
            return None;
        }
        let md = std::fs::metadata(&real).ok()?;
        md.is_file().then_some(())?;
        Some(PhotoFile { content_type: mime_of(&real)?, size: md.len(), path: real })
    }

    fn dir(&self) -> PathBuf {
        self.dir.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
    use std::sync::Arc;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Tmp {
            static N: AtomicUsize = AtomicUsize::new(0);
            let p = std::env::temp_dir().join(format!("deck-photos-{}-{}", std::process::id(), N.fetch_add(1, SeqCst)));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
        fn put(&self, rel: &str, body: &str) -> PathBuf {
            let f = self.0.join(rel);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(&f, body).unwrap();
            f
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn photos(t: &Tmp, secret: u8) -> Photos {
        Photos::new(t.0.clone(), [secret; 32])
    }

    #[test]
    fn ids_are_32_hex_stable_mtime_and_secret_sensitive() {
        let t = Tmp::new();
        let f = t.put("a.jpg", "x");
        let a1 = photos(&t, 1).list(false)[0].clone();
        let a2 = photos(&t, 1).list(false)[0].clone();
        assert_eq!(a1.id.len(), 32);
        assert!(a1.id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(a1, a2);
        assert_ne!(photos(&t, 2).list(false)[0].id, a1.id);
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(86400);
        std::fs::OpenOptions::new().write(true).open(&f).unwrap().set_modified(old).unwrap();
        assert_ne!(photos(&t, 1).list(false)[0].id, a1.id);
    }

    #[test]
    fn list_respects_extensions_heic_depth_dot_files_and_sorts() {
        let t = Tmp::new();
        for r in ["b.PNG", "a.jpeg", "c.txt", "d.heic", ".hidden.jpg", "sub/e.webp", ".dots/f.jpg", "l1/l2/l3/l4/ok.gif", "l1/l2/l3/l4/l5/deep.gif"] {
            t.put(r, "x");
        }
        assert_eq!(photos(&t, 1).list(false).len(), 4); // a.jpeg b.PNG sub/e.webp l1/../ok.gif
        let p = photos(&t, 1);
        let refs = p.list(true);
        assert_eq!(refs.len(), 5);
        let types: Vec<_> = refs.iter().map(|r| p.open(&r.id).unwrap().content_type).collect();
        assert_eq!(types, ["image/jpeg", "image/png", "image/heic", "image/gif", "image/webp"]); // a, b, d, l1/.., sub/e
    }

    #[test]
    fn rescans_at_most_every_30s() {
        let t = Tmp::new();
        t.put("a.jpg", "x");
        let clock = Arc::new(AtomicU64::new(0));
        let mut p = photos(&t, 1);
        let c = clock.clone();
        p.now = Box::new(move || c.load(SeqCst));
        assert_eq!(p.list(false).len(), 1);
        t.put("b.jpg", "x");
        assert_eq!(p.list(false).len(), 1);
        clock.store(31_000, SeqCst);
        assert_eq!(p.list(false).len(), 2);
    }

    #[test]
    fn max_files_is_enforced() {
        let t = Tmp::new();
        for i in 0..MAX_FILES + 3 {
            t.put(&format!("d{}/{i}.jpg", i % 10), "x");
        }
        assert_eq!(photos(&t, 1).list(false).len(), MAX_FILES);
    }

    #[test]
    fn open_valid_unknown_and_malformed_ids() {
        let t = Tmp::new();
        t.put("a.jpg", "12345");
        let p = photos(&t, 1);
        let id = p.list(false)[0].id.clone();
        let o = p.open(&id).unwrap();
        assert_eq!(o.content_type, "image/jpeg");
        assert_eq!(o.size, 5);
        assert_eq!(o.path.file_name().unwrap(), "a.jpg");
        let upper = id.to_uppercase();
        let long = format!("{id}/../x");
        for bad in ["0".repeat(32).as_str(), "../../etc/passwd", "..%2f..%2fsecret", "a.jpg", &long, &upper, "", &id[1..]] {
            assert!(p.open(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn file_removed_after_the_scan_is_refused() {
        let t = Tmp::new();
        let f = t.put("a.jpg", "x");
        let p = photos(&t, 1);
        let id = p.list(false)[0].id.clone();
        assert!(p.open(&id).is_some());
        std::fs::remove_file(f).unwrap();
        assert!(p.open(&id).is_none());
    }

    fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
        #[cfg(windows)]
        return std::os::windows::fs::symlink_file(target, link);
        #[cfg(unix)]
        return std::os::unix::fs::symlink(target, link);
    }

    #[test]
    fn file_swapped_for_an_outside_symlink_after_the_scan_is_refused() {
        let (t, outside) = (Tmp::new(), Tmp::new());
        let f = t.put("a.jpg", "x");
        let secret = outside.put("secret.jpg", "private");
        let p = photos(&t, 1);
        let id = p.list(false)[0].id.clone();
        assert!(p.open(&id).is_some());
        std::fs::remove_file(&f).unwrap();
        if symlink(&secret, &f).is_err() {
            eprintln!("skipped: creating a symlink is not permitted for this account");
            return;
        }
        assert!(p.open(&id).is_none());
    }

    #[test]
    fn symlinked_files_and_folders_are_not_indexed() {
        let (t, outside) = (Tmp::new(), Tmp::new());
        t.put("real.jpg", "x");
        let target = outside.put("linked.jpg", "x");
        if symlink(&target, &t.0.join("link.jpg")).is_err() {
            eprintln!("skipped: creating a symlink is not permitted for this account");
            return;
        }
        assert_eq!(photos(&t, 1).list(false).len(), 1);
    }

    #[test]
    fn missing_folder_gives_empty_list_and_is_not_created() {
        let t = Tmp::new();
        let dir = t.0.join("nope");
        let p = Photos::new(dir.clone(), [1; 32]);
        assert!(p.list(false).is_empty());
        assert!(p.open(&"0".repeat(32)).is_none());
        assert!(!dir.exists());
        assert_eq!(p.dir(), dir);
    }
}
