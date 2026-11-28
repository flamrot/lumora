//! Performance overlay: a small translucent, always-on-top, click-through
//! bar (FPS, CPU, GPU, RAM) drawn with GDI on its own thread, so it keeps
//! working while the main window is hidden in the tray.
//!
//! No injection into games: it's an ordinary topmost window, so it shows
//! over borderless/windowed games but not exclusive fullscreen.

use crate::sensors::{Sampler, Snapshot};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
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

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayConfig {
    pub enabled: bool,
    pub corner: Corner,
    pub show_fps: bool,
    pub show_cpu: bool,
    pub show_gpu: bool,
    pub show_ram: bool,
    /// 0.3 ..= 1.0
    pub opacity: f32,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            corner: Corner::TopLeft,
            show_fps: true,
            show_cpu: true,
            show_gpu: true,
            show_ram: true,
            opacity: 0.85,
        }
    }
}

const WM_APP_CONFIG: u32 = WM_APP + 1;
const HOTKEY_ID: i32 = 1;
const TIMER_ID: usize = 1;
const MARGIN: i32 = 8;
const PAD_X: i32 = 10;
const PAD_Y: i32 = 5;

static THREAD_ID: AtomicU32 = AtomicU32::new(0);
static HOTKEY_OK: AtomicBool = AtomicBool::new(false);
static READY: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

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
}

struct State {
    hwnd: HWND,
    cfg: OverlayConfig,
    visible: bool,
    sampler: Option<Sampler>,
    snap: Snapshot,
    fonts: [HFONT; 3],
    pieces: Vec<Piece>,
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
                fonts: [make_font(13, FW_BOLD as i32), make_font(15, FW_SEMIBOLD as i32), make_font(12, FW_NORMAL as i32)],
                pieces: Vec::new(),
            })
        });
        take_pending_config();
        signal_ready();

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if msg.hwnd.is_null() && msg.message == WM_APP_CONFIG {
                take_pending_config();
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn take_pending_config() {
    let Some(cfg) = PENDING.lock().unwrap_or_else(|p| p.into_inner()).take() else { return };
    set_config(cfg);
}

fn set_config(cfg: OverlayConfig) {
    let hwnd = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let st = s.as_mut()?;
        st.cfg = cfg;
        Some(st.hwnd)
    });
    let Some(hwnd) = hwnd else { return };
    unsafe {
        let alpha = (cfg.opacity.clamp(0.3, 1.0) * 255.0) as u8;
        SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
    }
    set_visible(cfg.enabled);
}

fn set_visible(on: bool) {
    let hwnd = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let st = s.as_mut()?;
        st.visible = on;
        if on && st.sampler.is_none() {
            st.sampler = Some(Sampler::new());
        }
        Some(st.hwnd)
    });
    let Some(hwnd) = hwnd else { return };
    unsafe {
        if on {
            tick(hwnd);
            SetTimer(hwnd, TIMER_ID, crate::sensors::INTERVAL.as_millis() as u32, None);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        } else {
            KillTimer(hwnd, TIMER_ID);
            ShowWindow(hwnd, SW_HIDE);
        }
    }
}

fn fmt(v: f32, decimals: usize) -> String {
    format!("{v:.decimals$}")
}

fn build_pieces(cfg: &OverlayConfig, s: &Snapshot) -> Vec<Piece> {
    let mut p: Vec<Piece> = Vec::new();
    let group = |p: &mut Vec<Piece>, label: &str, color: COLORREF, items: Vec<(String, Font, COLORREF)>| {
        if items.is_empty() {
            return;
        }
        if !p.is_empty() {
            p.push(Piece { text: "|".into(), color: SEP, font: Font::Value, gap_before: 10 });
        }
        p.push(Piece { text: label.into(), color, font: Font::Label, gap_before: if p.is_empty() { 0 } else { 10 } });
        let mut first = true;
        for (text, font, c) in items {
            let gap = match (first, font) {
                (true, _) => 6,
                (false, Font::Small) => 1,
                (false, _) => 6,
            };
            p.push(Piece { text, color: c, font, gap_before: gap });
            first = false;
        }
    };

    if cfg.show_fps {
        let mut v = Vec::new();
        if let Some(f) = s.fps {
            v.push((fmt(f, 0), Font::Value, VALUE));
            if let (Some(lo), Some(hi)) = (s.fps_low, s.fps_high) {
                v.push((format!("↓{}", fmt(lo, 0)), Font::Small, UNIT));
                v.push((format!("↑{}", fmt(hi, 0)), Font::Small, UNIT));
            }
        } else {
            v.push(("–".into(), Font::Value, UNIT));
        }
        group(&mut p, "FPS", C_FPS, v);
    }
    if cfg.show_cpu {
        let mut v = Vec::new();
        if let Some(u) = s.cpu_usage {
            v.push((format!("{}%", fmt(u, 0)), Font::Value, VALUE));
        }
        if let Some(m) = s.cpu_usage_max_core {
            v.push((format!("↑{}%", fmt(m, 0)), Font::Small, UNIT));
        }
        if let Some(t) = s.cpu_temp {
            v.push((format!("{}°C", fmt(t, 0)), Font::Value, VALUE));
        }
        if let (Some(a), Some(m)) = (s.cpu_clock_avg_ghz, s.cpu_clock_max_ghz) {
            v.push((format!("{}/{}", fmt(a, 2), fmt(m, 2)), Font::Value, VALUE));
            v.push(("GHz".into(), Font::Small, UNIT));
        }
        group(&mut p, "CPU", C_CPU, v);
    }
    if cfg.show_gpu {
        let mut v = Vec::new();
        if let Some(u) = s.gpu_usage {
            v.push((format!("{}%", fmt(u, 0)), Font::Value, VALUE));
        }
        if let Some(t) = s.gpu_temp {
            v.push((format!("{}°C", fmt(t, 0)), Font::Value, VALUE));
        }
        if let (Some(u), Some(t)) = (s.vram_used_gb, s.vram_total_gb) {
            v.push((format!("{}/{}", fmt(u, 1), fmt(t, 1)), Font::Value, VALUE));
            v.push(("GB".into(), Font::Small, UNIT));
        }
        group(&mut p, "GPU", C_GPU, v);
    }
    if cfg.show_ram {
        let mut v = Vec::new();
        if let (Some(u), Some(t)) = (s.ram_used_gb, s.ram_total_gb) {
            v.push((format!("{}/{}", fmt(u, 1), fmt(t, 1)), Font::Value, VALUE));
            v.push(("GB".into(), Font::Small, UNIT));
        }
        group(&mut p, "RAM", C_RAM, v);
    }
    p
}

