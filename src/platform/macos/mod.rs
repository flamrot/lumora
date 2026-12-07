//! Helpers shared by the macOS feature modules (platform/macos/*.rs).
//!
//! AppKit windows, the menu bar icon and global hotkeys must be made on the
//! main thread, and only once the app's run loop is going. Several modules
//! start before eframe creates the app (overlay::spawn, toast::spawn), so
//! they queue their setup with `on_main`; the queue runs as soon as the run
//! loop starts.

use std::sync::Mutex;

/// Run `f` on the main thread (later, from the main run loop).
pub fn on_main(f: impl FnOnce() + Send + 'static) {
    dispatch2::DispatchQueue::main().exec_async(f);
}

pub mod hotkeys {
    //! System-wide hotkeys (Carbon hot keys through the global-hotkey
    //! crate: no Accessibility permission needed).

    use super::{on_main, Mutex};
    use global_hotkey::hotkey::{Code, HotKey, Modifiers};
    use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
    use std::cell::OnceCell;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Registered hotkeys: (id, callback). Callbacks run on the main thread,
    /// so they must only signal other threads, never block.
    static CALLBACKS: Mutex<Vec<(u32, fn())>> = Mutex::new(Vec::new());

    thread_local! {
        // The manager lives on the main thread for the life of the app.
        static MANAGER: OnceCell<Option<GlobalHotKeyManager>> = const { OnceCell::new() };
    }

    /// Ctrl+Shift+<key>, the same hotkeys Lumora uses on Windows.
    pub fn ctrl_shift(key: Code) -> HotKey {
        HotKey::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), key)
    }

    /// Register a hotkey; `ok` is set once it is in place (false if another
    /// app holds it). Safe to call from any thread, before the app starts.
    pub fn register(hotkey: HotKey, ok: &'static AtomicBool, callback: fn()) {
        CALLBACKS.lock().unwrap_or_else(|p| p.into_inner()).push((hotkey.id(), callback));
        on_main(move || {
            MANAGER.with(|cell| {
                let manager = cell.get_or_init(|| {
                    GlobalHotKeyEvent::set_event_handler(Some(|event: GlobalHotKeyEvent| {
                        if event.state != HotKeyState::Pressed {
                            return;
                        }
                        let found = CALLBACKS
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .iter()
                            .find(|(id, _)| *id == event.id)
                            .map(|(_, f)| *f);
                        if let Some(f) = found {
                            f();
                        }
                    }));
                    match GlobalHotKeyManager::new() {
                        Ok(m) => Some(m),
                        Err(e) => {
                            crate::log::line(&format!("hotkeys unavailable: {e}"));
                            None
                        }
                    }
                });
                let registered = match manager {
                    Some(m) => match m.register(hotkey) {
                        Ok(()) => true,
                        Err(e) => {
                            crate::log::line(&format!("hotkey {hotkey} not registered: {e}"));
                            false
                        }
                    },
                    None => false,
                };
                ok.store(registered, Ordering::SeqCst);
            });
        });
    }
}
pub mod coreaudio;
pub mod panel;
