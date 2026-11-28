//! Background thread that owns the devices and the desired lighting state.
//! It renders effects (~30 fps when animating), writes only devices whose
//! colours changed, and re-applies the state after every scan, so lighting
//! is restored at startup even when the window is never opened.

use crate::config::Config;
use crate::devices::{self, Rgb, RgbDevice};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

const FRAME: Duration = Duration::from_millis(33);
/// How often "lights off while gaming" checks the foreground window.
const GAME_CHECK: Duration = Duration::from_millis(750);

#[derive(Clone, Debug)]
pub struct DeviceMeta {
    pub id: String,
    pub name: String,
    pub zones: Vec<String>,
}

pub enum Command {
    Apply(Config),
    Rescan,
}

pub enum Event {
    Devices { devices: Vec<DeviceMeta>, warnings: Vec<String> },
    Error { device_id: String, message: String },
}

struct Worker {
    state: Config,
    devs: Vec<Box<dyn RgbDevice>>,
    /// Settings key per device (unique even for identical devices).
    ids: Vec<String>,
    last: Vec<Option<Vec<Rgb>>>,
    epoch: Instant,
    last_error: Vec<Option<String>>,
    events: Sender<Event>,
    /// A fullscreen app was in front at the last render.
    gaming: bool,
}

impl Worker {
    fn scan(&mut self) {
        let (found, warnings) = devices::discover_all(self.state.ram_kit);
        crate::log::line(&format!(
            "scan (ram_kit {:?}): {} device(s) [{}]; warnings: {:?}",
            self.state.ram_kit,
            found.len(),
            found.iter().map(|d| d.name()).collect::<Vec<_>>().join(", "),
            warnings
        ));
        self.devs = found;
        self.last = vec![None; self.devs.len()];
        self.last_error = vec![None; self.devs.len()];
        // Identical devices (same VID:PID) get "#2", "#3"... so their
        // per-zone settings stay separate.
        self.ids.clear();
        for d in &self.devs {
            let base = d.id();
            let n = self.ids.iter().filter(|i| **i == base || i.starts_with(&format!("{base}#"))).count();
            self.ids.push(if n == 0 { base } else { format!("{base}#{}", n + 1) });
        }
        let meta = self
            .devs
            .iter()
            .zip(&self.ids)
            .map(|(d, id)| DeviceMeta {
                id: id.clone(),
                name: d.name(),
                zones: d.zones().iter().map(|z| z.name.clone()).collect(),
            })
            .collect();
        let _ = self.events.send(Event::Devices { devices: meta, warnings });
    }

    fn render(&mut self) {
        let t = self.epoch.elapsed().as_secs_f32();
        let total = self.devs.iter().map(|d| d.zones().len()).sum::<usize>().max(1);
        // While a fullscreen app is in front: "lights off while gaming" makes
        // everything dark, otherwise the chosen game scene is shown. The
        // normal colours come back when it isn't in front.
        let watch = self.state.lights_off_in_games || self.state.game_scene().is_some();
        self.gaming = watch && crate::gaming::fullscreen_app_in_front();
        let dark = self.gaming && self.state.lights_off_in_games;
        let scene = if self.gaming && !dark { self.state.game_scene() } else { None };
        let (sync_all, effect) = match scene {
            Some(s) => (s.sync_all, s.effect),
            None => (self.state.sync_all, self.state.effect),
        };
        let mut idx = 0;
        for (i, d) in self.devs.iter_mut().enumerate() {
            let id = &self.ids[i];
            let n = d.zones().len();
            let colors: Vec<Rgb> = (0..n)
                .map(|z| {
                    if dark {
                        Rgb::new(0, 0, 0)
                    } else if sync_all {
                        effect.color_at(t, (idx + z) as f32 / total as f32)
                    } else if let Some(s) = scene {
                        s.zone_color(id, z)
                    } else {
                        self.state.zone_color(id, z)
                    }
                })
                .collect();
            idx += n;
            if self.last[i].as_ref() == Some(&colors) {
                continue;
            }
            match d.set_zones(&colors) {
                Ok(()) => {
                    self.last[i] = Some(colors);
                    self.last_error[i] = None;
                }
                Err(e) => {
                    // A partial write leaves the device in an unknown state:
                    // forget the cache so the next frame rewrites everything.
                    self.last[i] = None;
                    let msg = format!("{}: {e:#}", d.name());
                    if self.last_error[i].as_ref() != Some(&msg) {
                        let _ = self.events.send(Event::Error {
                            device_id: id.clone(),
                            message: msg.clone(),
                        });
                        self.last_error[i] = Some(msg);
                    }
                }
            }
        }
    }
}

pub fn spawn(initial: Config, epoch: Instant) -> (Sender<Command>, Receiver<Event>) {
    let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();
    let (evt_tx, evt_rx) = mpsc::channel::<Event>();

    thread::Builder::new()
        .name("lumora-worker".into())
        .spawn(move || {
            let mut w = Worker {
                state: initial,
                devs: Vec::new(),
                ids: Vec::new(),
                last: Vec::new(),
                epoch,
                last_error: Vec::new(),
                events: evt_tx,
                gaming: false,
            };
            w.scan();
            loop {
                w.render();

                // The look on screen right now (the game scene while gaming).
                let look = match w.state.game_scene() {
                    Some(s) if w.gaming && !w.state.lights_off_in_games => (s.sync_all, s.effect),
                    _ if w.gaming && w.state.lights_off_in_games => (true, crate::effects::Effect::default()),
                    _ => (w.state.sync_all, w.state.effect),
                };
                let animated = look.0 && look.1.is_animated();
                // Animations need frames; the gaming options need a regular
                // check of what's in front; otherwise just wait.
                let wait = if animated {
                    Some(FRAME)
                } else if w.state.lights_off_in_games || w.state.game_scene().is_some() {
                    Some(GAME_CHECK)
                } else {
                    None
                };
                let first = if let Some(wait) = wait {
                    match cmd_rx.recv_timeout(wait) {
                        Ok(c) => Some(c),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match cmd_rx.recv() {
                        Ok(c) => Some(c),
                        Err(_) => break,
                    }
                };

                let mut rescan = false;
                for cmd in first.into_iter().chain(cmd_rx.try_iter()) {
                    match cmd {
                        Command::Apply(cfg) => w.state = cfg,
                        Command::Rescan => rescan = true,
                    }
                }
                if rescan {
                    w.scan();
                }
            }
        })
        .expect("failed to start worker thread");

    (cmd_tx, evt_rx)
}
