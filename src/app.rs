use crate::config::Config;
use crate::devices::Rgb;
use crate::worker::{self, Command, DeviceMeta, Event};
use eframe::egui::{self, Color32, RichText};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

const PRESETS: &[(&str, Rgb)] = &[
    ("Red", Rgb::new(255, 0, 0)),
    ("Orange", Rgb::new(255, 100, 0)),
    ("Yellow", Rgb::new(255, 220, 0)),
    ("Green", Rgb::new(0, 255, 40)),
    ("Cyan", Rgb::new(0, 220, 255)),
    ("Blue", Rgb::new(0, 60, 255)),
    ("Purple", Rgb::new(150, 0, 255)),
    ("Pink", Rgb::new(255, 0, 140)),
    ("White", Rgb::new(255, 255, 255)),
    ("Off", Rgb::new(0, 0, 0)),
];

fn to_c32(c: Rgb) -> Color32 {
    Color32::from_rgb(c.r, c.g, c.b)
}
fn from_c32(c: Color32) -> Rgb {
    Rgb::new(c.r(), c.g(), c.b())
}

pub struct LightSyncApp {
    tx: Sender<Command>,
    rx: Receiver<Event>,
    config: Config,
    devices: Vec<DeviceMeta>,
    /// colours[device][zone]
    colors: Vec<Vec<Rgb>>,
    scanning: bool,
    warnings: Vec<String>,
    last_error: Option<String>,
    dirty_since: Option<Instant>,
}

impl LightSyncApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        let (tx, rx) = worker::spawn();
        Self {
            tx,
            rx,
            config: Config::load(),
            devices: Vec::new(),
            colors: Vec::new(),
            scanning: true,
            warnings: Vec::new(),
            last_error: None,
            dirty_since: None,
        }
    }

    fn send(&self, device: usize, zone: usize, color: Rgb) {
        let _ = self.tx.send(Command::SetZone { device, zone, color });
    }

    fn set_zone(&mut self, device: usize, zone: usize, color: Rgb) {
        self.colors[device][zone] = color;
        self.send(device, zone, color);
        self.config.devices.insert(self.devices[device].id.clone(), self.colors[device].clone());
        self.mark_dirty();
    }

    fn set_everything(&mut self, color: Rgb) {
        self.config.sync_color = color;
        for d in 0..self.devices.len() {
            for z in 0..self.colors[d].len() {
                self.set_zone(d, z, color);
            }
        }
        self.mark_dirty();
    }

    fn mark_dirty(&mut self) {
        self.dirty_since.get_or_insert_with(Instant::now);
    }

    fn handle_events(&mut self) {
        while let Ok(evt) = self.rx.try_recv() {
            match evt {
                Event::Devices { devices, warnings } => {
                    self.scanning = false;
                    self.warnings = warnings;
                    self.colors = devices
                        .iter()
                        .map(|d| {
                            let saved = self.config.devices.get(&d.id);
                            (0..d.zones.len())
                                .map(|z| match (self.config.sync_all, saved) {
                                    (false, Some(s)) if z < s.len() => s[z],
                                    _ => self.config.sync_color,
                                })
                                .collect()
                        })
                        .collect();
                    self.devices = devices;
                    // Restore saved colours on the hardware.
                    for (d, zones) in self.colors.iter().enumerate() {
                        for (z, &c) in zones.iter().enumerate() {
                            self.send(d, z, c);
                        }
                    }
                }
                Event::Error(e) => self.last_error = Some(e),
            }
        }
    }

    fn preset_row(&mut self, ui: &mut egui::Ui) -> Option<Rgb> {
        let mut picked = None;
        ui.horizontal_wrapped(|ui| {
            for &(name, c) in PRESETS {
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::click());
                ui.painter().rect_filled(rect, 6.0, to_c32(c));
                ui.painter().rect_stroke(
                    rect,
                    6.0,
                    egui::Stroke::new(1.0_f32, Color32::from_gray(90)),
                    egui::StrokeKind::Inside,
                );
                if resp.on_hover_text(name).clicked() {
                    picked = Some(c);
                }
            }
        });
        picked
    }
}

impl eframe::App for LightSyncApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_events();

        if self.dirty_since.is_some_and(|t| t.elapsed() > Duration::from_millis(800)) {
            self.config.save();
            self.dirty_since = None;
        }

        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.add_space(4.0);
            if let Some(e) = &self.last_error {
                ui.colored_label(Color32::from_rgb(255, 120, 100), e);
            }
            for w in &self.warnings {
                ui.colored_label(Color32::from_rgb(240, 190, 80), w);
            }
            if self.last_error.is_none() && self.warnings.is_empty() {
                ui.weak(format!("{} device(s) connected", self.devices.len()));
            }
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading(RichText::new("LightSync").strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!self.scanning, egui::Button::new("Rescan")).clicked() {
                        self.scanning = true;
                        self.last_error = None;
                        let _ = self.tx.send(Command::Rescan);
                    }
                    if self.scanning {
                        ui.spinner();
                    }
                });
            });
            ui.separator();

            if self.devices.is_empty() {
                ui.add_space(20.0);
                ui.vertical_centered(|ui| {
                    ui.label(if self.scanning { "Looking for devices…" } else { "No lighting devices found." });
                });
                return;
            }

            if ui.checkbox(&mut self.config.sync_all, "Sync all devices").changed() {
                if self.config.sync_all {
                    let c = self.config.sync_color;
                    self.set_everything(c);
                }
                self.mark_dirty();
            }
            ui.add_space(8.0);

            egui::ScrollArea::vertical().show(ui, |ui| {
                if self.config.sync_all {
                    let mut c = to_c32(self.config.sync_color);
                    if egui::color_picker::color_picker_color32(ui, &mut c, egui::color_picker::Alpha::Opaque) {
                        self.set_everything(from_c32(c));
                    }
                    ui.add_space(8.0);
                    if let Some(p) = self.preset_row(ui) {
                        self.set_everything(p);
                    }
                    ui.add_space(12.0);
                    for d in &self.devices {
                        ui.label(format!("• {}  ({} zone(s))", d.name, d.zones.len()));
                    }
                } else {
                    for d in 0..self.devices.len() {
                        let meta = self.devices[d].clone();
                        egui::CollapsingHeader::new(RichText::new(&meta.name).strong())
                            .default_open(true)
                            .show(ui, |ui| {
                                for (z, zname) in meta.zones.iter().enumerate() {
                                    ui.horizontal(|ui| {
                                        let mut rgb = [self.colors[d][z].r, self.colors[d][z].g, self.colors[d][z].b];
                                        if egui::color_picker::color_edit_button_srgb(ui, &mut rgb).changed() {
                                            self.set_zone(d, z, Rgb::new(rgb[0], rgb[1], rgb[2]));
                                        }
                                        ui.label(zname);
                                    });
                                }
                                ui.horizontal(|ui| {
                                    ui.weak("All zones:");
                                    if let Some(p) = self.preset_row(ui) {
                                        for z in 0..meta.zones.len() {
                                            self.set_zone(d, z, p);
                                        }
                                    }
                                });
                            });
                        ui.add_space(6.0);
                    }
                }
            });
        });

        // Keep polling the worker for events while idle.
        ctx.request_repaint_after(Duration::from_millis(250));
    }
}
