//! Background thread that owns the devices and the desired lighting state.
//! It renders effects (~30 fps when animating), writes only devices whose
//! colours changed, and re-applies the state after every scan, so lighting
//! is restored at startup even when the window is never opened.

use crate::config::Config;
use crate::devices::{self, Rgb, RgbDevice};
use crate::effects::Effect;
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
    /// Backend not yet confirmed on real hardware of this model.
    pub experimental: bool,
    /// Per-LED layout (per-key keyboards etc.), for the key editor.
    pub layout: Option<devices::LedLayout>,
}

pub enum Command {
    Apply(Config),
    Rescan,
    /// Send this device's colours again even if unchanged.
    Resend(String),
    /// Release every device (each hands its lights back) and stop; the
    /// sender is signalled once done.
    Shutdown(mpsc::Sender<()>),
}

/// The running worker's command channel, for `shutdown` from quit paths.
static WORKER: std::sync::Mutex<Option<Sender<Command>>> = std::sync::Mutex::new(None);

/// Stop the worker and wait (up to `timeout`) until it has released its
/// devices. Call before `process::exit`, which skips their Drop.
pub fn shutdown(timeout: Duration) {
    let tx = WORKER.lock().ok().and_then(|g| g.clone());
    let Some(tx) = tx else { return };
    let (ack_tx, ack_rx) = mpsc::channel();
    if tx.send(Command::Shutdown(ack_tx)).is_ok() {
        let _ = ack_rx.recv_timeout(timeout);
    }
}

/// Send `device_id`'s colours again, e.g. after reloading its onboard profile
/// brought back the profile's own lighting.
pub fn resend(device_id: &str) {
    let tx = WORKER.lock().ok().and_then(|g| g.clone());
    if let Some(tx) = tx {
        let _ = tx.send(Command::Resend(device_id.to_string()));
    }
}

pub enum Event {
    Devices { devices: Vec<DeviceMeta>, warnings: Vec<String> },
    Error { device_id: String, message: String },
}

/// What a device was last told to show.
#[derive(Clone, PartialEq)]
enum Look {
    Colors(Vec<Rgb>),
    /// An effect the device plays by itself.
    Effect(Effect),
}

struct Worker {
    state: Config,
    devs: Vec<Box<dyn RgbDevice>>,
    /// Settings key per device (unique even for identical devices).
    ids: Vec<String>,
    last: Vec<Option<Look>>,
    epoch: Instant,
    last_error: Vec<Option<String>>,
    events: Sender<Event>,
    /// A fullscreen app was in front at the last render.
    gaming: bool,
    /// The profile of the game in front at the last render, if any.
    profile: Option<crate::config::GameProfile>,
    last_write: Vec<Option<Instant>>,
    /// A device write was skipped (too soon); render again shortly.
    catch_up: bool,
    /// A device write failed: rescan at this time to reopen it.
    reconnect_at: Option<Instant>,
    /// Delay before the next reconnect attempt (doubles up to a minute,
    /// back to the minimum once every device writes fine again).
    reconnect_delay: Duration,
    /// Devices (by id) whose last write failed or that went missing after
    /// failing; retried until found again and writing.
    failed: std::collections::HashSet<String>,
}

const RECONNECT_MIN: Duration = Duration::from_secs(3);
const RECONNECT_MAX: Duration = Duration::from_secs(60);

