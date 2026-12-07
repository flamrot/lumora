//! What the host needs from the operating system. One implementation per
//! platform (`platform/`), a logging wrapper for dry runs, and a fake for tests.
//! Every method is blocking and may be called from any thread.

use crate::errors::{ActionError, ActionResult};
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// One launchable app. `launch` and `icon` are opaque: only the adapter that
/// produced them reads them. They never come from a phone.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppEntry {
    /// `"app_"` + first 24 hex chars of sha256(stable launch identity).
    pub app_id: String,
    pub name: String,
    pub launch: String,
    pub icon: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Cap {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl Cap {
    pub fn yes() -> Self {
        Self { ok: true, reason: None, hint: None }
    }
    pub fn no(reason: impl Into<String>, hint: impl Into<String>) -> Self {
        Self { ok: false, reason: Some(reason.into()), hint: Some(hint.into()) }
    }
}

/// Which action types work on this PC right now. Sent to every phone.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Capabilities {
    pub app: Cap,
    pub url: Cap,
    pub hotkey: Cap,
    pub text: Cap,
    pub media: Cap,
    pub system: Cap,
}

impl Capabilities {
    pub fn all() -> Self {
        Self { app: Cap::yes(), url: Cap::yes(), hotkey: Cap::yes(), text: Cap::yes(), media: Cap::yes(), system: Cap::yes() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKey {
    PlayPause,
    Next,
    Prev,
    Mute,
    VolUp,
    VolDown,
}

impl MediaKey {
    /// The config spelling: `playpause | next | prev | mute | volup | voldown`.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "playpause" => Self::PlayPause,
            "next" => Self::Next,
            "prev" => Self::Prev,
            "mute" => Self::Mute,
            "volup" => Self::VolUp,
            "voldown" => Self::VolDown,
            _ => return None,
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PlayPause => "playpause",
            Self::Next => "next",
            Self::Prev => "prev",
            Self::Mute => "mute",
            Self::VolUp => "volup",
            Self::VolDown => "voldown",
        }
    }
}

/// The home network the deck may be served on. `ok: false` means "do not listen".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkStatus {
    pub ok: bool,
    pub address: Option<Ipv4Addr>,
    /// Subnet prefix length of `address` (24 for 255.255.255.0); 0 if unknown.
    pub prefix_len: u8,
    pub iface: String,
    /// One plain sentence when `ok` is false (e.g. "This network is set to Public in Windows.").
    pub reason: Option<String>,
    pub hint: Option<String>,
}

pub trait Adapter: Send + Sync {
    /// `"windows" | "linux" | "macos"`.
    fn platform(&self) -> &'static str;
    fn pc_name(&self) -> String;
    fn capabilities(&self) -> Capabilities;
    /// All launchable apps. Slow (seconds); the catalog caches it.
    fn discover_apps(&self) -> Result<Vec<AppEntry>, ActionError>;
    /// A square PNG of `size` px, or None. Slow; the catalog caches it on disk.
    fn app_icon(&self, app: &AppEntry, size: u32) -> Option<Vec<u8>>;
    fn launch_app(&self, app: &AppEntry) -> ActionResult;
    /// `url` is already validated: absolute http(s), parsed form.
    fn open_url(&self, url: &str) -> ActionResult;
    /// `keys` comes from `keys::parse_hotkey`: modifiers first, the key last, all lower case.
    fn send_hotkey(&self, keys: &[String]) -> ActionResult;
    fn type_text(&self, text: &str) -> ActionResult;
    fn media(&self, key: MediaKey) -> ActionResult;
    fn lock(&self) -> ActionResult;
    fn network_status(&self) -> NetworkStatus;
    /// The user's Pictures folder (photo mode default).
    fn pictures_dir(&self) -> Option<PathBuf>;
}

/// Wraps an adapter so actions are logged instead of run. Discovery, icons,
/// capabilities and network status still go to the real adapter.
pub struct DryRun<A: Adapter + ?Sized> {
    pub inner: Arc<A>,
    pub log: fn(&str),
}

