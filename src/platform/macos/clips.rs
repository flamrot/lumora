//! Clips on macOS: instant replay ("save the last 30 seconds") and manual
//! recording.
//!
//! ScreenCaptureKit captures the screen and the sound, VideoToolbox encodes
//! the frames on the Mac's media engine (H.264 or HEVC), and the encoded
//! packets go into small chunk files on disk (the same replay buffer as on
//! Windows), so memory use stays flat. Saving copies the buffered video into
//! an MP4 without re-encoding it (AVAssetWriter); the sound is kept as plain
//! PCM in the buffer and compressed to AAC while the clip is written.

#[path = "clips_capture.rs"]
mod capture;
#[path = "clips_library.rs"]
pub mod library;
#[path = "clips_mux.rs"]
mod mux;
#[path = "../../clips/ring.rs"]
mod ring;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use global_hotkey::hotkey::Code;

use crate::clips_types::{ClipCodec, ClipsConfig, ReplayMode, SoundSource};

/// Times in the replay buffer are in 100 ns units (as on Windows).
const HNS: i64 = 10_000_000;

/// One encoded video packet or one piece of PCM sound.
pub struct Packet {
    pub video: bool,
    pub time: i64,
    pub dur: i64,
    pub key: bool,
    pub data: Vec<u8>,
}

/// What the Clips tab shows.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub running: bool,
    pub starting: bool,
    pub encoder: String,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub buffered: f32,
    pub recording_since: Option<Instant>,
    pub saving: u32,
    pub error: Option<String>,
    pub last_clip: Option<PathBuf>,
    pub hotkeys_ok: bool,
    /// Bumped whenever a clip is saved or deleted (the list reloads).
    pub library_rev: u64,
}

enum Cmd {
    Save(u32),
    Record,
    Stop,
}

type Session = (Sender<Cmd>, std::thread::JoinHandle<bool>, ClipsConfig);

struct Manager {
    cfg: Mutex<ClipsConfig>,
    status: Mutex<Status>,
    session: Mutex<Option<Session>>,
    /// Keep a session running for a manual recording even when replay is off.
    force: AtomicBool,
    wake: Mutex<Option<Sender<()>>>,
}

static MGR: OnceLock<Manager> = OnceLock::new();
/// Clips being written right now (across sessions), so quitting waits.
static SAVES_ACTIVE: AtomicU32 = AtomicU32::new(0);
static SAVE_KEY_OK: AtomicBool = AtomicBool::new(false);
static RECORD_KEY_OK: AtomicBool = AtomicBool::new(false);

const PERMISSION: &str = "Allow Lumora in System Settings › Privacy & Security › Screen & System Audio Recording, then turn clips on again.";

fn mgr() -> &'static Manager {
    MGR.get_or_init(|| Manager {
        cfg: Mutex::new(ClipsConfig::default()),
        status: Mutex::new(Status::default()),
        session: Mutex::new(None),
        force: AtomicBool::new(false),
        wake: Mutex::new(None),
    })
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn status() -> Status {
    let mut s = lock(&mgr().status).clone();
    s.hotkeys_ok = SAVE_KEY_OK.load(Ordering::SeqCst) && RECORD_KEY_OK.load(Ordering::SeqCst);
    s
}

fn set_status(f: impl FnOnce(&mut Status)) {
    f(&mut lock(&mgr().status));
}

/// Where clips are saved (~/Movies/Lumora by default).
pub fn folder(cfg: &ClipsConfig) -> PathBuf {
    if let Some(f) = cfg.folder.as_ref().filter(|f| !f.trim().is_empty()) {
        return PathBuf::from(f);
    }
    dirs::video_dir().unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Movies")).join("Lumora")
}

static TEST_MODE: AtomicBool = AtomicBool::new(false);

fn replay_root() -> PathBuf {
    if TEST_MODE.load(Ordering::Relaxed) {
        return std::env::temp_dir().join("lumora-clip-test");
    }
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("Lumora").join("replay")
}

/// Ask for Screen Recording permission (shows the system prompt once).
/// Only on a user action, never at app start.
fn request_permission() {
    if !capture::screen_access() {
        std::thread::spawn(capture::request_screen_access);
    }
}

