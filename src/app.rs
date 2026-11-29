use crate::autostart;
use crate::config::{Config, RamKit};
use crate::sensors::live::LiveSensors;
use crate::sensors::{Snapshot, INTERVAL};
use crate::shared::Handle;
use crate::tray::{self, Window};
use crate::ui::{
    self, audio, scenes, settings, setup, system, widgets, ACCENT, ERROR, INSET, MUTED, SURFACE,
    TEXT, WARNING,
};
use crate::worker::{self, DeviceMeta, Event};
use eframe::egui::{self, vec2, Align, Button, Frame, Layout, Margin, RichText, Ui};
use std::borrow::Cow;
use std::ops::RangeInclusive;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// Developer screenshot mode (`lumora --shots <dir>`): the app shows each
/// view in turn, saves a PNG of it to this folder, then exits. Used to review
/// the UI design.
pub static SHOT_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

#[derive(Default)]
struct Shots {
    index: usize,
    frames: u32,
    requested: bool,
}

#[derive(PartialEq, Eq, Hash)]
enum ErrorSource {
    Device(String),
    Autostart,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Lighting,
    System,
    Audio,
    Overlay,
    Settings,
}

pub struct LumoraApp {
    shared: Handle,
    rx: Receiver<Event>,
    window: Window,
    icon: egui::TextureHandle,
    epoch: Instant,
    /// Started with --tray: hide once eframe has shown the first frame.
    hide_pending: bool,
    devices: Vec<DeviceMeta>,
    scanning: bool,
    warnings: Vec<String>,
    errors: Vec<(ErrorSource, String)>,
    new_error: bool,
    autostart: bool,
    view: View,
    shots: Shots,
    setup_step: Option<setup::Step>,
    scenes: scenes::ScenesPanel,
    sensors: LiveSensors,
    system: system::SystemPanel,
    audio: audio::AudioPanel,
}

