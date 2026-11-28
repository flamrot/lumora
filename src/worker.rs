//! Background thread that owns the devices. The UI sends colour changes;
//! the worker coalesces bursts (e.g. dragging a colour picker) so only the
//! latest colour per zone is written, keeping the UI responsive even if a
//! device is slow or unplugged.

use crate::devices::{self, Rgb};
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

#[derive(Clone, Debug)]
pub struct DeviceMeta {
    pub id: String,
    pub name: String,
    pub zones: Vec<String>,
}

pub enum Command {
    SetZone { device: usize, zone: usize, color: Rgb },
    Rescan,
}

pub enum Event {
    Devices { devices: Vec<DeviceMeta>, warnings: Vec<String> },
    Error(String),
}

pub fn spawn() -> (Sender<Command>, Receiver<Event>) {
    let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();
    let (evt_tx, evt_rx) = mpsc::channel::<Event>();

    thread::Builder::new()
        .name("lightsync-worker".into())
        .spawn(move || {
            let mut devs = Vec::new();
            let scan = |devs: &mut Vec<Box<dyn devices::RgbDevice>>| {
                let (found, warnings) = devices::discover_all();
                *devs = found;
                let meta = devs
                    .iter()
                    .map(|d| DeviceMeta {
                        id: d.id(),
                        name: d.name(),
                        zones: d.zones().iter().map(|z| z.name.clone()).collect(),
                    })
                    .collect();
                let _ = evt_tx.send(Event::Devices { devices: meta, warnings });
            };
            scan(&mut devs);

            while let Ok(first) = cmd_rx.recv() {
                let mut pending: HashMap<(usize, usize), Rgb> = HashMap::new();
                let mut rescan = false;
                for cmd in std::iter::once(first).chain(cmd_rx.try_iter()) {
                    match cmd {
                        Command::SetZone { device, zone, color } => {
                            pending.insert((device, zone), color);
                        }
                        Command::Rescan => rescan = true,
                    }
                }
                if rescan {
                    pending.clear();
                    scan(&mut devs);
                    continue;
                }
                for ((device, zone), color) in pending {
                    if let Some(d) = devs.get_mut(device) {
                        if let Err(e) = d.set_zone_color(zone, color) {
                            let _ = evt_tx.send(Event::Error(format!("{}: {e:#}", d.name())));
                        }
                    }
                }
            }
        })
        .expect("failed to start worker thread");

    (cmd_tx, evt_rx)
}