/// Apply settings (called whenever the config changes). Starts the watcher
/// and hotkeys the first time.
pub fn apply(cfg: &ClipsConfig) {
    let cfg = &cfg.clamped();
    let m = mgr();
    let was_off = std::mem::replace(&mut *lock(&m.cfg), cfg.clone()).mode == ReplayMode::Off;
    let mut wake = lock(&m.wake);
    if let Some(w) = wake.as_ref() {
        // The user just turned the replay on.
        if was_off && cfg.mode != ReplayMode::Off {
            request_permission();
        }
        let _ = w.send(());
        return;
    }
    let (tx, rx) = channel();
    *wake = Some(tx);
    drop(wake);
    let _ = std::fs::remove_dir_all(replay_root());
    std::thread::Builder::new().name("clips".into()).spawn(move || watch(rx)).ok();
    // Ctrl+Shift+F8 saves a clip, Ctrl+Shift+F7 starts/stops recording.
    use crate::platform::macos::hotkeys::{ctrl_shift, register};
    register(ctrl_shift(Code::F8), &SAVE_KEY_OK, save_clip);
    register(ctrl_shift(Code::F7), &RECORD_KEY_OK, toggle_record);
}

/// Save the last N seconds (hotkey or button).
pub fn save_clip() {
    let secs = lock(&mgr().cfg).seconds;
    let sent = lock(&mgr().session).as_ref().is_some_and(|(tx, _, _)| tx.send(Cmd::Save(secs)).is_ok());
    if !sent {
        crate::toast::show("Replay is off", (255, 255, 255));
    }
}

/// Start or stop a manual recording.
pub fn toggle_record() {
    let m = mgr();
    let running = lock(&m.session).as_ref().is_some_and(|(tx, _, _)| tx.send(Cmd::Record).is_ok());
    if !running {
        if m.force.swap(false, Ordering::SeqCst) {
            // Pressed again before the capture started: cancel.
            set_status(|s| s.recording_since = None);
            return;
        }
        request_permission();
        // Start a session just for this recording.
        m.force.store(true, Ordering::SeqCst);
        set_status(|s| s.recording_since = Some(Instant::now()));
        if let Some(w) = lock(&m.wake).as_ref() {
            let _ = w.send(());
        }
    }
}

/// Set first thing in `shutdown`, so the watch loop starts no new capture.
static QUITTING: AtomicBool = AtomicBool::new(false);

