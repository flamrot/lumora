use crate::autostart;
use crate::config::{Config, RamKit};
use crate::sensors::live::LiveSensors;
use crate::sensors::{Snapshot, INTERVAL};
use crate::shared::Handle;
use crate::tray::{self, Window};
use crate::ui::{
    self, audio, games, keys, scenes, settings, setup, system, widgets, ACCENT, ERROR, MUTED, SURFACE,
    TEXT, WARNING,
};
use crate::worker::{self, DeviceMeta, Event};
use eframe::egui::{self, vec2, Align, Frame, Layout, Margin, RichText, Ui};
use std::borrow::Cow;
use std::ops::RangeInclusive;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// Developer screenshot mode (`lumora --shots <dir>`): the app shows each
/// view in turn, saves a PNG of it to this folder, then exits. Used to review
/// the UI design.
pub static SHOT_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Set once the window exists, so every quit path (tray, takeover, sign-out)
/// can save settings.
static SHARED: std::sync::OnceLock<Handle> = std::sync::OnceLock::new();

/// The window's size (main.rs opens it at this size).
pub const WINDOW_SIZE: egui::Vec2 = egui::vec2(760.0, 840.0);

/// The window's size on a monitor this big: the default, shrunk on small
/// screens to leave room for the title bar and a taskbar.
fn fitted_size(monitor: egui::Vec2) -> egui::Vec2 {
    WINDOW_SIZE.min(monitor - egui::vec2(40.0, 120.0)).max(egui::vec2(420.0, 420.0))
}

/// Size the window for its monitor and centre it there.
fn place_window(ctx: &egui::Context, monitor: egui::Vec2) {
    let size = fitted_size(monitor);
    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
    let pos = ((monitor - size) / 2.0).max(egui::Vec2::ZERO);
    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos.to_pos2()));
}

/// The one quit sequence, for every exit path: fans first (a fan stuck at a
/// fixed speed is the real risk), then everything else, settings last.
/// Returns false if a fan couldn't be handed back to the BIOS.
pub fn shutdown_all(clips_timeout: Duration) -> bool {
    let fans_ok = crate::fans::shutdown();
    crate::power::shutdown();
    crate::clips::shutdown(clips_timeout);
    worker::shutdown(Duration::from_secs(3));
    crate::deck_sup::shutdown();
    crate::devices::lamparray::release_all();
    crate::devices::smbus_boards::release_all();
    // ETW sessions outlive their process: the overlay thread drops its trace,
    // then the session is stopped by name as a backstop.
    crate::overlay::shutdown();
    crate::sensors::stop_overlay_trace();
    if let Some(s) = SHARED.get() {
        s.lock().save_now();
    }
    fans_ok
}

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
    Peripherals,
    System,
    Audio,
    Games,
    Clips,
    Deck,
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
    /// Not yet checked that the window fits its monitor (done once it's on screen).
    fit_pending: bool,
    devices: Vec<DeviceMeta>,
    #[cfg(debug_assertions)]
    fake_keyboard: keys::FakeKeyboard,
    scanning: bool,
    warnings: Vec<String>,
    /// The device report from Settings, once made.
    report: Option<String>,
    errors: Vec<(ErrorSource, String)>,
    new_error: bool,
    autostart: bool,
    view: View,
    shots: Shots,
    /// Minimized last frame (memory is trimmed once on minimize).
    was_minimized: bool,
    setup_step: Option<setup::Step>,
    scenes: scenes::ScenesPanel,
    sensors: LiveSensors,
    system: system::SystemPanel,
    audio: audio::AudioPanel,
    games: games::GamesPanel,
    clips: crate::ui::clips::ClipsPanel,
    deck: crate::ui::deck::DeckPanel,
}