impl LumoraApp {
    pub fn new(cc: &eframe::CreationContext<'_>, start_hidden: bool) -> Self {
        ui::install(&cc.egui_ctx);
        const ICON_SIZE: usize = 64;
        let icon = cc.egui_ctx.load_texture(
            "Lumora icon",
            egui::ColorImage::from_rgba_unmultiplied(
                [ICON_SIZE; 2],
                &crate::icon_art::icon_rgba(ICON_SIZE as u32),
            ),
            egui::TextureOptions::LINEAR,
        );
        let config = Config::load();
        let epoch = Instant::now();
        let (tx, rx) = worker::spawn(config.clone(), epoch);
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
            icon,
            epoch,
            hide_pending: start_hidden && tray::is_active(),
            devices: Vec::new(),
            scanning: true,
            warnings: Vec::new(),
            errors: Vec::new(),
            new_error: false,
            autostart: autostart::any_enabled(),
            view: View::Lighting,
            shots: Shots::default(),
            setup_step: None,
            scenes: scenes::ScenesPanel::default(),
            sensors: LiveSensors::new(),
            system: system::SystemPanel::default(),
            audio: audio::AudioPanel::default(),
        }
    }

    fn handle_events(&mut self) {
        while let Ok(evt) = self.rx.try_recv() {
            match evt {
                Event::Devices { devices, warnings } => {
                    self.scanning = false;
                    self.warnings = warnings;
                    self.devices = devices;
                    self.errors
                        .retain(|(source, _)| *source == ErrorSource::Autostart);
                }
                Event::Error { device_id, message } => {
                    self.report_error(ErrorSource::Device(device_id), message);
                }
            }
        }
    }

    fn report_error(&mut self, source: ErrorSource, message: String) {
        self.errors.retain(|(existing, _)| *existing != source);
        self.errors.insert(0, (source, message));
        self.new_error = true;
    }

    fn header(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("header")
            .frame(ui::panel(SURFACE, Margin::symmetric(20, 12)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.image((self.icon.id(), vec2(40.0, 40.0)));
                    ui.add_space(3.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(RichText::new("Lumora").size(24.0).strong());
                        let count = self.devices.len();
                        let device = if count == 1 { "device" } else { "devices" };
                        ui.label(
                            RichText::new(format!("{count} {device} connected"))
                                .size(12.0)
                                .color(MUTED),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if rescan_button(ui, self.scanning) {
                            self.rescan(None);
                        }
                    });
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    for (view, label) in [
                        (View::Lighting, "Lighting"),
                        (View::System, "System"),
                        (View::Audio, "Audio"),
                        (View::Overlay, "Overlay"),
                    ] {
                        self.nav_button(ui, view, label);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.nav_button(ui, View::Settings, "Settings");
                    });
                });
            });
    }

    fn nav_button(&mut self, ui: &mut Ui, view: View, label: &str) {
        if ui
            .add(ui::selectable_button(label, self.view == view).min_size(vec2(76.0, 28.0)))
            .clicked()
            && self.view != view
        {
            self.system.finish_fan_name(ui.ctx(), &self.shared);
            self.view = view;
        }
    }

    fn footer(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("footer")
            .frame(ui::panel(SURFACE, Margin::symmetric(20, 8)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(Button::new("Quit").min_size(vec2(54.0, 28.0)))
                            .clicked()
                        {
                            self.system.finish_fan_name(ctx, &self.shared);
                            tray::quit(&self.shared);
                        }
                    });
                });
            });
    }

    fn settings(&mut self, ui: &mut Ui, cfg: &Config) {
        ui::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui::section_heading(ui, "General");
            if ui
                .checkbox(
                    &mut self.autostart,
                    RichText::new("Start with Windows").color(TEXT),
                )
                .changed()
            {
                self.update_autostart(true);
            }
            if ui.button("Run setup again").clicked() {
                self.setup_step = Some(setup::Step::Gear);
                ui.ctx().request_repaint();
            }
        });

        self.ram_lighting(ui, cfg);
    }

    fn ram_lighting(&mut self, ui: &mut Ui, cfg: &Config) {
        if let Some(kit) = settings::ram_lighting(ui, cfg.ram_kit) {
            self.rescan(Some(kit));
        }
    }

    fn rescan(&mut self, kit: Option<RamKit>) {
        self.scanning = true;
        self.errors.clear();
        let mut shared = self.shared.lock();
        if let Some(kit) = kit {
            shared.update(|cfg| cfg.ram_kit = kit);
        }
        shared.rescan();
    }

    fn update_autostart(&mut self, activate_now: bool) {
        match autostart::set(self.autostart) {
            Ok(()) => {
                // Switch to the elevated copy right away when changed from Settings.
                if activate_now && self.autostart && !autostart::is_elevated() {
                    if let Err(e) = autostart::run_task_now() {
                        self.report_error(
                            ErrorSource::Autostart,
                            format!("Start with Windows: {e:#}"),
                        );
                    }
                }
            }
            Err(e) => {
                self.report_error(ErrorSource::Autostart, format!("Start with Windows: {e:#}"));
                self.autostart = autostart::any_enabled();
            }
        }
    }

    fn setup(
        &mut self,
        ctx: &egui::Context,
        step: setup::Step,
        cfg: &mut Config,
        snapshot: Option<&Snapshot>,
    ) {
        let outcome = step.show(ctx, |ui| match step {
            setup::Step::Gear => {
                let needs_attention = !self.warnings.is_empty()
                    || self
                        .errors
                        .iter()
                        .any(|(source, _)| matches!(source, ErrorSource::Device(_)));
                let (rescan, kit) = setup::gear(
                    ui,
                    &self.devices,
                    self.scanning,
                    snapshot,
                    cfg.ram_kit,
                    needs_attention,
                );
                if rescan || kit.is_some() {
                    self.rescan(kit);
                }
            }
            setup::Step::Look => scenes::pick(ui, cfg, &self.shared, &self.devices),
            setup::Step::Extras => {
                let mut overlay = cfg.overlay.enabled;
                if setup::toggle(ui, "In-game stats", "FPS and temperatures", &mut overlay) {
                    self.shared
                        .lock()
                        .update(|cfg| cfg.overlay.enabled = overlay);
                }
                if setup::toggle(
                    ui,
                    "Start with Windows",
                    "Unlocks RAM lighting, fans and CPU temp",
                    &mut self.autostart,
                ) {
                    self.errors
                        .retain(|(source, _)| *source != ErrorSource::Autostart);
                    self.update_autostart(false);
                }
                if self
                    .errors
                    .iter()
                    .any(|(source, _)| *source == ErrorSource::Autostart)
                {
                    ui.label(
                        RichText::new("Couldn’t change startup. See Settings after setup.")
                            .small()
                            .color(MUTED),
                    );
                }
            }
        });
        match outcome {
            setup::Outcome::Stay => {}
            setup::Outcome::Go(next) => {
                self.setup_step = Some(next);
                ctx.request_repaint();
            }
            setup::Outcome::Skip | setup::Outcome::Finish => {
                self.setup_step = None;
                if matches!(outcome, setup::Outcome::Finish) {
                    self.view = View::Lighting;
                }
                let mut state = self.shared.lock();
                if !state.config.setup_done {
                    state.update(|cfg| cfg.setup_done = true);
                }
                state.save_now();
                ctx.request_repaint();
            }
        }
    }

    fn error_banner(&mut self, ui: &mut Ui) {
        let new_error = std::mem::take(&mut self.new_error);
        if self.errors.is_empty() {
            return;
        }

        ui::card().show(ui, |ui| {
            ui.label(RichText::new("Errors").color(ERROR).strong());
            let mut scroll = egui::ScrollArea::vertical()
                .id_salt("errors")
                .max_height(ui.available_height() * 0.4)
                .drag_to_scroll(false);
            if new_error {
                scroll = scroll.vertical_scroll_offset(0.0);
            }
            scroll.show(ui, |ui| {
                self.errors.retain(|(source, message)| {
                    !ui.push_id(source, |ui| {
                        ui.allocate_ui_with_layout(
                            vec2(ui.available_width(), ui.spacing().interact_size.y),
                            Layout::right_to_left(Align::Center),
                            |ui| {
                                let dismissed = ui.small_button("Dismiss").clicked();
                                ui.allocate_ui_with_layout(
                                    vec2(ui.available_width(), 0.0),
                                    Layout::left_to_right(Align::Center),
                                    |ui| ui.add(egui::Label::new(message).wrap()),
                                );
                                dismissed
                            },
                        )
                        .inner
                    })
                    .inner
                });
            });
        });
        ui.add_space(6.0);
    }

    fn device_warnings(&self, ui: &mut Ui) {
        if !self.warnings.is_empty() {
            ui::card().show(ui, |ui| {
                egui::CollapsingHeader::new(
                    RichText::new(format!("Device warnings ({})", self.warnings.len()))
                        .color(WARNING),
                )
                .default_open(self.devices.is_empty())
                .show(ui, |ui| {
                    for warning in &self.warnings {
                        ui.add(egui::Label::new(warning).wrap());
                    }
                });
            });
            ui.add_space(6.0);
        }
    }

    fn lighting_mode(&self, ui: &mut Ui, cfg: &mut Config) {
        let mut sync = cfg.sync_all;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Lighting").size(19.0).color(TEXT).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let per_zone =
                    ui.add(ui::selectable_button("Per zone", !sync).min_size(vec2(82.0, 30.0)));
                let sync_all =
                    ui.add(ui::selectable_button("Sync all", sync).min_size(vec2(82.0, 30.0)));
                if per_zone.clicked() {
                    sync = false;
                }
                if sync_all.clicked() {
                    sync = true;
                }
            });
        });
        if sync != cfg.sync_all {
            ui.memory_mut(|memory| memory.close_popup());
            self.shared.lock().update(|c| c.sync_all = sync);
            cfg.sync_all = sync;
        }
    }

    fn sync_controls(&self, ui: &mut Ui, cfg: &mut Config, total: usize, time: f32, animate: bool) {
        let before = cfg.effect;
        let effect = &mut cfg.effect;
        ui::card().show(ui, |ui| {
            // Paint the preview after the controls have handled input.
            let title = ui.allocate_space(vec2(ui.available_width(), 20.0)).1;
            let slots = widgets::preview_slots(ui, self.devices.len());
            ui.add_space(4.0);

            effect.kind = widgets::effect_picker(ui, effect.kind);
            ui.add_space(4.0);

            if effect.kind.uses_color() {
                if let Some(color) = widgets::color_controls(ui, effect.color) {
                    effect.color = color;
                }
                ui.add_space(2.0);
            }

            if effect.is_animated() {
                slider(ui, "Speed", &mut effect.speed, 0.2..=3.0, None, |v| {
                    format!("{v:.1}×")
                });
            }
            slider(
                ui,
                "Brightness",
                &mut effect.brightness,
                0.05..=1.0,
                Some(parse_percent),
                |v| format!("{:.0}%", v * 100.0),
            );

            let painter = ui.painter();
            painter.text(
                title.left_center(),
                egui::Align2::LEFT_CENTER,
                effect.kind.label(),
                egui::FontId::proportional(15.0),
                ui::TEXT,
            );
            painter.text(
                title.right_center(),
                egui::Align2::RIGHT_CENTER,
                "Live preview",
                egui::FontId::proportional(12.0),
                MUTED,
            );
            widgets::preview(
                ui,
                slots.into_iter().zip(&self.devices),
                *effect,
                time,
                total,
                animate,
            );
        });
        if *effect != before {
            self.shared.lock().update(|c| {
                if effect.kind != before.kind {
                    c.effect.kind = effect.kind;
                }
                if effect.color != before.color {
                    c.effect.color = effect.color;
                }
                if effect.speed != before.speed {
                    c.effect.speed = effect.speed;
                }
                if effect.brightness != before.brightness {
                    c.effect.brightness = effect.brightness;
                }
            });
        }
    }

    fn device_cards(&self, ui: &mut Ui, cfg: &Config, total: usize, time: f32, animate: bool) {
        let mut offset = 0;
        for device in &self.devices {
            let count = device.zones.len();
            let preview_visible = ui
                .push_id(&device.id, |ui| {
                    ui::card()
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(zone_count(count)).size(12.0).color(MUTED),
                                    );
                                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&device.name)
                                                    .size(15.0)
                                                    .color(TEXT)
                                                    .strong(),
                                            )
                                            .wrap(),
                                        )
                                        .on_hover_text(&device.name);
                                    });
                                });
                            });

                            let tiles = ui.scope(|ui| {
                                let labels: Vec<_> = device
                                    .zones
                                    .iter()
                                    .map(|name| compact_zone_name(name))
                                    .collect();
                                let min_width =
                                    widgets::label_width(ui, labels.iter().map(AsRef::as_ref))
                                        + widgets::COLOR_TILE_INSET
                                        + 2.0;
                                let columns = widgets::fit_columns(ui, min_width, count);
                                let width = widgets::column_width(ui, columns);
                                for (row, labels) in labels.chunks(columns).enumerate() {
                                    ui.horizontal(|ui| {
                                        for (column, label) in labels.iter().enumerate() {
                                            let zone = row * columns + column;
                                            let color = if cfg.sync_all {
                                                cfg.effect.color_at(
                                                    time,
                                                    (offset + zone) as f32 / total.max(1) as f32,
                                                )
                                            } else {
                                                cfg.zone_color(&device.id, zone)
                                            };
                                            let size =
                                                vec2(width, if cfg.sync_all { 28.0 } else { 34.0 });
                                            let choice = ui.push_id(zone, |ui| {
                                                widgets::color_tile(
                                                    ui,
                                                    size,
                                                    label,
                                                    &device.zones[zone],
                                                    color,
                                                    !cfg.sync_all,
                                                )
                                            });
                                            if let Some(picked) =
                                                choice.inner.filter(|picked| *picked != color)
                                            {
                                                self.shared.lock().update(|c| {
                                                    let mut colors: Vec<_> = (0..count)
                                                        .map(|z| c.zone_color(&device.id, z))
                                                        .collect();
                                                    colors[zone] = picked;
                                                    c.devices.insert(device.id.clone(), colors);
                                                });
                                            }
                                        }
                                    });
                                }
                            });
                            if !cfg.sync_all && count > 0 {
                                ui.add_space(3.0);
                                ui.label(RichText::new("Set all zones").size(12.0).color(MUTED));
                                let first = cfg.zone_color(&device.id, 0);
                                let uniform = (1..count)
                                    .all(|zone| cfg.zone_color(&device.id, zone) == first);
                                if let Some(color) = widgets::presets(ui, uniform.then_some(first))
                                    .filter(|p| !uniform || *p != first)
                                {
                                    self.shared.lock().update(|c| {
                                        c.devices.insert(device.id.clone(), vec![color; count]);
                                    });
                                }
                            }
                            count > 0 && ui.is_rect_visible(tiles.response.rect)
                        })
                        .inner
                })
                .inner;
            if animate && cfg.sync_all && cfg.effect.is_animated() && preview_visible {
                ui.ctx().request_repaint_after(Duration::from_millis(33));
            }
            offset += count;
            ui.add_space(3.0);
        }
    }
}

