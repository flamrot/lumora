//! Clip recording on Linux, by driving existing command-line tools.
//!
//! Backends (first usable one wins):
//! - `gpu-screen-recorder`: its own replay buffer (SIGUSR1 saves), works on
//!   X11 and on Wayland (KMS capture). Without it on PATH, its Flathub build,
//!   which on Wayland captures through the desktop's screen-share portal.
//! - `ffmpeg` with `x11grab` (X11 sessions): encodes 1 s MPEG-TS segments
//!   into a small wrapping ring directory; saving concatenates the newest
//!   segments with `-c copy`.
//! - `wf-recorder` piped into `ffmpeg` (wlroots Wayland compositors), same
//!   segment ring.
//!
//! Manual recordings run as a separate process writing a hidden file that is
//! renamed when stopped. Global hotkeys are not implemented (no portal / X11
//! binding crate is available), so the buttons are the only trigger.
//! Other platforms (macOS) report that capture isn't available yet.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use crate::clips_types::{ClipCodec, ClipQuality, ClipResolution, ClipsConfig, ReplayMode};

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
    pub library_rev: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    Gsr,
    X11,
    Wf,
}

struct Tools {
    ffmpeg: bool,
    gsr: bool,
    /// gpu-screen-recorder is the Flathub build (none on PATH).
    gsr_flatpak: bool,
    wf: bool,
    x11grab: bool,
    pulse: bool,
    x264: bool,
    x265: bool,
    screen: Option<(u32, u32)>,
}

struct Replay {
    children: Vec<Child>,
    dir: PathBuf,
    log: PathBuf,
    cfg: ClipsConfig,
    backend: Backend,
    started: Instant,
    encoder: String,
    size: (u32, u32),
}

struct Rec {
    children: Vec<Child>,
    log: PathBuf,
    hidden: PathBuf,
    since: Instant,
}

#[derive(Default)]
struct State {
    cfg: ClipsConfig,
    tools: Option<&'static Tools>,
    replay: Option<Replay>,
    rec: Option<Rec>,
    /// Sticky failure; cleared when settings change.
    err: Option<String>,
    /// The settings the failed (or impossible) start was made with.
    err_cfg: Option<ClipsConfig>,
    transient: Option<(String, Instant)>,
    last_clip: Option<PathBuf>,
    rev: u64,
    saving: u32,
    saving_since: Option<Instant>,
    buffered: (f32, Option<Instant>),
    monitor: bool,
    /// The monitor is starting or stopping a recorder without the lock;
    /// shutdown waits for it so no recorder outlives Lumora.
    busy: bool,
    /// Saves still copying segments out of the replay folder; a new replay
    /// (which empties that folder) waits for them.
    copying: u32,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static TOOLS: OnceLock<Tools> = OnceLock::new();

fn st() -> MutexGuard<'static, State> {
    STATE.get_or_init(|| Mutex::new(State::default())).lock().unwrap_or_else(|p| p.into_inner())
}

pub fn status() -> Status {
    let mut s = st();
    #[cfg(target_os = "linux")]
    let hotkeys_ok = crate::hotkeys::clips_ok();
    #[cfg(not(target_os = "linux"))]
    let hotkeys_ok = false;
    let mut out = Status { hotkeys_ok, library_rev: s.rev, last_clip: s.last_clip.clone(), saving: s.saving, ..Status::default() };
    out.recording_since = s.rec.as_ref().map(|r| r.since);
    if let Some(r) = &s.replay {
        out.running = r.started.elapsed() > Duration::from_millis(1500);
        out.starting = !out.running;
        out.encoder = r.encoder.clone();
        out.width = r.size.0;
        out.height = r.size.1;
        out.fps = r.cfg.fps as f32;
    }
    if s.rec.is_some() {
        out.running = true;
        out.starting = false;
    }
    if let Some((_, until)) = &s.transient {
        if Instant::now() > *until {
            s.transient = None;
        }
    }
    out.error = s.transient.as_ref().map(|t| t.0.clone()).or_else(|| s.err.clone());
    if out.running {
        let stale = s.buffered.1.map_or(true, |t| t.elapsed() > Duration::from_millis(900));
        if stale {
            let b = match &s.replay {
                Some(r) if r.backend != Backend::Gsr => {
                    let n = segments(&r.dir).len() as f32;
                    n.min(r.cfg.seconds as f32)
                }
                Some(r) => r.started.elapsed().as_secs_f32().min(r.cfg.seconds as f32),
                None => 0.0,
            };
            s.buffered = (b, Some(Instant::now()));
        }
        out.buffered = s.buffered.0;
    }
    out
}

/// Where clips are saved.
pub fn folder(cfg: &ClipsConfig) -> PathBuf {
    if let Some(f) = cfg.folder.as_ref().filter(|f| !f.trim().is_empty()) {
        return PathBuf::from(f);
    }
    dirs::video_dir().unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Videos")).join("Lumora")
}

pub fn fmt_secs(s: f64) -> String {
    let s = s.round() as u64;
    if s >= 60 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{s} s")
    }
}

fn replay_root() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(std::env::temp_dir).join("Lumora").join("replay")
}

/// Work folders of clip saves. Apart from the replay folder, which a restart
/// of the replay deletes while a save may still be reading its copies.
fn saves_root() -> PathBuf {
    replay_root().with_file_name("saves")
}

/// Remove the save work folders ("save-N") and nothing else: whatever else
/// might be in that folder isn't ours.
fn clear_saves() {
    let root = saves_root();
    for e in fs::read_dir(&root).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with("save-") {
            let _ = fs::remove_dir_all(e.path());
        }
    }
    let _ = fs::remove_dir(&root);
}

/// The replay should run: always, or in games while one runs.
fn wanted(cfg: &ClipsConfig, in_game: bool) -> bool {
    match cfg.mode {
        ReplayMode::Off => false,
        ReplayMode::InGames => in_game,
        ReplayMode::Always => true,
    }
}

/// Settings that need a restart of the capture process when they change.
fn key(cfg: &ClipsConfig) -> ClipsConfig {
    let mut k = cfg.clone();
    k.mode = ReplayMode::Always;
    k.sound = Default::default();
    k
}

