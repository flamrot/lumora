//! System tray icon + menu, window show/hide, and single-instance handling.
//!
//! eframe stops calling `update` while the window is hidden, so the tray
//! handlers act directly: they change the shared state (which the worker
//! applies) and show the window with Win32 calls.

use crate::devices::Rgb;
use crate::effects::EffectKind;
use crate::shared::Handle;
use anyhow::Result;
use eframe::egui;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use std::cell::RefCell;
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IsIconic, SetForegroundWindow, ShowWindow, SW_HIDE, SW_RESTORE, SW_SHOW,
};

const SHOW_EVENT: &str = r"Local\Lumora.ShowWindow";
/// Signalled by a `--takeover` launch (the elevated task) to make this
/// instance save and exit.
const QUIT_EVENT: &str = r"Local\Lumora.Quit";
const INSTANCE_MUTEX: &str = r"Local\Lumora.Instance";

/// Security attributes for the instance mutex and the show/quit events: full
/// access for this user (and SYSTEM) with a *medium* integrity label. By
/// default an object made by the elevated copy is labelled high, which
/// stops a normal launch from opening it, so it couldn't tell an elevated
/// Lumora is already running. Built once and kept for the process.
fn shared_object_attributes() -> *const windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
    use std::sync::OnceLock;
    use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    struct Sa(SECURITY_ATTRIBUTES);
    unsafe impl Send for Sa {}
    unsafe impl Sync for Sa {}
    static SA: OnceLock<Option<Sa>> = OnceLock::new();
    SA.get_or_init(|| {
        let sid = crate::autostart::current_user_sid().ok()?;
        let sddl = wide(&format!("D:(A;;GA;;;{sid})(A;;GA;;;SY)S:(ML;;NW;;;ME)"));
        let mut sd = std::ptr::null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut())
        } != 0;
        ok.then(|| {
            Sa(SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd,
                bInheritHandle: 0,
            })
        })
    })
    .as_ref()
    .map_or(std::ptr::null(), |s| &s.0 as *const _)
}

thread_local! {
    /// The tray icon lives on the main (UI) thread; menu callbacks run there
    /// too, so Quit can drop it (removing the icon) before exiting.
    static TRAY: RefCell<Option<TrayIcon>> = const { RefCell::new(None) };
}

/// Shared state for the overlay hotkey callback (a plain fn, no captures).
static HOTKEY_SHARED: std::sync::OnceLock<Handle> = std::sync::OnceLock::new();

thread_local! {
    /// The tray's "Lights off while gaming" item (main thread only).
    static LIGHTS_ITEM: RefCell<Option<CheckMenuItem>> = const { RefCell::new(None) };
    /// The tray's "Scenes" submenu and its items, one per scene, in order.
    /// Plain items (no check marks): eframe doesn't run the UI while the
    /// window is hidden, so marks couldn't be kept right from the tray.
    static SCENES: RefCell<Option<(Submenu, Vec<(String, MenuItem)>)>> = const { RefCell::new(None) };
}

/// Menu ids of scene items are "scene:<name>", so the click handler doesn't
/// need a lookup table that changes with the scene list.
const SCENE_ID_PREFIX: &str = "scene:";

/// Keep the tray's Scenes submenu in step with the saved scenes (call from
/// the UI thread, e.g. each frame; cheap when nothing changed). Scenes are
/// only added, renamed or deleted from the window, so this keeps up.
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
            // Escape '&' so Windows doesn't treat it as an accelerator marker.
            let item = MenuItem::with_id(format!("{SCENE_ID_PREFIX}{name}"), name.replace('&', "&&"), true, None);
            if menu.append(&item).is_ok() {
                items.push((name.to_string(), item));
            }
        }
        menu.set_enabled(!items.is_empty());
    });
}

/// Keep the tray check mark in step with the setting (call from the UI
/// thread, e.g. each frame; cheap when nothing changed).
pub fn sync_lights_off(on: bool) {
    LIGHTS_ITEM.with(|i| {
        if let Some(item) = i.borrow().as_ref() {
            if item.is_checked() != on {
                item.set_checked(on);
            }
        }
    });
}

pub fn is_active() -> bool {
    TRAY.with(|t| t.borrow().is_some())
}

