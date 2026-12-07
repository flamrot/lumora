//! Clips: instant replay ("save the last 30 seconds") and manual recording.
//!
//! Everything runs on the GPU that drives the display: Desktop Duplication
//! captures the screen, the D3D11 video processor converts it to NV12, and
//! the GPU's own encoder (AMD AMF, NVIDIA NVENC, Intel Quick Sync, through
//! Media Foundation) compresses it. The replay buffer lives in small files
//! on disk, so memory use stays flat. Saving copies the buffered packets
//! into an MP4 without re-encoding. No FFmpeg, nothing extra to install.

mod audio;
pub mod library;
mod mux;
mod ring;
mod video;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_LITE, MF_VERSION};

use crate::clips_types::{ClipCodec, ClipsConfig, ReplayMode};

const HNS: i64 = 10_000_000;

/// One encoded audio or video packet.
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

struct Manager {
    cfg: Mutex<ClipsConfig>,
    status: Mutex<Status>,
    session: Mutex<Option<(Sender<Cmd>, std::thread::JoinHandle<bool>, ClipsConfig)>>,
    /// Keep a session running for a manual recording even when replay is off.
    force: AtomicBool,
    wake: Mutex<Option<Sender<()>>>,
}

static MGR: OnceLock<Manager> = OnceLock::new();
/// Clips being written right now (across sessions), so quitting waits.
static SAVES_ACTIVE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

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
    lock(&mgr().status).clone()
}

fn set_status(f: impl FnOnce(&mut Status)) {
    f(&mut lock(&mgr().status));
}

/// Where clips are saved.
pub fn folder(cfg: &ClipsConfig) -> PathBuf {
    if let Some(f) = cfg.folder.as_ref().filter(|f| !f.trim().is_empty()) {
        return PathBuf::from(f);
    }
    dirs::video_dir().unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Videos")).join("Lumora")
}

static TEST_MODE: AtomicBool = AtomicBool::new(false);

fn replay_root() -> PathBuf {
    if TEST_MODE.load(Ordering::Relaxed) {
        return std::env::temp_dir().join("lumora-clip-test");
    }
    dirs::data_local_dir().unwrap_or_else(std::env::temp_dir).join("Lumora").join("replay")
}

/// Apply settings (called whenever the config changes). Starts the watcher
/// and hotkeys the first time.
pub fn apply(cfg: &ClipsConfig) {
    let cfg = &cfg.clamped();
    let m = mgr();
    *lock(&m.cfg) = cfg.clone();
    audio::GAME_ON.store(cfg.game_audio, Ordering::SeqCst);
    audio::MIC_ON.store(cfg.mic, Ordering::SeqCst);
    let mut wake = lock(&m.wake);
    if let Some(w) = wake.as_ref() {
        let _ = w.send(());
        return;
    }
    let (tx, rx) = channel();
    *wake = Some(tx);
    drop(wake);
    let _ = std::fs::remove_dir_all(replay_root());
    std::thread::Builder::new().name("clips".into()).spawn(move || watch(rx)).ok();
    spawn_hotkeys();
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
        // Start a session just for this recording.
        m.force.store(true, Ordering::SeqCst);
        set_status(|s| s.recording_since = Some(Instant::now()));
        if let Some(w) = lock(&m.wake).as_ref() {
            let _ = w.send(());
        }
    }
}

