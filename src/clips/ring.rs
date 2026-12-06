//! The replay buffer: encoded packets written to small chunk files on disk
//! (a few MB each), with only a tiny index in memory. Old chunks are deleted
//! as new ones arrive, unless a clip that is still being saved needs them.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use anyhow::Result;

use super::Packet;

const HNS: i64 = 10_000_000;
/// Start a new chunk file after this much video.
const CHUNK_HNS: i64 = 5 * HNS;
/// Audio is dropped once video has been silent this long (lock screen):
/// trimming follows video, so audio alone would pile up forever.
const AUDIO_LEAD_HNS: i64 = 3 * HNS;
/// How long audio may arrive before the first video packet.
const AUDIO_GRACE_HNS: i64 = 10 * HNS;

#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub video: bool,
    pub time: i64,
    pub dur: i64,
    pub key: bool,
    pub chunk: u64,
    pub off: u64,
    pub len: u32,
}

pub struct Ring {
    dir: PathBuf,
    index: VecDeque<Entry>,
    writer: Option<BufWriter<File>>,
    chunk: u64,
    chunk_start: i64,
    chunk_len: u64,
    oldest_chunk: u64,
    /// Chunks from this id on are in use by a save (id, owner).
    pins: Vec<(u64, u64)>,
    next_pin: u64,
    /// Keep everything from this time on (a recording is running).
    pub hold_from: Option<i64>,
    keep_hns: i64,
    pub bytes: u64,
}

impl Ring {
    pub fn new(dir: PathBuf, keep_seconds: u32) -> Result<Self> {
        // Leftovers from a crash or an earlier session.
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir);
        }
        fs::create_dir_all(&dir)?;
        Ok(Ring {
            dir,
            index: VecDeque::new(),
            writer: None,
            chunk: 0,
            chunk_start: 0,
            chunk_len: 0,
            oldest_chunk: 0,
            pins: Vec::new(),
            next_pin: 1,
            hold_from: None,
            keep_hns: keep_seconds as i64 * HNS,
            bytes: 0,
        })
    }

    fn path(&self, chunk: u64) -> PathBuf {
        self.dir.join(format!("{chunk:08}.bin"))
    }

    pub fn push(&mut self, p: &Packet) -> Result<()> {
        if !p.video && self.end_time().map_or(p.time > AUDIO_GRACE_HNS, |e| p.time - e > AUDIO_LEAD_HNS) {
            return Ok(());
        }
        let rotate = self.writer.is_none() || (p.video && p.key && p.time - self.chunk_start >= CHUNK_HNS);
        if rotate {
            if let Some(mut w) = self.writer.take() {
                w.flush()?;
                self.chunk += 1;
            }
            let f = OpenOptions::new().create(true).write(true).truncate(true).open(self.path(self.chunk))?;
            self.writer = Some(BufWriter::with_capacity(256 * 1024, f));
            self.chunk_start = p.time;
            self.chunk_len = 0;
        }
        let w = self.writer.as_mut().expect("writer");
        w.write_all(&p.data)?;
        self.index.push_back(Entry {
            video: p.video,
            time: p.time,
            dur: p.dur,
            key: p.key,
            chunk: self.chunk,
            off: self.chunk_len,
            len: p.data.len() as u32,
        });
        self.chunk_len += p.data.len() as u64;
        self.bytes += p.data.len() as u64;
        Ok(())
    }

    /// Newest video time (end of the buffer).
    pub fn end_time(&self) -> Option<i64> {
        self.index.iter().rev().find(|e| e.video).map(|e| e.time + e.dur)
    }

    /// Seconds of video held.
    pub fn seconds(&self) -> f64 {
        let first = self.index.iter().find(|e| e.video && e.key).map(|e| e.time);
        match (first, self.end_time()) {
            (Some(a), Some(b)) if b > a => (b - a) as f64 / HNS as f64,
            _ => 0.0,
        }
    }

    /// Drop what is older than the buffer length (always cutting at a
    /// keyframe) and delete chunk files nobody needs any more.
    pub fn trim(&mut self) {
        let Some(end) = self.end_time() else { return };
        let mut cutoff = end - self.keep_hns;
        if let Some(h) = self.hold_from {
            cutoff = cutoff.min(h);
        }
        // The newest keyframe at or before the cutoff stays.
        let keep_from = self
            .index
            .iter()
            .filter(|e| e.video && e.key && e.time <= cutoff)
            .map(|e| e.time)
            .last();
        if let Some(k) = keep_from {
            while let Some(f) = self.index.front() {
                if f.time < k {
                    self.index.pop_front();
                } else {
                    break;
                }
            }
        }
        let mut min_needed = self.index.front().map(|e| e.chunk).unwrap_or(self.chunk);
        for (c, _) in &self.pins {
            min_needed = min_needed.min(*c);
        }
        while self.oldest_chunk < min_needed {
            let p = self.path(self.oldest_chunk);
            if let Ok(m) = fs::metadata(&p) {
                self.bytes = self.bytes.saturating_sub(m.len());
            }
            let _ = fs::remove_file(p);
            self.oldest_chunk += 1;
        }
    }

    /// The packets from the last keyframe at or before `from` up to the end
    /// (or `to`). Pins their chunk files until `unpin` is called.
    pub fn snapshot(&mut self, from: i64, to: Option<i64>) -> Result<(Vec<Entry>, u64)> {
        if let Some(w) = self.writer.as_mut() {
            w.flush()?;
        }
        let start = self
            .index
            .iter()
            .filter(|e| e.video && e.key && e.time <= from)
            .map(|e| e.time)
            .last()
            .or_else(|| self.index.iter().find(|e| e.video && e.key).map(|e| e.time));
        let Some(start) = start else { return Ok((Vec::new(), 0)) };
        let to = to.unwrap_or(i64::MAX);
        let list: Vec<Entry> = self.index.iter().copied().filter(|e| e.time >= start && e.time < to).collect();
        let first_chunk = list.first().map(|e| e.chunk).unwrap_or(self.chunk);
        let id = self.next_pin;
        self.next_pin += 1;
        self.pins.push((first_chunk, id));
        Ok((list, id))
    }

    pub fn unpin(&mut self, id: u64) {
        self.pins.retain(|(_, o)| *o != id);
    }

    pub fn set_keep(&mut self, seconds: u32) {
        self.keep_hns = seconds as i64 * HNS;
    }

    pub fn dir(&self) -> PathBuf {
        self.dir.clone()
    }
}