/// Measure pieces with the given fonts: (widths, total width, height).
unsafe fn measure(hdc: HDC, fonts: &[HFONT; 3], pieces: &[Piece]) -> (Vec<i32>, i32, i32) {
    let mut widths = Vec::with_capacity(pieces.len());
    let mut total = 0;
    let mut height = 0;
    for p in pieces {
        SelectObject(hdc, fonts[p.font as usize] as HGDIOBJ);
        let w = wide(&p.text);
        let mut sz = SIZE { cx: 0, cy: 0 };
        GetTextExtentPoint32W(hdc, w.as_ptr(), (w.len() - 1) as i32, &mut sz);
        widths.push(sz.cx);
        total += p.gap_before + sz.cx;
        height = height.max(sz.cy);
    }
    (widths, total, height)
}

/// Sample sensors, rebuild the text, resize/reposition, repaint.
unsafe fn tick(hwnd: HWND) {
    let layout = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let st = s.as_mut()?;
        if !st.visible {
            return None;
        }
        if let Some(sm) = st.sampler.as_mut() {
            st.snap = sm.sample();
        }
        st.pieces = build_pieces(&st.cfg, &st.snap);
        let hdc = GetDC(hwnd);
        let (_, w, h) = measure(hdc, &st.fonts, &st.pieces);
        ReleaseDC(hwnd, hdc);
        Some((w + PAD_X * 2, h + PAD_Y * 2, st.cfg.corner))
    });
    let Some((w, h, corner)) = layout else { return };
    // Follow the monitor of the foreground window (the game), not just the
    // primary display.
    let mut mi: MONITORINFO = std::mem::zeroed();
    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    let mon = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
    let r = if GetMonitorInfoW(mon, &mut mi) != 0 {
        mi.rcMonitor
    } else {
        RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) }
    };
    let (x, y) = match corner {
        Corner::TopLeft => (r.left + MARGIN, r.top + MARGIN),
        Corner::TopRight => (r.right - w - MARGIN, r.top + MARGIN),
        Corner::BottomLeft => (r.left + MARGIN, r.bottom - h - MARGIN),
        Corner::BottomRight => (r.right - w - MARGIN, r.bottom - h - MARGIN),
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
        let (widths, _, line_h) = measure(mem, &st.fonts, &st.pieces);
        let mut x = PAD_X;
        for (p, pw) in st.pieces.iter().zip(widths) {
            x += p.gap_before;
            SelectObject(mem, st.fonts[p.font as usize] as HGDIOBJ);
            let mut sz = SIZE { cx: 0, cy: 0 };
            let t = wide(&p.text);
            GetTextExtentPoint32W(mem, t.as_ptr(), (t.len() - 1) as i32, &mut sz);
            // Bottom-align so small units sit on the value baseline.
            let y = PAD_Y + (line_h - sz.cy) - if matches!(p.font, Font::Small) { 1 } else { 0 };
            SetTextColor(mem, p.color);
            TextOutW(mem, x, y, t.as_ptr(), (t.len() - 1) as i32);
            x += pw;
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
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_HOTKEY if wp as i32 == HOTKEY_ID => {
            let cfg = STATE.with(|s| s.borrow().as_ref().map(|st| st.cfg));
            if let Some(mut cfg) = cfg {
                cfg.enabled = !cfg.enabled;
                set_config(cfg);
                if let Some(cb) = TOGGLED.lock().ok().and_then(|g| *g) {
                    cb(cfg.enabled);
                }
            }
            0
        }
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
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