fn zone_count(count: usize) -> String {
    if count == 1 {
        "1 zone".to_owned()
    } else {
        format!("{count} zones")
    }
}

fn rescan_button(ui: &mut Ui, scanning: bool) -> bool {
    let label = if scanning { "Scanning…" } else { "Rescan" };
    let clicked = ui
        .add_enabled(!scanning, Button::new(label).min_size(vec2(92.0, 30.0)))
        .on_hover_text("Search for connected lighting devices")
        .clicked();
    ui.add_visible(scanning, egui::Spinner::new().size(16.0));
    clicked
}

fn compact_zone_name(name: &str) -> Cow<'_, str> {
    if name == "Onboard LEDs" {
        return "Onboard".into();
    }
    match name.split_once(" (") {
        Some((header, "12V RGB header)")) => format!("{header} · 12V").into(),
        Some((header, "5V ARGB header)")) => format!("{header} · ARGB").into(),
        _ => name.into(),
    }
}

fn parse_percent(text: &str) -> Option<f64> {
    let percent = text
        .trim()
        .trim_end_matches('%')
        .trim()
        .parse::<f64>()
        .ok()?;
    percent.is_finite().then_some(percent / 100.0)
}

fn slider(
    ui: &mut Ui,
    label: &str,
    value: &mut f32,
    range: RangeInclusive<f32>,
    parse: Option<fn(&str) -> Option<f64>>,
    format: impl Fn(f64) -> String,
) {
    ui.horizontal(|ui| {
        let label = ui.allocate_ui_with_layout(
            vec2(82.0, 23.0),
            Layout::left_to_right(Align::Center),
            |ui| ui.label(label),
        );
        let readout_width = if parse.is_some() { 60.0 } else { 45.0 };
        let width = ui.available_width() - readout_width - ui.spacing().item_spacing.x;
        let rail = ui
            .scope(|ui| {
                ui.spacing_mut().slider_width = width.max(24.0);
                ui.visuals_mut().selection.bg_fill = ACCENT;
                ui.add(egui::Slider::new(value, range.clone()).show_value(false))
                    .labelled_by(label.inner.id)
            })
            .inner;
        if let Some(parse) = parse {
            // Match the rail's value change per point between the handle's endpoints.
            let travel = (rail.rect.width() - 2.0 * rail.rect.height() / 2.5).max(1.0);
            let speed = f64::from(*range.end() - *range.start()) / f64::from(travel);
            ui.add(
                egui::DragValue::new(value)
                    .speed(speed)
                    .range(range)
                    .custom_formatter(|v, _| format(v))
                    .custom_parser(parse),
            )
            .labelled_by(label.inner.id);
        } else {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format(f64::from(*value)))
                        .monospace()
                        .size(12.0)
                        .color(ACCENT),
                );
            });
        }
    });
}

