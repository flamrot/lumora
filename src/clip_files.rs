//! Clip file names and MP4 length: pure helpers shared by every platform's
//! clip library.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// Tag a clip is renamed with just before it goes to the Recycle Bin.
pub const STAGING_TAG: &str = " (deleting ";

/// "Game 2026-12-01 06-10-00 (deleting 1a2b3c4d)" -> "Game 2026-12-01 06-10-00"
pub fn strip_staging_tag(name: &str) -> &str {
    match name.rsplit_once(STAGING_TAG) {
        Some((base, tag))
            if (tag.len() == 9 || tag.len() == 33) && tag.ends_with(')') && tag[..tag.len() - 1].chars().all(|c| c.is_ascii_hexdigit()) =>
        {
            base
        }
        _ => name,
    }
}

/// File stem -> (name to show, game). "Game 2026-11-30 21-04-55" -> game "Game".
/// Files Lumora didn't name get an empty game ("Other files").
pub fn parse_name(stem: &str) -> (String, String) {
    // A clip restored from the Recycle Bin keeps the " (deleting 1a2b3c4d)"
    // tag it was recycled under: show and group it without the tag.
    let mut name = stem;
    while strip_staging_tag(name) != name {
        name = strip_staging_tag(name);
    }
    // A " (2)" suffix marks a second clip saved in the same second.
    let base = match name.rsplit_once(" (") {
        Some((b, n)) if n.ends_with(')') && n[..n.len() - 1].chars().all(|c| c.is_ascii_digit()) => b,
        _ => name,
    };
    let mut parts = base.rsplitn(3, ' ');
    let (time, date, rest) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next());
    // Exactly what the recorder writes: YYYY-MM-DD and HH-MM-SS.
    let stamp = |s: &str, widths: [usize; 3]| {
        let f: Vec<&str> = s.split('-').collect();
        f.len() == 3 && f.iter().zip(widths).all(|(x, w)| x.len() == w && x.chars().all(|c| c.is_ascii_digit()))
    };
    let game = match rest {
        Some(g) if stamp(date, [4, 2, 2]) && stamp(time, [2, 2, 2]) => g.to_string(),
        _ => String::new(),
    };
    (name.to_string(), game)
}

/// Length from the MP4's movie header, cached by (path, size, modified)
/// since the clip list rescans every few seconds.
pub fn mp4_seconds(path: &Path) -> Option<f64> {
    type Cache = HashMap<(PathBuf, u64, SystemTime), Option<f64>>;
    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
    let m = std::fs::metadata(path).ok()?;
    let key = (path.to_path_buf(), m.len(), m.modified().ok()?);
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    let cache = cache.get_or_insert_with(HashMap::new);
    if let Some(v) = cache.get(&key) {
        return *v;
    }
    if cache.len() > 4096 {
        cache.clear(); // deleted/rewritten files never age out otherwise
    }
    let v = read_mp4_seconds(path);
    cache.insert(key, v);
    v
}

/// Length from the MP4's movie header (moov/mvhd).
fn read_mp4_seconds(path: &Path) -> Option<f64> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut pos = 0u64;
    while pos + 8 <= len {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h[..8]).ok()?;
        let mut size = u64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]]));
        let kind = [h[4], h[5], h[6], h[7]];
        let mut header = 8;
        if size == 1 {
            f.read_exact(&mut h[8..16]).ok()?;
            size = u64::from_be_bytes(h[8..16].try_into().ok()?);
            header = 16;
        } else if size == 0 {
            size = len - pos;
        }
        if size < header || size > len - pos {
            return None;
        }
        if &kind == b"moov" {
            // Find mvhd inside.
            let mut p = pos + header;
            while p + 8 <= pos + size {
                f.seek(SeekFrom::Start(p)).ok()?;
                let mut b = [0u8; 8];
                f.read_exact(&mut b).ok()?;
                let s = u64::from(u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
                if &b[4..8] == b"mvhd" {
                    let mut v = [0u8; 32];
                    f.read_exact(&mut v).ok()?;
                    let (scale, dur) = if v[0] == 1 {
                        (f64::from(u32::from_be_bytes(v[20..24].try_into().ok()?)), u64::from_be_bytes(v[24..32].try_into().ok()?) as f64)
                    } else {
                        (f64::from(u32::from_be_bytes(v[12..16].try_into().ok()?)), f64::from(u32::from_be_bytes(v[16..20].try_into().ok()?)))
                    };
                    return (scale > 0.0).then(|| dur / scale);
                }
                if s < 8 || s > pos + size - p {
                    return None;
                }
                p += s;
            }
            return None;
        }
        pos += size;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_name() {
        assert_eq!(parse_name("Elden Ring 2026-11-30 21-04-55"), ("Elden Ring 2026-11-30 21-04-55".into(), "Elden Ring".into()));
        assert_eq!(parse_name("holiday"), ("holiday".into(), String::new()));
    }

    #[test]
    fn same_second_suffix() {
        assert_eq!(parse_name("Desktop 2026-11-30 21-04-55 (2)").1, "Desktop");
    }

    #[test]
    fn staging_tag_stripped() {
        let (name, game) = parse_name("Desktop 2026-11-30 21-04-55 (2) (deleting 1a2b3c4d)");
        assert_eq!(name, "Desktop 2026-11-30 21-04-55 (2)");
        assert_eq!(game, "Desktop");
        // Not hex: a real part of the name.
        assert_eq!(strip_staging_tag("x (deleting soon)"), "x (deleting soon)");
    }

    fn mp4(name: &str, bytes: &[u8]) -> Option<f64> {
        let p = std::env::temp_dir().join(format!("lumora-mp4-{name}-{}.mp4", std::process::id()));
        std::fs::write(&p, bytes).unwrap();
        let r = read_mp4_seconds(&p);
        let _ = std::fs::remove_file(&p);
        r
    }

    /// ftyp (64-bit size header) + moov/mvhd v0 with timescale 1000, duration 12500.
    fn sample() -> Vec<u8> {
        let mut d = Vec::new();
        d.extend(1u32.to_be_bytes());
        d.extend(b"ftyp");
        d.extend(24u64.to_be_bytes());
        d.extend(b"isom\0\0\0\0");
        let mut mvhd = vec![0u8; 8 + 100];
        mvhd[..4].copy_from_slice(&108u32.to_be_bytes());
        mvhd[4..8].copy_from_slice(b"mvhd");
        mvhd[8 + 12..8 + 16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[8 + 16..8 + 20].copy_from_slice(&12500u32.to_be_bytes());
        d.extend((8 + mvhd.len() as u32).to_be_bytes());
        d.extend(b"moov");
        d.extend(mvhd);
        d
    }

    #[test]
    fn mp4_length_with_64bit_box() {
        assert_eq!(mp4("ok", &sample()), Some(12.5));
    }

    #[test]
    fn mp4_truncated() {
        let d = sample();
        assert_eq!(mp4("cut", &d[..d.len() - 40]), None);
        assert_eq!(mp4("tiny", &d[..5]), None);
    }
}
