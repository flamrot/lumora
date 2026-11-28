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
        f(&mut self.config);
        let _ = self.tx.send(Command::Apply(self.config.clone()));
        if self.config.overlay != overlay_before {
            crate::overlay::apply(self.config.overlay);
        }
        if self.config.fan_control != fans_before {
            crate::fans::apply(self.config.fan_control.clone());
        }
        crate::power::set_game_switch(self.config.performance_while_gaming);
        self.dirty_since.get_or_insert_with(Instant::now);
    }

    pub fn rescan(&self) {
        let _ = self.tx.send(Command::Rescan);
    }

    /// Save at most every ~0.8 s while the user drags sliders/pickers.
    pub fn save_if_due(&mut self) {
        if self.dirty_since.is_some_and(|t| t.elapsed() > Duration::from_millis(800)) {
            self.save_now();
        }
    }

    pub fn save_now(&mut self) {
        self.config.save();
        self.dirty_since = None;
    }
}