impl eframe::App for LumoraApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_events();
        self.shared.lock().save_if_due();

        // eframe forces the window visible after painting its first frame
        // (egui may run several passes before that), so a --tray start
        // hides it as soon as Windows reports it visible.
        let hiding_on_start = self.hide_pending;
        if self.hide_pending && tray::take_early_show_request() {
            // Another launch handed over to us during startup and asked for
            // the window: skip the startup hide, just bring it on-screen.
            let monitor = ctx.input(|i| i.viewport().monitor_size).unwrap_or(egui::vec2(1920.0, 1080.0));
            let pos = ((monitor - egui::vec2(520.0, 680.0)) / 2.0).max(egui::Vec2::ZERO);
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos.to_pos2()));
            self.hide_pending = false;
            self.window.show(ctx);
        }
        if self.hide_pending {
            if self.window.is_visible() {
                // Through winit, so its own visibility state stays in sync.
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                // Bring it back from off-screen (see main.rs) for later shows.
                let monitor = ctx
                    .input(|i| i.viewport().monitor_size)
                    .unwrap_or(egui::vec2(1920.0, 1080.0));
                let pos = ((monitor - egui::vec2(520.0, 680.0)) / 2.0).max(egui::Vec2::ZERO);
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos.to_pos2()));
                self.hide_pending = false;
            } else {
                ctx.request_repaint();
            }
        }

        // Closing the window hides it to the tray; Quit is in the tray menu.
        let closing = ctx.input(|i| i.viewport().close_requested());
        if closing && tray::is_active() {
            self.system.finish_fan_name(ctx, &self.shared);
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.sensors.stop();
            self.window.hide();
        }

        let mut cfg = self.shared.lock().config.clone();
        let time = self.epoch.elapsed().as_secs_f32();
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        let animate = !minimized && !self.hide_pending && self.window.is_visible();

        let needs_setup = (self.setup_step.is_some() || !cfg.setup_done) && SHOT_DIR.get().is_none();
        let setup_step = if needs_setup && animate && !hiding_on_start {
            Some(*self.setup_step.get_or_insert_default())
        } else {
            None
        };
        if !needs_setup {
            self.header(ctx);
            self.footer(ctx);
        }

        // Read the selected view after navigation, so leaving System stops sampling
        // in the same frame. A queued startup hide has yet to reach the OS.
        let system_active =
            !needs_setup && self.view == View::System && animate && !hiding_on_start;
        let audio_active =
            !needs_setup && self.view == View::Audio && animate && !hiding_on_start && !closing;
        self.audio.watch(audio_active);
        let sensors_active = system_active || setup_step == Some(setup::Step::Gear);
        let snapshot = if sensors_active {
            self.sensors.start();
            let snapshot = self.sensors.latest();
            if system_active {
                self.system.record_temperatures(&snapshot);
            }
            Some(snapshot)
        } else {
            self.sensors.stop();
            None
        };
        if !system_active {
            self.system.pause_history();
        }

        if let Some(step) = setup_step {
            self.setup(ctx, step, &mut cfg, snapshot.as_ref());
        } else if !needs_setup {
            egui::CentralPanel::default()
                .frame(
                    Frame::new()
                        .fill(ui::BACKGROUND)
                        .inner_margin(Margin::symmetric(20, 12)),
                )
                .show(ctx, |ui| {
                    self.error_banner(ui);
                    // Keep a fixed gutter clear for the overlay scrollbar in every view.
                    let scrollbar_width = ui.spacing().scroll.bar_width;
                    ui.spacing_mut().scroll.floating_allocated_width = 0.0;
                    egui::ScrollArea::vertical()
                        .id_salt(match self.view {
                            View::Lighting => "lighting",
                            View::System => "system",
                            View::Audio => "audio",
                            View::Overlay => "overlay",
                            View::Settings => "settings",
                        })
                        .auto_shrink([false, false])
                        .drag_to_scroll(false)
                        .show(ui, |ui| {
                            ui.set_width((ui.available_width() - scrollbar_width).max(0.0));
                            match self.view {
                                View::Settings => return self.settings(ui, &cfg),
                                View::Overlay => return settings::overlay(ui, cfg.overlay, &self.shared),
                                View::System => {
                                    if let Some(snapshot) = &snapshot {
                                        self.system.show(ui, snapshot, &cfg, &self.shared);
                                    }
                                    return;
                                }
                                View::Audio => {
                                    if audio_active {
                                        self.audio.show(ui);
                                    }
                                    return;
                                }
                                View::Lighting => {}
                            }
                            self.scenes.show(ui, &mut cfg, &self.shared, &self.devices);
                            ui.add_space(6.0);
                            self.device_warnings(ui);
                            if self.devices.is_empty() {
                                ui::card().fill(INSET).show(ui, |ui| {
                                    ui.add_space(12.0);
                                    ui.vertical_centered(|ui| {
                                        let title = if self.scanning {
                                            "Looking for devices…"
                                        } else {
                                            "No lighting devices found"
                                        };
                                        ui.label(RichText::new(title).size(18.0).strong());
                                        if !self.scanning {
                                            ui.weak(
                                                "Connect a lighting device, then select Rescan.",
                                            );
                                        }
                                    });
                                    ui.add_space(12.0);
                                });
                                return;
                            }

                            let total = self.devices.iter().map(|device| device.zones.len()).sum();
                            self.lighting_mode(ui, &mut cfg);
                            ui.add_space(4.0);
                            if cfg.sync_all {
                                self.sync_controls(ui, &mut cfg, total, time, animate);
                                ui.add_space(10.0);
                            }
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Devices").size(16.0).color(TEXT).strong());
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(zone_count(total)).size(12.0).color(MUTED),
                                    );
                                });
                            });
                            self.device_cards(ui, &cfg, total, time, animate);
                        });
                });
        }

        let cfg = self.shared.lock().config.clone();
        crate::tray::sync_lights_off(cfg.lights_off_in_games);
        {
            let names: Vec<&str> = cfg.scenes.iter().map(|s| s.name.as_str()).collect();
            crate::tray::sync_scenes(&names);
        }
        ctx.request_repaint_after(if sensors_active {
            INTERVAL
        } else if audio_active {
            Duration::from_millis(100)
        } else {
            Duration::from_millis(250)
        });
        if let Some(dir) = SHOT_DIR.get() {
            self.take_shots(ctx, dir);
        }
    }
}