/// Save settings, remove the tray icon cleanly, and exit.
pub fn quit(shared: &Handle) -> ! {
    crate::log::line("quit (from the tray menu or Quit button)");
    shared.lock().save_now();
    // Hand any fans Lumora controls back to the BIOS. If that fails, say so
    // rather than quietly leaving a fan at a fixed speed.
    crate::power::shutdown();
    crate::clips::shutdown(std::time::Duration::from_secs(5));
    crate::worker::shutdown(std::time::Duration::from_secs(3));
    crate::deck_sup::shutdown();
    crate::devices::lamparray::release_all();
    crate::devices::smbus_boards::release_all();
    if !crate::fans::shutdown() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};
        let text = wide(
            "Lumora couldn't hand every fan back to the BIOS (another program may be using the fan controller).\n\n\
             The affected fan keeps its current speed until Lumora starts again, which restores it automatically. \
             Starting Lumora again now is the safest option.",
        );
        let title = wide("Lumora: fans");
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONWARNING) };
    }
    // The overlay thread's trace wouldn't be dropped by exit(), and ETW
    // sessions outlive their process: shut the thread down (it drops the
    // trace), then stop the session by name as a backstop.
    crate::overlay::shutdown();
    crate::sensors::stop_overlay_trace();
    TRAY.with(|t| drop(t.borrow_mut().take()));
    std::process::exit(0)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Win32 handle of the main window, stored as isize so it is Send + Sync.
#[derive(Clone, Copy)]
pub struct Window {
    hwnd: isize,
}

impl Window {
    pub fn from_cc(cc: &eframe::CreationContext<'_>) -> Self {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let hwnd = cc
            .window_handle()
            .ok()
            .and_then(|h| match h.as_raw() {
                RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
                _ => None,
            })
            .unwrap_or(0);
        Self { hwnd }
    }

    pub fn show(&self, ctx: &egui::Context) {
        if self.hwnd != 0 {
            unsafe {
                let mode = if IsIconic(self.hwnd as _) != 0 { SW_RESTORE } else { SW_SHOW };
                ShowWindow(self.hwnd as _, mode);
                SetForegroundWindow(self.hwnd as _);
            }
        }
        ctx.request_repaint();
    }

    pub fn is_visible(&self) -> bool {
        self.hwnd != 0
            && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(self.hwnd as _) != 0 }
    }

    pub fn hide(&self) {
        if self.hwnd != 0 {
            unsafe { ShowWindow(self.hwnd as _, SW_HIDE) };
        }
        trim_memory_soon();
    }
}

/// Hand idle memory back to Windows a moment after the window goes to the
/// tray (once the last frame and the sensor/audio feeds have wound down).
/// Pages that are needed again come back on their own.
pub fn trim_memory_soon() {
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(2));
        unsafe {
            use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
            SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    });
}

/// Is a Lumora window/tray instance running? (CLI writes would be
/// overwritten by its worker.)
pub fn instance_running() -> bool {
    mutex_exists(INSTANCE_MUTEX) || legacy_running()
}

/// The app's old name; a still-running LightSync drives the same hardware.
const LEGACY_INSTANCE_MUTEX: &str = r"Local\LightSync.Instance";

pub fn legacy_running() -> bool {
    mutex_exists(LEGACY_INSTANCE_MUTEX)
}

fn mutex_exists(name: &str) -> bool {
    use windows_sys::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    unsafe {
        let m = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, wide(name).as_ptr());
        if m.is_null() {
            return false;
        }
        windows_sys::Win32::Foundation::CloseHandle(m);
        true
    }
}

/// Atomically claim the single-instance slot. Returns false if another
/// Lumora already owns it; in that case its window is asked to show.
/// The mutex handle is intentionally leaked: it must live for the process.
/// Ask a running Lumora to quit cleanly (it saves, hands fans back and
/// exits, as for a takeover) and wait up to `secs` for it to be gone.
/// True when no instance is running any more.
pub fn ask_running_to_quit(secs: u64) -> bool {
    if !instance_running() {
        return true;
    }
    unsafe {
        let ev = OpenEventW(EVENT_MODIFY_STATE, 0, wide(QUIT_EVENT).as_ptr());
        if !ev.is_null() {
            SetEvent(ev);
            windows_sys::Win32::Foundation::CloseHandle(ev);
        }
    }
    for _ in 0..secs * 10 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if !instance_running() {
            return true;
        }
    }
    false
}

