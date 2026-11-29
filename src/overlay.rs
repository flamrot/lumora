//! Performance overlay: a small translucent, always-on-top, click-through
//! bar (FPS, CPU, GPU, RAM) drawn with GDI on its own thread, so it keeps
//! working while the main window is hidden in the tray.
//!
//! No injection into games: it's an ordinary topmost window, so it shows
//! over borderless/windowed games but not exclusive fullscreen.

use crate::sensors::{FpsMode, Sampler, Snapshot};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, VK_F9};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Corner {
    #[default]
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// When the bar is on screen (while `enabled`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum When {
    Always,
    /// Only while a fullscreen or borderless game is in front.
    #[default]
    InGames,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Layout {
    /// One line.
    #[default]
    Horizontal,
    /// One line per group (FPS, CPU, GPU, RAM).
    Vertical,
}

/// How big the bar is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Size {
    #[default]
    Small,
    Medium,
    Large,
}

impl Size {
    pub fn scale(self) -> f32 {
        match self {
            Size::Small => 0.8,
            Size::Medium => 1.0,
            Size::Large => 1.25,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayConfig {
    /// Master switch (the hotkey and tray item flip this). Off = never shown.
    pub enabled: bool,
    pub when: When,
    pub layout: Layout,
    pub size: Size,
    pub corner: Corner,
    pub show_fps: bool,
    pub show_cpu: bool,
    pub show_gpu: bool,
    pub show_ram: bool,
    /// Details inside the groups above.
    pub fps_range: bool,
    pub cpu_usage: bool,
    pub cpu_temp: bool,
    pub cpu_clock: bool,
    pub gpu_usage: bool,
    pub gpu_temp: bool,
    pub gpu_vram: bool,
    /// 0.3 ..= 1.0
    pub opacity: f32,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            when: When::InGames,
            layout: Layout::Horizontal,
            size: Size::Small,
            corner: Corner::TopLeft,
            show_fps: true,
            show_cpu: true,
            show_gpu: true,
            show_ram: true,
            fps_range: true,
            cpu_usage: true,
            cpu_temp: true,
            cpu_clock: true,
            gpu_usage: true,
            gpu_temp: true,
            gpu_vram: true,
            opacity: 0.85,
        }
    }
}

impl OverlayConfig {
    /// Is at least one stat chosen? (Otherwise there is nothing to draw.)
    pub fn any_stat(&self) -> bool {
        self.show_fps
            || (self.show_cpu && (self.cpu_usage || self.cpu_temp || self.cpu_clock))
            || (self.show_gpu && (self.gpu_usage || self.gpu_temp || self.gpu_vram))
            || self.show_ram
    }
}

const WM_APP_CONFIG: u32 = WM_APP + 1;
const WM_APP_SHUTDOWN: u32 = WM_APP + 2;
/// Re-evaluate visibility with the current settings (see `recheck`).
const WM_APP_RECHECK: u32 = WM_APP + 3;
const HOTKEY_ID: i32 = 1;
const TIMER_ID: usize = 1;
/// "In games" mode: checks once a second whether a game is in front.
const WATCH_ID: usize = 2;
const WATCH_MS: u32 = 1000;
/// How long the bar shows after a settings change in "In games" mode, so
/// the change can be seen without starting a game.
const PREVIEW: std::time::Duration = std::time::Duration::from_secs(6);
const ROW_GAP: i32 = 2;
const MARGIN: i32 = 8;
const PAD_X: i32 = 10;
const PAD_Y: i32 = 5;

static THREAD_ID: AtomicU32 = AtomicU32::new(0);
static HOTKEY_OK: AtomicBool = AtomicBool::new(false);
static READY: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
static STOPPED: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// Stop the overlay thread and wait (up to 3 s) until it has released its
/// sensors, including the machine-wide ETW trace. The thread handles this
/// after any pending startup work, so a trace it was just starting is
/// dropped too. Call before exiting the process.
pub fn shutdown() {
    let tid = THREAD_ID.load(Ordering::SeqCst);
    if tid == 0 {
        return;
    }
    let (lock, cv) = &STOPPED;
    let guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    if *guard {
        return;
    }
    if unsafe { PostThreadMessageW(tid, WM_APP_SHUTDOWN, 0, 0) } == 0 {
        return; // thread is gone, nothing to release
    }
    let _ = cv.wait_timeout_while(guard, std::time::Duration::from_secs(3), |stopped| !*stopped);
}

pub const HOTKEY_LABEL: &str = "Ctrl+Shift+F9";

/// Was the global hotkey registered? (Another app may already own it.)
pub fn hotkey_registered() -> bool {
    HOTKEY_OK.load(Ordering::SeqCst)
}
static PENDING: Mutex<Option<OverlayConfig>> = Mutex::new(None);

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}
const BG: COLORREF = rgb(14, 16, 20);
const VALUE: COLORREF = rgb(240, 242, 245);
const UNIT: COLORREF = rgb(150, 156, 166);
const SEP: COLORREF = rgb(80, 86, 96);
const C_FPS: COLORREF = rgb(255, 107, 107);
const C_CPU: COLORREF = rgb(255, 209, 102);
const C_GPU: COLORREF = rgb(6, 214, 160);
const C_RAM: COLORREF = rgb(179, 136, 255);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[derive(Clone, Copy)]
enum Font {
    Label,
    Value,
    Small,
}

