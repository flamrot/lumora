//! A small on-screen notice (e.g. "Mic muted") shown briefly at the top of
//! the screen the user is looking at, and the mic mute hotkey. The notice is
//! click-through, never takes focus and shows over fullscreen apps too.

use crate::platform::macos::{hotkeys, on_main, panel};
use global_hotkey::hotkey::Code;
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSAttributedStringNSStringDrawing, NSFont, NSFontWeightSemibold, NSPanel, NSScreen};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use std::cell::{OnceCell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

pub const MIC_HOTKEY_LABEL: &str = "Ctrl+Shift+F10";

const SHOW: Duration = Duration::from_millis(1500);
const BG: (u8, u8, u8) = (14, 16, 20);
const TEXT: (u8, u8, u8) = (240, 242, 245);
const ACCENT_W: f64 = 5.0;
const FONT_SIZE: f64 = 16.0;

static MIC_HOTKEY_OK: AtomicBool = AtomicBool::new(false);
static SPAWNED: AtomicBool = AtomicBool::new(false);
/// Bumped per notice, so only the latest one's timer hides the window.
static SHOWN_ID: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static PANEL: OnceCell<Retained<NSPanel>> = const { OnceCell::new() };
    /// What the window shows: text and accent colour.
    static SHOWN: RefCell<(String, (u8, u8, u8))> = const { RefCell::new((String::new(), (0, 0, 0))) };
}

/// Was the mic hotkey registered? (Another app may already own it.)
pub fn mic_hotkey_registered() -> bool {
    MIC_HOTKEY_OK.load(Ordering::SeqCst)
}

/// Register the mic hotkey (once). Ctrl+Shift+F10 mutes/unmutes the mic from
/// anywhere (not Ctrl+Shift+M: Teams and others use it for their own mute).
pub fn spawn() {
    if !SPAWNED.swap(true, Ordering::SeqCst) {
        hotkeys::register(hotkeys::ctrl_shift(Code::F10), &MIC_HOTKEY_OK, || {
            crate::audio::send(crate::audio::Command::ToggleMicMute)
        });
    }
}

/// Show `text` for a moment, with a coloured accent bar. Any thread.
pub fn show(text: &str, accent: (u8, u8, u8)) {
    let id = SHOWN_ID.fetch_add(1, Ordering::SeqCst) + 1;
    let text = text.to_string();
    on_main(move || show_now(text, accent));
    std::thread::spawn(move || {
        std::thread::sleep(SHOW);
        on_main(move || {
            if SHOWN_ID.load(Ordering::SeqCst) == id {
                PANEL.with(|p| p.get().map(|p| p.orderOut(None)));
            }
        });
    });
}

fn font() -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(FONT_SIZE, unsafe { NSFontWeightSemibold })
}

fn show_now(text: String, accent: (u8, u8, u8)) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // The screen with the menu bar the user is using (the active app's).
    let Some(screen) = NSScreen::mainScreen(mtm) else { return };
    let f = screen.frame();
    // 200 x 44 like Windows, wider for a long notice.
    let w = (panel::text(&text, &font(), TEXT).size().width + ACCENT_W + 32.0).max(200.0).ceil();
    let h = 44.0;
    let origin = NSPoint::new(f.origin.x + (f.size.width - w) / 2.0, f.origin.y + f.size.height - 64.0 - h);
    SHOWN.with(|s| *s.borrow_mut() = (text, accent));
    PANEL.with(|p| {
        let p = p.get_or_init(|| panel::new(mtm, paint));
        p.setAlphaValue(235.0 / 255.0);
        p.setFrame_display(NSRect::new(origin, NSSize::new(w, h)), true);
        if let Some(v) = p.contentView() {
            v.setNeedsDisplay(true);
        }
        p.orderFrontRegardless();
    });
}

fn paint(size: NSSize) {
    SHOWN.with(|s| {
        let (text, accent) = &*s.borrow();
        panel::rounded_background(size, 8.0, BG);
        panel::color(*accent).setFill();
        objc2_app_kit::NSBezierPath::fillRect(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(ACCENT_W, size.height)));
        let t = panel::text(text, &font(), TEXT);
        let ts = t.size();
        let x = ACCENT_W + (size.width - ACCENT_W - ts.width) / 2.0;
        panel::draw(&t, x, (size.height - ts.height) / 2.0);
    });
}