/// The buffer folder goes when the last owner (session or a save) lets go.
impl Drop for Ring {
    fn drop(&mut self) {
        self.writer = None;
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Reads packet data for a saved clip (on the saving thread).
pub struct Reader {
    dir: PathBuf,
    open: Option<(u64, File)>,
}

impl Reader {
    pub fn new(dir: PathBuf) -> Self {
        Reader { dir, open: None }
    }

    pub fn read(&mut self, e: &Entry) -> Result<Vec<u8>> {
        if self.open.as_ref().map(|(c, _)| *c) != Some(e.chunk) {
            let f = File::open(self.dir.join(format!("{:08}.bin", e.chunk)))?;
            self.open = Some((e.chunk, f));
        }
        let f = &mut self.open.as_mut().expect("file").1;
        f.seek(SeekFrom::Start(e.off))?;
        let mut v = vec![0u8; e.len as usize];
        f.read_exact(&mut v)?;
        Ok(v)
    }
}

// Ring needs `super::Packet` from the Windows-only clips module.
#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn ring(name: &str, keep: u32) -> Ring {
        Ring::new(std::env::temp_dir().join(format!("lumora-ring-{name}-{}", std::process::id())), keep).unwrap()
    }

    /// Video at 10 fps, a keyframe every `gop` frames, from `from` to `to` seconds.
    fn video(r: &mut Ring, from: i64, to: i64, gop: i64) {
        for i in from * 10..to * 10 {
            r.push(&Packet { video: true, time: i * HNS / 10, dur: HNS / 10, key: i % gop == 0, data: vec![0; 64] }).unwrap();
        }
    }

    fn audio(r: &mut Ring, from: i64, to: i64) {
        for i in from * 50..to * 50 {
            r.push(&Packet { video: false, time: i * HNS / 50, dur: HNS / 50, key: true, data: vec![0; 16] }).unwrap();
        }
    }

    #[test]
    fn pinned_chunk_survives_trim() {
        let mut r = ring("pin", 5);
        video(&mut r, 0, 3, 10);
        let (list, pin) = r.snapshot(0, None).unwrap();
        assert_eq!(list[0].chunk, 0);
        video(&mut r, 3, 30, 10);
        r.trim();
        assert!(r.path(0).exists());
        r.unpin(pin);
        r.trim();
        assert!(!r.path(0).exists());
    }

    #[test]
    fn trim_starts_on_keyframe() {
        let mut r = ring("key", 5);
        video(&mut r, 0, 20, 25);
        r.trim();
        let f = r.index.front().unwrap();
        assert!(f.video && f.key);
        // Newest keyframe at or before the 15 s cutoff.
        assert_eq!(f.time, 15 * HNS);
    }

    #[test]
    fn audio_alone_is_bounded() {
        let mut r = ring("audio", 5);
        video(&mut r, 0, 2, 10);
        audio(&mut r, 0, 120);
        assert!(r.index.iter().filter(|e| !e.video).count() <= 5 * 50 + 1);
        let mut r = ring("noaudio", 5);
        audio(&mut r, 0, 120);
        assert!(r.index.len() <= 10 * 50 + 1);
    }

    #[test]
    fn drop_removes_folder() {
        let r = ring("drop", 5);
        let dir = r.dir();
        assert!(dir.exists());
        drop(r);
        assert!(!dir.exists());
    }
}
