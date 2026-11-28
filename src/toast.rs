//! A small on-screen notice (e.g. "Mic muted") shown briefly at the top of
//! the screen the user is looking at, and the mic mute hotkey. Both live on
//! their own thread with a message loop.
//!
//! The notice is click-through and never takes focus. Like the overlay, it
//! shows over windowed and borderless games, not exclusive fullscreen.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, VK_F10,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const MIC_HOTKEY_LABEL: &str = "Ctrl+Shift+F10";

const WM_APP_SHOW: u32 = WM_APP + 1;
const MIC_HOTKEY: i32 = 1;
const HIDE_TIMER: usize = 1;
const SHOW_MS: u32 = 1500;

static THREAD: AtomicU32 = AtomicU32::new(0);
static MIC_HOTKEY_OK: AtomicBool = AtomicBool::new(false);
static MESSAGE: Mutex<Option<(String, (u8, u8, u8))>> = Mutex::new(None);

thread_local! {
    /// What the window shows: text, accent colour, monitor DPI.
    static SHOWN: RefCell<(String, COLORREF, u32)> = const { RefCell::new((String::new(), 0, 96)) };
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}
const BG: COLORREF = rgb(14, 16, 20);
const TEXT: COLORREF = rgb(240, 242, 245);

/// Was the mic hotkey registered? (Another app may already own it.)
pub fn mic_hotkey_registered() -> bool {
    MIC_HOTKEY_OK.load(Ordering::SeqCst)
}

/// Start the notice/hotkey thread (once).
pub fn spawn() {
    if THREAD.load(Ordering::SeqCst) != 0 {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new().name("lumora-toast".into()).spawn(move || run(tx));
    // Wait briefly so callers can tell whether the hotkey registered.
    let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
}

/// Show `text` for a moment, with a coloured accent bar.
pub fn show(text: &str, accent: (u8, u8, u8)) {
    *MESSAGE.lock().unwrap_or_else(|p| p.into_inner()) = Some((text.to_string(), accent));
    let tid = THREAD.load(Ordering::SeqCst);
    if tid != 0 {
        unsafe { PostThreadMessageW(tid, WM_APP_SHOW, 0, 0) };
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn run(ready: std::sync::mpsc::Sender<()>) {
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = wide("LumoraToast");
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
        let title = wide("Lumora notice");
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0, 0, 200, 44,
            std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null(),
        );
        if hwnd.is_null() {
            let _ = ready.send(());
            return;
        }
        SetLayeredWindowAttributes(hwnd, 0, 235, LWA_ALPHA);
        let round: u32 = 2; // DWMWCP_ROUND
        DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE as u32, (&round as *const u32).cast(), 4);
        // Ctrl+Shift+F10 mutes/unmutes the mic from anywhere. (Not
        // Ctrl+Shift+M: Teams and others use it for their own mute.)
        let ok = RegisterHotKey(hwnd, MIC_HOTKEY, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, VK_F10 as u32) != 0;
        MIC_HOTKEY_OK.store(ok, Ordering::SeqCst);
        THREAD.store(GetCurrentThreadId(), Ordering::SeqCst);
        let _ = ready.send(());

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if msg.hwnd.is_null() && msg.message == WM_APP_SHOW {
                show_now(hwnd);
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe fn show_now(hwnd: HWND) {
    let Some((text, (r, g, b))) = MESSAGE.lock().unwrap_or_else(|p| p.into_inner()).take() else { return };
    // The monitor the user is looking at (the foreground window's).
    let fg = GetForegroundWindow();
    let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTOPRIMARY);
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(mon, &mut info) == 0 {
        return;
    }
    let (mut dx, mut dy) = (96u32, 96u32);
    if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) != 0 {
        dx = 96;
    }
    let px = |v: i32| (v as f32 * dx as f32 / 96.0).round() as i32;
    SHOWN.with(|s| *s.borrow_mut() = (text, rgb(r, g, b), dx));
    let (w, h) = (px(200), px(44));
    let m = info.rcMonitor;
    let x = m.left + (m.right - m.left - w) / 2;
    let y = m.top + px(64);
    SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    InvalidateRect(hwnd, std::ptr::null(), 1);
    SetTimer(hwnd, HIDE_TIMER, SHOW_MS, None);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY if wp as i32 == MIC_HOTKEY => {
            crate::audio::send(crate::audio::Command::ToggleMicMute);
            0
        }
        WM_TIMER if wp == HIDE_TIMER => {
            KillTimer(hwnd, HIDE_TIMER);
            ShowWindow(hwnd, SW_HIDE);
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            SHOWN.with(|s| {
                let (text, accent, dpi) = &*s.borrow();
                let px = |v: i32| (v as f32 * *dpi as f32 / 96.0).round() as i32;
                let bg = CreateSolidBrush(BG);
                FillRect(hdc, &rc, bg);
                DeleteObject(bg as HGDIOBJ);
                // Accent bar on the left.
                let bar = RECT { left: rc.left, top: rc.top, right: rc.left + px(5), bottom: rc.bottom };
                let ab = CreateSolidBrush(*accent);
                FillRect(hdc, &bar, ab);
                DeleteObject(ab as HGDIOBJ);
                let face = wide("Segoe UI");
                let font = CreateFontW(
                    -px(16), 0, 0, 0, FW_SEMIBOLD as i32, 0, 0, 0,
                    DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32,
                    CLEARTYPE_QUALITY as u32, (DEFAULT_PITCH | FF_SWISS) as u32, face.as_ptr(),
                );
                let old = SelectObject(hdc, font as HGDIOBJ);
                SetBkMode(hdc, TRANSPARENT as i32);
                SetTextColor(hdc, TEXT);
                // Always a real, NUL-terminated buffer: an empty Vec's pointer
                // is dangling, and DrawTextW reads it even for a count of 0.
                let mut wtext = wide(text);
                let mut trc = RECT { left: rc.left + px(5), ..rc };
                if wtext.len() > 1 {
                    DrawTextW(hdc, wtext.as_mut_ptr(), -1, &mut trc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                }
                SelectObject(hdc, old);
                DeleteObject(font as HGDIOBJ);
            });
            EndPaint(hwnd, &ps);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