struct Piece {
    text: String,
    color: COLORREF,
    font: Font,
    gap_before: i32,
    /// Widest text this slot shows (e.g. "000" for FPS). The slot is at
    /// least this wide and the value is right-aligned in it, so the bar
    /// doesn't change width as the numbers change.
    template: Option<&'static str>,
}

struct State {
    hwnd: HWND,
    cfg: OverlayConfig,
    visible: bool,
    sampler: Option<Sampler>,
    snap: Snapshot,
    fonts: [HFONT; 3],
    /// One row of pieces per line (one row when horizontal).
    rows: Vec<Vec<Piece>>,
    /// "In games" mode: show until then even without a game (preview).
    preview_until: Option<std::time::Instant>,
    /// "In games" mode: checks in a row that found no game.
    misses: u8,
    /// DPI of the monitor the overlay is on (96 = 100%).
    dpi: u32,
}

impl State {
    /// Scale a 96-DPI pixel size to the current monitor.
    fn px(&self, v: i32) -> i32 {
        (v as f32 * self.dpi as f32 / 96.0).round() as i32
    }

    /// (Re)create the fonts for the current DPI.
    fn set_fonts(&mut self) {
        for f in self.fonts {
            if !f.is_null() {
                unsafe { DeleteObject(f as HGDIOBJ) };
            }
        }
        self.fonts = [
            make_font(self.px(13), FW_BOLD as i32),
            make_font(self.px(15), FW_SEMIBOLD as i32),
            make_font(self.px(12), FW_NORMAL as i32),
        ];
    }
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Start the overlay thread (once). Call `apply` to change settings.
pub fn spawn(cfg: OverlayConfig) {
    if THREAD_ID.load(Ordering::SeqCst) != 0 {
        apply(cfg);
        return;
    }
    *PENDING.lock().unwrap_or_else(|p| p.into_inner()) = Some(cfg);
    std::thread::Builder::new()
        .name("overlay".into())
        .spawn(run)
        .expect("failed to start overlay thread");
    // Wait (briefly) until the window and hotkey exist, so callers can tell
    // whether the hotkey registered.
    let (lock, cv) = &READY;
    let guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    let _ = cv.wait_timeout_while(guard, std::time::Duration::from_secs(2), |ready| !*ready);
}

fn signal_ready() {
    let (lock, cv) = &READY;
    *lock.lock().unwrap_or_else(|p| p.into_inner()) = true;
    cv.notify_all();
}

/// Send new settings (show/hide, corner, which stats) to the overlay.
pub fn apply(cfg: OverlayConfig) {
    *PENDING.lock().unwrap_or_else(|p| p.into_inner()) = Some(cfg);
    let tid = THREAD_ID.load(Ordering::SeqCst);
    if tid != 0 {
        unsafe { PostThreadMessageW(tid, WM_APP_CONFIG, 0, 0) };
    }
}

fn make_font(height: i32, weight: i32) -> HFONT {
    let face = wide("Segoe UI");
    unsafe {
        CreateFontW(
            -height, 0, 0, 0, weight, 0, 0, 0,
            DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32, (DEFAULT_PITCH | FF_SWISS) as u32, face.as_ptr(),
        )
    }
}

fn run() {
    unsafe {
        THREAD_ID.store(GetCurrentThreadId(), Ordering::SeqCst);
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = wide("LumoraOverlay");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);
        let title = wide("Lumora overlay");
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            MARGIN, MARGIN, 300, 30,
            std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null(),
        );
        if hwnd.is_null() {
            // No overlay: make shutdown() a no-op instead of a 3 s wait.
            THREAD_ID.store(0, Ordering::SeqCst);
            signal_ready();
            return;
        }
        let round: u32 = 2; // DWMWCP_ROUND
        DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE as u32, (&round as *const u32).cast(), 4);
        // Ctrl+Shift+F9 toggles the overlay from anywhere, even in a game.
        // (Not Ctrl+Shift+O: that's AMD Adrenalin's own overlay hotkey.)
        let ok = RegisterHotKey(hwnd, HOTKEY_ID, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, VK_F9 as u32) != 0;
        HOTKEY_OK.store(ok, Ordering::SeqCst);

        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd,
                cfg: OverlayConfig::default(),
                visible: false,
                sampler: None,
                snap: Snapshot::default(),
                fonts: [std::ptr::null_mut(); 3],
                rows: Vec::new(),
                preview_until: None,
                misses: 0,
                dpi: 0, // fonts are created on the first tick, at the monitor's DPI
            })
        });
        take_pending_config(false);
        signal_ready();

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if msg.hwnd.is_null() && msg.message == WM_APP_CONFIG {
                take_pending_config(true);
                continue;
            }
            if msg.hwnd.is_null() && msg.message == WM_APP_RECHECK {
                let cfg = STATE.with(|s| s.borrow().as_ref().map(|st| st.cfg));
                if let Some(cfg) = cfg {
                    set_config(cfg, false);
                }
                continue;
            }
            if msg.hwnd.is_null() && msg.message == WM_APP_SHUTDOWN {
                // Drop the sampler (and its ETW trace) on the thread that owns it.
                STATE.with(|s| {
                    if let Some(st) = s.borrow_mut().as_mut() {
                        st.sampler = None;
                        st.visible = false;
                    }
                });
                let (lock, cv) = &STOPPED;
                *lock.lock().unwrap_or_else(|p| p.into_inner()) = true;
                cv.notify_all();
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn take_pending_config(preview: bool) {
    let Some(cfg) = PENDING.lock().unwrap_or_else(|p| p.into_inner()).take() else { return };
    set_config(cfg, preview);
}

/// `preview`: in "In games" mode, show the bar for a moment so the change
/// can be seen (not at startup).
fn set_config(cfg: OverlayConfig, preview: bool) {
    let hwnd = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let st = s.as_mut()?;
        // Turning the FPS widget on/off starts/stops frame tracing.
        if st.cfg.show_fps != cfg.show_fps {
            st.sampler = None;
        }
        let changed = st.cfg != cfg;
        st.cfg = cfg;
        st.misses = 0;
        // An identical config (e.g. the app saving a hotkey toggle) keeps
        // the preview that is already running.
        if changed {
            st.preview_until = preview.then(|| std::time::Instant::now() + PREVIEW);
        }
        Some(st.hwnd)
    });
    let Some(hwnd) = hwnd else { return };
    unsafe {
        let alpha = (cfg.opacity.clamp(0.3, 1.0) * 255.0) as u8;
        SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
    }
    // With every stat turned off there's nothing to show: hide the bar and
    // stop sampling rather than draw an empty box.
    let on = cfg.enabled && cfg.any_stat();
    // Games are watched in "In games" mode, and whenever a game profile
    // shows or hides the overlay for its game.
    if (on && cfg.when == When::InGames) || crate::profiles::any_overlay_choice() {
        unsafe { SetTimer(hwnd, WATCH_ID, WATCH_MS, None) };
    } else {
        unsafe { KillTimer(hwnd, WATCH_ID) };
    }
    set_visible(preview_active() || desired(&cfg));
}