impl LumoraApp {
    pub fn new(cc: &eframe::CreationContext<'_>, start_hidden: bool) -> Self {
        crate::updater::keep_checking();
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
        let _ = SHARED.set(shared.clone());
        let window = Window::from_cc(cc);

        tray::listen_for_other_instances(window, cc.egui_ctx.clone());
        if let Err(e) = tray::create(shared.clone(), window, cc.egui_ctx.clone()) {
            eprintln!("tray icon unavailable: {e:#}");
        }
        crate::deck_sup::spawn(shared.clone(), cc.egui_ctx.clone());

        Self {
            shared,
            rx,
            window,
            icon,
            epoch,
            hide_pending: start_hidden && tray::is_active(),
            fit_pending: true,
            devices: Vec::new(),
            #[cfg(debug_assertions)]
            fake_keyboard: keys::FakeKeyboard::new(),
            scanning: true,
            warnings: Vec::new(),
            report: None,
            errors: Vec::new(),
            new_error: false,
            autostart: autostart::any_enabled(),
            view: View::Lighting,
            shots: Shots::default(),
            was_minimized: false,
            setup_step: None,
            scenes: scenes::ScenesPanel::default(),
            sensors: LiveSensors::new(),
            system: system::SystemPanel::default(),
            audio: audio::AudioPanel::default(),
            games: games::GamesPanel::default(),
            clips: crate::ui::clips::ClipsPanel::default(),
            deck: crate::ui::deck::DeckPanel::default(),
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

    fn header(&mut self, ctx: &egui::Context, snapshot: Option<&Snapshot>) {
        egui::TopBottomPanel::top("header")
            .frame(ui::panel(ui::BACKGROUND, Margin::symmetric(18, 0)))
            .show(ctx, |ui| {
                ui.add_space(17.0);
                ui.horizontal(|ui| {
                    let brand_width = (ui.available_width() * 0.27).clamp(106.0, 130.0);
                    let rect = ui.allocate_space(vec2(brand_width, 58.0)).1;
                    let painter = ui.painter();
                    ui::plate(painter, rect, SURFACE, egui::Stroke::NONE);
                    let mark = egui::Rect::from_center_size(
                        rect.left_center() + vec2(20.0, 0.0),
                        vec2(22.0, 22.0),
                    );
                    painter.image(
                        self.icon.id(),
                        mark,
                        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                    painter.text(
                        rect.left_center() + vec2(38.0, 0.0),
                        egui::Align2::LEFT_CENTER,
                        "Lumora",
                        ui::display(26.0),
                        TEXT,
                    );
                    let width = widgets::column_width(ui, 3);
                    // macOS can't measure another app's FPS: show RAM there instead.
                    let first = if cfg!(target_os = "macos") {
                        ("RAM", snapshot.and_then(|s| s.ram_used_gb), "GB")
                    } else {
                        ("FPS", snapshot.and_then(|s| s.fps), "")
                    };
                    for (label, value, unit) in [
                        first,
                        ("CPU", snapshot.and_then(|s| s.cpu_temp), "°C"),
                        ("GPU", snapshot.and_then(|s| s.gpu_temp), "°C"),
                    ] {
                        score_plate(ui, width, label, value, unit);
                    }
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let caps = crate::platform::caps();
                    let has_peripherals = self.devices.iter().any(|d| ui::mouse::supported(&d.id));
                    // Tabs whose backend this system doesn't have yet are hidden.
                    let tabs: Vec<(View, &str)> = [
                        (View::Lighting, "LIGHTING"),
                        (View::Peripherals, "PERIPHERALS"),
                        (View::System, "SYSTEM"),
                        (View::Audio, "AUDIO"),
                        (View::Games, "GAMES"),
                        (View::Clips, "CLIPS"),
                        (View::Deck, "DECK"),
                        (View::Overlay, "OVERLAY"),
                        (View::Settings, "SETTINGS"),
                    ]
                    .into_iter()
                    .filter(|(view, _)| match view {
                        View::Audio => caps.audio_per_app,
                        View::Overlay => caps.overlay,
                        View::Games => caps.game_profiles,
                        View::Clips => caps.clips,
                        View::Deck => caps.deck,
                        View::Peripherals => has_peripherals,
                        _ => true,
                    })
                    .collect();
                    // Each tab is as wide as its own label, and the text shrinks before a label is cut.
                    let text = |font: f32| tabs.iter().map(|(_, l)| widgets::segment_text_width(ui, l, font)).sum::<f32>();
                    let (font, extra) = widgets::fit_tabs(text, tabs.len(), ui.spacing().item_spacing.x, ui.available_width());
                    for (view, label) in tabs {
                        let width = widgets::segment_text_width(ui, label, font) + extra;
                        self.nav_button(ui, view, label, width, font);
                    }
                });
            });
    }

    fn nav_button(&mut self, ui: &mut Ui, view: View, label: &str, width: f32, font: f32) {
        if widgets::segment_sized(ui, vec2(width, 36.0), label, self.view == view, font).clicked() {
            self.go_to(ui.ctx(), view);
        }
    }

    fn go_to(&mut self, ctx: &egui::Context, view: View) {
        if self.view != view {
            self.system.finish_fan_name(ctx, &self.shared);
            self.view = view;
            ui::restart_strips(ctx);
        }
    }

    fn footer(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("footer")
            .frame(ui::panel(SURFACE, Margin::symmetric(18, 12)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let count = self.devices.len();
                    let device = if count == 1 { "device" } else { "devices" };
                    ui.label(ui::numeric(format!("{count} {device}"), 13.0).color(MUTED));
                    if let crate::updater::Status::Available(r) | crate::updater::Status::InstallFailed(r, _) = crate::updater::status() {
                        if ui.link(RichText::new(format!("Update to {}", r.version)).color(ACCENT)).clicked() {
                            self.go_to(ctx, View::Settings);
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // Hides to the tray (Lumora keeps running); Quit is in
                        // the tray menu. Without a tray icon it really quits.
                        let label = if tray::is_active() { "Hide" } else { "Quit" };
                        let button = widgets::plain_button(ui, vec2(58.0, 30.0), label);
                        let button = if tray::is_active() {
                            button.on_hover_text("Keeps running in the tray")
                        } else {
                            button
                        };
                        if button.clicked()
                        {
                            self.system.finish_fan_name(ctx, &self.shared);
                            self.games.finish_name(ctx, &self.shared);
                            if tray::is_active() {
                                self.sensors.stop();
                                self.window.hide();
                            } else {
                                tray::quit(&self.shared);
                            }
                        }
                        if rescan_button(ui, self.scanning) {
                            self.rescan(None);
                        }
                    });
                });
            });
    }

    fn settings(&mut self, ui: &mut Ui, cfg: &Config) {
        ui::section_heading(ui, "General");
        ui::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if crate::platform::caps().autostart
                && ui
                    .checkbox(
                        &mut self.autostart,
                        RichText::new(crate::platform::autostart_label()).color(TEXT),
                    )
                    .changed()
            {
                self.update_autostart(true);
            }
            if ui.button("Run setup again").clicked() {
                self.setup_step = Some(setup::Step::Gear);
                ui::restart_strips(ui.ctx());
                ui.ctx().request_repaint();
            }
        });