/// Stop everything (app quitting). Waits for clips being saved.
pub fn shutdown(timeout: Duration) {
    QUITTING.store(true, Ordering::SeqCst);
    let m = mgr();
    m.force.store(false, Ordering::SeqCst);
    *lock(&m.wake) = None;
    let s = status();
    // Never cut off a clip that is still being written.
    let timeout = if s.saving > 0 || s.recording_since.is_some() { timeout.max(Duration::from_secs(60)) } else { timeout };
    stop_session(timeout);
    let until = Instant::now() + Duration::from_secs(60);
    while SAVES_ACTIVE.load(Ordering::SeqCst) > 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn stop_session(timeout: Duration) {
    let s = lock(&mgr().session).take();
    if let Some((tx, h, _)) = s {
        let _ = tx.send(Cmd::Stop);
        let until = Instant::now() + timeout;
        while !h.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Does this setting change need a new capture session?
fn needs_restart(a: &ClipsConfig, b: &ClipsConfig) -> bool {
    a.fps != b.fps
        || a.quality != b.quality
        || a.resolution != b.resolution
        || a.codec != b.codec
        || a.game_audio != b.game_audio
        || a.mic != b.mic
        || a.sound != b.sound
        || a.mic_device != b.mic_device
}

/// Decides when the replay buffer runs.
fn watch(rx: Receiver<()>) {
    let mut game: Option<String> = None;
    let mut session_game: Option<String> = None;
    let mut last_game_seen = Instant::now();
    // Last failed start: no retry until the settings change or 30 s pass.
    let mut failed: Option<(Instant, ClipsConfig)> = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(1500)) {
            Ok(()) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let m = mgr();
        let cfg = lock(&m.cfg).clone();
        let fg = if cfg.mode == ReplayMode::InGames { crate::profiles::foreground().filter(|e| !NOT_GAMES.contains(&e.as_str())) } else { None };
        if let Some(exe) = fg {
            game = Some(exe);
            last_game_seen = Instant::now();
        }
        // In games: keep running while the game is still open (switching
        // apps keeps the buffer), stop once it has quit.
        if let Some(exe) = game.clone() {
            if last_game_seen.elapsed() > Duration::from_secs(3) && !crate::gaming::process_running(&exe) {
                game = None;
            }
        }
        let want = match cfg.mode {
            ReplayMode::Off => false,
            ReplayMode::Always => true,
            ReplayMode::InGames => game.is_some(),
        } || m.force.load(Ordering::SeqCst);

        let mut session = lock(&m.session);
        // A different game came to the front (maybe on another display):
        // start over so the right screen is captured.
        if session.is_some() && cfg.mode == ReplayMode::InGames && game.is_some() && session_game.is_some() && game != session_game && status().recording_since.is_none() {
            drop(session);
            stop_session(Duration::from_secs(10));
            session = lock(&m.session);
        }
        let finished = session.as_ref().is_some_and(|(_, h, _)| h.is_finished());
        if finished {
            if let Some((_, h, c)) = session.take() {
                failed = (!h.join().unwrap_or(false)).then(|| (Instant::now(), c));
            }
            m.force.store(false, Ordering::SeqCst);
        }
        // New settings: forget the failure (and its message) and try again.
        if failed.as_ref().is_some_and(|(_, c)| *c != cfg) {
            failed = None;
            set_status(|s| s.error = None);
        }
        let backoff = failed.as_ref().is_some_and(|(t, _)| t.elapsed() < Duration::from_secs(30));
        let recording = status().recording_since.is_some();
        // A recording started with replay off has ended: let the session go.
        if session.is_some() && !recording {
            m.force.store(false, Ordering::SeqCst);
        }
        let want = want && (cfg.mode != ReplayMode::Off || m.force.load(Ordering::SeqCst) || recording);
        match session.as_ref() {
            Some(_) if !want && !recording => {
                drop(session);
                stop_session(Duration::from_secs(10));
            }
            Some((_, _, running_cfg)) if needs_restart(running_cfg, &cfg) && !recording => {
                drop(session);
                stop_session(Duration::from_secs(10));
            }
            None if want && !finished && (!backoff || m.force.load(Ordering::SeqCst)) && !QUITTING.load(Ordering::SeqCst) => {
                let (tx, crx) = channel();
                let force_record = m.force.load(Ordering::SeqCst);
                let c = cfg.clone();
                let h = std::thread::Builder::new().name("clips-capture".into()).spawn(move || session_thread(c, crx, force_record));
                if let Ok(h) = h {
                    *session = Some((tx, h, cfg));
                    session_game = game.clone();
                }
            }
            _ => {}
        }
    }
}

/// A readable name for the game in front, safe for a file name.
fn game_name() -> String {
    let name = if crate::gaming::fullscreen_app_in_front() {
        crate::gaming::foreground_game_exe().map(|e| crate::profiles::display_name(&e)).unwrap_or_default()
    } else {
        String::new()
    };
    let clean: String = name.chars().filter(|c| !r#"<>:"/\|?*"#.contains(*c) && !c.is_control()).collect();
    let clean = clean.trim().trim_start_matches('.').trim_end_matches('.').to_string();
    if clean.is_empty() || clean.len() > 48 {
        "Desktop".into()
    } else {
        clean
    }
}

/// Fullscreen apps that aren't games (browsers and video players).
const NOT_GAMES: &[&str] = &[
    "safari", "google chrome", "firefox", "microsoft edge", "brave browser", "arc", "opera", "vivaldi", "quicktime player", "tv", "vlc",
    "iina", "infuse", "keynote", "microsoft powerpoint", "zoom.us", "facetime",
];

fn timestamp() -> String {
    unsafe {
        let now: libc::time_t = libc::time(std::ptr::null_mut());
        let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
        if libc::localtime_r(&now, tm.as_mut_ptr()).is_null() {
            return "0000-00-00 00-00-00".into();
        }
        let t = tm.assume_init();
        format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday, t.tm_hour, t.tm_min, t.tm_sec)
    }
}

fn clip_path(cfg: &ClipsConfig, game: &str) -> PathBuf {
    let dir = folder(cfg);
    let base = format!("{game} {}", timestamp());
    let mut p = dir.join(format!("{base}.mp4"));
    let mut n = 2;
    // Reserve the name now (an empty .part file), so two saves in the same
    // second never pick the same file.
    let _ = std::fs::create_dir_all(&dir);
    loop {
        let part = p.with_extension("mp4.part");
        if !p.exists() && std::fs::OpenOptions::new().write(true).create_new(true).open(&part).is_ok() {
            return p;
        }
        p = dir.join(format!("{base} ({n}).mp4"));
        n += 1;
        if n > 999 {
            return p;
        }
    }
}

/// Returns false if the session failed.
fn session_thread(cfg: ClipsConfig, rx: Receiver<Cmd>, record_now: bool) -> bool {
    // The old error stays visible until a session actually runs.
    set_status(|s| s.starting = true);
    let r = run_session(&cfg, &rx, record_now);
    if let Err(e) = &r {
        crate::log::line(&format!("clips: {e:#}"));
    }
    let ok = r.is_ok();
    set_status(|s| {
        s.running = false;
        s.starting = false;
        s.fps = 0.0;
        s.buffered = 0.0;
        s.recording_since = None;
        if let Err(e) = r {
            let e = e.to_string();
            s.error = Some(if e == PERMISSION { e } else { format!("Capture failed: {e}") });
        }
    });
    ok
}

struct SaveJob {
    entries: Vec<ring::Entry>,
    pin: u64,
    path: PathBuf,
    video: capture::Format,
    recording: bool,
}

fn run_session(cfg: &ClipsConfig, rx: &Receiver<Cmd>, record_now: bool) -> Result<()> {
    // Checking never prompts; the prompt only comes from a user action.
    if !capture::screen_access() {
        return Err(anyhow!(PERMISSION));
    }
    let dir = replay_root().join(format!("{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()));
    // Keep a little more than one clip, so a clip can start on a keyframe.
    let ring = Arc::new(Mutex::new(ring::Ring::new(dir, cfg.seconds + 4)?));
    let cap = capture::Capture::start(cfg, ring.clone())?;
    let (w, h) = (cap.width, cap.height);
    let hevc = cfg.codec == ClipCodec::Hevc;
    let enc = capture::Encoder::new(w, h, cfg.fps, cfg.bitrate_kbps(w, h), hevc, ring.clone())?;
    let start = cap.start;

    set_status(|s| {
        s.running = true;
        s.starting = false;
        s.encoder = format!("VideoToolbox{} {}", if enc.hardware { "" } else { " (software)" }, if hevc { "HEVC" } else { "H.264" });
        s.width = w;
        s.height = h;
        s.error = None;
    });

    let frame = Duration::from_nanos(1_000_000_000 / cfg.fps as u64);
    let frame_hns = HNS / cfg.fps as i64;
    let mut last_index: i64 = -1;
    let mut record_from: Option<i64> = None;
    let mut last_stats = Instant::now();
    let mut frames_sent = 0u32;
    let mut last_disk_check = Instant::now();
    let (done_tx, done_rx) = channel::<()>();
    let mut saving = 0u32;
    let mut pending: Vec<(i64, bool)> = Vec::new();

    if record_now {
        record_from = Some(0);
        lock(&ring).hold_from = Some(0);
        set_status(|s| s.recording_since = Some(Instant::now()));
    }

    let spawn_save = |from: i64, recording: bool, record_from: Option<i64>, saving: &mut u32| -> Result<()> {
        let Some(video) = enc.format() else { return Ok(()) };
        let (entries, pin) = lock(&ring).snapshot(from, None)?;
        if recording {
            // Release only this recording's hold (a new one may have started).
            let mut r = lock(&ring);
            if r.hold_from == Some(from) {
                r.hold_from = record_from;
            }
        }
        if entries.is_empty() {
            lock(&ring).unpin(pin);
            return Ok(());
        }
        let job = SaveJob { entries, pin, path: clip_path(cfg, &game_name()), video, recording };
        *saving += 1;
        set_status(|s| s.saving = *saving);
        let (ring, done) = (ring.clone(), done_tx.clone());
        std::thread::Builder::new().name("clips-save".into()).spawn(move || save(job, ring, done))?;
        Ok(())
    };

    let result: Result<()> = (|| loop {
        // Commands.
        loop {
            match rx.try_recv() {
                Ok(Cmd::Stop) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if let Some(from) = record_from.take() {
                        pending.push((from, true));
                    }
                    return Ok(());
                }
                Ok(Cmd::Save(secs)) => {
                    let end = lock(&ring).end_time().unwrap_or(0);
                    pending.push(((end - secs as i64 * HNS).max(0), false));
                }
                Ok(Cmd::Record) => match record_from.take() {
                    Some(from) => {
                        pending.push((from, true));
                        set_status(|s| s.recording_since = None);
                    }
                    None => {
                        let now = lock(&ring).end_time().unwrap_or(0);
                        record_from = Some(now);
                        lock(&ring).hold_from = Some(now);
                        set_status(|s| s.recording_since = Some(Instant::now()));
                        crate::toast::show("Recording", (255, 70, 70));
                    }
                },
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
            }
        }
        // Start saves once the stream format is known.
        if enc.format().is_some() {
            for (from, recording) in std::mem::take(&mut pending) {
                spawn_save(from, recording, record_from, &mut saving)?;
            }
        }
        while done_rx.try_recv().is_ok() {
            saving = saving.saturating_sub(1);
            set_status(|s| s.saving = saving);
        }
        if let Some(e) = cap.stopped() {
            return Err(anyhow!("the screen capture stopped: {e}"));
        }

        // Encode the newest picture at a steady frame rate (ScreenCaptureKit
        // only sends a frame when the screen changes).
        let index = (start.elapsed().as_nanos() / frame.as_nanos()) as i64;
        let next = start + frame * (index as u32 + 1);
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        let index = (start.elapsed().as_nanos() / frame.as_nanos()) as i64;
        if index != last_index {
            last_index = index;
            if let Some(img) = cap.latest() {
                enc.encode(&img, index * frame_hns, frame_hns)?;
                frames_sent += 1;
            }
        }

        if last_stats.elapsed() >= Duration::from_secs(1) {
            let secs = last_stats.elapsed().as_secs_f32();
            last_stats = Instant::now();
            let mut r = lock(&ring);
            // The clip length may have changed in the meantime.
            r.set_keep(lock(&mgr().cfg).seconds + 4);
            r.trim();
            let buffered = r.seconds() as f32;
            drop(r);
            let fps = frames_sent as f32 / secs;
            frames_sent = 0;
            set_status(|s| {
                s.fps = fps;
                s.buffered = buffered;
            });
        }
        // Long recordings: stop before the disk fills up.
        if last_disk_check.elapsed() > Duration::from_secs(10) {
            last_disk_check = Instant::now();
            if record_from.is_none() {
                if free_space(&replay_root()) < 1024 * 1024 * 1024 {
                    return Err(anyhow!("Disk almost full: replay stopped"));
                }
            } else {
                // The buffer and the finished MP4 both need room (maybe on two drives).
                let need = 2 * 1024 * 1024 * 1024 + lock(&ring).bytes;
                if free_space(&folder(cfg)) < need || free_space(&replay_root()) < need {
                    crate::toast::show("Disk almost full: recording stopped", (255, 170, 60));
                    if let Some(from) = record_from.take() {
                        pending.push((from, true));
                    }
                    set_status(|s| s.recording_since = None);
                }
            }
        }
    })();

    // Finish: stop the capture, let the encoder hand over its last frames,
    // then save what was asked for (a capture error mid-recording still
    // saves what was recorded).
    cap.stop();
    enc.finish();
    if let Some(from) = record_from.take() {
        pending.push((from, true));
    }
    for (from, recording) in pending.drain(..) {
        if let Err(e) = spawn_save(from, recording, None, &mut saving) {
            crate::log::line(&format!("clips: save not started: {e:#}"));
        }
    }
    drop(enc);
    let until = Instant::now() + Duration::from_secs(60);
    while saving > 0 && Instant::now() < until {
        if done_rx.recv_timeout(Duration::from_millis(200)).is_ok() {
            saving -= 1;
        }
    }
    set_status(|s| s.saving = 0);
    // Ring's Drop removes the folder once the last save releases it.
    drop(ring);
    result
}

fn save(job: SaveJob, ring: Arc<Mutex<ring::Ring>>, done: Sender<()>) {
    SAVES_ACTIVE.fetch_add(1, Ordering::SeqCst);
    let dir = lock(&ring).dir();
    // The empty .part file reserves the name (see clip_path) until the clip
    // is in place; the writer works in a file of its own.
    let part = job.path.with_extension("mp4.part");
    let writing = job.path.with_extension("mp4.writing");
    let r = (|| -> Result<f64> {
        let mut reader = ring::Reader::new(dir);
        let secs = mux::write_mp4(&writing, &job.entries, &mut reader, &job.video)?;
        std::fs::rename(&writing, &job.path)?;
        Ok(secs)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&writing);
    }
    // Only now: the name stays reserved until its files are settled.
    let _ = std::fs::remove_file(&part);
    lock(&ring).unpin(job.pin);
    match r {
        Ok(secs) => {
            crate::log::line(&format!("clips: saved {} ({secs:.1} s)", job.path.display()));
            let what = if job.recording { "Recording saved" } else { "Clip saved" };
            crate::toast::show(&format!("{what} · {}", fmt_secs(secs)), (90, 220, 140));
            set_status(|s| {
                s.last_clip = Some(job.path.clone());
                s.library_rev += 1;
            });
        }
        Err(e) => {
            crate::log::line(&format!("clips: save failed: {e:#}"));
            crate::toast::show("Clip could not be saved", (255, 90, 90));
            set_status(|s| s.error = Some(format!("Saving failed: {e}")));
        }
    }
    SAVES_ACTIVE.fetch_sub(1, Ordering::SeqCst);
    let _ = done.send(());
}

pub fn fmt_secs(s: f64) -> String {
    let s = s.round() as u64;
    if s >= 60 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{s} s")
    }
}

fn free_space(dir: &Path) -> u64 {
    use std::os::unix::ffi::OsStrExt;
    let _ = std::fs::create_dir_all(dir);
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else { return u64::MAX };
    let mut st = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    unsafe {
        if libc::statvfs(c.as_ptr(), st.as_mut_ptr()) != 0 {
            return u64::MAX;
        }
        let st = st.assume_init();
        st.f_bavail as u64 * st.f_frsize
    }
}

/// Development check: record `secs` seconds through the replay buffer and
/// save them (`lumora --clip-test`). The buffer and the clip go to the temp
/// folder, not the clip library.
pub fn self_test(secs: u64, hevc: bool, sound: SoundSource) -> Result<PathBuf> {
    TEST_MODE.store(true, Ordering::Relaxed);
    if !capture::screen_access() {
        capture::request_screen_access();
        return Err(anyhow!("{PERMISSION} (asked just now; run the test again once it is allowed)"));
    }
    let codec = if hevc { ClipCodec::Hevc } else { ClipCodec::H264 };
    let out = std::env::temp_dir().join("lumora-clip-test-clips");
    let cfg = ClipsConfig { mode: ReplayMode::Always, codec, sound, folder: Some(out.display().to_string()), ..Default::default() };
    apply(&cfg);
    let until = Instant::now() + Duration::from_secs(20);
    while !status().running && Instant::now() < until {
        if let Some(e) = status().error {
            return Err(anyhow!(e));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_secs(secs));
    let before = status().library_rev;
    lock(&mgr().cfg).seconds = secs as u32;
    save_clip();
    let until = Instant::now() + Duration::from_secs(30);
    while status().library_rev == before && Instant::now() < until {
        if let Some(e) = status().error {
            return Err(anyhow!(e));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let s = status();
    println!("encoder: {} {}x{} fps {:.1} buffered {:.1}s", s.encoder, s.width, s.height, s.fps, s.buffered);
    shutdown(Duration::from_secs(10));
    s.last_clip.ok_or_else(|| anyhow!("no clip saved"))
}
