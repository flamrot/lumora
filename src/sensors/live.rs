//! Sensor feed for the main window. Driver and bus calls stay off the UI thread.

use super::{fps_etw, fps_session, FpsMode, Sampler, Snapshot, INTERVAL};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

pub struct LiveSensors {
    latest: Arc<Mutex<Snapshot>>,
    worker: Option<(Arc<Sampling>, JoinHandle<()>)>,
    /// FPS trace session name: each instance needs its own.
    session: &'static str,
}

struct Sampling {
    running: AtomicBool,
    with_fps: AtomicBool,
    with_fans: AtomicBool,
}

impl LiveSensors {
    pub fn new() -> Self {
        Self::named("Scorebug")
    }

    pub fn named(session: &'static str) -> Self {
        Self { latest: Default::default(), worker: None, session }
    }

    pub fn start(&mut self, with_fps: bool, with_fans: bool) {
        if let Some((sampling, worker)) = &self.worker {
            if sampling.running.load(Relaxed) && !worker.is_finished() {
                sampling.with_fps.store(with_fps, Relaxed);
                sampling.with_fans.store(with_fans, Relaxed);
                return;
            }
            // Wait for the old trace to be released without blocking the UI.
            if !worker.is_finished() {
                return;
            }
        }
        let sampling = Arc::new(Sampling {
            running: AtomicBool::new(true),
            with_fps: AtomicBool::new(with_fps),
            with_fans: AtomicBool::new(with_fans),
        });
        let (options, latest, session) = (sampling.clone(), self.latest.clone(), self.session);
        let spawned = thread::Builder::new()
            .name("live-sensors".into())
            .spawn(move || {
                let mut sampler = Sampler::new(FpsMode::Off, true);
                let mut trace = None;
                while options.running.load(Relaxed) {
                    let game =
                        options.with_fps.load(Relaxed) && crate::gaming::fullscreen_app_in_front();
                    let pid = if game {
                        fps_etw::foreground_pid()
                    } else {
                        None
                    };
                    if pid.is_some() && trace.is_none() {
                        trace = Some(fps_etw::EtwFps::start(&fps_session(session), true).ok());
                    } else if pid.is_none() {
                        trace = None;
                    }

                    let mut snap = sampler.sample_with_fans(options.with_fans.load(Relaxed));
                    snap.fps = pid.and_then(|pid| {
                        let etw = trace.as_ref().and_then(Option::as_ref);
                        if let Some(etw) = etw.filter(|etw| etw.measured(pid)) {
                            etw.fps(pid)
                        } else {
                            etw.and_then(|etw| etw.fps(pid)).or(snap.fps)
                        }
                    });

                    snap.fps_low = None;
                    snap.fps_high = None;

                    if let Ok(mut current) = latest.lock() {
                        if options.running.load(Relaxed) {
                            *current = snap;
                        }
                    }
                    thread::park_timeout(INTERVAL);
                }
            });
        if let Ok(worker) = spawned {
            self.worker = Some((sampling, worker));
        }
    }

    pub fn stop(&mut self) {
        if let Some((sampling, worker)) = &self.worker {
            sampling.running.store(false, Relaxed);
            worker.thread().unpark();
        }
        // Hold the same lock used when publishing so a stopped worker cannot
        // replace the cleared snapshot.
        if let Ok(mut current) = self.latest.lock() {
            *current = Snapshot::default();
        }
    }

    pub fn latest(&self) -> Snapshot {
        self.latest.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

impl Drop for LiveSensors {
    fn drop(&mut self) {
        self.stop();
    }
}
