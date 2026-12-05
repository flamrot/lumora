//! Window and single-instance handling on Linux and macOS.
//!
//! No tray icon yet (Linux/macOS support: planned; Linux will use a D-Bus
//! StatusNotifierItem). Without a tray, closing the window quits Lumora.
//! One instance per user through an exclusive lock on a file in the
//! settings folder.

use crate::shared::Handle;
use anyhow::Result;
use eframe::egui;
use std::os::fd::IntoRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

static CTX: OnceLock<egui::Context> = OnceLock::new();
static VISIBLE: AtomicBool = AtomicBool::new(true);

pub fn sync_scenes(_names: &[&str]) {}

pub fn sync_lights_off(_on: bool) {}

/// No tray icon on this system yet.
pub fn is_active() -> bool {
    false
}

/// Save settings, release devices and exit.
pub fn quit(shared: &Handle) -> ! {
    crate::log::line("quit");
    shared.lock().save_now();
    crate::worker::shutdown(std::time::Duration::from_secs(3));
    crate::deck_sup::shutdown();
    crate::devices::lamparray::release_all();
    crate::devices::smbus_boards::release_all();
    std::process::exit(0)
}

/// The main window (shown/hidden through egui viewport commands).
#[derive(Clone, Copy)]
pub struct Window;

impl Window {
    pub fn from_cc(cc: &eframe::CreationContext<'_>) -> Self {
        let _ = CTX.set(cc.egui_ctx.clone());
        Self
    }

    pub fn show(&self, ctx: &egui::Context) {
        VISIBLE.store(true, Ordering::SeqCst);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }

    pub fn is_visible(&self) -> bool {
        VISIBLE.load(Ordering::SeqCst)
    }

    pub fn hide(&self) {
        VISIBLE.store(false, Ordering::SeqCst);
        if let Some(ctx) = CTX.get() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
    }
}

pub fn trim_memory_soon() {}

fn lock_path() -> Option<std::path::PathBuf> {
    let dir = crate::config::app_dir()?;
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("instance.lock"))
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

/// Is a Lumora window/tray instance running?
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

/// Can't signal another instance yet; true only if none is running.
pub fn ask_running_to_quit(_secs: u64) -> bool {
    !instance_running()
}

pub fn claim_single_instance(_takeover: bool) -> bool {
    match try_lock() {
        Some(_fd) => {
            // The descriptor stays open for the life of the process.
            HELD.store(true, Ordering::SeqCst);
            true
        }
        None => false,
    }
}

pub fn ask_running_to_show(_tries: u32) -> bool {
    false
}

pub fn listen_for_other_instances(_window: Window, _ctx: egui::Context) {}

pub fn take_early_show_request() -> bool {
    false
}

/// No tray icon on this system yet.
pub fn create(_shared: Handle, _window: Window, _ctx: egui::Context) -> Result<()> {
    anyhow::bail!("no tray icon on this system yet")
}