/// Stop everything (app quitting). Waits for clips being saved.
pub fn shutdown(timeout: Duration) {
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
        || a.output_device != b.output_device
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
        // In games: keep running while the game is still open (alt-tab
        // keeps the buffer), stop once it has exited.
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
        // A different game came to the front (maybe on another monitor):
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
            Some((_, _, running_cfg)) if !want && !recording => {
                let _ = running_cfg;
                drop(session);
                stop_session(Duration::from_secs(10));
            }
            Some((_, _, running_cfg)) if needs_restart(running_cfg, &cfg) && !recording => {
                drop(session);
                stop_session(Duration::from_secs(10));
            }
            None if want && !finished && (!backoff || m.force.load(Ordering::SeqCst)) => {
                let (tx, crx) = channel();
                let force_record = m.force.load(Ordering::SeqCst);
                let c = cfg.clone();
                let h = std::thread::Builder::new()
                    .name("clips-capture".into())
                    .spawn(move || session_thread(c, crx, force_record));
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
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW};
    let mut name = String::new();
    if crate::gaming::fullscreen_app_in_front() {
        unsafe {
            let mut buf = [0u16; 128];
            let n = GetWindowTextW(GetForegroundWindow(), buf.as_mut_ptr(), buf.len() as i32);
            name = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
        }
        if name.trim().is_empty() || name.len() > 48 {
            name = crate::gaming::foreground_game_exe().map(|e| crate::profiles::display_name(&e)).unwrap_or_default();
        }
    }
    let clean: String = name.chars().filter(|c| !r#"<>:"/\|?*"#.contains(*c) && !c.is_control()).collect();
    let clean = clean.trim().trim_end_matches('.').to_string();
    if clean.is_empty() {
        "Desktop".into()
    } else {
        clean
    }
}

/// Fullscreen apps that aren't games (fullscreen video).
pub(crate) const NOT_GAMES: &[&str] = &[
    "chrome.exe", "msedge.exe", "firefox.exe", "opera.exe", "opera_gx.exe", "brave.exe", "vivaldi.exe",
    "vlc.exe", "mpc-hc64.exe", "mpc-be64.exe", "mpv.exe", "potplayermini64.exe", "wmplayer.exe",
    "video.ui.exe", "microsoft.media.player.exe", "applicationframehost.exe", "powerpnt.exe",
];

fn timestamp() -> String {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        let t: windows_sys::Win32::Foundation::SYSTEMTIME = t;
        format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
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
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);
    }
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
            s.error = Some(short_error(&e));
        }
    });
    unsafe {
        let _ = MFShutdown();
    }
    ok
}

fn short_error(e: &anyhow::Error) -> String {
    let s = format!("{e}");
    if s.contains("No hardware video encoder") {
        s
    } else {
        format!("Capture failed: {s}")
    }
}

struct SaveJob {
    entries: Vec<ring::Entry>,
    pin: u64,
    path: PathBuf,
    video_type: Vec<u8>,
    audio_type: Option<Vec<u8>>,
    recording: bool,
}

