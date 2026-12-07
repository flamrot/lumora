//! Window, tray icon and single-instance handling on Linux and macOS.
//!
//! Linux: a StatusNotifierItem tray icon over D-Bus (KDE, and GNOME with the
//! AppIndicator extension) with Show / Quit. Without a tray host, closing the
//! window quits Lumora. macOS: no tray yet.
//! One instance per user through an exclusive lock on a file in the settings
//! folder; a second launch asks the running one to show its window through a
//! Unix socket next to it.

use crate::shared::Handle;
use anyhow::Result;
use eframe::egui;
use std::io::{Read, Write};
use std::os::fd::IntoRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

static CTX: OnceLock<egui::Context> = OnceLock::new();
static VISIBLE: AtomicBool = AtomicBool::new(true);
static TRAY: AtomicBool = AtomicBool::new(false);

pub fn sync_scenes(_names: &[&str]) {}

pub fn sync_lights_off(_on: bool) {}

/// Is the tray icon up (so closing the window only hides it)?
pub fn is_active() -> bool {
    TRAY.load(Ordering::SeqCst)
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

/// The running instance listens here for "show" and "quit".
fn socket_path() -> Option<std::path::PathBuf> {
    let dir = dirs::runtime_dir().or_else(crate::config::app_dir)?;
    Some(dir.join("lumora.sock"))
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
                    "quit" => quit_now(),
                    _ => {}
                }
            }
        })
        .ok();
}

pub fn take_early_show_request() -> bool {
    false
}

#[cfg(target_os = "linux")]
pub fn create(_shared: Handle, window: Window, ctx: egui::Context) -> Result<()> {
    sni::start(window, ctx)?;
    TRAY.store(true, Ordering::SeqCst);
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn create(_shared: Handle, _window: Window, _ctx: egui::Context) -> Result<()> {
    anyhow::bail!("no tray icon on this system yet")
}

/// The tray icon: org.kde.StatusNotifierItem plus a com.canonical.dbusmenu
/// menu (Show Lumora, Quit), registered with the desktop's tray host.
#[cfg(target_os = "linux")]
mod sni {
    use super::{quit_now, Window};
    use eframe::egui;
    use std::collections::HashMap;
    use zbus::zvariant::{ObjectPath, OwnedValue, Value};

    const SHOW: i32 = 1;
    const QUIT: i32 = 3;

    struct Item {
        window: Window,
        ctx: egui::Context,
    }

    impl Item {
        fn toggle(&self) {
            if self.window.is_visible() {
                self.window.hide();
            } else {
                self.window.show(&self.ctx);
            }
        }
    }

    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl Item {
        fn activate(&self, _x: i32, _y: i32) {
            self.toggle();
        }
        fn secondary_activate(&self, _x: i32, _y: i32) {
            self.toggle();
        }
        fn context_menu(&self, _x: i32, _y: i32) {}
        fn scroll(&self, _delta: i32, _orientation: &str) {}

        #[zbus(property)]
        fn category(&self) -> &str {
            "ApplicationStatus"
        }
        #[zbus(property)]
        fn id(&self) -> &str {
            "lumora"
        }
        #[zbus(property)]
        fn title(&self) -> &str {
            "Lumora"
        }
        #[zbus(property)]
        fn status(&self) -> &str {
            "Active"
        }
        #[zbus(property)]
        fn icon_name(&self) -> &str {
            ""
        }
        /// ARGB32, network byte order, as the spec asks.
        #[zbus(property)]
        fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
            [22u32, 32, 64]
                .into_iter()
                .map(|n| {
                    let argb = crate::icon_art::icon_rgba(n).chunks_exact(4).flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
                    (n as i32, n as i32, argb)
                })
                .collect()
        }
        #[zbus(property)]
        fn tool_tip(&self) -> (String, Vec<(i32, i32, Vec<u8>)>, String, String) {
            (String::new(), Vec::new(), "Lumora".into(), String::new())
        }
        #[zbus(property)]
        fn item_is_menu(&self) -> bool {
            false
        }
        #[zbus(property)]
        fn menu(&self) -> ObjectPath<'_> {
            ObjectPath::from_static_str_unchecked("/MenuBar")
        }
    }

    struct Menu {
        window: Window,
        ctx: egui::Context,
    }

    fn entry<const N: usize>(id: i32, props: [(&str, Value<'static>); N]) -> Value<'static> {
        let map: HashMap<String, Value<'static>> = props.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        Value::from((id, map, Vec::<Value<'static>>::new()))
    }

    fn owned(v: Value<'static>) -> OwnedValue {
        OwnedValue::try_from(v).expect("menu values hold no file descriptors")
    }

    #[zbus::interface(name = "com.canonical.dbusmenu")]
    impl Menu {
        fn get_layout(
            &self,
            _parent_id: i32,
            _recursion_depth: i32,
            _property_names: Vec<String>,
        ) -> (u32, (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>)) {
            let label = if self.window.is_visible() { "Hide Lumora" } else { "Show Lumora" };
            let children = vec![
                owned(entry(SHOW, [("label", Value::from(label))])),
                owned(entry(2, [("type", Value::from("separator"))])),
                owned(entry(QUIT, [("label", Value::from("Quit"))])),
            ];
            let root = HashMap::from([("children-display".to_string(), owned(Value::from("submenu")))]);
            (1, (0, root, children))
        }

        fn get_group_properties(&self, _ids: Vec<i32>, _property_names: Vec<String>) -> Vec<(i32, HashMap<String, OwnedValue>)> {
            Vec::new()
        }

        fn event(&self, id: i32, event_id: &str, _data: Value<'_>, _timestamp: u32) {
            if event_id != "clicked" {
                return;
            }
            match id {
                SHOW if self.window.is_visible() => self.window.hide(),
                SHOW => self.window.show(&self.ctx),
                // Off the D-Bus thread: shutdown takes a few seconds.
                QUIT => drop(std::thread::Builder::new().name("quit".into()).spawn(|| quit_now())),
                _ => {}
            }
        }

        fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
            for (id, event_id, data, ts) in events {
                self.event(id, &event_id, Value::from(data), ts);
            }
            Vec::new()
        }

        fn about_to_show(&self, _id: i32) -> bool {
            // The Show/Hide label may have changed.
            true
        }

        fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
            (Vec::new(), Vec::new())
        }

        #[zbus(property)]
        fn version(&self) -> u32 {
            3
        }
        #[zbus(property)]
        fn text_direction(&self) -> &str {
            "ltr"
        }
        #[zbus(property)]
        fn status(&self) -> &str {
            "normal"
        }
        #[zbus(property)]
        fn icon_theme_path(&self) -> Vec<String> {
            Vec::new()
        }
    }

    pub fn start(window: Window, ctx: egui::Context) -> anyhow::Result<()> {
        let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        let conn = zbus::blocking::connection::Builder::session()?
            .name(name.as_str())?
            .serve_at("/StatusNotifierItem", Item { window, ctx: ctx.clone() })?
            .serve_at("/MenuBar", Menu { window, ctx })?
            .build()?;
        conn.call_method(
            Some("org.kde.StatusNotifierWatcher"),
            "/StatusNotifierWatcher",
            Some("org.kde.StatusNotifierWatcher"),
            "RegisterStatusNotifierItem",
            &(name.as_str(),),
        )
        .map_err(|e| anyhow::anyhow!("no tray host on this desktop ({e})"))?;
        // Serves for the life of the process.
        std::mem::forget(conn);
        Ok(())
    }
}