/// Should the bar be on screen now? The game's profile decides first (show
/// or hide for that game), then the Show setting.
fn desired(cfg: &OverlayConfig) -> bool {
    if !cfg.any_stat() {
        return false;
    }
    let game = crate::gaming::fullscreen_app_in_front();
    if game {
        if let Some(show) = crate::profiles::active().and_then(|p| p.overlay) {
            return show;
        }
    }
    cfg.enabled && (cfg.when == When::Always || game)
}

/// Re-evaluate after a setting that isn't the overlay's own changed (e.g. a
/// game profile's overlay choice). No preview.
pub fn recheck() {
    let tid = THREAD_ID.load(Ordering::SeqCst);
    if tid != 0 {
        unsafe { PostThreadMessageW(tid, WM_APP_RECHECK, 0, 0) };
    }
}

fn preview_active() -> bool {
    STATE.with(|s| {
        s.borrow().as_ref().and_then(|st| st.preview_until).is_some_and(|t| std::time::Instant::now() < t)
    })
}

/// "In games" mode, once a second: show when a game comes to the front, hide
/// when it has been gone for two checks (so a brief focus change doesn't
/// restart the sensors).
fn watch() {
    let cfg = STATE.with(|s| s.borrow().as_ref().map(|st| st.cfg));
    let Some(cfg) = cfg else { return };
    let want = preview_active() || desired(&cfg);
    let change = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let st = s.as_mut()?;
        if want {
            st.misses = 0;
            (!st.visible).then_some(true)
        } else if st.visible {
            st.misses += 1;
            (st.misses >= 2).then_some(false)
        } else {
            None
        }
    });
    if let Some(on) = change {
        set_visible(on);
    }
}