fn run_session(cfg: &ClipsConfig, rx: &Receiver<Cmd>, record_now: bool) -> Result<()> {
    // Capture the monitor the game is on (or the primary one).
    let monitor = unsafe {
        use windows_sys::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTOPRIMARY};
        use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        if crate::gaming::fullscreen_app_in_front() {
            MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY) as isize
        } else {
            0
        }
    };
    let display = video::find_display(monitor)?;
    let (w, h) = cfg.output_size(display.width, display.height);
    let mut cap = video::Capture::new(&display, w, h, cfg.fps)?;
    let vcfg = video::VideoConfig { fps: cfg.fps, width: w, height: h, bitrate_kbps: cfg.bitrate_kbps(w, h), hevc: cfg.codec == ClipCodec::Hevc };
    let mut enc = video::Encoder::new(&cap.device, display.luid, &vcfg)?;

    let dir = replay_root().join(format!("{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()));
    // Keep a little more than one clip, so a clip can start on a keyframe.
    let ring = Arc::new(Mutex::new(ring::Ring::new(dir, cfg.seconds + 4)?));
    let start = Instant::now();

    // Audio on its own thread, writing into the same buffer.
    let stop_audio = Arc::new(AtomicBool::new(false));
    let audio_type: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
    let audio_thread = if cfg.game_audio || cfg.mic {
        let (ring, stop, at) = (ring.clone(), stop_audio.clone(), audio_type.clone());
        let opts = audio::AudioOptions {
            game: cfg.game_audio,
            mic: cfg.mic,
            sound: cfg.sound.clone(),
            output_device: cfg.output_device.clone(),
            mic_device: cfg.mic_device.clone(),
        };
        std::thread::Builder::new()
            .name("clips-audio".into())
            .spawn(move || {
                audio::run(opts, start, stop, at, |pkts| {
                    let mut r = lock(&ring);
                    for p in &pkts {
                        if let Err(e) = r.push(p) {
                            crate::log::line(&format!("clips: buffer write failed: {e}"));
                        }
                    }
                })
            })
            .ok()
    } else {
        None
    };

    set_status(|s| {
        s.running = true;
        s.starting = false;
        s.encoder = format!("{} {}", enc.name, if enc.hevc { "HEVC" } else { "H.264" });
        s.width = w;
        s.height = h;
        s.error = None;
    });

    let frame = Duration::from_nanos(1_000_000_000 / cfg.fps as u64);
    let mut last_index: i64 = -1;
    let mut packets = Vec::new();
    let mut video_type: Option<Vec<u8>> = None;
    let mut record_from: Option<i64> = None;
    let mut reopen_at: Option<Instant> = None;
    let mut last_stats = Instant::now();
    let mut frames_sent = 0u32;
    let mut last_disk_check = Instant::now();
    let (done_tx, done_rx) = channel::<()>();
    let mut saving = 0u32;
    let mut pending = Vec::new();

    if record_now {
        record_from = Some(0);
        lock(&ring).hold_from = Some(0);
        set_status(|s| s.recording_since = Some(Instant::now()));
    }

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
        // Start saves once the stream type is known.
        if let Some(vt) = video_type.clone() {
            for (from, recording) in pending.drain(..) {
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
                    continue;
                }
                let job = SaveJob {
                    entries,
                    pin,
                    path: clip_path(cfg, &game_name()),
                    video_type: vt.clone(),
                    audio_type: lock(&audio_type).clone(),
                    recording,
                };
                saving += 1;
                set_status(|s| s.saving = saving);
                let (ring, done) = (ring.clone(), done_tx.clone());
                std::thread::Builder::new().name("clips-save".into()).spawn(move || save(job, ring, done)).ok();
            }
        }
        while done_rx.try_recv().is_ok() {
            saving = saving.saturating_sub(1);
            set_status(|s| s.saving = saving);
        }

        // Wait for the next frame time, picking up screen changes meanwhile.
        let index = (start.elapsed().as_nanos() / frame.as_nanos()) as i64;
        let next = start + frame * (index as u32 + 1);
        loop {
            let left = next.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            if cap.is_open() {
                if cap.grab(left.as_millis().max(1) as u32).is_err() {
                    reopen_at = Some(Instant::now() + Duration::from_millis(200));
                }
            } else {
                std::thread::sleep(left.min(Duration::from_millis(5)));
                if reopen_at.is_some_and(|t| Instant::now() >= t) {
                    match cap.reopen() {
                        Ok(()) => reopen_at = None,
                        Err(_) => reopen_at = Some(Instant::now() + Duration::from_millis(250)),
                    }
                }
            }
        }
        let index = (start.elapsed().as_nanos() / frame.as_nanos()) as i64;
        // Display lost (unplugged, secure desktop): don't fill the buffer with
        // a frozen image; resume once frames arrive again.
        let lost = reopen_at.is_some() && !cap.is_open();
        if index != last_index && !lost {
            last_index = index;
            enc.pump(&mut packets)?;
            if enc.wants_input() {
                if let Some((sample, tex)) = enc.next_surface() {
                    cap.convert_into(&tex)?;
                    enc.submit(&sample, index)?;
                    frames_sent += 1;
                }
            }
        }
        enc.pump(&mut packets)?;
        if !packets.is_empty() {
            let mut r = lock(&ring);
            for p in packets.drain(..) {
                if video_type.is_none() && p.video && p.key {
                    video_type = Some(mux::type_to_blob(&enc.mux_type(Some(&p.data))?)?);
                }
                r.push(&p)?;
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
        if record_from.is_none() && last_disk_check.elapsed() > Duration::from_secs(10) {
            last_disk_check = Instant::now();
            if free_space(&replay_root()) < 1024 * 1024 * 1024 {
                return Err(anyhow!("Disk almost full: replay stopped"));
            }
        }
        if record_from.is_some() && last_disk_check.elapsed() > Duration::from_secs(10) {
            last_disk_check = Instant::now();
            // The buffer and the finished MP4 both need room (maybe on two drives).
            let held = lock(&ring).bytes;
            let need = 2 * 1024 * 1024 * 1024 + held;
            if free_space(&folder(cfg)) < need || free_space(&replay_root()) < need {
                crate::toast::show("Disk almost full: recording stopped", (255, 170, 60));
                if let Some(from) = record_from.take() {
                    pending.push((from, true));
                }
                set_status(|s| s.recording_since = None);
            }
        }
    })();

    // A capture error mid-recording still saves what was recorded.
    if let Some(from) = record_from.take() {
        pending.push((from, true));
    }
    // Finish: save what was asked for, wait for saves, release everything.
    if let Some(vt) = video_type.clone() {
        for (from, recording) in pending.drain(..) {
            if let Ok((entries, pin)) = lock(&ring).snapshot(from, None) {
                if entries.is_empty() {
                    continue;
                }
                let job = SaveJob { entries, pin, path: clip_path(cfg, &game_name()), video_type: vt.clone(), audio_type: lock(&audio_type).clone(), recording };
                saving += 1;
                let (ring, done) = (ring.clone(), done_tx.clone());
                std::thread::Builder::new().name("clips-save".into()).spawn(move || save(job, ring, done)).ok();
            }
        }
    }
    stop_audio.store(true, Ordering::SeqCst);
    if let Some(h) = audio_thread {
        let _ = h.join();
    }
    enc.shutdown();
    drop(cap);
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
    save_inner(job, ring, done);
    SAVES_ACTIVE.fetch_sub(1, Ordering::SeqCst);
}

