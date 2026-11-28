//! The desired lighting state. Saved at %APPDATA%\Lumora\config.json,
//! and also what the UI/tray send to the worker to apply.

use crate::devices::Rgb;
use crate::effects::Effect;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// true: `effect` drives every zone. false: per-zone static colours.
    pub sync_all: bool,
    pub effect: Effect,
    /// device id -> colour per zone (used when sync_all is false)
    pub devices: HashMap<String, Vec<Rgb>>,
}

impl Default for Config {
    fn default() -> Self {
        Self { sync_all: true, effect: Effect::default(), devices: HashMap::new() }
    }
}

/// %APPDATA%\Lumora. On first use, copies settings over from the app's old
/// name (%APPDATA%\LightSync) so colours and the MSI backup carry over.
pub fn app_dir() -> Option<PathBuf> {
    let base = dirs::config_dir()?;
    let dir = base.join("Lumora");
    let legacy = base.join("LightSync");
    if !dir.exists() && legacy.is_dir() {
        if std::fs::create_dir_all(&dir).is_ok() {
            if let Ok(entries) = std::fs::read_dir(&legacy) {
                for e in entries.flatten() {
                    if e.path().is_file() {
                        let _ = std::fs::copy(e.path(), dir.join(e.file_name()));
                    }
                }
            }
        }
    }
    Some(dir)
}

fn path() -> Option<PathBuf> {
    Some(app_dir()?.join("config.json"))
}

impl Config {
    pub fn load() -> Self {
        let Some(text) = path().and_then(|p| std::fs::read_to_string(p).ok()) else {
            return Self::default();
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            return Self::default();
        };
        let mut cfg: Config = serde_json::from_value(value.clone()).unwrap_or_default();
        // Configs from before effects stored the synced colour as `sync_color`.
        if value.get("effect").is_none() {
            if let Some(c) = value.get("sync_color").and_then(|v| serde_json::from_value::<Rgb>(v.clone()).ok()) {
                cfg.effect.color = c;
            }
        }
        cfg
    }

    pub fn save(&self) {
        let Some(p) = path() else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(p, s);
        }
    }

    /// Colour of one zone when not syncing.
    pub fn zone_color(&self, device_id: &str, zone: usize) -> Rgb {
        self.devices
            .get(device_id)
            .and_then(|v| v.get(zone))
            .copied()
            .unwrap_or(self.effect.color)
    }
}
