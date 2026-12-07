//! Menu bar icon + menu, window show/hide, and single-instance handling on
//! macOS.
//!
//! Lumora is a menu bar app that also has a window: while the window shows
//! it has a Dock icon and an app menu; closing the window hides it and the
//! Dock icon, leaving the menu bar icon. eframe stops calling `update` while
//! the window is hidden, so showing it goes straight to AppKit.
//!
//! One instance per user through an exclusive lock on a file in the settings
//! folder; a second launch asks the running one to show its window through a
//! Unix socket next to it. Opening Lumora.app again (Finder, Spotlight,
//! `open`) sends the running copy a "reopen" Apple event instead, which also
//! shows the window.

use crate::devices::Rgb;
use crate::effects::EffectKind;
use crate::platform::macos::on_main;
use crate::shared::Handle;
use anyhow::Result;
use eframe::egui;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSApplicationWillTerminateNotification, NSView, NSWindow};
use objc2_foundation::{NSAppleEventManager, NSNotificationCenter};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::os::fd::IntoRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::Duration;
use tray_icon::menu::accelerator::{Accelerator, Code, Modifiers};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

static CTX: OnceLock<egui::Context> = OnceLock::new();
/// The main NSWindow (retained for the life of the process), 0 until known.
static NS_WINDOW: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// The menu bar icon and its menu items live on the main thread.
    static TRAY: RefCell<Option<TrayIcon>> = const { RefCell::new(None) };
    /// "Lights off while gaming" (main thread only).
    static LIGHTS_ITEM: RefCell<Option<CheckMenuItem>> = const { RefCell::new(None) };
    /// The "Scenes" submenu and its items, one per scene, in order. Plain
    /// items (no check marks): eframe doesn't run the UI while the window is
    /// hidden, so marks couldn't be kept right from the menu.
    static SCENES: RefCell<Option<(Submenu, Vec<(String, MenuItem)>)>> = const { RefCell::new(None) };
    /// The overlay and mic items, until their shortcuts are shown.
    static HINTS: RefCell<Option<(MenuItem, MenuItem)>> = const { RefCell::new(None) };
}

/// Shared state for the overlay hotkey callback (a plain fn, no captures).
static HOTKEY_SHARED: OnceLock<Handle> = OnceLock::new();

/// Menu ids of scene items are "scene:<name>", so the click handler doesn't
/// need a lookup table that changes with the scene list.
const SCENE_ID_PREFIX: &str = "scene:";

/// Keep the Scenes submenu in step with the saved scenes (call from the UI
/// thread, e.g. each frame; cheap when nothing changed).
pub fn sync_scenes(names: &[&str]) {
    SCENES.with(|s| {
        let mut s = s.borrow_mut();
        let Some((menu, items)) = s.as_mut() else { return };
        if items.iter().map(|(n, _)| n.as_str()).eq(names.iter().copied()) {
            return;
        }
        for (_, item) in items.drain(..) {
            let _ = menu.remove(&item);
        }
        for &name in names {
            // Escape '&' so it isn't taken as a mnemonic marker.
            let item = MenuItem::with_id(format!("{SCENE_ID_PREFIX}{name}"), name.replace('&', "&&"), true, None);
            if menu.append(&item).is_ok() {
                items.push((name.to_string(), item));
            }
        }
        menu.set_enabled(!items.is_empty());
    });
}

/// Keep the check mark in step with the setting (call from the UI thread).
pub fn sync_lights_off(on: bool) {
    LIGHTS_ITEM.with(|i| {
        if let Some(item) = i.borrow().as_ref() {
            if item.is_checked() != on {
                item.set_checked(on);
            }
        }
    });
}

/// Is the menu bar icon up (so closing the window only hides it)?
pub fn is_active() -> bool {
    TRAY.with(|t| t.borrow().is_some())
}

/// Save settings, release devices and exit.
pub fn quit(_shared: &Handle) -> ! {
    quit_now()
}

fn quit_now() -> ! {
    crate::log::line("quit");
    crate::app::shutdown_all(Duration::from_secs(5));
    std::process::exit(0)
}

/// Run `f` on the main thread: now if already there, else queued.
fn main_thread(f: impl FnOnce(MainThreadMarker) + Send + 'static) {
    match MainThreadMarker::new() {
        Some(mtm) => f(mtm),
        None => on_main(move || f(MainThreadMarker::new().expect("on the main queue"))),
    }
}