pub fn apply(cfg: &ClipsConfig) {
    let cfg = &cfg.clamped();
    let mut s = st();
    s.cfg = cfg.clone();
    if s.err_cfg.as_ref().is_some_and(|e| key(e) != key(cfg) || e.mode != cfg.mode) {
        s.err = None;
        s.err_cfg = None;
    }
    if !s.monitor {
        s.monitor = true;
        let _ = fs::remove_dir_all(replay_root());
        clear_saves();
        std::thread::Builder::new().name("clips".into()).spawn(monitor).ok();
    }
}

fn monitor() {
    loop {
        // Game detection reads /proc, so it runs without the lock.
        let in_games = st().cfg.mode == ReplayMode::InGames;
        let in_game = in_games && crate::profiles::foreground().is_some();
        // finish_recording locks the state itself, so run it after the guard is gone.
        let work = {
            let mut s = st();
            tick(&mut s, in_game)
        };
        // Slow work (stopping and starting recorders) happens without the lock,
        // so the UI's status() never waits on it.
        if let Some(r) = work.finished {
            finish_recording(r, Duration::from_secs(5), true);
        }
        if let Some(children) = work.stop {
            stop_children(children, Duration::from_secs(3));
        }
        if let Some(cfg) = work.start {
            let res = start_replay(&cfg);
            let mut s = st();
            match res {
                Ok(r) if wanted(&s.cfg, in_game) && key(&s.cfg) == key(&cfg) => {
                    s.err = None;
                    s.replay = Some(r);
                }
                Ok(r) => {
                    // Settings changed (or Lumora is quitting) while it was
                    // starting: stop it; the next tick sorts out the rest.
                    drop(s);
                    stop_children(r.children, Duration::from_secs(3));
                }
                Err(e) => {
                    s.err = Some(e);
                    s.err_cfg = Some(cfg);
                }
            }
        }
        st().busy = false;
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[derive(Default)]
struct Work {
    finished: Option<Rec>,
    stop: Option<Vec<Child>>,
    start: Option<ClipsConfig>,
}

fn tick(s: &mut State, in_game: bool) -> Work {
    let mut work = Work::default();
    // Reap dead processes.
    if let Some(r) = &mut s.replay {
        if let Some(code) = r.children.iter_mut().find_map(|c| c.try_wait().ok().flatten()) {
            let tail = log_tail(&r.log);
            let cfg = r.cfg.clone();
            if let Some(mut r) = s.replay.take() {
                for c in &mut r.children {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
            s.err = Some(format!("The recorder stopped ({code}){}", if tail.is_empty() { String::new() } else { format!(": {tail}") }));
            s.err_cfg = Some(cfg);
        }
    }
    if s.rec.as_mut().is_some_and(|r| r.children.iter_mut().any(|c| c.try_wait().ok().flatten().is_some())) {
        if let Some(r) = s.rec.take() {
            let tail = log_tail(&r.log);
            if !tail.is_empty() && fs::metadata(&r.hidden).map_or(true, |m| m.len() < 4096) {
                s.err = Some(format!("The recording stopped: {tail}"));
            }
            work.finished = Some(r);
        }
    }
    if s.saving > 0 && s.saving_since.is_some_and(|t| t.elapsed() > Duration::from_secs(60)) {
        s.saving = 0;
    }

    // Start/stop the replay buffer to match the settings.
    let cfg = s.cfg.clone();
    let wanted = wanted(&cfg, in_game);
    if let Some(r) = &s.replay {
        if !wanted || key(&r.cfg) != key(&cfg) {
            if let Some(r) = s.replay.take() {
                work.stop = Some(r.children);
            }
        }
    }
    if wanted && s.replay.is_none() && s.copying == 0 && s.err_cfg.as_ref().map_or(true, |e| key(e) != key(&cfg) || e.mode != cfg.mode) {
        work.start = Some(cfg);
    }
    if !wanted && s.rec.is_none() && s.replay.is_none() && s.err_cfg.is_none() {
        // Nothing is wanted: a stale failure message has no meaning.
        s.err = None;
    }
    s.busy = work.stop.is_some() || work.start.is_some();
    work
}

fn tools() -> &'static Tools {
    TOOLS.get_or_init(detect_tools)
}

fn which(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

fn out_of(cmd: &mut Command) -> String {
    cmd.stdin(Stdio::null()).stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

fn detect_tools() -> Tools {
    let ffmpeg = which("ffmpeg");
    let (mut x11grab, mut pulse, mut x264, mut x265) = (false, false, false, false);
    if ffmpeg {
        let dev = out_of(Command::new("ffmpeg").args(["-hide_banner", "-devices"]));
        x11grab = dev.contains("x11grab");
        pulse = dev.contains("pulse");
        let enc = out_of(Command::new("ffmpeg").args(["-hide_banner", "-encoders"]));
        x264 = enc.contains("libx264");
        x265 = enc.contains("libx265");
    }
    let screen = if std::env::var_os("DISPLAY").is_some() { screen_size() } else { None };
    let gsr = which("gpu-screen-recorder");
    let installs: Vec<PathBuf> = [Some(PathBuf::from("/var/lib/flatpak")), dirs::data_dir().map(|d| d.join("flatpak"))].into_iter().flatten().collect();
    let gsr_flatpak = !gsr && flatpak_in(&installs);
    Tools { ffmpeg, gsr: gsr || gsr_flatpak, gsr_flatpak, wf: which("wf-recorder"), x11grab, pulse, x264, x265, screen }
}

const GSR_FLATPAK: &str = "com.dec05eba.gpu_screen_recorder";

/// Is Flathub's gpu-screen-recorder deployed in one of these Flatpak installations?
fn flatpak_in(installs: &[PathBuf]) -> bool {
    installs.iter().any(|d| d.join("app").join(GSR_FLATPAK).join("current/active").exists())
}

fn wayland() -> bool {
    std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v == "wayland") || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

fn screen_size() -> Option<(u32, u32)> {
    if which("xdotool") {
        let o = out_of(Command::new("xdotool").arg("getdisplaygeometry"));
        let mut it = o.split_whitespace().filter_map(|x| x.parse::<u32>().ok());
        if let (Some(w), Some(h)) = (it.next(), it.next()) {
            return Some((w, h));
        }
    }
    if which("xrandr") {
        let o = out_of(&mut Command::new("xrandr"));
        // "Screen 0: minimum 16 x 16, current 2560 x 1440, maximum ..."
        let cur = o.split("current ").nth(1)?;
        let mut it = cur.split(|c: char| !c.is_ascii_digit()).filter(|x| !x.is_empty()).filter_map(|x| x.parse::<u32>().ok());
        return Some((it.next()?, it.next()?));
    }
    None
}

fn pick_backend(t: &Tools) -> Result<Backend, String> {
    if !cfg!(target_os = "linux") {
        return Err("Clip recording isn't available on this system yet.".into());
    }
    let wayland = wayland();
    let x11 = std::env::var_os("DISPLAY").is_some() && !wayland;
    if t.gsr {
        return Ok(Backend::Gsr);
    }
    if x11 {
        if !t.ffmpeg {
            return Err("Install ffmpeg (or gpu-screen-recorder) to record clips.".into());
        }
        if !t.x11grab {
            return Err("This ffmpeg has no x11grab support. Install a full ffmpeg or gpu-screen-recorder.".into());
        }
        return Ok(Backend::X11);
    }
    if wayland {
        if t.wf && t.ffmpeg {
            return Ok(Backend::Wf);
        }
        return Err("Recording on Wayland needs gpu-screen-recorder (or wf-recorder plus ffmpeg on wlroots desktops). Install it with \"flatpak install --user -y flathub com.dec05eba.gpu_screen_recorder\", then restart Lumora.".into());
    }
    Err("No graphical session found to record.".into())
}

fn encoder_for(t: &Tools, cfg: &ClipsConfig, backend: Backend) -> Result<(String, &'static str), String> {
    let hevc = cfg.codec == ClipCodec::Hevc;
    if backend == Backend::Gsr {
        return Ok((format!("gpu-screen-recorder {}", if hevc { "HEVC" } else { "H.264" }), if hevc { "hevc" } else { "h264" }));
    }
    if hevc && t.x265 {
        Ok(("x265 (CPU) HEVC".into(), "libx265"))
    } else if t.x264 {
        Ok(("x264 (CPU) H.264".into(), "libx264"))
    } else {
        Err("This ffmpeg has no libx264 encoder. Install a full ffmpeg.".into())
    }
}

fn open_log(path: &Path) -> Stdio {
    fs::File::create(path).map(Stdio::from).unwrap_or_else(|_| Stdio::null())
}

fn log_tail(path: &Path) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(2)..].join(" / ");
    tail.chars().take(220).collect()
}

fn quality_gsr(q: ClipQuality) -> &'static str {
    match q {
        ClipQuality::Standard => "medium",
        ClipQuality::High => "high",
        ClipQuality::Max => "very_high",
    }
}

/// Source and output size, from the screen size when it is known.
fn out_size(t: &Tools, cfg: &ClipsConfig) -> (u32, u32) {
    match t.screen {
        Some((w, h)) => cfg.output_size(w, h),
        None => (0, 0),
    }
}

/// Everything the ffmpeg-based backends put in front of the output.
/// Returns the children that were started (producer first).
fn spawn_ffmpeg(t: &Tools, cfg: &ClipsConfig, backend: Backend, enc: &str, output: &[String], log: &Path) -> Result<Vec<Child>, String> {
    let fps = cfg.fps.clamp(10, 144);
    let mut children: Vec<Child> = Vec::new();
    let mut args: Vec<String> = ["-hide_banner", "-loglevel", "warning", "-nostdin", "-y"].map(String::from).to_vec();
    let sh = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    match backend {
        Backend::X11 => {
            args.extend(sh(&["-thread_queue_size", "512", "-f", "x11grab", "-framerate"]));
            args.push(fps.to_string());
            args.extend(sh(&["-draw_mouse", "1", "-i"]));
            args.push(std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into()));
        }
        Backend::Wf => {
            let mut wf = Command::new("wf-recorder");
            let kbps = cfg.bitrate_kbps(t.screen.map_or(1920, |s| s.0), t.screen.map_or(1080, |s| s.1));
            wf.args(["-m", "mpegts", "-f", "/dev/stdout", "-c", enc, "-r", &fps.to_string(), "-p", "preset=veryfast", "-p"])
                .arg(format!("b={kbps}k"))
                .arg("-p")
                .arg(format!("g={fps}"))
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(open_log(&log.with_extension("wf.log")));
            let mut child = wf.spawn().map_err(|e| format!("Couldn't start wf-recorder: {e}"))?;
            let out = child.stdout.take().ok_or("wf-recorder gave no output")?;
            children.push(child);
            args.extend(sh(&["-f", "mpegts", "-i", "pipe:0"]));
            return finish_ffmpeg(t, cfg, backend, enc, output, log, args, Some(out), children);
        }
        Backend::Gsr => return Err("internal: gsr has its own process".into()),
    }
    finish_ffmpeg(t, cfg, backend, enc, output, log, args, None, children)
}

#[allow(clippy::too_many_arguments)]
fn finish_ffmpeg(
    t: &Tools,
    cfg: &ClipsConfig,
    backend: Backend,
    enc: &str,
    output: &[String],
    log: &Path,
    mut args: Vec<String>,
    stdin: Option<std::process::ChildStdout>,
    mut children: Vec<Child>,
) -> Result<Vec<Child>, String> {
    let fps = cfg.fps.clamp(10, 144);
    let mut audio: Vec<String> = Vec::new();
    if t.pulse {
        if cfg.game_audio {
            audio.push(cfg.output_device.as_ref().map_or("@DEFAULT_MONITOR@".to_string(), |d| format!("{d}.monitor")));
        }
        if cfg.mic {
            audio.push(cfg.mic_device.clone().unwrap_or_else(|| "@DEFAULT_SOURCE@".into()));
        }
    }
    for a in &audio {
        args.extend(["-thread_queue_size", "512", "-f", "pulse", "-i", a].map(String::from));
    }
    let mut vf = String::new();
    if backend == Backend::X11 {
        let h = match cfg.resolution {
            ClipResolution::Native => 0,
            ClipResolution::P1080 => 1080,
            ClipResolution::P720 => 720,
        };
        if h > 0 {
            vf = format!("scale=-2:'min(ih,{h})'");
        }
    }
    let n = audio.len();
    if n == 2 {
        args.extend(["-filter_complex", "[1:a][2:a]amix=inputs=2:duration=longest:normalize=0[a]", "-map", "0:v", "-map", "[a]"].map(String::from));
    } else if n == 1 {
        args.extend(["-map", "0:v", "-map", "1:a"].map(String::from));
    } else {
        args.extend(["-map", "0:v"].map(String::from));
    }
    if backend == Backend::Wf {
        args.extend(["-c:v", "copy"].map(String::from));
    } else {
        if !vf.is_empty() {
            args.extend(["-vf".to_string(), vf]);
        }
        let (w, h) = out_size(t, cfg);
        let kbps = cfg.bitrate_kbps(w.max(1280), h.max(720));
        args.extend(["-c:v", enc, "-preset", "veryfast", "-pix_fmt", "yuv420p", "-g"].map(String::from));
        args.push(fps.to_string());
        args.extend(["-sc_threshold", "0", "-b:v"].map(String::from));
        args.push(format!("{kbps}k"));
        args.extend(["-maxrate".to_string(), format!("{}k", kbps * 3 / 2), "-bufsize".to_string(), format!("{}k", kbps * 2)]);
        if enc == "libx265" {
            args.extend(["-tag:v", "hvc1"].map(String::from));
        }
    }
    if n > 0 {
        args.extend(["-c:a", "aac", "-b:a", "160k"].map(String::from));
    }
    args.extend(output.iter().cloned());
    let mut cmd = Command::new("ffmpeg");
    cmd.args(&args).stdout(Stdio::null()).stderr(open_log(log));
    match stdin {
        Some(s) => cmd.stdin(Stdio::from(s)),
        None => cmd.stdin(Stdio::null()),
    };
    match cmd.spawn() {
        Ok(c) => {
            children.push(c);
            Ok(children)
        }
        Err(e) => {
            for c in &mut children {
                let _ = c.kill();
            }
            Err(format!("Couldn't start ffmpeg: {e}"))
        }
    }
}

/// gpu-screen-recorder from PATH, else the Flathub build run the same way.
fn gsr_command(t: &Tools, cfg: &ClipsConfig, replay: bool, out: &Path) -> Command {
    let mut c = Command::new(if t.gsr_flatpak { "flatpak" } else { "gpu-screen-recorder" });
    if t.gsr_flatpak {
        // The sandbox dies with the thread that spawned it: ours all live as long as Lumora.
        c.args(["run", "--die-with-parent", "--command=gpu-screen-recorder", GSR_FLATPAK]);
    }
    c.args(gsr_args(cfg, replay, out, t.gsr_flatpak && wayland()));
    c
}

/// `portal`: capture through the screen-share portal. The Flatpak's KMS
/// capture of a Wayland screen asks for the root password at every start.
fn gsr_args(cfg: &ClipsConfig, replay: bool, out: &Path, portal: bool) -> Vec<String> {
    let window: &[&str] = if portal { &["-w", "portal", "-restore-portal-session", "yes"] } else { &["-w", "screen"] };
    let mut a: Vec<String> = window.iter().map(|s| s.to_string()).collect();
    a.push("-f".into());
    a.push(cfg.fps.clamp(10, 144).to_string());
    let mut audio = Vec::new();
    if cfg.game_audio {
        audio.push(cfg.output_device.as_ref().map_or("default_output".to_string(), |d| format!("device:{d}.monitor")));
    }
    if cfg.mic {
        audio.push(cfg.mic_device.as_ref().map_or("default_input".to_string(), |d| format!("device:{d}")));
    }
    if !audio.is_empty() {
        a.push("-a".into());
        a.push(audio.join("|"));
    }
    a.extend(["-k", if cfg.codec == ClipCodec::Hevc { "hevc" } else { "h264" }, "-q", quality_gsr(cfg.quality), "-c", "mp4"].map(String::from));
    if replay {
        a.push("-r".into());
        a.push(cfg.seconds.clamp(5, 1200).to_string());
    }
    a.push("-o".into());
    a.push(out.display().to_string());
    a
}

fn start_replay(cfg: &ClipsConfig) -> Result<Replay, String> {
    let t = tools();
    let backend = pick_backend(t)?;
    let (encoder, enc) = encoder_for(t, cfg, backend)?;
    let root = replay_root();
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).map_err(|e| format!("Couldn't create {}: {e}", root.display()))?;
    let log = root.join("capture.log");
    let size = out_size(t, cfg);
    let children = match backend {
        Backend::Gsr => {
            let dir = folder(cfg);
            fs::create_dir_all(&dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
            let mut child = gsr_command(t, cfg, true, &dir)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(open_log(&log))
                .spawn()
                .map_err(|e| format!("Couldn't start gpu-screen-recorder: {e}"))?;
            if let Some(out) = child.stdout.take() {
                std::thread::spawn(move || gsr_saved_reader(out));
            }
            vec![child]
        }
        _ => {
            let n = cfg.seconds + 4;
            let output: Vec<String> = [
                "-f",
                "segment",
                "-segment_time",
                "1",
                "-segment_wrap",
                &n.to_string(),
                "-segment_format",
                "mpegts",
                "-reset_timestamps",
                "1",
            ]
            .map(String::from)
            .into_iter()
            .chain([root.join("seg%04d.ts").display().to_string()])
            .collect();
            spawn_ffmpeg(t, cfg, backend, enc, &output, &log)?
        }
    };
    Ok(Replay { children, dir: root, log, cfg: cfg.clone(), backend, started: Instant::now(), encoder, size })
}

/// gpu-screen-recorder prints the path of each saved replay; rename it to
/// Lumora's naming and tell the library.
fn gsr_saved_reader(out: std::process::ChildStdout) {
    for line in BufReader::new(out).lines().map_while(Result::ok) {
        let p = PathBuf::from(line.trim());
        if !p.is_file() {
            continue;
        }
        let dir = p.parent().map(Path::to_path_buf).unwrap_or_default();
        let final_path = publish(&p, &dir);
        let mut s = st();
        s.last_clip = Some(final_path);
        s.rev += 1;
        s.saving = s.saving.saturating_sub(1);
    }
}

/// Stop the children gracefully, producer first: SIGINT lets ffmpeg and the
/// recorders finish their files. Returns false if the last one (the one that
/// writes the file) had to be killed.
fn stop_children(mut children: Vec<Child>, timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    // Each child gets an equal part of the time. A consumer (ffmpeg behind
    // wf-recorder) also records live sound, so it never stops on its own.
    let n = children.len().max(1) as u32;
    let last = children.len().saturating_sub(1);
    for (i, c) in children.iter_mut().enumerate() {
        // A child that already exited was reaped: its pid may belong to someone else now.
        if c.try_wait().ok().flatten().is_some() {
            continue;
        }
        unsafe {
            libc::kill(gsr_pid(c).unwrap_or(c.id() as i32), libc::SIGINT);
        }
        let until = if i == last { end } else { (Instant::now() + timeout / n).min(end) };
        while c.try_wait().ok().flatten().is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let mut clean = true;
    for (i, c) in children.iter_mut().enumerate() {
        if c.try_wait().ok().flatten().is_none() {
            clean &= i != last;
            if let Some(pid) = gsr_pid(c) {
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
            let _ = c.kill();
            let _ = c.wait();
        }
    }
    clean
}

/// The gpu-screen-recorder process to signal: `child` itself, or the one
/// under the Flatpak's bwrap, which dies on SIGINT and SIGUSR1 instead of
/// passing them on.
fn gsr_pid(child: &Child) -> Option<i32> {
    in_tree(&procs(), child.id() as i32, "gpu-screen-reco")
}

/// The first process in the tree under `root` (itself included) whose
/// name (comm, cut to 15 bytes) starts with `name`.
fn in_tree(procs: &[(i32, i32, String)], root: i32, name: &str) -> Option<i32> {
    let mut tree = vec![root];
    // Bounded: a pid reused during the /proc scan could make a loop.
    for i in 0..=procs.len() {
        let &p = tree.get(i)?;
        if procs.iter().any(|x| x.0 == p && x.2.starts_with(name)) {
            return Some(p);
        }
        tree.extend(procs.iter().filter(|x| x.1 == p).map(|x| x.0));
    }
    None
}

/// (pid, parent pid, comm) of every process.
fn procs() -> Vec<(i32, i32, String)> {
    let Ok(rd) = fs::read_dir("/proc") else { return Vec::new() };
    rd.flatten()
        .filter_map(|e| {
            let pid = e.file_name().to_str()?.parse().ok()?;
            let stat = fs::read_to_string(e.path().join("stat")).ok()?;
            // "pid (comm) state ppid ...", where comm may hold spaces and ')'.
            let (head, rest) = stat.rsplit_once(") ")?;
            Some((pid, rest.split(' ').nth(1)?.parse().ok()?, head.split_once('(')?.1.to_string()))
        })
        .collect()
}

pub fn save_clip() {
    let mut s = st();
    let Some(r) = &s.replay else {
        s.transient = Some(("Turn the replay on to save a clip.".into(), Instant::now() + Duration::from_secs(5)));
        return;
    };
    let seconds = r.cfg.seconds;
    let backend = r.backend;
    if backend == Backend::Gsr {
        // Before the recorder installs its handler SIGUSR1 would kill it; the
        // Flatpak's wrapper (until it has started the recorder) always dies of it.
        let pid = r.children.first().and_then(gsr_pid);
        let Some(pid) = pid.filter(|_| r.started.elapsed() >= Duration::from_millis(2500)) else {
            s.transient = Some(("The recorder is still starting, try again in a moment.".into(), Instant::now() + Duration::from_secs(4)));
            return;
        };
        unsafe {
            libc::kill(pid, libc::SIGUSR1);
        }
        s.saving += 1;
        s.saving_since = Some(Instant::now());
        return;
    }
    // Newest `seconds + 1` non-empty segments (the last one is still growing).
    let segs = segments(&r.dir);
    if segs.len() < 2 {
        s.transient = Some(("Nothing buffered yet.".into(), Instant::now() + Duration::from_secs(4)));
        return;
    }
    let take: Vec<PathBuf> = segs[segs.len().saturating_sub(seconds as usize + 1)..].to_vec();
    let out_dir = folder(&r.cfg);
    static SAVE_N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let work = saves_root().join(format!("save-{}", SAVE_N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    s.saving += 1;
    s.copying += 1;
    s.saving_since = Some(Instant::now());
    drop(s);
    let started = std::thread::Builder::new().name("clips-save".into()).spawn(move || {
        let copied = copy_segments(&take, &work);
        st().copying -= 1;
        let res = copied.and_then(|list| write_clip(&list, &work, &out_dir));
        let _ = fs::remove_dir_all(&work);
        let mut s = st();
        s.saving = s.saving.saturating_sub(1);
        match res {
            Ok(p) => {
                s.last_clip = Some(p);
                s.rev += 1;
            }
            Err(e) => s.transient = Some((e, Instant::now() + Duration::from_secs(8))),
        }
    });
    if let Err(e) = started {
        let mut s = st();
        s.saving = s.saving.saturating_sub(1);
        s.copying = s.copying.saturating_sub(1);
        s.transient = Some((format!("Couldn't save the clip: {e}"), Instant::now() + Duration::from_secs(8)));
    }
}

/// Non-empty ring segments, oldest first (by modification time).
fn segments(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<(SystemTime, PathBuf)> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "ts"))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            (m.len() > 0).then(|| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), e.path()))
        })
        .collect();
    v.sort();
    v.into_iter().map(|x| x.1).collect()
}

