//! The desired lighting state. Saved at %APPDATA%\Lumora\config.json,
//! and also what the UI/tray send to the worker to apply.

use crate::devices::Rgb;
use crate::effects::{Effect, EffectKind};
use crate::overlay::OverlayConfig;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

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
    /// Saved lighting looks (starts with the built-in presets).
    pub scenes: Vec<Scene>,
    /// Scene to show while a fullscreen game is in front (by name).
    /// "Lights off while gaming" wins if both are on.
    pub game_scene: Option<String>,
    /// The first-run setup has been completed (or skipped).
    pub setup_done: bool,
    /// The scene last chosen, so it stays selected even when another saved
    /// scene looks the same. Only shown while the lighting still matches it.
    pub active_scene: Option<String>,
    /// Switch to the Performance power mode while a fullscreen game is in
    /// front, and back afterwards.
    pub performance_while_gaming: bool,
    /// Per-key colours painted in the key editor: device id -> LED name ->
    /// colour. Drawn on top of every scene (not while lights are off).
    pub key_colors: std::collections::BTreeMap<String, std::collections::BTreeMap<String, Rgb>>,
    /// Per-game settings, applied while that game is the fullscreen app in front.
    pub game_profiles: Vec<GameProfile>,
    /// Instant replay and recording.
    pub clips: crate::clips_types::ClipsConfig,
    /// Lumora Deck (phone button deck).
    pub deck: lumora_deck::control::DeckSettings,
    /// Linux with ufw: the Deck port "Set up Deck" last opened (ufw's rules need root to read).
    pub deck_firewall_port: Option<u16>,
}

/// Settings for one game. `None` means "use the normal setting".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct GameProfile {
    /// Program file name, lower case (e.g. "riskofrain2.exe").
    pub exe: String,
    /// Name shown in the Games tab.
    pub name: String,
    /// Lighting scene while playing (by name).
    pub scene: Option<String>,
    /// Power mode while playing.
    pub power: Option<crate::power::Mode>,
    /// Show (true) or hide (false) the in-game overlay for this game.
    pub overlay: Option<bool>,
}

/// A saved lighting look: everything that decides the colours.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Scene {
    pub name: String,
    pub sync_all: bool,
    pub effect: Effect,
    /// Per-zone colours (used when `sync_all` is false; a full snapshot).
    pub devices: HashMap<String, Vec<Rgb>>,
}

impl Default for Scene {
    fn default() -> Self {
        Self { name: String::new(), sync_all: true, effect: Effect::default(), devices: HashMap::new() }
    }
}

impl Scene {
    fn synced(name: &str, kind: EffectKind, color: Rgb, speed: f32, brightness: f32) -> Self {
        Self {
            name: name.into(),
            sync_all: true,
            effect: Effect { kind, color, speed, brightness },
            devices: HashMap::new(),
        }
    }

    /// Colour of one zone in this scene (zones it didn't store use the
    /// scene's own colour, like `Config::zone_color`).
    pub fn zone_color(&self, device_id: &str, zone: usize) -> Rgb {
        self.devices.get(device_id).and_then(|v| v.get(zone)).copied().unwrap_or(self.effect.color)
    }
}

