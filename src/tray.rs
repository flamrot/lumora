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
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use std::cell::RefCell;
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IsIconic, SetForegroundWindow, ShowWindow, SW_HIDE, SW_RESTORE, SW_SHOW,
};

const SHOW_EVENT: &str = r"Local\LightSync.ShowWindow";
const INSTANCE_MUTEX: &str = r"Local\LightSync.Instance";

thread_local! {
    /// The tray icon lives on the main (UI) thread; menu callbacks run there
    /// too, so Quit can drop it (removing the icon) before exiting.
    static TRAY: RefCell<Option<TrayIcon>> = const { RefCell::new(None) };
}

pub fn is_active() -> bool {
    TRAY.with(|t| t.borrow().is_some())
}

/// Save settings, remove the tray icon cleanly, and exit.
pub fn quit(shared: &Handle) -> ! {
    shared.lock().save_now();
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
    }
}

/// Is a LightSync window/tray instance running? (CLI writes would be
/// overwritten by its worker.)
pub fn instance_running() -> bool {
    use windows_sys::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    unsafe {
        let m = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, wide(INSTANCE_MUTEX).as_ptr());
        if m.is_null() {
            return false;
        }
        windows_sys::Win32::Foundation::CloseHandle(m);
        true
    }
}

/// Atomically claim the single-instance slot. Returns false if another
/// LightSync already owns it; in that case its window is asked to show.
/// The mutex handle is intentionally leaked: it must live for the process.
pub fn claim_single_instance() -> bool {
    unsafe {
        let m = CreateMutexW(std::ptr::null(), 0, wide(INSTANCE_MUTEX).as_ptr());
        if m.is_null() || GetLastError() != ERROR_ALREADY_EXISTS {
            return true;
        }
        // The other instance may still be starting up; give it a moment to
        // create its show event.
        for _ in 0..20 {
            let ev = OpenEventW(EVENT_MODIFY_STATE, 0, wide(SHOW_EVENT).as_ptr());
            if !ev.is_null() {
                SetEvent(ev);
                windows_sys::Win32::Foundation::CloseHandle(ev);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        false
    }
}

/// Listen for "show window" requests from later launches.
pub fn listen_for_other_instances(window: Window, ctx: egui::Context) {
    let ev = unsafe { CreateEventW(std::ptr::null(), 0, 0, wide(SHOW_EVENT).as_ptr()) };
    if ev.is_null() {
        return;
    }
    let ev = ev as isize;
    std::thread::spawn(move || loop {
        let r = unsafe { WaitForSingleObject(ev as HANDLE, INFINITE) };
        if r != 0 {
            break;
        }
        window.show(&ctx);
    });
}

const PRESETS: &[(&str, Rgb)] = &[
    ("Red", Rgb::new(255, 0, 0)),
    ("Green", Rgb::new(0, 255, 40)),
    ("Blue", Rgb::new(0, 60, 255)),
    ("Purple", Rgb::new(150, 0, 255)),
    ("White", Rgb::new(255, 255, 255)),
    ("Off", Rgb::new(0, 0, 0)),
];

/// Create the tray icon (kept in main-thread storage, see `TRAY`).
pub fn create(shared: Handle, window: Window, ctx: egui::Context) -> Result<()> {
    let menu = Menu::new();
    let show = MenuItem::new("Show LightSync", true, None);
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
    let quit = MenuItem::new("Quit", true, None);
    menu.append_items(&[
        &show,
        &PredefinedMenuItem::separator(),
        &colors,
        &effects,
        &PredefinedMenuItem::separator(),
        &quit,
    ])?;

    let (show_id, quit_id) = (show.id().clone(), quit.id().clone());
    {
        let ctx = ctx.clone();
        MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
            if e.id == show_id {
                window.show(&ctx);
            } else if e.id == quit_id {
                self::quit(&shared);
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
        .with_tooltip("LightSync")
        .with_icon(icon)
        .build()?;
    TRAY.with(|t| *t.borrow_mut() = Some(tray));
    Ok(())
}