/// Copy the segments out first: the ring keeps overwriting its files.
/// Returns the concat list for ffmpeg.
fn copy_segments(segs: &[PathBuf], work: &Path) -> Result<String, String> {
    fs::create_dir_all(work).map_err(|e| format!("Couldn't save the clip: {e}"))?;
    let mut list = String::new();
    for (i, s) in segs.iter().enumerate() {
        let to = work.join(format!("{i:04}.ts"));
        if fs::copy(s, &to).is_ok() {
            list.push_str(&format!("file '{}'\n", to.display().to_string().replace('\'', "'\\''")));
        }
    }
    Ok(list)
}

fn write_clip(list: &str, work: &Path, out_dir: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(out_dir).map_err(|e| format!("Couldn't create {}: {e}", out_dir.display()))?;
    let list_path = work.join("list.txt");
    let result = (|| {
        fs::write(&list_path, list).map_err(|e| format!("Couldn't save the clip: {e}"))?;
        // The reservation is ffmpeg's own output file, renamed into place at the end.
        let dest = unique_name(out_dir, "Screen").ok_or_else(|| "Couldn't save the clip: no free file name".to_string())?;
        let hidden = part_of(&dest);
        let out = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-f", "concat", "-safe", "0", "-i"])
            .arg(&list_path)
            .args(["-c", "copy", "-movflags", "+faststart", "-f", "mp4"])
            .arg(&hidden)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("Couldn't run ffmpeg: {e}"))?;
        if !out.status.success() {
            let _ = fs::remove_file(&hidden);
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("ffmpeg couldn't write the clip: {}", err.lines().last().unwrap_or("unknown error")));
        }
        fs::rename(&hidden, &dest).map_err(|e| format!("Couldn't save the clip: {e}"))?;
        Ok(dest)
    })();
    result
}

