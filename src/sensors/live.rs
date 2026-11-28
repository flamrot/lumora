//! Live sensor feed for the app's System view: samples on its own thread
//! (so the UI never waits on drivers or bus locks) only while started.

use super::{FpsMode, Sampler, Snapshot, INTERVAL};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct LiveSensors {
    latest: Arc<Mutex<Snapshot>>,
    running: Option<Arc<AtomicBool>>,
}

impl LiveSensors {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start sampling (no-op if already running). Includes fans.
    pub fn start(&mut self) {
        if self.running.is_some() {
            return;
        }
        let flag = Arc::new(AtomicBool::new(true));
        let (run, latest) = (flag.clone(), self.latest.clone());
        let spawned = std::thread::Builder::new().name("live-sensors".into()).spawn(move || {
            let mut sampler = Sampler::new(FpsMode::Off, true);
            while run.load(Ordering::SeqCst) {
                let snap = sampler.sample();
                // Not after stop(): it cleared the feed and must stay clear.
                // The flag is checked while holding the lock stop() takes to
                // clear, so a stopped worker can never publish after the reset.
                if let Ok(mut l) = latest.lock() {
                    if run.load(Ordering::SeqCst) {
                        *l = snap;
                    }
                }
                std::thread::sleep(INTERVAL);
            }
        });
        if spawned.is_ok() {
            self.running = Some(flag);
        }
    }

    /// Stop sampling; the thread releases the sensors within one interval.
    pub fn stop(&mut self) {
        if let Some(flag) = self.running.take() {
            flag.store(false, Ordering::SeqCst);
        }
        // Don't serve a stale reading when started again.
        if let Ok(mut l) = self.latest.lock() {
            *l = Snapshot::default();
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