pub fn claim_single_instance(takeover: bool) -> bool {
    unsafe {
        let m = CreateMutexW(shared_object_attributes(), 0, wide(INSTANCE_MUTEX).as_ptr());
        let err = GetLastError();
        if !m.is_null() && err != ERROR_ALREADY_EXISTS {
            return true; // we own the slot
        }
        if m.is_null() && err != windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED {
            // Couldn't create or open it for an unknown reason: fail closed
            // rather than risk two copies driving the same hardware.
            return false;
        }
        if takeover {
            // Ask the running instance to quit, then wait (up to 10 s) for its
            // mutex to disappear and take the slot.
            if !m.is_null() {
                windows_sys::Win32::Foundation::CloseHandle(m);
            }
            let ev = OpenEventW(EVENT_MODIFY_STATE, 0, wide(QUIT_EVENT).as_ptr());
            if !ev.is_null() {
                SetEvent(ev);
                windows_sys::Win32::Foundation::CloseHandle(ev);
            }
            for _ in 0..100 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                let m = CreateMutexW(shared_object_attributes(), 0, wide(INSTANCE_MUTEX).as_ptr());
                if !m.is_null() && GetLastError() != ERROR_ALREADY_EXISTS {
                    return true;
                }
                if !m.is_null() {
                    windows_sys::Win32::Foundation::CloseHandle(m);
                }
            }
            return false;
        }
        // The other instance may still be starting up; give it a moment to
        // create its show event.
        if !m.is_null() {
            windows_sys::Win32::Foundation::CloseHandle(m);
        }
        ask_running_to_show(20);
        false
    }
}