fn ns_window(_mtm: MainThreadMarker) -> Option<&'static NSWindow> {
    let p = NS_WINDOW.load(Ordering::SeqCst) as *const NSWindow;
    // SAFETY: a retained NSWindow that is never released; used on the main thread.
    unsafe { p.as_ref() }
}

fn set_policy(mtm: MainThreadMarker, policy: NSApplicationActivationPolicy) {
    NSApplication::sharedApplication(mtm).setActivationPolicy(policy);
}

/// Bring the window (and the Dock icon) back and to the front.
fn show_now(mtm: MainThreadMarker) {
    set_policy(mtm, NSApplicationActivationPolicy::Regular);
    if let Some(w) = ns_window(mtm) {
        w.deminiaturize(None);
        w.makeKeyAndOrderFront(None);
    }
    #[allow(deprecated)] // `activate` needs macOS 14; Lumora supports 13.
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    if let Some(ctx) = CTX.get() {
        ctx.request_repaint();
    }
}

/// Hidden (not minimized): drop the Dock icon, as menu bar apps do.
fn hide_dock_icon_if_hidden(mtm: MainThreadMarker) {
    if ns_window(mtm).is_some_and(|w| !w.isVisible() && !w.isMiniaturized()) {
        set_policy(mtm, NSApplicationActivationPolicy::Accessory);
    }
}

/// The main window.
#[derive(Clone, Copy)]
pub struct Window;

impl Window {
    pub fn from_cc(cc: &eframe::CreationContext<'_>) -> Self {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let _ = CTX.set(cc.egui_ctx.clone());
        if let Ok(h) = cc.window_handle() {
            if let RawWindowHandle::AppKit(h) = h.as_raw() {
                // SAFETY: winit's NSView for this window, on the main thread.
                let view = unsafe { h.ns_view.cast::<NSView>().as_ref() };
                if let Some(w) = view.window() {
                    NS_WINDOW.store(Retained::into_raw(w) as usize, Ordering::SeqCst);
                }
            }
        }
        Self
    }

    pub fn show(&self, ctx: &egui::Context) {
        main_thread(show_now);
        ctx.request_repaint();
    }

    pub fn is_visible(&self) -> bool {
        MainThreadMarker::new().and_then(ns_window).is_some_and(|w| w.isVisible())
    }

    pub fn hide(&self) {
        main_thread(|mtm| {
            if let Some(w) = ns_window(mtm) {
                w.orderOut(None);
            }
            hide_dock_icon_if_hidden(mtm);
        });
    }
}

/// Called after every hide (and minimize): macOS reclaims idle memory on its
/// own, so this only drops the Dock icon once the window is really hidden
/// (the --tray startup hide goes through eframe, not `Window::hide`).
pub fn trim_memory_soon() {
    on_main(|| hide_dock_icon_if_hidden(MainThreadMarker::new().expect("on the main queue")));
}

fn lock_path() -> Option<std::path::PathBuf> {
    let dir = crate::config::app_dir()?;
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("instance.lock"))
}

/// The running instance listens here for "show" and "quit".
fn socket_path() -> Option<std::path::PathBuf> {
    Some(crate::config::app_dir()?.join("lumora.sock"))
}

/// Try to take the instance lock on a fresh open of the lock file.
/// Returns the fd on success (kept open = lock held).
fn try_lock() -> Option<i32> {
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(lock_path()?).ok()?;
    let fd = file.into_raw_fd();
    // SAFETY: fd is a valid, open descriptor we own.
    if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        Some(fd)
    } else {
        // SAFETY: closing our own descriptor.
        unsafe { libc::close(fd) };
        None
    }
}

static HELD: AtomicBool = AtomicBool::new(false);

/// Is a Lumora window/menu bar instance running?
pub fn instance_running() -> bool {
    if HELD.load(Ordering::SeqCst) {
        return true;
    }
    match try_lock() {
        Some(fd) => {
            // SAFETY: releasing the probe lock we just took.
            unsafe { libc::close(fd) };
            false
        }
        None => lock_path().is_some(),
    }
}

pub fn legacy_running() -> bool {
    false
}

/// Send one word to the running instance.
fn send(word: &str) -> bool {
    let Some(path) = socket_path() else { return false };
    let Ok(mut s) = UnixStream::connect(path) else { return false };
    let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
    s.write_all(word.as_bytes()).is_ok()
}