/// The presets every new install starts with.
pub fn builtin_scenes() -> Vec<Scene> {
    use EffectKind::*;
    vec![
        Scene::synced("Gaming", RainbowWave, Rgb::new(0, 160, 255), 1.2, 1.0),
        Scene::synced("Work", Static, Rgb::new(255, 245, 230), 1.0, 0.6),
        Scene::synced("Night", Static, Rgb::new(255, 120, 40), 1.0, 0.15),
        Scene::synced("Calm", Breathing, Rgb::new(0, 160, 255), 0.5, 0.7),
        Scene::synced("Off", Static, Rgb::new(0, 0, 0), 1.0, 1.0),
    ]
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RamKit {
    /// Recognise supported kits from the sticks' SPD chips.
    #[default]
    Auto,
    /// Never touch RAM lighting.
    None,
    /// Auto, plus the Viper Steel protocol even when the SPD doesn't say so.
    PatriotViperSteel,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            sync_all: true,
            effect: Effect::default(),
            devices: HashMap::new(),
            overlay: OverlayConfig::default(),
            ram_kit: RamKit::Auto,
            lights_off_in_games: false,
            fan_names: Default::default(),
            fan_control: Default::default(),
            scenes: builtin_scenes(),
            game_scene: None,
            setup_done: false,
            active_scene: None,
            performance_while_gaming: false,
            key_colors: Default::default(),
            game_profiles: Vec::new(),
            clips: Default::default(),
            deck: Default::default(),
            deck_firewall_port: None,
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
        let Some(p) = path() else {
            crate::log::line("config: no settings folder; using defaults");
            return Self::default();
        };
        Self::load_from(&p)
    }

    fn load_from(p: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(p) else {
            crate::log::line(&format!("config: could not read {p:?}; using defaults"));
            return Self::default();
        };
        // Keep a copy of a broken file: the next autosave overwrites it with defaults.
        let keep_bad = || {
            if let Err(e) = std::fs::copy(p, p.with_extension("json.bad")) {
                // No backup: saving would destroy the only copy, so don't save this session.
                crate::log::line(&format!("config: couldn't back up the broken file ({e}); not saving settings this session"));
                SAVE_BLOCKED.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            crate::log::line(&format!("config: {p:?} is not valid JSON; using defaults (copy kept as config.json.bad)"));
            keep_bad();
            return Self::default();
        };
        let mut cfg: Config = match serde_json::from_value(value.clone()) {
            Ok(c) => c,
            Err(e) => {
                crate::log::line(&format!("config: {p:?} didn't parse ({e}); using defaults (copy kept as config.json.bad)"));
                keep_bad();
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
        self.save_to(&path().ok_or_else(|| anyhow::anyhow!("no settings folder"))?)
    }

    /// Temp file + rename, so a crash mid-write never leaves a truncated config.
    fn save_to(&self, p: &Path) -> anyhow::Result<()> {
        if SAVE_BLOCKED.load(std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("not saving: the broken {} couldn't be backed up", p.display());
        }
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)
            .and_then(|_| std::fs::rename(&tmp, p))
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

    pub fn scene(&self, name: &str) -> Option<&Scene> {
        self.scenes.iter().find(|s| s.name == name)
    }

    /// The scene used while gaming, if one is chosen and still exists.
    /// The scene for the game in front: its profile's scene, else the
    /// general "in games" scene. (Only meaningful while a game is in front.)
    pub fn scene_for_game(&self, profile: Option<&GameProfile>) -> Option<&Scene> {
        match profile.and_then(|p| p.scene.as_deref()) {
            Some(name) => self.scene(name),
            None => self.game_scene(),
        }
    }

    pub fn game_scene(&self) -> Option<&Scene> {
        self.game_scene.as_deref().and_then(|n| self.scene(n))
    }

    /// Name of the saved scene that matches the current lighting, if any
    /// (the one last chosen wins when several look the same).
    pub fn current_scene(&self) -> Option<&str> {
        let matches = |s: &Scene| {
            s.sync_all == self.sync_all && s.effect == self.effect && (s.sync_all || s.devices == self.devices)
        };
        self.active_scene
            .as_deref()
            .and_then(|n| self.scene(n))
            .filter(|s| matches(s))
            .or_else(|| self.scenes.iter().find(|s| matches(s)))
            .map(|s| s.name.as_str())
    }

    /// Switch the lighting to a saved scene. Returns false if it doesn't exist.
    pub fn apply_scene(&mut self, name: &str) -> bool {
        let Some(s) = self.scene(name).cloned() else { return false };
        self.sync_all = s.sync_all;
        self.effect = s.effect;
        // Per-zone scenes are full snapshots; synced scenes leave the
        // per-zone colours alone for when the user switches back.
        if !s.sync_all {
            self.devices = s.devices;
        }
        self.active_scene = Some(s.name);
        true
    }

    /// Save the current lighting as a scene (replacing one with that name).
    pub fn save_scene(&mut self, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let scene = Scene {
            name: name.into(),
            sync_all: self.sync_all,
            effect: self.effect,
            devices: if self.sync_all { HashMap::new() } else { self.devices.clone() },
        };
        match self.scenes.iter_mut().find(|s| s.name == name) {
            Some(s) => *s = scene,
            None => self.scenes.push(scene),
        }
        self.active_scene = Some(name.into());
    }

    /// Rename a scene. Fails if the new name is empty or already taken.
    pub fn rename_scene(&mut self, old: &str, new: &str) -> bool {
        let new = new.trim();
        if new.is_empty() || (new != old && self.scene(new).is_some()) {
            return false;
        }
        let Some(s) = self.scenes.iter_mut().find(|s| s.name == old) else { return false };
        s.name = new.into();
        for r in [&mut self.game_scene, &mut self.active_scene]
            .into_iter()
            .chain(self.game_profiles.iter_mut().map(|profile| &mut profile.scene))
        {
            if r.as_deref() == Some(old) {
                *r = Some(new.into());
            }
        }
        true
    }

    pub fn delete_scene(&mut self, name: &str) {
        self.scenes.retain(|s| s.name != name);
        for r in [&mut self.game_scene, &mut self.active_scene]
            .into_iter()
            .chain(self.game_profiles.iter_mut().map(|profile| &mut profile.scene))
        {
            if r.as_deref() == Some(name) {
                *r = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_is_atomic_and_bad_file_is_kept() {
        let dir = std::env::temp_dir().join(format!("lumora-config-test-{}", std::process::id()));
        let p = dir.join("config.json");
        let mut cfg = Config::default();
        cfg.sync_all = !cfg.sync_all;
        cfg.save_to(&p).unwrap();
        assert!(!p.with_extension("json.tmp").exists());
        assert_eq!(Config::load_from(&p).sync_all, cfg.sync_all);
        std::fs::write(&p, "{ truncated").unwrap();
        assert_eq!(Config::load_from(&p).sync_all, Config::default().sync_all);
        assert_eq!(std::fs::read_to_string(p.with_extension("json.bad")).unwrap(), "{ truncated");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Set when a broken config couldn't be backed up (see load_from).
static SAVE_BLOCKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
