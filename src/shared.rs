//! State shared by the window and the tray menu: the config (desired
//! lighting) and the channel to the worker. Every change goes through
//! `update`, which sends the new state to the worker and schedules a save.

use crate::config::Config;
use crate::worker::Command;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub struct Shared {
    pub config: Config,
    tx: Sender<Command>,
    dirty_since: Option<Instant>,
}

#[derive(Clone)]
pub struct Handle(Arc<Mutex<Shared>>);

impl Handle {
    pub fn new(config: Config, tx: Sender<Command>) -> Self {
        Self(Arc::new(Mutex::new(Shared { config, tx, dirty_since: None })))
    }

    pub fn lock(&self) -> MutexGuard<'_, Shared> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl Shared {
    pub fn update(&mut self, f: impl FnOnce(&mut Config)) {
        let overlay_before = self.config.overlay;
        let fans_before = self.config.fan_control.clone();
        let clips_before = self.config.clips.clone();
        let deck_before = self.config.deck.clone();
        let overlay_choices = |c: &Config| -> Vec<(String, Option<bool>)> {
            c.game_profiles.iter().map(|p| (p.exe.clone(), p.overlay)).collect()
        };
        let choices_before = overlay_choices(&self.config);
        f(&mut self.config);
        let _ = self.tx.send(Command::Apply(self.config.clone()));
        if self.config.overlay != overlay_before {
            crate::overlay::apply(self.config.overlay);
        }
        if self.config.fan_control != fans_before {
            crate::fans::apply(self.config.fan_control.clone());
        }
        if self.config.clips != clips_before {
            crate::clips::apply(&self.config.clips);
        }
        if self.config.deck != deck_before {
            crate::deck_sup::apply(self.config.deck.clone());
        }
        crate::profiles::set(&self.config.game_profiles);
        crate::power::set_game_switch(self.config.performance_while_gaming);
        if self.config.overlay == overlay_before && overlay_choices(&self.config) != choices_before {
            // A profile's overlay choice changed: let the overlay re-check.
            crate::overlay::recheck();
        }
        self.dirty_since.get_or_insert_with(Instant::now);
    }

    pub fn rescan(&self) {
        let _ = self.tx.send(Command::Rescan);
    }

    /// Save when due, or return the time until the pending save.
    pub fn save_if_due(&mut self) -> Option<Duration> {
        let remaining = Duration::from_millis(800).saturating_sub(self.dirty_since?.elapsed());
        if remaining.is_zero() {
            self.save_now();
            None
        } else {
            Some(remaining)
        }
    }

    pub fn save_now(&mut self) {
        self.config.save();
        self.dirty_since = None;
    }
}
