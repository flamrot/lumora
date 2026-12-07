//! Performance overlay on macOS: a small translucent, click-through bar (CPU,
//! GPU, RAM) in a floating window above other apps, fullscreen ones included,
//! on every Space. A thread of its own samples the sensors and decides when
//! the bar shows, so it keeps working while the main window is hidden; the
//! main thread only draws. No FPS: macOS has no way to measure another app's
//! frame rate from outside it.

pub use crate::overlay_types::*;
use crate::platform::macos::{hotkeys, on_main, panel};
use crate::sensors::{FpsMode, Sampler, Snapshot};
use global_hotkey::hotkey::Code;
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing, NSFont, NSFontWeightBold, NSFontWeightRegular, NSFontWeightSemibold, NSPanel,
    NSScreen,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use std::cell::{OnceCell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

pub const HOTKEY_LABEL: &str = "Ctrl+Shift+F9";

/// "In games" mode: checks once a second whether a game is in front.
const WATCH: Duration = Duration::from_secs(1);
/// How long the bar shows after a settings change in "In games" mode, so
/// the change can be seen without starting a game.
const PREVIEW: Duration = Duration::from_secs(6);
const ROW_GAP: f64 = 2.0;
const MARGIN: f64 = 8.0;
const PAD_X: f64 = 10.0;
const PAD_Y: f64 = 5.0;

type Rgb = (u8, u8, u8);
const BG: Rgb = (14, 16, 20);
const VALUE: Rgb = (240, 242, 245);
const UNIT: Rgb = (150, 156, 166);
const SEP: Rgb = (80, 86, 96);
const C_CPU: Rgb = (255, 209, 102);
const C_GPU: Rgb = (6, 214, 160);
const C_RAM: Rgb = (179, 136, 255);

static HOTKEY_OK: AtomicBool = AtomicBool::new(false);
static TOGGLED: Mutex<Option<fn(bool)>> = Mutex::new(None);

/// What the overlay thread works from; `CV` wakes it.
struct Ctl {
    cfg: Option<OverlayConfig>,
    preview_until: Option<Instant>,
    /// Settings changed: re-decide now.
    changed: bool,
    stop: bool,
    running: bool,
    stopped: bool,
}
static CTL: Mutex<Ctl> =
    Mutex::new(Ctl { cfg: None, preview_until: None, changed: false, stop: false, running: false, stopped: false });
static CV: Condvar = Condvar::new();

fn ctl() -> std::sync::MutexGuard<'static, Ctl> {
    CTL.lock().unwrap_or_else(|p| p.into_inner())
}

/// The overlay is built in on macOS.
pub fn available() -> bool {
    true
}

/// Was the global hotkey registered? (Another app may already own it.)
pub fn hotkey_registered() -> bool {
    HOTKEY_OK.load(Ordering::SeqCst)
}

/// Called (on the main thread) when the hotkey toggles the overlay, so the
/// app can save the new on/off state.
pub fn on_hotkey_toggle(cb: fn(bool)) {
    *TOGGLED.lock().unwrap_or_else(|p| p.into_inner()) = Some(cb);
}

/// Start the overlay thread (once). Call `apply` to change settings.
pub fn spawn(cfg: OverlayConfig) {
    {
        let mut c = ctl();
        if c.running {
            drop(c);
            return apply(cfg);
        }
        c.running = true;
        c.cfg = Some(cfg);
        c.changed = true;
    }
    std::thread::Builder::new().name("overlay".into()).spawn(run).expect("failed to start overlay thread");
    // Ctrl+Shift+F9 toggles the overlay from anywhere, even in a game.
    hotkeys::register(hotkeys::ctrl_shift(Code::F9), &HOTKEY_OK, toggle);
}

/// Send new settings (show/hide, corner, which stats) to the overlay. In
/// "In games" mode a change shows the bar for a moment (a preview).
pub fn apply(cfg: OverlayConfig) {
    let mut c = ctl();
    // An identical config (e.g. the app saving a hotkey toggle) keeps the
    // preview that is already running.
    if c.cfg != Some(cfg) {
        c.preview_until = Some(Instant::now() + PREVIEW);
        c.cfg = Some(cfg);
    }
    c.changed = true;
    CV.notify_all();
}

/// Re-evaluate after a setting that isn't the overlay's own changed (e.g. a
/// game profile's overlay choice). No preview.
pub fn recheck() {
    ctl().changed = true;
    CV.notify_all();
}

/// Stop the overlay thread and wait (up to 3 s) until it has released its
/// sensors. Call before exiting the process.
pub fn shutdown() {
    let mut c = ctl();
    if !c.running {
        return;
    }
    c.stop = true;
    CV.notify_all();
    let _ = CV.wait_timeout_while(c, Duration::from_secs(3), |c| !c.stopped);
}

/// The hotkey (main thread): flip the master switch and tell the app.
fn toggle() {
    let on = {
        let mut c = ctl();
        let Some(cfg) = c.cfg.as_mut() else { return };
        cfg.enabled = !cfg.enabled;
        let on = cfg.enabled;
        c.preview_until = Some(Instant::now() + PREVIEW);
        c.changed = true;
        CV.notify_all();
        on
    };
    // Unlocked: saving the setting calls `apply` again.
    if let Some(cb) = *TOGGLED.lock().unwrap_or_else(|p| p.into_inner()) {
        cb(on);
    }
}