impl<A: Adapter + ?Sized> Adapter for DryRun<A> {
    fn platform(&self) -> &'static str {
        self.inner.platform()
    }
    fn pc_name(&self) -> String {
        self.inner.pc_name()
    }
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
    fn discover_apps(&self) -> Result<Vec<AppEntry>, ActionError> {
        self.inner.discover_apps()
    }
    fn app_icon(&self, app: &AppEntry, size: u32) -> Option<Vec<u8>> {
        self.inner.app_icon(app, size)
    }
    fn launch_app(&self, app: &AppEntry) -> ActionResult {
        (self.log)(&format!("dry run: launch_app {} ({})", app.name, app.app_id));
        Ok(())
    }
    fn open_url(&self, url: &str) -> ActionResult {
        (self.log)(&format!("dry run: open_url {url}"));
        Ok(())
    }
    fn send_hotkey(&self, keys: &[String]) -> ActionResult {
        (self.log)(&format!("dry run: send_hotkey {}", keys.join("+")));
        Ok(())
    }
    fn type_text(&self, text: &str) -> ActionResult {
        (self.log)(&format!("dry run: type_text ({} chars)", text.chars().count()));
        Ok(())
    }
    fn media(&self, key: MediaKey) -> ActionResult {
        (self.log)(&format!("dry run: media {}", key.as_str()));
        Ok(())
    }
    fn lock(&self) -> ActionResult {
        (self.log)("dry run: lock");
        Ok(())
    }
    fn network_status(&self) -> NetworkStatus {
        self.inner.network_status()
    }
    fn pictures_dir(&self) -> Option<PathBuf> {
        self.inner.pictures_dir()
    }
}

/// Test double: records every action as a line in `calls`, touches nothing.
/// Public (not cfg(test)) so every module's tests and the main crate can use it.
pub struct FakeAdapter {
    pub calls: Mutex<Vec<String>>,
    pub apps: Vec<AppEntry>,
    pub caps: Capabilities,
    /// Behind a lock so tests can change the network under a running host.
    pub network: Mutex<NetworkStatus>,
    /// When set, every action fails with this error.
    pub fail: Mutex<Option<ActionError>>,
    /// When set, every action sleeps this long first (for timeout and queue tests).
    pub delay: Mutex<Option<std::time::Duration>>,
}

impl Default for FakeAdapter {
    fn default() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            apps: Vec::new(),
            caps: Capabilities::all(),
            network: Mutex::new(NetworkStatus { ok: true, address: Some(Ipv4Addr::LOCALHOST), prefix_len: 8, iface: "lo".into(), reason: None, hint: None }),
            fail: Mutex::new(None),
            delay: Mutex::new(None),
        }
    }
}

impl FakeAdapter {
    fn act(&self, line: String) -> ActionResult {
        if let Some(d) = *self.delay.lock().unwrap() {
            std::thread::sleep(d);
        }
        if let Some(e) = self.fail.lock().unwrap().clone() {
            return Err(e);
        }
        self.calls.lock().unwrap().push(line);
        Ok(())
    }
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl Adapter for FakeAdapter {
    fn platform(&self) -> &'static str {
        "windows"
    }
    fn pc_name(&self) -> String {
        "Test PC".into()
    }
    fn capabilities(&self) -> Capabilities {
        self.caps.clone()
    }
    fn discover_apps(&self) -> Result<Vec<AppEntry>, ActionError> {
        Ok(self.apps.clone())
    }
    fn app_icon(&self, _app: &AppEntry, _size: u32) -> Option<Vec<u8>> {
        None
    }
    fn launch_app(&self, app: &AppEntry) -> ActionResult {
        self.act(format!("launch_app {}", app.app_id))
    }
    fn open_url(&self, url: &str) -> ActionResult {
        self.act(format!("open_url {url}"))
    }
    fn send_hotkey(&self, keys: &[String]) -> ActionResult {
        self.act(format!("send_hotkey {}", keys.join("+")))
    }
    fn type_text(&self, text: &str) -> ActionResult {
        self.act(format!("type_text {text}"))
    }
    fn media(&self, key: MediaKey) -> ActionResult {
        self.act(format!("media {}", key.as_str()))
    }
    fn lock(&self) -> ActionResult {
        self.act("lock".into())
    }
    fn network_status(&self) -> NetworkStatus {
        self.network.lock().unwrap().clone()
    }
    fn pictures_dir(&self) -> Option<PathBuf> {
        None
    }
}