fn set_visible(on: bool) {
    let hwnd = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let st = s.as_mut()?;
        st.visible = on;
        if on && st.sampler.is_none() {
            let session = crate::sensors::overlay_session();
            let mode = if st.cfg.show_fps {
                FpsMode::Trace { session: &session, stop_stale: true }
            } else {
                FpsMode::Off
            };
            st.sampler = Some(Sampler::new(mode, false)); // the overlay doesn't show fans
        } else if !on {
            // Hidden: release the sensors, including the system-wide trace.
            st.sampler = None;
        }
        Some(st.hwnd)
    });
    let Some(hwnd) = hwnd else { return };
    unsafe {
        if on {
            // tick() shows the window (or keeps it hidden while there is
            // nothing to draw).
            tick(hwnd);
            SetTimer(hwnd, TIMER_ID, crate::sensors::INTERVAL.as_millis() as u32, None);
        } else {
            KillTimer(hwnd, TIMER_ID);
            ShowWindow(hwnd, SW_HIDE);
        }
    }
}

fn fmt(v: f32, decimals: usize) -> String {
    format!("{v:.decimals$}")
}

/// The text to draw, as rows of pieces: one row when horizontal, one row per
/// group (FPS, CPU, GPU, RAM) when vertical.
fn build_rows(cfg: &OverlayConfig, s: &Snapshot) -> Vec<Vec<Piece>> {
    let vertical = cfg.layout == Layout::Vertical;
    let mut rows: Vec<Vec<Piece>> = Vec::new();
    type Item = (String, Font, COLORREF, Option<&'static str>);
    let group = |rows: &mut Vec<Vec<Piece>>, label: &str, color: COLORREF, items: Vec<Item>| {
        if items.is_empty() {
            return;
        }
        if vertical || rows.is_empty() {
            rows.push(Vec::new());
        }
        let p = rows.last_mut().expect("a row was just ensured");
        if !p.is_empty() {
            p.push(Piece { text: "|".into(), color: SEP, font: Font::Value, gap_before: 10, template: None });
        }
        let gap = if p.is_empty() { 0 } else { 10 };
        p.push(Piece { text: label.into(), color, font: Font::Label, gap_before: gap, template: None });
        let mut first = true;
        for (text, font, c, template) in items {
            let gap = match (first, font) {
                (true, _) => 6,
                (false, Font::Small) => 1,
                (false, _) => 6,
            };
            p.push(Piece { text, color: c, font, gap_before: gap, template });
            first = false;
        }
    };
    // Shown in a slot when a value isn't available yet, keeping the layout.
    let dash = || "–".to_string();

    if cfg.show_fps {
        // FPS slots are always present (dashes until a game is measured), so
        // the bar doesn't jump when a game starts or stops.
        let mut v: Vec<Item> = vec![(
            s.fps.map_or_else(dash, |f| fmt(f, 0)),
            Font::Value,
            if s.fps.is_some() { VALUE } else { UNIT },
            Some("000"),
        )];
        if cfg.fps_range {
            v.push((format!("↓{}", s.fps_low.map_or_else(dash, |f| fmt(f, 0))), Font::Small, UNIT, Some("↓000")));
            v.push((format!("↑{}", s.fps_high.map_or_else(dash, |f| fmt(f, 0))), Font::Small, UNIT, Some("↑000")));
        }
        group(&mut rows, "FPS", C_FPS, v);
    }
    if cfg.show_cpu {
        let mut v: Vec<Item> = Vec::new();
        if cfg.cpu_usage {
            if let Some(u) = s.cpu_usage {
                v.push((format!("{}%", fmt(u, 0)), Font::Value, VALUE, Some("100%")));
            }
            if let Some(m) = s.cpu_usage_max_core {
                v.push((format!("↑{}%", fmt(m, 0)), Font::Small, UNIT, Some("↑100%")));
            }
        }
        if let (true, Some(t)) = (cfg.cpu_temp, s.cpu_temp) {
            v.push((format!("{}°C", fmt(t, 0)), Font::Value, VALUE, Some("100°C")));
        }
        if let (true, Some(a), Some(m)) = (cfg.cpu_clock, s.cpu_clock_avg_ghz, s.cpu_clock_max_ghz) {
            v.push((format!("{}/{}", fmt(a, 2), fmt(m, 2)), Font::Value, VALUE, Some("0.00/0.00")));
            v.push(("GHz".into(), Font::Small, UNIT, None));
        }
        group(&mut rows, "CPU", C_CPU, v);
    }
    if cfg.show_gpu {
        let mut v: Vec<Item> = Vec::new();
        if let (true, Some(u)) = (cfg.gpu_usage, s.gpu_usage) {
            v.push((format!("{}%", fmt(u, 0)), Font::Value, VALUE, Some("100%")));
        }
        if let (true, Some(t)) = (cfg.gpu_temp, s.gpu_temp) {
            v.push((format!("{}°C", fmt(t, 0)), Font::Value, VALUE, Some("100°C")));
        }
        if let (true, Some(u), Some(t)) = (cfg.gpu_vram, s.vram_used_gb, s.vram_total_gb) {
            v.push((format!("{}/{}", fmt(u, 1), fmt(t, 1)), Font::Value, VALUE, Some("00.0/00.0")));
            v.push(("GB".into(), Font::Small, UNIT, None));
        }
        group(&mut rows, "GPU", C_GPU, v);
    }
    if cfg.show_ram {
        let mut v: Vec<Item> = Vec::new();
        if let (Some(u), Some(t)) = (s.ram_used_gb, s.ram_total_gb) {
            v.push((format!("{}/{}", fmt(u, 1), fmt(t, 1)), Font::Value, VALUE, Some("00.0/00.0")));
            v.push(("GB".into(), Font::Small, UNIT, None));
        }
        group(&mut rows, "RAM", C_RAM, v);
    }
    rows
}

unsafe fn text_size(hdc: HDC, s: &str) -> SIZE {
    let w = wide(s);
    let mut sz = SIZE { cx: 0, cy: 0 };
    GetTextExtentPoint32W(hdc, w.as_ptr(), (w.len() - 1) as i32, &mut sz);
    sz
}

/// One measured row: slot widths, total width, height.
struct RowSize {
    widths: Vec<i32>,
    width: i32,
    height: i32,
}

/// Measure rows with the given fonts. A slot is as wide as its template (or
/// its text, if wider). With several rows, every row's label slot gets the
/// same width so the values line up.
unsafe fn measure(hdc: HDC, fonts: &[HFONT; 3], rows: &[Vec<Piece>], dpi: u32) -> Vec<RowSize> {
    let gap = |g: i32| (g as f32 * dpi.max(96) as f32 / 96.0).round() as i32;
    let mut out: Vec<RowSize> = Vec::with_capacity(rows.len());
    for pieces in rows {
        let mut row = RowSize { widths: Vec::with_capacity(pieces.len()), width: 0, height: 0 };
        for p in pieces {
            SelectObject(hdc, fonts[p.font as usize] as HGDIOBJ);
            let sz = text_size(hdc, &p.text);
            let slot = p.template.map_or(sz.cx, |t| text_size(hdc, t).cx.max(sz.cx));
            row.widths.push(slot);
            row.width += gap(p.gap_before) + slot;
            row.height = row.height.max(sz.cy);
        }
        out.push(row);
    }
    if out.len() > 1 {
        let label = out.iter().filter_map(|r| r.widths.first().copied()).max().unwrap_or(0);
        for r in &mut out {
            if let Some(first) = r.widths.first_mut() {
                r.width += label - *first;
                *first = label;
            }
        }
    }
    out
}

/// Sample sensors, rebuild the text, resize/reposition, repaint.
unsafe fn tick(hwnd: HWND) {
    // Follow the monitor of the foreground window (the game), not just the
    // primary display, and scale to that monitor's DPI (the process is
    // per-monitor DPI aware, so Windows won't scale this GDI window for us).
    let mut mi: MONITORINFO = std::mem::zeroed();
    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    let mon = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
    let r = if GetMonitorInfoW(mon, &mut mi) != 0 {
        mi.rcMonitor
    } else {
        RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) }
    };
    let (mut dx, mut dy) = (96u32, 96u32);
    if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) < 0 {
        dx = 96;
    }

    let layout = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let st = s.as_mut()?;
        if !st.visible {
            return None;
        }
        // The size setting scales everything, like a different DPI.
        let dpi = (dx as f32 * st.cfg.size.scale()).round() as u32;
        if st.dpi != dpi {
            st.dpi = dpi;
            st.set_fonts();
        }
        if let Some(sm) = st.sampler.as_mut() {
            st.snap = sm.sample();
        }
        st.rows = build_rows(&st.cfg, &st.snap);
        if st.rows.is_empty() {
            // The chosen stats aren't available (yet): no empty box.
            return Some(None);
        }
        let hdc = GetDC(hwnd);
        let sizes = measure(hdc, &st.fonts, &st.rows, st.dpi);
        ReleaseDC(hwnd, hdc);
        let w = sizes.iter().map(|r| r.width).max().unwrap_or(0);
        let h = sizes.iter().map(|r| r.height).sum::<i32>()
            + st.px(ROW_GAP) * (sizes.len() as i32 - 1).max(0);
        let (px, py, m) = (st.px(PAD_X), st.px(PAD_Y), st.px(MARGIN));
        Some(Some((w + px * 2, h + py * 2, st.cfg.corner, m)))
    });
    let Some(layout) = layout else { return };
    let Some((w, h, corner, margin)) = layout else {
        ShowWindow(hwnd, SW_HIDE);
        return;
    };
    if IsWindowVisible(hwnd) == 0 {
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    let (x, y) = match corner {
        Corner::TopLeft => (r.left + margin, r.top + margin),
        Corner::TopRight => (r.right - w - margin, r.top + margin),
        Corner::BottomLeft => (r.left + margin, r.bottom - h - margin),
        Corner::BottomRight => (r.right - w - margin, r.bottom - h - margin),
    };
    // Re-assert topmost each tick: games can push themselves above us.
    SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
    InvalidateRect(hwnd, std::ptr::null(), 0);
}