/// Ask the running instance to show its window, waiting up to `tries` x
/// 100 ms for it to be ready. Returns whether it was asked.
pub fn ask_running_to_show(tries: u32) -> bool {
    for _ in 0..tries {
        unsafe {
            let ev = OpenEventW(EVENT_MODIFY_STATE, 0, wide(SHOW_EVENT).as_ptr());
            if !ev.is_null() {
                SetEvent(ev);
                windows_sys::Win32::Foundation::CloseHandle(ev);
                return true;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

/// Listen for "show window" requests from later launches.
pub fn listen_for_other_instances(window: Window, ctx: egui::Context) {
    let ev = unsafe { CreateEventW(shared_object_attributes(), 0, 0, wide(SHOW_EVENT).as_ptr()) };
    if ev.is_null() {
        return;
    }
    let ev = ev as isize;
    std::thread::spawn(move || loop {
        let r = unsafe { WaitForSingleObject(ev as HANDLE, INFINITE) };
        if r != 0 {
            break;
        }
        SHOW_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
        window.show(&ctx);
    });
}

/// A later launch asked to show the window (see `take_early_show_request`).
static SHOW_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Was a show requested before the --tray startup hide finished? (Read once,
/// by that hide, so the request isn't lost.)
pub fn take_early_show_request() -> bool {
    SHOW_REQUESTED.swap(false, std::sync::atomic::Ordering::SeqCst)
}

const PRESETS: &[(&str, Rgb)] = &[
    ("Red", Rgb::new(255, 0, 0)),
    ("Green", Rgb::new(0, 255, 40)),
    ("Blue", Rgb::new(0, 60, 255)),
    ("Purple", Rgb::new(150, 0, 255)),
    ("White", Rgb::new(255, 255, 255)),
    ("Off", Rgb::new(0, 0, 0)),
];

/// Quit when a `--takeover` launch asks us to (switching to the elevated
/// task). Runs off the UI thread, so it can't remove the tray icon itself;
/// it saves, releases the overlay's trace and exits.
fn listen_for_quit(shared: Handle) {
    let ev = unsafe { CreateEventW(shared_object_attributes(), 0, 0, wide(QUIT_EVENT).as_ptr()) };
    if ev.is_null() {
        return;
    }
    let ev = ev as isize;
    std::thread::spawn(move || {
        if unsafe { WaitForSingleObject(ev as HANDLE, INFINITE) } == 0 {
            crate::log::line("quit (replaced by another Lumora starting with --takeover)");
            shared.lock().save_now();
            crate::fans::shutdown();
            crate::power::shutdown();
            crate::clips::shutdown(std::time::Duration::from_secs(5));
            crate::worker::shutdown(std::time::Duration::from_secs(3));
            crate::deck_sup::shutdown();
            crate::devices::lamparray::release_all();
            crate::devices::smbus_boards::release_all();
            crate::overlay::shutdown();
            crate::sensors::stop_overlay_trace();
            std::process::exit(0);
        }
    });
}

/// Create the tray icon (kept in main-thread storage, see `TRAY`).
pub fn create(shared: Handle, window: Window, ctx: egui::Context) -> Result<()> {
    listen_for_quit(shared.clone());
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
    let overlay_label = if crate::overlay::hotkey_registered() {
        format!("Performance overlay\t{}", crate::overlay::HOTKEY_LABEL)
    } else {
        "Performance overlay".to_string()
    };
    let overlay_item = MenuItem::new(overlay_label, true, None);
    let mic_label = if crate::toast::mic_hotkey_registered() {
        format!("Mute / unmute mic\t{}", crate::toast::MIC_HOTKEY_LABEL)
    } else {
        "Mute / unmute mic".to_string()
    };
    let mic_item = MenuItem::new(mic_label, true, None);
    let mic_id = mic_item.id().clone();
    // muda flips the check mark itself on click; the handler copies that state
    // into the config, and `sync_lights_off` follows changes made in Settings.
    let lights_off_initial = shared.lock().config.lights_off_in_games;
    let lights_off_item = CheckMenuItem::new("Lights off while gaming", true, lights_off_initial, None);
    LIGHTS_ITEM.with(|i| *i.borrow_mut() = Some(lights_off_item.clone()));
    let quit = MenuItem::new("Quit", true, None);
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

    // The overlay's own hotkey toggles it on its thread; save that state.
    let _ = HOTKEY_SHARED.set(shared.clone());
    crate::overlay::on_hotkey_toggle(|on| {
        if let Some(h) = HOTKEY_SHARED.get() {
            let mut s = h.lock();
            s.update(|cfg| cfg.overlay.enabled = on);
            s.save_now();
        }
    });

    let (show_id, quit_id, overlay_id) = (show.id().clone(), quit.id().clone(), overlay_item.id().clone());
    let lights_off_id = lights_off_item.id().clone();
    {
        let ctx = ctx.clone();
        MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
            if e.id == show_id {
                window.show(&ctx);
            } else if e.id == quit_id {
                self::quit(&shared);
            } else if e.id == lights_off_id {
                // Don't touch the menu item here: muda holds it borrowed while
                // this callback runs. It has already flipped its own check
                // mark, so flip the setting to match; `sync_lights_off` (run
                // from the UI each frame) corrects any drift afterwards.
                let mut s = shared.lock();
                s.update(|cfg| cfg.lights_off_in_games = !cfg.lights_off_in_games);
                s.save_now();
                ctx.request_repaint();
            } else if e.id == mic_id {
                crate::audio::send(crate::audio::Command::ToggleMicMute);
            } else if e.id == overlay_id {
                let mut s = shared.lock();
                s.update(|cfg| cfg.overlay.enabled = !cfg.overlay.enabled);
                s.save_now();
                ctx.request_repaint();
            } else if let Some(name) = e.id.0.strip_prefix(SCENE_ID_PREFIX) {
                let mut s = shared.lock();
                s.update(|cfg| {
                    cfg.apply_scene(name);
                });
                s.save_now();
                ctx.request_repaint();
            } else if let Some(&(_, c)) = color_ids.iter().find(|(id, _)| *id == e.id) {
                let mut s = shared.lock();
                s.update(|cfg| {
                    cfg.sync_all = true;
                    cfg.effect.color = c;
                    if !cfg.effect.kind.uses_color() {
                        cfg.effect.kind = EffectKind::Static;
                    }
                });
                s.save_now();
                ctx.request_repaint();
            } else if let Some(&(_, k)) = effect_ids.iter().find(|(id, _)| *id == e.id) {
                let mut s = shared.lock();
                s.update(|cfg| {
                    cfg.sync_all = true;
                    cfg.effect.kind = k;
                });
                s.save_now();
                ctx.request_repaint();
            }
        }));
    }
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
            window.show(&ctx);
        }
    }));

    let icon = Icon::from_rgba(crate::icon_art::icon_rgba(32), 32, 32)?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        // Left click opens the window; the menu is on right click.
        .with_menu_on_left_click(false)
        .with_tooltip("Lumora")
        .with_icon(icon)
        .build()?;
    TRAY.with(|t| *t.borrow_mut() = Some(tray));
    Ok(())
}