/// "<dir>/Screen 2026-12-06 14-03-09.mp4", with " (2)" if taken. Reserved
/// by creating its hidden `.part` file, so two saves in the same second
/// never pick the same name; `publish` (or the caller's rename) removes it.
fn unique_name(dir: &Path, game: &str) -> Option<PathBuf> {
    let base = format!("{game} {}", local_stamp());
    (1..1000).map(|n| dir.join(if n == 1 { format!("{base}.mp4") } else { format!("{base} ({n}).mp4") })).find(|p| {
        !p.exists() && fs::OpenOptions::new().write(true).create_new(true).open(part_of(p)).is_ok()
    })
}

/// The hidden reservation (and work file) of a clip name.
fn part_of(dest: &Path) -> PathBuf {
    dest.with_file_name(format!(".{}.part", dest.file_name().and_then(|n| n.to_str()).unwrap_or("clip")))
}

/// Move a finished file to a fresh clip name in `dir`. Returns where it ended up.
fn publish(file: &Path, dir: &Path) -> PathBuf {
    let Some(dest) = unique_name(dir, "Screen") else { return file.to_path_buf() };
    let moved = fs::rename(file, &dest).is_ok();
    let _ = fs::remove_file(part_of(&dest));
    if moved {
        dest
    } else {
        file.to_path_buf()
    }
}