        ui.add_space(10.0);
        updates(ui);
        ui.add_space(10.0);
        if crate::platform::caps().ram_lighting {
            self.ram_lighting(ui, cfg);
            ui.add_space(10.0);
        }
        self.device_report(ui);
        ui.add_space(10.0);
        settings::about(ui);
    }

    fn device_report(&mut self, ui: &mut Ui) {
        ui::section_heading(ui, "Device report");
        ui::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new("Something missing or not working? Send a report of this PC's hardware so support can be added. You see all of it before it's sent; it has no serial numbers or names.").size(13.0).color(MUTED));
            ui.add_space(6.0);
            let Some(report) = self.report.clone() else {
                if ui.button("Make a report").clicked() {
                    let mut problems = self.warnings.clone();
                    problems.extend(self.errors.iter().map(|(_, e)| e.clone()));
                    self.report = Some(crate::diagnostics::report(&self.devices, &problems));
                }
                return;
            };
            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                ui.add(egui::TextEdit::multiline(&mut report.as_str()).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY));
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Send on GitHub").on_hover_text("Opens a new GitHub issue with the report filled in (a free GitHub account is needed). It's also copied, to paste if the page is empty.").clicked() {
                    ui.ctx().copy_text(report.clone());
                    ui.ctx().open_url(egui::OpenUrl::new_tab(crate::diagnostics::issue_url(&report)));
                }
                if ui.button("Copy").clicked() {
                    ui.ctx().copy_text(report.clone());
                }
                if ui.button("Close").clicked() {
                    self.report = None;
                }
            });
        });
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
                if activate_now && self.autostart && cfg!(windows) && !autostart::is_elevated() {
                    if let Err(e) = autostart::run_task_now() {
                        self.report_error(
                            ErrorSource::Autostart,
                            format!("{}: {e:#}", crate::platform::autostart_label()),
                        );
                    }
                }
            }
            Err(e) => {
                self.report_error(ErrorSource::Autostart, format!("{}: {e:#}", crate::platform::autostart_label()));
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
        // While the first scan runs, keep the lighting step; once it finds
        // nothing, setup goes from Gear straight to Extras.
        let has_lights = self.scanning || !self.devices.is_empty();
        let step = if !has_lights && step == setup::Step::Look { setup::Step::Gear } else { step };
        let outcome = step.show(ctx, has_lights, |ui| match step {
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
                if crate::platform::caps().overlay
                    && setup::toggle(ui, "In-game stats", "FPS and temperatures", &mut overlay)
                {
                    self.shared
                        .lock()
                        .update(|cfg| cfg.overlay.enabled = overlay);
                }
                if setup::toggle(
                    ui,
                    crate::platform::autostart_label(),
                    if cfg!(windows) { "Unlocks RAM lighting, fans and CPU temp" } else { "Opens in the background" },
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
                ui::restart_strips(ctx);
                ctx.request_repaint();
            }
            setup::Outcome::Skip | setup::Outcome::Finish => {
                self.setup_step = None;
                ui::restart_strips(ctx);
                if matches!(outcome, setup::Outcome::Finish) {
                    self.view = if has_lights { View::Lighting } else { View::System };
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

        ui::section_strip_tinted(ui, "Errors", ERROR, |_| {});
        ui::card().show(ui, |ui| {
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
                #[cfg(target_os = "linux")]
                if crate::device_access::needed(&self.warnings) {
                    let state = crate::device_access::state();
                    ui.label(
                        RichText::new("Lumora can't open some devices. Set up access once (asks for your password).")
                            .color(MUTED),
                    );
                    let label = if state.running { "Setting up\u{2026}" } else { "Set up device access" };
                    if ui.add_enabled(!state.running, ui::selectable_button(label, true)).clicked() {
                        crate::device_access::start(self.shared.clone());
                    }
                    if state.running {
                        ui.ctx().request_repaint_after(Duration::from_millis(250));
                    }
                    if let Some(message) = state.message {
                        ui.label(RichText::new(message).color(WARNING));
                    }
                }
            });
            ui.add_space(6.0);
        }
    }

    fn lighting_mode(&self, ui: &mut Ui, cfg: &mut Config) {
        let mut sync = cfg.sync_all;
        ui::section_strip(ui, "Effects", |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let size = vec2(74.0, 23.0);
            let per_zone = ui.add(ui::selectable_button("Per zone", !sync).min_size(size));
            let sync_all = ui.add(ui::selectable_button("Sync all", sync).min_size(size));
            if per_zone.clicked() {
                sync = false;
            }
            if sync_all.clicked() {
                sync = true;
            }
        });
        if sync != cfg.sync_all {
            ui.memory_mut(|memory| memory.close_popup());
            self.shared.lock().update(|c| c.sync_all = sync);
            cfg.sync_all = sync;
        }
    }

    fn sync_controls(&self, ui: &mut Ui, cfg: &mut Config) {
        let before = cfg.effect;
        let effect = &mut cfg.effect;
        effect.kind = widgets::effect_picker(ui, effect.kind);
        ui::card().show(ui, |ui| {
            ui.horizontal(|ui| {
                let colour_width = widgets::COLOUR_SIZE.x + ui.spacing().item_spacing.x;
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width() - colour_width, 26.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        slider(
                            ui,
                            "Brightness",
                            &mut effect.brightness,
                            0.05..=1.0,
                            Some(parse_percent),
                            |v| format!("{:.0}%", v * 100.0),
                        )
                    },
                );
                if effect.kind.uses_color() {
                    if let Some(color) = widgets::colour_button(ui, effect.color) {
                        effect.color = color;
                    }
                }
            });
            if effect.kind.uses_color() {
                if let Some(color) = widgets::presets(ui, Some(effect.color)) {
                    effect.color = color;
                }
            }
            if effect.is_animated() {
                slider(ui, "Speed", &mut effect.speed, 0.2..=3.0, None, |v| {
                    format!("{v:.1}×")
                });
            }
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

    fn peripherals(&self, ui: &mut Ui) {
        let mice: Vec<_> = self.devices.iter().filter(|d| ui::mouse::supported(&d.id)).collect();
        if mice.is_empty() {
            ui.label(RichText::new("No mouse with adjustable settings is connected.").color(MUTED));
        }
        for device in mice {
            ui::section_heading(ui, &device.name);
            ui.push_id(&device.id, |ui| ui::mouse::panel(ui, &device.id, &device.name));
            ui.add_space(12.0);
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
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let icon = ui.allocate_space(vec2(23.0, 26.0)).1;
                                setup::device_icon(ui, icon.center(), &device.id, 0.68);
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.add_sized(
                                        vec2(50.0, 26.0),
                                        egui::Label::new(
                                            ui::numeric(zone_count(count), 12.0).color(MUTED),
                                        )
                                        .halign(Align::Max)
                                        .truncate(),
                                    );
                                    if device.experimental {
                                        ui.label(
                                            RichText::new("EXPERIMENTAL")
                                                .font(ui::semibold(11.0))
                                                .color(ui::WARNING),
                                        )
                                        .on_hover_text("Not confirmed on this model yet. Tell us if it works.");
                                    }
                                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&device.name)
                                                    .font(ui::semibold(14.0)),
                                            )
                                            .truncate(),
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
                                let columns = widgets::fit_columns(ui, 68.0, count);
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
                                            let size = vec2(width, 26.0);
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
                            let mut preview_visible =
                                count > 0 && ui.is_rect_visible(tiles.response.rect);
                            if let Some(layout) = &device.layout {
                                let editor = ui.scope(|ui| {
                                    keys::expander(
                                        ui,
                                        layout,
                                        cfg.key_colors.get(&device.id),
                                        cfg.effect.color,
                                        |index, led| {
                                            if cfg.sync_all {
                                                let pos = (offset as f32
                                                    + led.x * count.max(1) as f32)
                                                    / total.max(1) as f32;
                                                cfg.effect.color_at(time, pos)
                                            } else {
                                                cfg.zone_color(
                                                    &device.id,
                                                    layout.zone_of.get(index).copied().unwrap_or(0),
                                                )
                                            }
                                        },
                                    )
                                });
                                preview_visible |= ui.is_rect_visible(editor.response.rect);
                                if let Some(painted) = editor.inner {
                                    self.shared.lock().update(|cfg| {
                                        if painted.is_empty() {
                                            cfg.key_colors.remove(&device.id);
                                        } else {
                                            cfg.key_colors.insert(device.id.clone(), painted);
                                        }
                                    });
                                }
                            }
                            preview_visible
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

fn score_plate(ui: &mut Ui, width: f32, label: &str, value: Option<f32>, unit: &str) {
    let (rect, response) = ui.allocate_exact_size(vec2(width, 58.0), egui::Sense::hover());
    let value = value.filter(|v| v.is_finite());
    let cap = if unit.is_empty() {
        ACCENT
    } else {
        ui::temperature_color(value)
    };
    let painter = ui.painter_at(rect);
    ui::plate(&painter, rect, SURFACE, egui::Stroke::NONE);
    painter.hline(
        rect.left()..=(rect.right() - 8.0),
        rect.top() + 1.0,
        egui::Stroke::new(2.0_f32, cap),
    );
    painter.text(
        rect.min + vec2(10.0, 5.0),
        egui::Align2::LEFT_TOP,
        label,
        ui::label_font(12.0),
        MUTED,
    );
    let number = value.map_or_else(|| "–".to_owned(), |value| format!("{value:.0}"));
    let digits = painter.layout_job(ui::numeric_job(ui, &number, ui::display(30.0), TEXT));
    painter.galley(rect.min + vec2(10.0, 17.0), digits, TEXT);
    if !unit.is_empty() {
        painter.text(
            rect.min + vec2(63.0, 33.0),
            egui::Align2::LEFT_TOP,
            unit,
            ui::label_font(14.0),
            MUTED,
        );
    }
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Label,
            true,
            format!("{label} {number} {unit}"),
        )
    });
}

