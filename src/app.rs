use crate::autostart;
use crate::config::Config;
use crate::devices::Rgb;
use crate::effects::EffectKind;
use crate::shared::Handle;
use crate::tray::{self, Window};
use crate::worker::{self, DeviceMeta, Event};
use eframe::egui::{self, Color32, RichText};
use std::sync::mpsc::Receiver;
use std::time::Duration;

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
    shared: Handle,
    rx: Receiver<Event>,
    window: Window,
    /// Started with --tray: hide once eframe has shown the first frame.
    hide_pending: bool,
    devices: Vec<DeviceMeta>,
    scanning: bool,
    warnings: Vec<String>,
    last_error: Option<String>,
    autostart: bool,
}

impl LightSyncApp {
    pub fn new(cc: &eframe::CreationContext<'_>, start_hidden: bool) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        let config = Config::load();
        let (tx, rx) = worker::spawn(config.clone());
        let shared = Handle::new(config, tx);
        let window = Window::from_cc(cc);

        tray::listen_for_other_instances(window, cc.egui_ctx.clone());
        if let Err(e) = tray::create(shared.clone(), window, cc.egui_ctx.clone()) {
            eprintln!("tray icon unavailable: {e:#}");
        }

        Self {
            shared,
            rx,
            window,
            hide_pending: start_hidden && tray::is_active(),
            devices: Vec::new(),
            scanning: true,
            warnings: Vec::new(),
            last_error: None,
            autostart: autostart::is_enabled(),
        }
    }

    fn handle_events(&mut self) {
        while let Ok(evt) = self.rx.try_recv() {
            match evt {
                Event::Devices { devices, warnings } => {
                    self.scanning = false;
                    self.warnings = warnings;
                    self.devices = devices;
                }
                Event::Error(e) => self.last_error = Some(e),
            }
        }
    }

    fn preset_row(ui: &mut egui::Ui) -> Option<Rgb> {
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

    fn sync_controls(&mut self, ui: &mut egui::Ui) {
        let mut cfg = self.shared.lock().config.clone();
        let before = cfg.clone();

        ui.horizontal_wrapped(|ui| {
            for kind in EffectKind::ALL {
                ui.selectable_value(&mut cfg.effect.kind, kind, kind.label());
            }
        });
        ui.add_space(8.0);

        if cfg.effect.kind.uses_color() {
            let mut c = to_c32(cfg.effect.color);
            if egui::color_picker::color_picker_color32(ui, &mut c, egui::color_picker::Alpha::Opaque) {
                cfg.effect.color = from_c32(c);
            }
            ui.add_space(8.0);
            if let Some(p) = Self::preset_row(ui) {
                cfg.effect.color = p;
            }
            ui.add_space(8.0);
        }

        egui::Grid::new("effect_sliders").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            if cfg.effect.is_animated() {
                ui.label("Speed");
                ui.add(egui::Slider::new(&mut cfg.effect.speed, 0.2..=3.0).show_value(false));
                ui.end_row();
            }
            ui.label("Brightness");
            ui.add(egui::Slider::new(&mut cfg.effect.brightness, 0.05..=1.0).custom_formatter(|v, _| format!("{:.0}%", v * 100.0)));
            ui.end_row();
        });

        if cfg.effect != before.effect {
            self.shared.lock().update(|c| c.effect = cfg.effect);
        }

        ui.add_space(12.0);
        for d in &self.devices {
            ui.label(format!("• {}  ({} zone(s))", d.name, d.zones.len()));
        }
    }

    fn per_zone_controls(&mut self, ui: &mut egui::Ui) {
        for meta in self.devices.clone() {
            egui::CollapsingHeader::new(RichText::new(&meta.name).strong())
                .default_open(true)
                .show(ui, |ui| {
                    let mut colors: Vec<Rgb> = {
                        let s = self.shared.lock();
                        (0..meta.zones.len()).map(|z| s.config.zone_color(&meta.id, z)).collect()
                    };
                    let mut changed = false;
                    for (z, zname) in meta.zones.iter().enumerate() {
                        ui.horizontal(|ui| {
                            let mut rgb = [colors[z].r, colors[z].g, colors[z].b];
                            if egui::color_picker::color_edit_button_srgb(ui, &mut rgb).changed() {
                                colors[z] = Rgb::new(rgb[0], rgb[1], rgb[2]);
                                changed = true;
                            }
                            ui.label(zname);
                        });
                    }
                    ui.horizontal(|ui| {
                        ui.weak("All zones:");
                        if let Some(p) = Self::preset_row(ui) {
                            colors.iter_mut().for_each(|c| *c = p);
                            changed = true;
                        }
                    });
                    if changed {
                        self.shared.lock().update(|c| {
                            c.devices.insert(meta.id.clone(), colors);
                        });
                    }
                });
            ui.add_space(6.0);
        }
    }
}

impl eframe::App for LightSyncApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_events();
        self.shared.lock().save_if_due();

        // eframe forces the window visible after painting its first frame
        // (egui may run several passes before that), so a --tray start
        // hides it as soon as Windows reports it visible.
        if self.hide_pending {
            if self.window.is_visible() {
                // Through winit, so its own visibility state stays in sync.
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                // Bring it back from off-screen (see main.rs) for later shows.
                let monitor = ctx.input(|i| i.viewport().monitor_size).unwrap_or(egui::vec2(1920.0, 1080.0));
                let pos = ((monitor - egui::vec2(520.0, 680.0)) / 2.0).max(egui::Vec2::ZERO);
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos.to_pos2()));
                self.hide_pending = false;
            } else {
                ctx.request_repaint();
            }
        }

        // Closing the window hides it to the tray; Quit is in the tray menu.
        if ctx.input(|i| i.viewport().close_requested()) && tray::is_active() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.window.hide();
        }

        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.checkbox(&mut self.autostart, "Start with Windows").changed() {
                    if let Err(e) = autostart::set(self.autostart) {
                        self.last_error = Some(format!("Start with Windows: {e:#}"));
                        self.autostart = autostart::is_enabled();
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Quit").clicked() {
                        tray::quit(&self.shared);
                    }
                });
            });
            if let Some(e) = &self.last_error {
                ui.colored_label(Color32::from_rgb(255, 120, 100), e);
            }
            for w in &self.warnings {
                ui.colored_label(Color32::from_rgb(240, 190, 80), w);
            }
            if self.last_error.is_none() && self.warnings.is_empty() {
                ui.weak(format!(
                    "{} device(s) connected · closing the window keeps LightSync running in the tray",
                    self.devices.len()
                ));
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
                        self.shared.lock().rescan();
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

            let mut sync = self.shared.lock().config.sync_all;
            if ui.checkbox(&mut sync, "Sync all devices").changed() {
                self.shared.lock().update(|c| c.sync_all = sync);
            }
            ui.add_space(8.0);

            egui::ScrollArea::vertical().show(ui, |ui| {
                if sync {
                    self.sync_controls(ui);
                } else {
                    self.per_zone_controls(ui);
                }
            });
        });

        ctx.request_repaint_after(Duration::from_millis(250));
    }
}