fn save_inner(job: SaveJob, ring: Arc<Mutex<ring::Ring>>, done: Sender<()>) {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);
    }
    let dir = lock(&ring).dir();
    let part = job.path.with_extension("mp4.part");
    let r = (|| -> Result<f64> {
        std::fs::create_dir_all(job.path.parent().ok_or_else(|| anyhow!("bad folder"))?)?;
        let mut reader = ring::Reader::new(dir);
        let secs = mux::write_mp4(&part, &job.entries, &mut reader, &job.video_type, job.audio_type.as_deref())?;
        std::fs::rename(&part, &job.path)?;
        Ok(secs)
    })();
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
            let _ = std::fs::remove_file(&part);
            crate::log::line(&format!("clips: save failed: {e:#}"));
            crate::toast::show("Clip could not be saved", (255, 90, 90));
            set_status(|s| s.error = Some(format!("Saving failed: {e}")));
        }
    }
    unsafe {
        let _ = MFShutdown();
    }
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

fn free_space(dir: &std::path::Path) -> u64 {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let _ = std::fs::create_dir_all(dir);
    let w: Vec<u16> = dir.as_os_str().encode_wide_z();
    let mut free = 0u64;
    unsafe {
        if GetDiskFreeSpaceExW(w.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
            return u64::MAX;
        }
    }
    free
}

trait WideZ {
    fn encode_wide_z(&self) -> Vec<u16>;
}
impl WideZ for std::ffi::OsStr {
    fn encode_wide_z(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain(std::iter::once(0)).collect()
    }
}

/// Ctrl+Shift+F8 saves a clip, Ctrl+Shift+F7 starts/stops recording.
/// (Not F-keys alone: games use those. Ctrl+Shift+F9 is the overlay.)
fn spawn_hotkeys() {
    std::thread::Builder::new()
        .name("clips-hotkeys".into())
        .spawn(|| unsafe {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, VK_F7, VK_F8};
            use windows_sys::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};
            let mods = MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT;
            let a = RegisterHotKey(std::ptr::null_mut(), 1, mods, VK_F8 as u32) != 0;
            let b = RegisterHotKey(std::ptr::null_mut(), 2, mods, VK_F7 as u32) != 0;
            set_status(|s| s.hotkeys_ok = a && b);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if msg.message == WM_HOTKEY {
                    match msg.wParam {
                        1 => save_clip(),
                        2 => toggle_record(),
                        _ => {}
                    }
                }
            }
        })
        .ok();
}

/// Development check: record `secs` seconds and save it (`lumora --clip-test`).
pub fn self_test(secs: u64, hevc: bool, sound: crate::clips_types::SoundSource) -> Result<PathBuf> {
    TEST_MODE.store(true, Ordering::Relaxed);
    let codec = if hevc { ClipCodec::Hevc } else { ClipCodec::H264 };
    let cfg = ClipsConfig { mode: ReplayMode::Always, codec, sound, ..Default::default() };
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
    {
        let mut c = lock(&mgr().cfg);
        c.seconds = secs as u32;
    }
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