/// Ask the running instance to quit; true once it has (or none was running).
pub fn ask_running_to_quit(secs: u64) -> bool {
    if !instance_running() {
        return true;
    }
    send("quit");
    for _ in 0..secs * 10 {
        if !instance_running() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

pub fn claim_single_instance(takeover: bool) -> bool {
    if takeover {
        ask_running_to_quit(10);
    }
    match try_lock() {
        Some(_fd) => {
            // The descriptor stays open for the life of the process.
            HELD.store(true, Ordering::SeqCst);
            true
        }
        None => {
            // Already running: bring its window up instead of starting twice.
            if ask_running_to_show(20) {
                eprintln!("Lumora is already running; showing its window.");
            } else {
                eprintln!("Lumora is already running.");
            }
            false
        }
    }
}

pub fn ask_running_to_show(tries: u32) -> bool {
    for _ in 0..tries.max(1) {
        if send("show") {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

pub fn listen_for_other_instances(window: Window, ctx: egui::Context) {
    let Some(path) = socket_path() else { return };
    // We hold the instance lock, so a socket file left here is stale.
    let _ = std::fs::remove_file(&path);
    let Ok(listener) = UnixListener::bind(&path) else { return };
    std::thread::Builder::new()
        .name("instances".into())
        .spawn(move || {
            for mut conn in listener.incoming().flatten() {
                let _ = conn.set_read_timeout(Some(Duration::from_secs(1)));
                let mut word = String::new();
                let _ = (&mut conn).take(16).read_to_string(&mut word);
                match word.trim() {
                    "show" => window.show(&ctx),
                    "quit" => on_main(|| quit_now()),
                    _ => {}
                }
            }
        })
        .ok();
}

pub fn take_early_show_request() -> bool {
    false
}

define_class!(
    /// Receives the "reopen" Apple event (Lumora.app opened again, or its
    /// Dock icon clicked) and shows the window.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "LumoraReopenHandler"]
    struct ReopenHandler;

    impl ReopenHandler {
        #[unsafe(method(handleReopen:withReplyEvent:))]
        fn handle_reopen(&self, _event: &AnyObject, _reply: &AnyObject) {
            show_now(self.mtm());
        }
    }
);

/// Show the window on reopen, and quit cleanly from the app menu's Quit
/// (Cmd+Q), which exits without returning to main().
fn hook_app_events(mtm: MainThreadMarker) {
    let handler: Retained<ReopenHandler> = unsafe { msg_send![ReopenHandler::alloc(mtm), init] };
    // 'aevt' / 'rapp': kCoreEventClass / kAEReopenApplication.
    let (class, id): (u32, u32) = (u32::from_be_bytes(*b"aevt"), u32::from_be_bytes(*b"rapp"));
    let manager = NSAppleEventManager::sharedAppleEventManager();
    let _: () = unsafe {
        msg_send![&manager, setEventHandler: &*handler, andSelector: sel!(handleReopen:withReplyEvent:), forEventClass: class, andEventID: id]
    };
    // The event manager doesn't retain its handler.
    std::mem::forget(handler);

    let block = block2::RcBlock::new(|_: std::ptr::NonNull<objc2_foundation::NSNotification>| {
        crate::log::line("quit (app menu)");
        crate::app::shutdown_all(Duration::from_secs(5));
    });
    let observer = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSApplicationWillTerminateNotification),
            None,
            None,
            &block,
        )
    };
    std::mem::forget(observer);
}

const PRESETS: &[(&str, Rgb)] = &[
    ("Red", Rgb::new(255, 0, 0)),
    ("Green", Rgb::new(0, 255, 40)),
    ("Blue", Rgb::new(0, 60, 255)),
    ("Purple", Rgb::new(150, 0, 255)),
    ("White", Rgb::new(255, 255, 255)),
    ("Off", Rgb::new(0, 0, 0)),
];

/// Create the menu bar icon (kept in main-thread storage, see `TRAY`).
pub fn create(shared: Handle, window: Window, ctx: egui::Context) -> Result<()> {
    let mtm = MainThreadMarker::new().ok_or_else(|| anyhow::anyhow!("not on the main thread"))?;
    hook_app_events(mtm);
    let menu = Menu::new();
    let show = MenuItem::new("Show Lumora", true, None);
    let scenes = Submenu::new("Scenes", true);
    SCENES.with(|s| *s.borrow_mut() = Some((scenes.clone(), Vec::new())));
    {
        let s = shared.lock();
        let names: Vec<&str> = s.config.scenes.iter().map(|sc| sc.name.as_str()).collect();
        sync_scenes(&names);
    }
    let colors = Submenu::new("Colour", true);
    let mut color_ids: Vec<(MenuId, Rgb)> = Vec::new();
    for &(name, c) in PRESETS {
        let item = MenuItem::new(name, true, None);
        color_ids.push((item.id().clone(), c));
        colors.append(&item)?;
    }
    let effects = Submenu::new("Effect", true);
    let mut effect_ids: Vec<(MenuId, EffectKind)> = Vec::new();
    for kind in EffectKind::ALL {
        let item = MenuItem::new(kind.label(), true, None);
        effect_ids.push((item.id().clone(), kind));
        effects.append(&item)?;
    }
    let overlay_item = MenuItem::new("Performance overlay", true, None);
    let mic_item = MenuItem::new("Mute / unmute mic", true, None);
    // The hotkeys register on the main queue, queued at startup before this
    // ran; show each shortcut once its registration has had its turn.
    HINTS.with(|h| *h.borrow_mut() = Some((overlay_item.clone(), mic_item.clone())));
    on_main(|| {
        let shortcut = |item: &MenuItem, ok: bool, key: Code| {
            if ok {
                let _ = item.set_accelerator(Some(Accelerator::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), key)));
            }
        };
        if let Some((overlay, mic)) = HINTS.with(|h| h.borrow_mut().take()) {
            shortcut(&overlay, crate::overlay::hotkey_registered(), Code::F9);
            shortcut(&mic, crate::toast::mic_hotkey_registered(), Code::F10);
        }
    });
    // muda flips the check mark itself on click; the handler copies that state
    // into the config, and `sync_lights_off` follows changes made in Settings.
    let lights_off_initial = shared.lock().config.lights_off_in_games;
    let lights_off_item = CheckMenuItem::new("Lights off while gaming", true, lights_off_initial, None);
    LIGHTS_ITEM.with(|i| *i.borrow_mut() = Some(lights_off_item.clone()));
    let quit = MenuItem::new("Quit Lumora", true, None);
    menu.append_items(&[
        &show,
        &PredefinedMenuItem::separator(),
        &scenes,
        &colors,
        &effects,
        &overlay_item,
        &mic_item,
        &lights_off_item,
        &PredefinedMenuItem::separator(),
        &quit,
    ])?;

    // The overlay's own hotkey toggles it; save that state.
    let _ = HOTKEY_SHARED.set(shared.clone());
    crate::overlay::on_hotkey_toggle(|on| {
        if let Some(h) = HOTKEY_SHARED.get() {
            let mut s = h.lock();
            s.update(|cfg| cfg.overlay.enabled = on);
            s.save_now();
        }
    });

    let (show_id, quit_id, overlay_id) = (show.id().clone(), quit.id().clone(), overlay_item.id().clone());
    let (lights_off_id, mic_id) = (lights_off_item.id().clone(), mic_item.id().clone());
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        let change = |f: &dyn Fn(&mut crate::config::Config)| {
            let mut s = shared.lock();
            s.update(f);
            s.save_now();
            ctx.request_repaint();
        };
        if e.id == show_id {
            window.show(&ctx);
        } else if e.id == quit_id {
            // After the menu has closed: shutdown takes a few seconds.
            on_main(|| quit_now());
        } else if e.id == lights_off_id {
            // muda has already flipped its own check mark; flip the setting to
            // match. `sync_lights_off` (run from the UI) corrects any drift.
            change(&|cfg| cfg.lights_off_in_games = !cfg.lights_off_in_games);
        } else if e.id == mic_id {
            crate::audio::send(crate::audio::Command::ToggleMicMute);
        } else if e.id == overlay_id {
            change(&|cfg| cfg.overlay.enabled = !cfg.overlay.enabled);
        } else if let Some(name) = e.id.0.strip_prefix(SCENE_ID_PREFIX) {
            change(&|cfg| {
                cfg.apply_scene(name);
            });
        } else if let Some(&(_, c)) = color_ids.iter().find(|(id, _)| *id == e.id) {
            change(&|cfg| {
                cfg.sync_all = true;
                cfg.effect.color = c;
                if !cfg.effect.kind.uses_color() {
                    cfg.effect.kind = EffectKind::Static;
                }
            });
        } else if let Some(&(_, k)) = effect_ids.iter().find(|(id, _)| *id == e.id) {
            change(&|cfg| {
                cfg.sync_all = true;
                cfg.effect.kind = k;
            });
        }
    }));

    let icon = Icon::from_rgba(crate::icon_art::icon_rgba(64), 64, 64)?;
    let tray = TrayIconBuilder::new().with_menu(Box::new(menu)).with_tooltip("Lumora").with_icon(icon).build()?;
    TRAY.with(|t| *t.borrow_mut() = Some(tray));
    Ok(())
}
