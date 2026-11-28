//! Saved colours, stored at %APPDATA%\LightSync\config.json and re-applied
//! on startup.

use crate::devices::Rgb;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Serialize, Deserialize)]
pub struct Config {
    pub sync_all: bool,
    pub sync_color: Rgb,
    /// device id -> colour per zone
    pub devices: HashMap<String, Vec<Rgb>>,
}

impl Default for Config {
    fn default() -> Self {
        Self { sync_all: true, sync_color: Rgb::new(0, 160, 255), devices: HashMap::new() }
    }
}

fn path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("LightSync").join("config.json"))
}

impl Config {
    pub fn load() -> Self {
        path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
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
}