impl Worker {
    /// Rediscover every device. `auto`: a reconnect attempt, so devices that
    /// were there before but aren't found now are retried later too.
    fn scan(&mut self, auto: bool) {
        let (found, warnings) = devices::discover_all(self.state.ram_kit);
        crate::log::line(&format!(
            "scan (ram_kit {:?}{}): {} device(s) [{}]; warnings: {:?}",
            self.state.ram_kit,
            if auto { ", reconnect" } else { "" },
            found.len(),
            found.iter().map(|d| d.name()).collect::<Vec<_>>().join(", "),
            warnings
        ));
        let previous = std::mem::take(&mut self.ids);
        self.devs = found;
        self.last = vec![None; self.devs.len()];
        self.last_error = vec![None; self.devs.len()];
        self.last_write = vec![None; self.devs.len()];
        // Identical devices (same VID:PID) get "#2", "#3"... so their
        // per-zone settings stay separate.
        for d in &self.devs {
            let base = d.id();
            let n = self.ids.iter().filter(|i| **i == base || i.starts_with(&format!("{base}#"))).count();
            self.ids.push(if n == 0 { base } else { format!("{base}#{}", n + 1) });
        }
        if auto {
            self.failed.extend(previous.into_iter().filter(|p| !self.ids.contains(p)));
        }
        // Failed devices found again get a fresh chance (and are added back
        // if they fail again); ones still absent keep the retries going.
        let ids = &self.ids;
        self.failed.retain(|f| !ids.contains(f));
        self.reconnect_at = (!self.failed.is_empty()).then(|| Instant::now() + self.reconnect_delay);
        let meta = self
            .devs
            .iter()
            .zip(&self.ids)
            .map(|(d, id)| DeviceMeta {
                id: id.clone(),
                name: d.name(),
                zones: d.zones().iter().map(|z| z.name.clone()).collect(),
                experimental: d.experimental(),
                layout: d.led_layout().cloned(),
            })
            .collect();
        let _ = self.events.send(Event::Devices { devices: meta, warnings });
        // The Devices event clears error banners; keep one up for each failed
        // device that is still missing while it's being retried.
        for id in &self.failed {
            let _ = self.events.send(Event::Error {
                device_id: id.clone(),
                message: "A lighting device stopped responding; Lumora keeps trying to reconnect it.".into(),
            });
        }
    }

    /// Does any game profile choose its own lighting scene?
    fn profiles_set_scenes(&self) -> bool {
        self.state.game_profiles.iter().any(|p| p.scene.is_some())
    }