fn updates(ui: &mut Ui) {
    use crate::updater::{self, Status};
    ui::section_heading(ui, "Updates");
    ui::card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        let status = updater::status();
        if matches!(status, Status::Checking | Status::Installing) {
            ui.ctx().request_repaint_after(Duration::from_millis(300));
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Lumora {}", env!("CARGO_PKG_VERSION"))).color(TEXT));
            let busy = matches!(status, Status::Checking | Status::Installing | Status::Installed(_));
            if ui.add_enabled(!busy, egui::Button::new("Check for updates")).clicked() {
                updater::check_in_background();
            }
        });
        let (text, error) = match &status {
            Status::Idle => (String::new(), false),
            Status::Checking => ("Checking…".into(), false),
            Status::UpToDate => ("You have the latest version.".into(), false),
            Status::Available(r) => (format!("Version {} is available.", r.version), false),
            Status::Installing => ("Downloading and installing…".into(), false),
            Status::Installed(msg) => (msg.clone(), false),
            Status::InstallFailed(_, msg) | Status::Failed(msg) => (msg.clone(), true),
        };
        if !text.is_empty() {
            ui.label(RichText::new(text).size(12.0).color(if error { ui::ERROR } else { MUTED }));
        }
        if let Status::Available(r) | Status::InstallFailed(r, _) = &status {
            ui.horizontal(|ui| {
                let label = match (updater::can_install(), matches!(status, Status::InstallFailed(..))) {
                    (false, _) => "Download",
                    (true, false) => "Update now",
                    (true, true) => "Try again",
                };
                if ui.button(label).clicked() {
                    updater::install_in_background(r.clone());
                }
                if ui.link("What's new").clicked() {
                    updater::open_page(&r.page);
                }
            });
        }
    });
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
    ui.add_visible(scanning, egui::Spinner::new().size(16.0));
    ui.add_enabled_ui(!scanning, |ui| {
        widgets::plain_button(ui, vec2(92.0, 30.0), label)
    })
    .inner
    .on_hover_text("Search for connected lighting devices")
    .on_disabled_hover_text("Search for connected lighting devices")
    .clicked()
}

