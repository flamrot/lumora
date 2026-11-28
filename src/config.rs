//! The desired lighting state. Saved at %APPDATA%\Lumora\config.json,
//! and also what the UI/tray send to the worker to apply.

use crate::devices::Rgb;
use crate::effects::Effect;
use crate::overlay::OverlayConfig;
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
    /// Performance overlay settings.
    pub overlay: OverlayConfig,
    /// Which RAM lighting controller is installed (must be chosen explicitly).
    pub ram_kit: RamKit,
    /// Turn all lights off while a fullscreen game (or app) is in front.
    pub lights_off_in_games: bool,
    /// User-chosen fan names (fan index -> name).
    pub fan_names: std::collections::BTreeMap<usize, String>,
    /// Fan control profiles (fan index -> setting); missing = BIOS curve.
    pub fan_control: crate::fans::FanSettings,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RamKit {
    #[default]
    None,
    PatriotViperSteel,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            sync_all: true,
            effect: Effect::default(),
            devices: HashMap::new(),
            overlay: OverlayConfig::default(),
            ram_kit: RamKit::None,
            lights_off_in_games: false,
            fan_names: Default::default(),
            fan_control: Default::default(),
        }
    }
}

/// %APPDATA%\Lumora. On first use, copies settings over from the app's old
/// name (%APPDATA%\LightSync) so colours and the MSI backup carry over.
pub fn app_dir() -> Option<PathBuf> {
    let base = dirs::config_dir()?;
    let dir = base.join("Lumora");
    let legacy = base.join("LightSync");
    if !dir.exists() && legacy.is_dir() {
        // Copy into a staging folder and only rename it into place once every
        // file copied, so an interrupted migration is retried next time.
        // Per-process staging folder: a concurrent CLI run can't clobber it.
        let staging = base.join(format!("Lumora.migrating.{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&staging);
        let copied = std::fs::create_dir_all(&staging).is_ok()
            && std::fs::read_dir(&legacy).is_ok_and(|entries| {
                entries.flatten().filter(|e| e.path().is_file()).all(|e| {
                    std::fs::copy(e.path(), staging.join(e.file_name())).is_ok()
                })
            });
        if !(copied && std::fs::rename(&staging, &dir).is_ok()) {
            let _ = std::fs::remove_dir_all(&staging);
            // Another process may have finished the migration first.
            if dir.is_dir() {
                return Some(dir);
            }
            // Keep using the old folder until a migration succeeds, so normal
            // saves don't create Lumora\ and block the retry.
            return Some(legacy);
        }
    }
    Some(dir)
}

fn path() -> Option<PathBuf> {
    Some(app_dir()?.join("config.json"))
}

impl Config {
    pub fn load() -> Self {
        let p = path();
        let Some(text) = p.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) else {
            crate::log::line(&format!("config: could not read {p:?}; using defaults"));
            return Self::default();
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            crate::log::line(&format!("config: {p:?} is not valid JSON; using defaults"));
            return Self::default();
        };
        let mut cfg: Config = match serde_json::from_value(value.clone()) {
            Ok(c) => c,
            Err(e) => {
                crate::log::line(&format!("config: {p:?} didn't parse ({e}); using defaults"));
                Config::default()
            }
        };
        // Configs from before effects stored the synced colour as `sync_color`.
        if value.get("effect").is_none() {
            if let Some(c) = value.get("sync_color").and_then(|v| serde_json::from_value::<Rgb>(v.clone()).ok()) {
                cfg.effect.color = c;
            }
        }
        cfg
    }

    /// Best-effort save (UI autosave); see `try_save` to report failures.
    pub fn save(&self) {
        if let Err(e) = self.try_save() {
            crate::log::line(&format!("config: save failed: {e:#}"));
        }
    }

    pub fn try_save(&self) -> anyhow::Result<()> {
        let p = path().ok_or_else(|| anyhow::anyhow!("no settings folder"))?;
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&p, serde_json::to_string_pretty(self)?)
            .map_err(|e| anyhow::anyhow!("could not save {}: {e}", p.display()))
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