fn local_stamp() -> String {
    unsafe {
        let now: libc::time_t = libc::time(std::ptr::null_mut());
        let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
        if libc::localtime_r(&now, tm.as_mut_ptr()).is_null() {
            return "0000-00-00 00-00-00".into();
        }
        let tm = tm.assume_init();
        format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}

pub fn toggle_record() {
    let mut s = st();
    if let Some(r) = s.rec.take() {
        s.saving += 1;
        s.saving_since = Some(Instant::now());
        drop(s);
        std::thread::Builder::new()
            .name("clips-rec-stop".into())
            .spawn(move || {
                finish_recording(r, Duration::from_secs(10), false);
                let mut s = st();
                s.saving = s.saving.saturating_sub(1);
            })
            .ok();
        return;
    }
    let cfg = s.cfg.clone();
    match start_recording(&cfg) {
        Ok(r) => {
            s.rec = Some(r);
        }
        Err(e) => s.transient = Some((e, Instant::now() + Duration::from_secs(8))),
    }
}

fn start_recording(cfg: &ClipsConfig) -> Result<Rec, String> {
    let t = tools();
    let backend = pick_backend(t)?;
    let (_, enc) = encoder_for(t, cfg, backend)?;
    let dir = folder(cfg);
    fs::create_dir_all(&dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    let root = replay_root();
    fs::create_dir_all(&root).map_err(|e| format!("Couldn't create {}: {e}", root.display()))?;
    let log = root.join("record.log");
    let hidden = dir.join(format!(".rec-{}.mp4", local_stamp()));
    let children = match backend {
        Backend::Gsr => {
            let child = gsr_command(t, cfg, false, &hidden)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(open_log(&log))
                .spawn()
                .map_err(|e| format!("Couldn't start gpu-screen-recorder: {e}"))?;
            vec![child]
        }
        _ => {
            let output = vec!["-movflags".to_string(), "+faststart".into(), "-f".into(), "mp4".into(), hidden.display().to_string()];
            spawn_ffmpeg(t, cfg, backend, enc, &output, &log)?
        }
    };
    Ok(Rec { children, log, hidden, since: Instant::now() })
}

/// Stop a recording (graceful, so the MP4 is finished) and move it into place.
fn finish_recording(mut r: Rec, timeout: Duration, already_dead: bool) {
    let clean = stop_children(std::mem::take(&mut r.children), if already_dead { Duration::from_secs(2) } else { timeout });
    let ok = fs::metadata(&r.hidden).map(|m| m.len() > 0).unwrap_or(false);
    if ok && !clean {
        // Killed before it could finish the MP4: the file has no index and
        // won't play. Keep it hidden rather than list a broken clip.
        st().transient = Some((format!("The recording didn't finish cleanly. The raw file is {}", r.hidden.display()), Instant::now() + Duration::from_secs(12)));
        return;
    }
    if !ok {
        let _ = fs::remove_file(&r.hidden);
        let tail = log_tail(&r.log);
        st().transient = Some((format!("Nothing was recorded{}", if tail.is_empty() { String::new() } else { format!(": {tail}") }), Instant::now() + Duration::from_secs(8)));
        return;
    }
    let dir = r.hidden.parent().map(Path::to_path_buf).unwrap_or_default();
    let final_path = publish(&r.hidden, &dir);
    let mut s = st();
    s.last_clip = Some(final_path);
    s.rev += 1;
}

pub fn shutdown(timeout: Duration) {
    let (replay, rec) = {
        let mut s = st();
        s.cfg.mode = ReplayMode::Off;
        (s.replay.take(), s.rec.take())
    };
    let end = Instant::now() + timeout;
    if let Some(r) = replay {
        stop_children(r.children, Duration::from_secs(2).min(timeout));
    }
    // A recorder the monitor is starting right now has no entry yet: wait
    // for the monitor, which stops it because the mode is now Off.
    while st().busy && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    if let Some(r) = rec {
        finish_recording(r, timeout, false);
    }
    while st().saving > 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = fs::remove_dir_all(replay_root());
    clear_saves();
}

pub mod library {
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::SystemTime;

    use super::which;

    #[derive(Clone, Debug)]
    pub struct Clip {
        pub path: PathBuf,
        pub name: String,
        pub game: String,
        pub size: u64,
        pub modified: SystemTime,
        pub seconds: Option<f64>,
        pub file_id: Option<FileId>,
    }
    /// (device, inode, is-reliable)
    pub type FileId = (u64, u128, bool);
    pub fn strong_id(id: &FileId) -> bool {
        id.2
    }

    pub fn file_info(path: &Path) -> Option<(u64, SystemTime, FileId)> {
        let m = std::fs::symlink_metadata(path).ok()?;
        if !m.is_file() {
            return None;
        }
        Some((m.len(), m.modified().ok()?, (m.dev(), u128::from(m.ino()), true)))
    }

    /// Delete only if the file is still the one the list showed.
    pub fn recycle_verified(path: &Path, size: u64, modified: SystemTime, id: FileId, _bulk: bool) -> Deleted {
        match file_info(path) {
            Some((s, m, i)) if s == size && m == modified && i == id => delete(path),
            _ => Deleted::Failed,
        }
    }

    /// Clips in `dir`, newest first.
    pub fn list(dir: &Path) -> Vec<Clip> {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(dir) else { return out };
        for e in rd.flatten() {
            let path = e.path();
            let fname = e.file_name().to_string_lossy().into_owned();
            if fname.starts_with('.') || path.extension().and_then(|x| x.to_str()).map(|x| x.eq_ignore_ascii_case("mp4")) != Some(true) {
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let (name, game) = crate::clip_files::parse_name(path.file_stem().and_then(|s| s.to_str()).unwrap_or_default());
            let info = file_info(&path);
            out.push(Clip {
                seconds: crate::clip_files::mp4_seconds(&path),
                file_id: info.map(|i| i.2),
                size: info.map_or(meta.len(), |i| i.0),
                modified: info.map_or_else(|| meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), |i| i.1),
                path,
                name,
                game,
            });
        }
        out.sort_by(|a, b| b.modified.cmp(&a.modified));
        out
    }

    pub fn local_date(time: SystemTime) -> Option<(u16, u16, u16)> {
        let seconds = match time.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(elapsed) => i128::from(elapsed.as_secs()),
            Err(before) => {
                let before = before.duration();
                -i128::from(before.as_secs()) - i128::from(before.subsec_nanos() > 0)
            }
        };
        let seconds = libc::time_t::try_from(seconds).ok()?;
        let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
        let local = unsafe { libc::localtime_r(&seconds, local.as_mut_ptr()).as_ref()? };
        Some(((local.tm_year + 1900).try_into().ok()?, (local.tm_mon + 1) as u16, local.tm_mday as u16))
    }

    /// A frame near the start as RGBA (needs ffmpeg).
    pub fn thumbnail(path: &Path, width: i32) -> Option<(usize, usize, Vec<u8>)> {
        if !which("ffmpeg") {
            return None;
        }
        for seek in ["1", "0"] {
            let mut cmd = Command::new("ffmpeg");
            cmd.args(["-v", "error", "-nostdin", "-ss", seek, "-i"])
                .arg(path)
                .args(["-frames:v", "1", "-vf"])
                .arg(format!("scale={}:-2", width.max(16)))
                .args(["-f", "image2pipe", "-vcodec", "ppm", "-"]);
            let data = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?.stdout;
            if let Some(img) = parse_ppm(&data) {
                return Some(img);
            }
        }
        None
    }

    fn parse_ppm(d: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
        // "P6\nW H\n255\n" then RGB bytes.
        let mut pos = 0;
        let mut tok = Vec::new();
        while tok.len() < 4 {
            while d.get(pos)?.is_ascii_whitespace() {
                pos += 1;
            }
            let start = pos;
            while !d.get(pos)?.is_ascii_whitespace() {
                pos += 1;
            }
            tok.push(std::str::from_utf8(&d[start..pos]).ok()?.to_owned());
        }
        pos += 1;
        if tok[0] != "P6" {
            return None;
        }
        let (w, h): (usize, usize) = (tok[1].parse().ok()?, tok[2].parse().ok()?);
        let rgb = d.get(pos..pos + w * h * 3)?;
        let mut out = Vec::with_capacity(w * h * 4);
        for px in rgb.chunks_exact(3) {
            out.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
        Some((w, h, out))
    }

    fn open(arg: &Path) {
        let _ = Command::new("xdg-open").arg(arg).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    }

    pub fn play(path: &Path) {
        open(path);
    }

    pub fn reveal(path: &Path) {
        // The file manager's own "show item" call, else just open the folder.
        if which("dbus-send") {
            let uri = format!("file://{}", pct_encode(&path.display().to_string()));
            let ok = Command::new("dbus-send")
                .args(["--session", "--print-reply", "--dest=org.freedesktop.FileManager1", "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1.ShowItems"])
                .arg(format!("array:string:{uri}"))
                .arg("string:")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if ok {
                return;
            }
        }
        if let Some(dir) = path.parent() {
            open(dir);
        }
    }

    pub fn open_folder(dir: &Path) {
        let _ = std::fs::create_dir_all(dir);
        open(dir);
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Deleted {
        Yes,
        Failed,
        Cancelled,
        OneAtATime,
        KeptRenamed,
    }

    fn pct_encode(s: &str) -> String {
        let mut o = String::new();
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
                o.push(b as char);
            } else {
                o.push_str(&format!("%{b:02X}"));
            }
        }
        o
    }

    fn quiet(cmd: &mut Command) -> bool {
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    }

    /// Move to the trash (can be restored): `gio trash`, `trash-put`, or the
    /// freedesktop home trash by hand.
    pub fn delete(path: &Path) -> Deleted {
        if !path.exists() {
            return Deleted::Failed;
        }
        if which("gio") && quiet(Command::new("gio").arg("trash").arg("--").arg(path)) {
            return Deleted::Yes;
        }
        if which("trash-put") && quiet(Command::new("trash-put").arg("--").arg(path)) {
            return Deleted::Yes;
        }
        if home_trash(path) {
            Deleted::Yes
        } else {
            Deleted::Failed
        }
    }

    fn home_trash(path: &Path) -> bool {
        let Some(data) = dirs::data_dir() else { return false };
        let (files, info) = (data.join("Trash/files"), data.join("Trash/info"));
        if std::fs::create_dir_all(&files).is_err() || std::fs::create_dir_all(&info).is_err() {
            return false;
        }
        let Ok(abs) = std::fs::canonicalize(path) else { return false };
        let stem = abs.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut name = stem.clone();
        let mut n = 1;
        while files.join(&name).exists() || info.join(format!("{name}.trashinfo")).exists() {
            n += 1;
            name = format!("{stem}.{n}");
        }
        let date = {
            let (y, mo, d) = local_date(SystemTime::now()).unwrap_or((1970, 1, 1));
            let secs = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            // Time of day in local time: ask libc again for the fields.
            let t = secs as libc::time_t;
            let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
            let (h, mi, s) = unsafe {
                match libc::localtime_r(&t, tm.as_mut_ptr()).as_ref() {
                    Some(tm) => (tm.tm_hour, tm.tm_min, tm.tm_sec),
                    None => (0, 0, 0),
                }
            };
            format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}")
        };
        let text = format!("[Trash Info]\nPath={}\nDeletionDate={date}\n", pct_encode(&abs.display().to_string()));
        let info_path = info.join(format!("{name}.trashinfo"));
        if std::fs::write(&info_path, text).is_err() {
            return false;
        }
        if std::fs::rename(&abs, files.join(&name)).is_err() {
            let _ = std::fs::remove_file(&info_path);
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_games_mode_needs_a_game() {
        let mut cfg = ClipsConfig { mode: ReplayMode::InGames, ..Default::default() };
        assert!(!wanted(&cfg, false) && wanted(&cfg, true));
        cfg.mode = ReplayMode::Always;
        assert!(wanted(&cfg, false));
        cfg.mode = ReplayMode::Off;
        assert!(!wanted(&cfg, true));
    }

    #[test]
    fn names_are_reserved_and_released() {
        let dir = std::env::temp_dir().join(format!("lumora-names-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let a = unique_name(&dir, "Screen").unwrap();
        let b = unique_name(&dir, "Screen").unwrap();
        assert_ne!(a, b, "two saves in the same second got one name");
        assert!(part_of(&a).exists());
        // Publishing moves the file in and drops its own reservation.
        let src = dir.join("raw.mp4");
        fs::write(&src, b"x").unwrap();
        let p = publish(&src, &dir);
        assert!(p.exists() && !src.exists() && !part_of(&p).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_reports_a_clean_stop() {
        let kids = vec![Command::new("sleep").arg("30").spawn().unwrap(), Command::new("sleep").arg("30").spawn().unwrap()];
        assert!(stop_children(kids, Duration::from_secs(3)), "SIGINT ends sleep");
        // One that ignores SIGINT has to be killed.
        let stubborn = Command::new("sh").args(["-c", "trap '' INT; sleep 30"]).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(!stop_children(vec![stubborn], Duration::from_millis(500)));
    }

    #[test]
    fn flatpak_counts_once_deployed() {
        let dir = std::env::temp_dir().join(format!("lumora-flatpak-{}", std::process::id()));
        let installs = [PathBuf::from("/nonexistent"), dir.clone()];
        let app = dir.join("app").join(GSR_FLATPAK);
        fs::create_dir_all(&app).unwrap();
        assert!(!flatpak_in(&installs), "an app folder without a deployed copy");
        fs::create_dir_all(app.join("current/active")).unwrap();
        assert!(flatpak_in(&installs));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn portal_capture_only_when_asked() {
        let cfg = ClipsConfig::default();
        assert_eq!(gsr_args(&cfg, true, Path::new("/v"), false)[..3], ["-w", "screen", "-f"]);
        assert_eq!(gsr_args(&cfg, true, Path::new("/v"), true)[..5], ["-w", "portal", "-restore-portal-session", "yes", "-f"]);
    }

    #[test]
    fn signals_find_the_recorder_under_a_wrapper() {
        // Lumora 100 -> bwrap 200 -> bwrap 201 -> recorder 202; 300 is someone else's recorder.
        let p = |pid, ppid, comm: &str| (pid, ppid, comm.to_string());
        let list = [p(100, 1, "lumora"), p(200, 100, "bwrap"), p(201, 200, "bwrap"), p(202, 201, "gpu-screen-reco"), p(203, 202, "gsr-kms-server"), p(300, 1, "gpu-screen-reco"), p(400, 100, "ffmpeg")];
        assert_eq!(in_tree(&list, 200, "gpu-screen-reco"), Some(202));
        assert_eq!(in_tree(&list, 300, "gpu-screen-reco"), Some(300), "a recorder from PATH is the child itself");
        assert_eq!(in_tree(&list, 400, "gpu-screen-reco"), None);
        // The real /proc: sh forks sleep, as it isn't the last command.
        let mut sh = Command::new("sh").args(["-c", "sleep 30; true"]).spawn().unwrap();
        let end = Instant::now() + Duration::from_secs(3);
        let mut sleep = None;
        while sleep.is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
            sleep = in_tree(&procs(), sh.id() as i32, "sleep");
        }
        let _ = sh.kill();
        let _ = sh.wait();
        let sleep = sleep.expect("sleep under sh");
        unsafe {
            libc::kill(sleep, libc::SIGKILL);
        }
        assert_ne!(sleep, sh.id() as i32);
    }
}