unsafe fn paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rc);
    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);

    // Double-buffered to avoid flicker.
    let mem = CreateCompatibleDC(hdc);
    let bmp = CreateCompatibleBitmap(hdc, w, h);
    let old_bmp = SelectObject(mem, bmp as HGDIOBJ);
    let brush = CreateSolidBrush(BG);
    FillRect(mem, &rc, brush);
    DeleteObject(brush as HGDIOBJ);
    SetBkMode(mem, TRANSPARENT as i32);

    STATE.with(|s| {
        let s = s.borrow();
        let Some(st) = s.as_ref() else { return };
        let sizes = measure(mem, &st.fonts, &st.rows, st.dpi);
        let (pad_x, pad_y) = (st.px(PAD_X), st.px(PAD_Y));
        let mut top = pad_y;
        for (pieces, size) in st.rows.iter().zip(&sizes) {
            let mut x = pad_x;
            for (p, &pw) in pieces.iter().zip(&size.widths) {
                x += st.px(p.gap_before);
                SelectObject(mem, st.fonts[p.font as usize] as HGDIOBJ);
                let mut sz = SIZE { cx: 0, cy: 0 };
                let t = wide(&p.text);
                GetTextExtentPoint32W(mem, t.as_ptr(), (t.len() - 1) as i32, &mut sz);
                // Bottom-align so small units sit on the value baseline.
                let y = top + (size.height - sz.cy) - if matches!(p.font, Font::Small) { st.px(1) } else { 0 };
                SetTextColor(mem, p.color);
                // Values are right-aligned inside their fixed-width slot;
                // labels start at the left edge of theirs.
                let dx = if matches!(p.font, Font::Label) { 0 } else { (pw - sz.cx).max(0) };
                TextOutW(mem, x + dx, y, t.as_ptr(), (t.len() - 1) as i32);
                x += pw;
            }
            top += size.height + st.px(ROW_GAP);
        }
    });

    BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old_bmp);
    DeleteObject(bmp as HGDIOBJ);
    DeleteDC(mem);
    EndPaint(hwnd, &ps);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp == TIMER_ID => {
            tick(hwnd);
            0
        }
        WM_TIMER if wp == WATCH_ID => {
            watch();
            0
        }
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_HOTKEY if wp as i32 == HOTKEY_ID => {
            let cfg = STATE.with(|s| s.borrow().as_ref().map(|st| st.cfg));
            if let Some(mut cfg) = cfg {
                cfg.enabled = !cfg.enabled;
                set_config(cfg, true);
                if let Some(cb) = TOGGLED.lock().ok().and_then(|g| *g) {
                    cb(cfg.enabled);
                }
            }
            0
        }
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION if wp != 0 => {
            // Signing out / shutting down: Windows may end the process without
            // our normal quit path, so drop the sampler (and its machine-wide
            // ETW trace) here on the thread that owns it.
            STATE.with(|s| {
                if let Ok(mut s) = s.try_borrow_mut() {
                    if let Some(st) = s.as_mut() {
                        st.sampler = None;
                    }
                }
            });
            crate::sensors::stop_overlay_trace();
            // And hand controlled fans back to the BIOS.
            crate::fans::shutdown();
            crate::power::shutdown();
            crate::worker::shutdown(std::time::Duration::from_secs(3));
            crate::devices::lamparray::release_all();
            crate::devices::smbus_boards::release_all();
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Called (on the overlay thread) when the hotkey toggles the overlay, so
/// the app can save the new on/off state.
static TOGGLED: Mutex<Option<fn(bool)>> = Mutex::new(None);

pub fn on_hotkey_toggle(cb: fn(bool)) {
    if let Ok(mut g) = TOGGLED.lock() {
        *g = Some(cb);
    }
}