/// Should the bar be on screen now? The game's profile decides first (show
/// or hide for that game), then the Show setting.
fn desired(cfg: &OverlayConfig) -> bool {
    if !any_stat(cfg) {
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

/// A stat macOS can show is chosen (FPS can't be measured here).
fn any_stat(cfg: &OverlayConfig) -> bool {
    OverlayConfig { show_fps: false, ..*cfg }.any_stat()
}

/// Games are watched in "In games" mode, and whenever a game profile shows
/// or hides the overlay for its game.
fn watching(cfg: &OverlayConfig) -> bool {
    (cfg.enabled && any_stat(cfg) && cfg.when == When::InGames) || crate::profiles::any_overlay_choice()
}

fn run() {
    let mut sampler: Option<Sampler> = None;
    let mut shown = false;
    let mut misses = 0u8;
    let mut last_check = Instant::now();
    loop {
        let (cfg, previewing, changed) = {
            let c = ctl();
            let watch = c.cfg.as_ref().is_some_and(watching);
            let wait = if shown {
                crate::sensors::INTERVAL
            } else if watch {
                WATCH
            } else {
                Duration::from_secs(3600)
            };
            let mut c = CV.wait_timeout_while(c, wait, |c| !c.changed && !c.stop).unwrap_or_else(|p| p.into_inner()).0;
            if c.stop {
                break;
            }
            let previewing = c.preview_until.is_some_and(|t| Instant::now() < t);
            (c.cfg.unwrap_or_default(), previewing, std::mem::take(&mut c.changed))
        };
        let on = cfg.enabled && any_stat(&cfg);
        if changed {
            // Settings changed: follow them straight away.
            shown = (on && previewing) || desired(&cfg);
            misses = 0;
            last_check = Instant::now();
        } else if last_check.elapsed() >= WATCH && (watching(&cfg) || shown && previewing) {
            last_check = Instant::now();
            // Hide only when the game has been gone for two checks, so a
            // brief focus change doesn't restart the sensors.
            if (on && previewing) || desired(&cfg) {
                misses = 0;
                shown = true;
            } else if shown {
                misses += 1;
                shown = misses < 2;
            }
        }
        if shown {
            let snap = sampler.get_or_insert_with(|| Sampler::new(FpsMode::Off, false)).sample();
            let rows = build_rows(&cfg, &snap);
            on_main(move || draw(rows, cfg));
        } else if sampler.take().is_some() {
            // Hidden: release the sensors.
            on_main(hide);
        }
    }
    drop(sampler);
    on_main(hide);
    let mut c = ctl();
    c.stopped = true;
    CV.notify_all();
}

#[derive(Clone, Copy)]
enum Font {
    Label,
    Value,
    Small,
}

struct Piece {
    text: String,
    color: Rgb,
    font: Font,
    gap_before: f64,
    /// Widest text this slot shows (e.g. "100%"). The slot is at least this
    /// wide and the value is right-aligned in it, so the bar doesn't change
    /// width as the numbers change.
    template: Option<&'static str>,
}

fn fmt(v: f32, decimals: usize) -> String {
    format!("{v:.decimals$}")
}

/// The text to draw, as rows of pieces: one row when horizontal, one row per
/// group (CPU, GPU, RAM) when vertical.
fn build_rows(cfg: &OverlayConfig, s: &Snapshot) -> Vec<Vec<Piece>> {
    let vertical = cfg.layout == Layout::Vertical;
    let mut rows: Vec<Vec<Piece>> = Vec::new();
    type Item = (String, Font, Rgb, Option<&'static str>);
    let group = |rows: &mut Vec<Vec<Piece>>, label: &str, color: Rgb, items: Vec<Item>| {
        if items.is_empty() {
            return;
        }
        if vertical || rows.is_empty() {
            rows.push(Vec::new());
        }
        let p = rows.last_mut().expect("a row was just ensured");
        if !p.is_empty() {
            p.push(Piece { text: "|".into(), color: SEP, font: Font::Value, gap_before: 10.0, template: None });
        }
        let gap = if p.is_empty() { 0.0 } else { 10.0 };
        p.push(Piece { text: label.into(), color, font: Font::Label, gap_before: gap, template: None });
        for (i, (text, font, c, template)) in items.into_iter().enumerate() {
            let gap = if i > 0 && matches!(font, Font::Small) { 1.0 } else { 6.0 };
            p.push(Piece { text, color: c, font, gap_before: gap, template });
        }
    };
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

// ---- Drawing (main thread) ----

thread_local! {
    static PANEL: OnceCell<Retained<NSPanel>> = const { OnceCell::new() };
    /// What the bar shows and its size scale.
    static SHOWN: RefCell<(Vec<Vec<Piece>>, f64)> = const { RefCell::new((Vec::new(), 1.0)) };
}

fn font(f: Font, scale: f64) -> Retained<NSFont> {
    // Digits all the same width, so values don't wobble as they change.
    unsafe {
        match f {
            Font::Label => NSFont::systemFontOfSize_weight(13.0 * scale, NSFontWeightBold),
            Font::Value => NSFont::monospacedDigitSystemFontOfSize_weight(15.0 * scale, NSFontWeightSemibold),
            Font::Small => NSFont::monospacedDigitSystemFontOfSize_weight(12.0 * scale, NSFontWeightRegular),
        }
    }
}

/// One measured row: slot widths, total width, height.
struct RowSize {
    widths: Vec<f64>,
    width: f64,
    height: f64,
}

/// Measure rows. A slot is as wide as its template (or its text, if wider).
/// With several rows, every row's label slot gets the same width so the
/// values line up.
fn measure(rows: &[Vec<Piece>], scale: f64) -> Vec<RowSize> {
    let fonts = [font(Font::Label, scale), font(Font::Value, scale), font(Font::Small, scale)];
    let mut out: Vec<RowSize> = rows
        .iter()
        .map(|pieces| {
            let mut row = RowSize { widths: Vec::with_capacity(pieces.len()), width: 0.0, height: 0.0 };
            for p in pieces {
                let f = &fonts[p.font as usize];
                let sz = panel::text(&p.text, f, p.color).size();
                let slot = p.template.map_or(sz.width, |t| panel::text(t, f, p.color).size().width.max(sz.width)).ceil();
                row.widths.push(slot);
                row.width += p.gap_before * scale + slot;
                row.height = row.height.max(sz.height.ceil());
            }
            row
        })
        .collect();
    if out.len() > 1 {
        let label = out.iter().filter_map(|r| r.widths.first().copied()).fold(0.0, f64::max);
        for r in &mut out {
            if let Some(first) = r.widths.first_mut() {
                r.width += label - *first;
                *first = label;
            }
        }
    }
    out
}

fn hide() {
    PANEL.with(|p| p.get().map(|p| p.orderOut(None)));
}

/// Resize and place the bar for these rows, then redraw it.
fn draw(rows: Vec<Vec<Piece>>, cfg: OverlayConfig) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    if rows.is_empty() {
        // The chosen stats aren't available (yet): no empty box.
        return hide();
    }
    let scale = cfg.size.scale() as f64;
    let sizes = measure(&rows, scale);
    let w = sizes.iter().map(|r| r.width).fold(0.0, f64::max) + PAD_X * scale * 2.0;
    let h = sizes.iter().map(|r| r.height).sum::<f64>()
        + ROW_GAP * scale * (sizes.len() as f64 - 1.0)
        + PAD_Y * scale * 2.0;
    // The screen with the menu bar the user is using (the active app's),
    // inside the menu bar, the notch and the Dock.
    let Some(screen) = NSScreen::mainScreen(mtm) else { return };
    let r = screen.visibleFrame();
    let m = MARGIN * scale;
    let (left, right) = (r.origin.x + m, r.origin.x + r.size.width - w - m);
    let (top, bottom) = (r.origin.y + r.size.height - h - m, r.origin.y + m);
    let origin = match cfg.corner {
        Corner::TopLeft => NSPoint::new(left, top),
        Corner::TopRight => NSPoint::new(right, top),
        Corner::BottomLeft => NSPoint::new(left, bottom),
        Corner::BottomRight => NSPoint::new(right, bottom),
    };
    SHOWN.with(|s| *s.borrow_mut() = (rows, scale));
    PANEL.with(|p| {
        let p = p.get_or_init(|| panel::new(mtm, paint));
        p.setAlphaValue(cfg.opacity.clamp(0.3, 1.0) as f64);
        p.setFrame_display(NSRect::new(origin, NSSize::new(w.ceil(), h.ceil())), false);
        if let Some(v) = p.contentView() {
            v.setNeedsDisplay(true);
        }
        // Re-asserted each tick: another app's window may have come above.
        p.orderFrontRegardless();
    });
}

fn paint(size: NSSize) {
    SHOWN.with(|s| {
        let (rows, scale) = &*s.borrow();
        let scale = *scale;
        panel::rounded_background(size, 8.0, BG);
        let fonts = [font(Font::Label, scale), font(Font::Value, scale), font(Font::Small, scale)];
        let mut top = PAD_Y * scale;
        for (pieces, row) in rows.iter().zip(measure(rows, scale)) {
            let mut x = PAD_X * scale;
            for (p, &slot) in pieces.iter().zip(&row.widths) {
                x += p.gap_before * scale;
                let t = panel::text(&p.text, &fonts[p.font as usize], p.color);
                let sz = t.size();
                // Bottom-aligned so small units sit on the value baseline;
                // values right-aligned in their slot, labels left-aligned.
                let y = top + (row.height - sz.height) - if matches!(p.font, Font::Small) { scale } else { 0.0 };
                let dx = if matches!(p.font, Font::Label) { 0.0 } else { (slot - sz.width).max(0.0) };
                panel::draw(&t, x + dx, y);
                x += slot;
            }
            top += row.height + ROW_GAP * scale;
        }
    });
}