fn compact_zone_name(name: &str) -> Cow<'_, str> {
    if name == "Onboard LEDs" {
        return "Onboard".into();
    }
    match name.split_once(" (") {
        Some((header, "12V RGB header)" | "5V ARGB header)")) => header.into(),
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
            ui.add_sized(
                vec2(readout_width, ui.spacing().interact_size.y),
                egui::DragValue::new(value)
                    .speed(speed)
                    .range(range)
                    .custom_formatter(|v, _| format(v))
                    .custom_parser(parse),
            )
            .labelled_by(label.inner.id);
        } else {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(ui::numeric(format(f64::from(*value)), 12.0).color(TEXT));
            });
        }
    });
}

impl eframe::App for LumoraApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_events();

        // eframe forces the window visible after painting its first frame
        // (egui may run several passes before that), so a --tray start
        // hides it as soon as Windows reports it visible.
        let hiding_on_start = self.hide_pending;
        let monitor = ctx.input(|i| i.viewport().monitor_size);
        if self.hide_pending && tray::take_early_show_request() {
            // Another launch handed over to us during startup and asked for
            // the window: skip the startup hide, just bring it on-screen.
            place_window(ctx, monitor.unwrap_or(egui::vec2(1920.0, 1080.0)));
            self.hide_pending = false;
            self.window.show(ctx);
        }
        if self.hide_pending {
            if self.window.is_visible() {
                // Through winit, so its own visibility state stays in sync.
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                // Bring it back from off-screen (see main.rs) for later shows.
                place_window(ctx, monitor.unwrap_or(egui::vec2(1920.0, 1080.0)));
                self.hide_pending = false;
                tray::trim_memory_soon();
            } else {
                ctx.request_repaint();
            }
        }
        // The first time the window is on screen: too big for a small monitor
        // (the default size is for 900 px and taller), shrink it to fit.
        if self.fit_pending && !self.hide_pending && self.window.is_visible() {
            if let Some(monitor) = monitor {
                self.fit_pending = false;
                if fitted_size(monitor) != WINDOW_SIZE {
                    place_window(ctx, monitor);
                }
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
        if minimized && !self.was_minimized {
            tray::trim_memory_soon();
        }
        self.was_minimized = minimized;
        let animate = !minimized && !hiding_on_start && !closing && self.window.is_visible();

        let needs_setup =
            (self.setup_step.is_some() || !cfg.setup_done) && SHOT_DIR.get().is_none();
        let setup_step = if needs_setup && animate && !hiding_on_start {
            Some(*self.setup_step.get_or_insert_default())
        } else {
            None
        };
        let header_active = !needs_setup && animate;
        let sensors_active = header_active || setup_step == Some(setup::Step::Gear);
        let snapshot = sensors_active.then(|| self.sensors.latest());
        if !needs_setup {
            self.header(ctx, snapshot.as_ref());
            self.footer(ctx);
        }
        let system_active = header_active && self.view == View::System;
        // Re-check visibility: the footer's Hide button may have just hidden the window.
        let visible = self.window.is_visible();
        if sensors_active && visible {
            self.sensors
                .start(header_active, system_active || needs_setup);
        } else {
            self.sensors.stop();
        }

        let audio_active = header_active && visible && matches!(self.view, View::Audio | View::Clips);
        let games_active = header_active && visible && self.view == View::Games;
        self.audio.watch(audio_active);
        if !games_active {
            self.games.finish_name(ctx, &self.shared);
            self.games.pause();
        }
        if let Some(snapshot) = snapshot.as_ref().filter(|_| system_active) {
            self.system.record_temperatures(snapshot);
        }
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
                        .inner_margin(Margin::symmetric(18, 0)),
                )
                .show(ctx, |ui| {
                    self.error_banner(ui);
                    // Keep a fixed gutter clear for the overlay scrollbar in every view.
                    let scrollbar_width = ui.spacing().scroll.bar_width;
                    ui.spacing_mut().scroll.floating_allocated_width = 0.0;
                    egui::ScrollArea::vertical()
                        .id_salt(match self.view {
                            View::Lighting => "lighting",
                            View::Peripherals => "peripherals",
                            View::System => "system",
                            View::Audio => "audio",
                            View::Games => "games",
                            View::Clips => "clips",
                            View::Deck => "deck",
                            View::Overlay => "overlay",
                            View::Settings => "settings",
                        })
                        .auto_shrink([false, false])
                        .drag_to_scroll(false)
                        .show(ui, |ui| {
                            ui.set_width((ui.available_width() - scrollbar_width).max(0.0));
                            ui.add_space(20.0);
                            match self.view {
                                View::Settings => return self.settings(ui, &cfg),
                                View::Overlay => {
                                    return settings::overlay(ui, cfg.overlay, &self.shared)
                                }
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
                                View::Games => {
                                    if games_active {
                                        self.games.show(ui, &cfg, &self.shared);
                                    }
                                    return;
                                }
                                View::Clips => {
                                    self.clips.show(ui, &cfg, &self.shared);
                                    return;
                                }
                                View::Deck => {
                                    self.deck.show(ui, &cfg, &self.shared);
                                    return;
                                }
                                View::Peripherals => return self.peripherals(ui),
                                View::Lighting => {}
                            }
                            self.scenes.show(ui, &mut cfg, &self.shared, &self.devices);
                            ui.add_space(12.0);
                            self.device_warnings(ui);
                            if self.devices.is_empty() {
                                ui::section_heading(ui, "Devices");
                                ui::card().show(ui, |ui| {
                                    ui.add_space(12.0);
                                    ui.vertical_centered(|ui| {
                                        let title = if self.scanning {
                                            "Looking for devices…"
                                        } else {
                                            "No lighting devices found"
                                        };
                                        ui.label(RichText::new(title).size(18.0).strong());
                                        if !self.scanning {
                                            ui.label(
                                                RichText::new("Connect a lighting device, then select Rescan.").color(MUTED),
                                            );
                                        }
                                    });
                                    ui.add_space(12.0);
                                });
                                #[cfg(debug_assertions)]
                                self.fake_keyboard.show(ui, cfg.effect.color);
                                return;
                            }

                            let total = self.devices.iter().map(|device| device.zones.len()).sum();
                            self.lighting_mode(ui, &mut cfg);
                            if cfg.sync_all {
                                self.sync_controls(ui, &mut cfg);
                            }
                            ui.add_space(12.0);
                            ui::section_strip(ui, "Devices", |ui| {
                                ui.label(ui::numeric(zone_count(total), 12.0).color(MUTED));
                            });
                            self.device_cards(ui, &cfg, total, time, animate);
                            #[cfg(debug_assertions)]
                            self.fake_keyboard.show(ui, cfg.effect.color);
                            if cfg.sync_all {
                                ui.add_space(10.0);
                                ui::section_heading(ui, "Live preview");
                                let slots = widgets::preview_slots(ui, self.devices.len());
                                widgets::preview(
                                    ui,
                                    slots.into_iter().zip(&self.devices),
                                    cfg.effect,
                                    time,
                                    total,
                                    animate,
                                );
                            }
                        });
                });
        }

        let (cfg, save_delay) = {
            let mut shared = self.shared.lock();
            let save_delay = shared.save_if_due();
            (shared.config.clone(), save_delay)
        };
        if let Some(delay) = save_delay {
            ctx.request_repaint_after(delay);
        }
        crate::tray::sync_lights_off(cfg.lights_off_in_games);
        {
            let names: Vec<&str> = cfg.scenes.iter().map(|s| s.name.as_str()).collect();
            crate::tray::sync_scenes(&names);
        }
        if audio_active {
            ctx.request_repaint_after(Duration::from_millis(100));
        } else if sensors_active && visible {
            ctx.request_repaint_after(INTERVAL);
        } else if self.view != View::Games {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        if let Some(dir) = SHOT_DIR.get() {
            self.take_shots(ctx, dir);
        }
    }
}

impl LumoraApp {
    /// Screenshot mode: show each view, wait for live data, save a PNG.
    fn take_shots(&mut self, ctx: &egui::Context, dir: &std::path::Path) {
        const VIEWS: [(View, &str); 8] = [
            (View::Lighting, "lighting"),
            (View::System, "system"),
            (View::Audio, "audio"),
            (View::Games, "games"),
            (View::Clips, "clips"),
            (View::Deck, "deck"),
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
                match image::RgbaImage::from_raw(w as u32, h as u32, bytes)
                    .map(|img| img.save(&path))
                {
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
        if self.view != view {
            self.view = view;
            ui::restart_strips(ctx);
        }
        self.shots.frames += 1;
        // Give sensors and audio a few seconds to fill in.
        if self.shots.frames > 120 && !self.shots.requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            self.shots.requested = true;
        }
        ctx.request_repaint_after(Duration::from_millis(30));
    }
}