impl LumoraApp {
    /// Screenshot mode: show each view, wait for live data, save a PNG.
    fn take_shots(&mut self, ctx: &egui::Context, dir: &std::path::Path) {
        const VIEWS: [(View, &str); 5] = [
            (View::Lighting, "lighting"),
            (View::System, "system"),
            (View::Audio, "audio"),
            (View::Overlay, "overlay"),
            (View::Settings, "settings"),
        ];
        let images: Vec<std::sync::Arc<egui::ColorImage>> = ctx.input(|i| {
            i.raw
                .events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
                .collect()
        });
        for image in images {
            if let Some((_, name)) = VIEWS.get(self.shots.index) {
                let [w, h] = image.size;
                let bytes: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
                let path = dir.join(format!("{name}.png"));
                match image::RgbaImage::from_raw(w as u32, h as u32, bytes).map(|img| img.save(&path)) {
                    Some(Ok(())) => crate::log::line(&format!("shot saved: {}", path.display())),
                    other => crate::log::line(&format!("shot failed for {name}: {other:?}")),
                }
            }
            self.shots.index += 1;
            self.shots.frames = 0;
            self.shots.requested = false;
        }
        let Some(&(view, _)) = VIEWS.get(self.shots.index) else {
            crate::overlay::shutdown();
            crate::sensors::stop_overlay_trace();
            std::process::exit(0);
        };
        if self.shots.index == 0 && self.shots.frames == 0 {
            // Tall enough to show most of each view.
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(520.0, 1000.0)));
        }
        self.view = view;
        self.shots.frames += 1;
        // Give sensors and audio a few seconds to fill in.
        if self.shots.frames > 120 && !self.shots.requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            self.shots.requested = true;
        }
        ctx.request_repaint_after(Duration::from_millis(30));
    }
}