    fn render(&mut self) {
        self.catch_up = false;
        let t = self.epoch.elapsed().as_secs_f32();
        let total = self.devs.iter().map(|d| d.zones().len()).sum::<usize>().max(1);
        // While a fullscreen app is in front: "lights off while gaming" makes
        // everything dark, otherwise the chosen game scene is shown. The
        // normal colours come back when it isn't in front.
        // A game profile with its own scene wins over the general one.
        let watch = self.state.lights_off_in_games || self.state.game_scene().is_some() || self.profiles_set_scenes();
        self.gaming = watch && crate::gaming::fullscreen_app_in_front();
        self.profile = if self.gaming { crate::profiles::active() } else { None };
        let dark = self.gaming && self.state.lights_off_in_games;
        let scene = if self.gaming && !dark { self.state.scene_for_game(self.profile.as_ref()) } else { None };
        let (sync_all, effect) = match scene {
            Some(s) => (s.sync_all, s.effect),
            None => (self.state.sync_all, self.state.effect),
        };
        let mut idx = 0;
        for (i, d) in self.devs.iter_mut().enumerate() {
            let id = &self.ids[i];
            let n = d.zones().len();
            let zone_color = |z: usize, pos: f32| {
                if dark {
                    Rgb::new(0, 0, 0)
                } else if sync_all {
                    effect.color_at(t, pos)
                } else if let Some(s) = scene {
                    s.zone_color(id, z)
                } else {
                    self.state.zone_color(id, z)
                }
            };
            // Per-LED devices: the effect runs across the LEDs' real
            // positions (a wave flows over the keyboard), zone colours fill
            // their LEDs, and painted keys sit on top.
            let per_led = d.led_layout().map(|layout| {
                let painted = self.state.key_colors.get(id);
                layout
                    .leds
                    .iter()
                    .zip(&layout.zone_of)
                    .map(|(led, &z)| {
                        let pos = (idx as f32 + led.x * n.max(1) as f32) / total as f32;
                        match painted.and_then(|p| p.get(&led.name)) {
                            Some(&c) if !dark => c,
                            _ => zone_color(z, pos),
                        }
                    })
                    .collect::<Vec<Rgb>>()
            });
            let colors: Vec<Rgb> = match per_led {
                Some(c) => c,
                None => (0..n).map(|z| zone_color(z, (idx + z) as f32 / total as f32)).collect(),
            };
            idx += n;
            let look = if !dark && sync_all && effect.is_animated() && d.plays_effect(&effect) {
                Look::Effect(effect)
            } else {
                Look::Colors(colors)
            };
            // Unchanged colours are skipped, except for devices that want a
            // periodic refresh (controllers that sleep or other apps reset).
            let stale = d
                .refresh_interval()
                .is_some_and(|r| self.last_write[i].is_none_or(|w| w.elapsed() >= r));
            if self.last[i].as_ref() == Some(&look) && !stale {
                continue;
            }
            // Slow controllers: skip this frame if the last write was too
            // recent; `catch_up` makes the loop come back for it.
            let now = Instant::now();
            if self.last_write[i].is_some_and(|w| now.duration_since(w) < d.min_interval()) {
                self.catch_up = true;
                continue;
            }
            self.last_write[i] = Some(now);
            let result = match &look {
                Look::Effect(e) => d.play_effect(e),
                Look::Colors(c) if d.led_layout().is_some() => d.set_leds(c),
                Look::Colors(c) => d.set_zones(c),
            };
            match result {
                Ok(()) => {
                    self.last[i] = Some(look);
                    self.last_error[i] = None;
                    self.failed.remove(id);
                }
                Err(e) => {
                    // A partial write leaves the device in an unknown state:
                    // forget the cache so the next frame rewrites everything.
                    self.last[i] = None;
                    // The device may have dropped off USB and come back
                    // (stale handle): rescan after a growing delay.
                    self.failed.insert(id.clone());
                    self.reconnect_at.get_or_insert(now + self.reconnect_delay);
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
        // Everything recovered on its own: no rescan needed.
        if self.failed.is_empty() {
            self.reconnect_at = None;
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
                profile: None,
                last_write: Vec::new(),
                catch_up: false,
                reconnect_at: None,
                reconnect_delay: RECONNECT_MIN,
                failed: Default::default(),
            };
            w.scan(false);
            loop {
                w.render();

                // The look on screen right now (the game scene while gaming).
                let look = match w.state.scene_for_game(w.profile.as_ref()) {
                    Some(s) if w.gaming && !w.state.lights_off_in_games => (s.sync_all, s.effect),
                    _ if w.gaming && w.state.lights_off_in_games => (true, crate::effects::Effect::default()),
                    _ => (w.state.sync_all, w.state.effect),
                };
                let animated = look.0 && look.1.is_animated();
                // Animations need frames; the gaming options need a regular
                // check of what's in front; otherwise just wait.
                let mut wait = if animated || w.catch_up {
                    Some(FRAME)
                } else if w.state.lights_off_in_games || w.state.game_scene().is_some() || w.profiles_set_scenes() {
                    Some(GAME_CHECK)
                } else {
                    None
                };
                // Devices that want their colours re-sent now and then.
                if let Some(r) = w.devs.iter().filter_map(|d| d.refresh_interval()).min() {
                    wait = Some(wait.map_or(r, |x| x.min(r)));
                }
                // Every device wrote fine: reset the reconnect back-off.
                if w.failed.is_empty() {
                    w.reconnect_delay = RECONNECT_MIN;
                }
                if let Some(at) = w.reconnect_at {
                    let left = at.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        crate::log::line("a device stopped responding; rescanning to reconnect");
                        w.reconnect_delay = (w.reconnect_delay * 2).min(RECONNECT_MAX);
                        w.scan(true);
                        continue;
                    }
                    wait = Some(wait.map_or(left, |x| x.min(left)));
                }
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
                let mut stop = None;
                for cmd in first.into_iter().chain(cmd_rx.try_iter()) {
                    match cmd {
                        Command::Apply(cfg) => w.state = cfg,
                        Command::Rescan => rescan = true,
                        Command::Resend(id) => {
                            if let Some(i) = w.ids.iter().position(|x| *x == id) {
                                w.last[i] = None;
                            }
                        }
                        Command::Shutdown(ack) => stop = Some(ack),
                    }
                }
                if let Some(ack) = stop {
                    // Dropping the devices hands each one back to its own effects.
                    w.devs.clear();
                    crate::log::line("lighting worker stopped; devices released");
                    let _ = ack.send(());
                    return;
                }
                if rescan {
                    // A manual rescan starts over (e.g. a RAM kit change may
                    // remove a device on purpose).
                    w.failed.clear();
                    w.reconnect_delay = RECONNECT_MIN;
                    crate::devices::patriot_viper::forget_identity();
                    w.scan(false);
                }
            }
        })
        .expect("failed to start worker thread");

    if let Ok(mut g) = WORKER.lock() {
        *g = Some(cmd_tx.clone());
    }
    (cmd_tx, evt_rx)
}
