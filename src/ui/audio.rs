use super::{card, section_heading, selectable_button, widgets, ACCENT, ERROR, INSET, MUTED, TEXT};
use crate::audio::{self, App, Command, Device, Flow, Snapshot};
use crate::toast::{mic_hotkey_registered, MIC_HOTKEY_LABEL};
use eframe::egui::{
    self, vec2, Align, ComboBox, Id, Label, Layout, RichText, Sense, Slider, TextWrapMode, Ui,
    WidgetInfo,
};
use std::collections::HashMap;

const MUTE_WIDTH: f32 = 78.0;
const PERCENT_WIDTH: f32 = 39.0;
const ROUTE_WIDTH: f32 = 146.0;

#[derive(Default)]
pub struct AudioPanel {
    watching: bool,
    volumes: HashMap<Id, VolumeEdit>,
    meters: HashMap<String, Meter>,
    app_order: Vec<String>,
}

#[derive(Clone, Copy)]
struct VolumeEdit {
    value: f32,
    until: f64,
    held: bool,
}

struct Meter {
    peak: f32,
    time: f64,
}

impl AudioPanel {
    pub fn watch(&mut self, visible: bool) {
        if self.watching != visible {
            audio::watch(visible);
            self.watching = visible;
            self.volumes.clear();
            self.meters.clear();
            self.app_order.clear();
        }
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let Some(snapshot) = audio::latest() else {
            audio_status(ui, "Loading audio…", MUTED);
            return;
        };
        if let Some(error) = &snapshot.error {
            if snapshot.outputs.is_empty() && snapshot.inputs.is_empty() {
                audio_status(ui, "Audio is unavailable.", ERROR);
                return;
            }
            // Devices still work (e.g. macOS hasn't allowed per-app audio yet).
            ui.label(RichText::new(error).small().color(ERROR));
        }

        let (now, pointer_down, pointer_released) = ui.input(|i| {
            (
                i.time,
                i.pointer.primary_down(),
                i.pointer.primary_released(),
            )
        });
        self.volumes
            .retain(|_, edit| now < edit.until || (pointer_down && edit.held));
        self.meters.retain(|_, meter| now - meter.time < 1.0);

        let columns = widgets::fit_columns(ui, 218.0, 2);
        let width = widgets::column_width(ui, columns);
        let mut devices = |ui: &mut Ui| {
            ui.vertical(|ui| self.device_card(ui, width, Flow::Output, snapshot.default_output()));
            ui.vertical(|ui| self.device_card(ui, width, Flow::Input, snapshot.default_input()));
        };
        if columns == 2 {
            ui.horizontal(devices);
        } else {
            devices(ui);
        }

        ui.add_space(12.0);
        section_heading(ui, "Apps");
        if snapshot.apps.is_empty() {
            card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new("Play something and it shows up here.").color(MUTED));
            });
        }
        let mut apps: Vec<_> = snapshot.apps.iter().collect();
        if pointer_down || pointer_released {
            // Playback can reorder a snapshot while a pointer is on a row.
            apps.sort_by_cached_key(|app| {
                self.app_order
                    .iter()
                    .position(|key| key == &app.key)
                    .unwrap_or(usize::MAX)
            });
        } else if !self.app_order.iter().eq(apps.iter().map(|app| &app.key)) {
            self.app_order = apps.iter().map(|app| app.key.clone()).collect();
        }
        for app in apps {
            ui.push_id(&app.key, |ui| self.app_row(ui, app, &snapshot, now));
        }
    }

    fn device_card(&mut self, ui: &mut Ui, width: f32, flow: Flow, device: Option<&Device>) {
        let frame = card();
        let (title, missing, volume_label) = match flow {
            Flow::Output => ("Speakers", "No speakers found", "Speaker volume"),
            Flow::Input => ("Mic", "No mic found", "Mic level"),
        };
        ui.set_width(width);
        super::section_strip(ui, title, |ui| {
            if flow == Flow::Input && mic_hotkey_registered() {
                ui.label(
                    RichText::new(MIC_HOTKEY_LABEL)
                        .font(super::label_font(12.0))
                        .color(MUTED),
                );
            }
        });
        frame.show(ui, |ui| {
            ui.set_width(width - frame.total_margin().sum().x);
            if let Some(device) = device {
                ui.add(
                    Label::new(RichText::new(short_device_name(&device.name)).color(MUTED))
                        .truncate(),
                )
                .on_hover_text(&device.name);
                ui.push_id((title, &device.id), |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().interact_size.y = 34.0;
                        if let Some(volume) = self.volume(ui, device.volume, volume_label) {
                            audio::send(Command::DeviceVolume {
                                id: device.id.clone(),
                                volume,
                            });
                        }
                        if mute_button(ui, device.muted, title) {
                            audio::send(Command::DeviceMute {
                                id: device.id.clone(),
                                muted: !device.muted,
                            });
                        }
                    });
                });
            } else {
                ui.label(RichText::new(missing).color(MUTED));
                ui.allocate_space(vec2(0.0, 34.0));
            }
        });
    }

    fn app_row(&mut self, ui: &mut Ui, app: &App, snapshot: &Snapshot, now: f64) {
        let previous = self.meters.entry(app.key.clone()).or_insert(Meter {
            peak: 0.0,
            time: now,
        });
        let decay = (-(now - previous.time) as f32 / 0.25).exp();
        let peak = app.peak.clamp(0.0, 1.0).max(previous.peak * decay);
        *previous = Meter { peak, time: now };

        let frame = card();
        let width = ui.available_width() - frame.total_margin().sum().x;
        frame.show(ui, |ui| {
            ui.set_width(width);
            let gap = ui.spacing().item_spacing.x;
            // Below this the volume slider would shrink to a stub next to the route pickers.
            let inline_routes = snapshot.routing_available && width >= 760.0;
            let name_width = if inline_routes {
                154.0
            } else {
                (width * 0.37).min(210.0)
            };
            let volume_width = if inline_routes {
                width - name_width - 2.0 * ROUTE_WIDTH - 3.0 * gap
            } else {
                width - name_width - gap
            };

            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(name_width);
                    let name = if app.active {
                        RichText::new(&app.name).strong().color(TEXT)
                    } else {
                        RichText::new(&app.name).color(MUTED)
                    };
                    ui.add(Label::new(name).truncate()).on_hover_text(&app.name);
                    let (track, _) = ui.allocate_exact_size(vec2(name_width, 4.0), Sense::hover());
                    ui.painter().rect_filled(track, 2, INSET);
                    if peak > 0.005 {
                        let mut fill = track;
                        fill.set_width(track.width() * peak);
                        ui.painter()
                            .rect_filled(fill, 2, if app.active { ACCENT } else { MUTED });
                    }
                });
                ui.allocate_ui_with_layout(
                    vec2(volume_width, 30.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().interact_size.y = 30.0;
                        // Mic-only apps have no playback to change.
                        if !app.has_output {
                            ui.disable();
                        }
                        if let Some(volume) = self.volume(ui, app.volume, &app.name) {
                            audio::send(Command::AppVolume {
                                key: app.key.clone(),
                                volume,
                            });
                        }
                        if mute_button(ui, app.muted, &app.name) {
                            audio::send(Command::AppMute {
                                key: app.key.clone(),
                                muted: !app.muted,
                            });
                        }
                    },
                );
                if inline_routes {
                    routes(ui, app, snapshot);
                }
            });
            if snapshot.routing_available && !inline_routes {
                ui.horizontal(|ui| routes(ui, app, snapshot));
            }
        });
    }

    fn volume(&mut self, ui: &mut Ui, actual: f32, label: &str) -> Option<f32> {
        let id = ui.make_persistent_id("volume");
        let now = ui.input(|i| i.time);
        // Hold the local value through the drag and give Windows time to echo the last edit.
        let pending = self
            .volumes
            .remove(&id)
            .filter(|edit| edit.held || (now < edit.until && (edit.value - actual).abs() > 0.004));
        let mut value = 100.0 * pending.map_or(actual, |edit| edit.value);
        let width =
            ui.available_width() - MUTE_WIDTH - PERCENT_WIDTH - 2.0 * ui.spacing().item_spacing.x;
        let response = ui
            .scope(|ui| {
                ui.spacing_mut().slider_width = width.max(24.0);
                ui.visuals_mut().selection.bg_fill = ACCENT;
                ui.add(
                    Slider::new(&mut value, 0.0..=100.0)
                        .step_by(1.0)
                        .clamping(egui::SliderClamping::Edits)
                        .show_value(false),
                )
            })
            .inner;
        response.widget_info(|| WidgetInfo::slider(ui.is_enabled(), f64::from(value), label));
        let value = value / 100.0;
        let changed = response.changed();
        let held = response.is_pointer_button_down_on();
        let until = if changed {
            now + 1.0
        } else {
            pending.map_or(now, |edit| edit.until)
        };
        if held || changed || (now < until && (value - actual).abs() > 0.004) {
            self.volumes.insert(id, VolumeEdit { value, until, held });
        }
        ui.add_sized(
            vec2(PERCENT_WIDTH, ui.spacing().interact_size.y),
            Label::new(super::numeric_job(
                ui,
                &format!("{:.0}%", 100.0 * value),
                super::label_font(13.0),
                MUTED,
            ))
            .truncate(),
        );
        changed.then_some(value)
    }
}

fn audio_status(ui: &mut Ui, message: &str, color: egui::Color32) {
    section_heading(ui, "Audio");
    card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.label(RichText::new(message).color(color));
    });
}

fn mute_button(ui: &mut Ui, muted: bool, name: &str) -> bool {
    let action = if muted { "Unmute" } else { "Mute" };
    let height = ui.spacing().interact_size.y;
    let mut button = selectable_button(action, muted).min_size(vec2(MUTE_WIDTH, height));
    if muted {
        button = selectable_button(RichText::new(action).color(ERROR), muted)
            .min_size(vec2(MUTE_WIDTH, height))
            .stroke(egui::Stroke::new(1.0_f32, ERROR))
            .fill(INSET);
    }
    ui.add(button)
        .on_hover_text(format!("{action} {name}"))
        .clicked()
}

fn short_device_name(name: &str) -> &str {
    name.split_once(" (")
        .filter(|(short, _)| !short.is_empty() && name.ends_with(')'))
        .map_or(name, |(short, _)| short)
}

fn routes(ui: &mut Ui, app: &App, snapshot: &Snapshot) {
    route_picker(
        ui,
        app,
        "Output",
        Flow::Output,
        app.output.as_deref(),
        &snapshot.outputs,
    );
    // macOS can't choose a mic per app.
    if app.uses_mic && !cfg!(target_os = "macos") {
        route_picker(
            ui,
            app,
            "Mic",
            Flow::Input,
            app.input.as_deref(),
            &snapshot.inputs,
        );
    }
}

fn route_picker(
    ui: &mut Ui,
    app: &App,
    label: &str,
    flow: Flow,
    selected: Option<&str>,
    devices: &[Device],
) {
    let (name, full_name) = match selected {
        None => ("Default", "System default"),
        Some(id) => devices
            .iter()
            .find(|device| device.id == id)
            .map_or(("Unavailable", "Device unavailable"), |device| {
                (short_device_name(&device.name), device.name.as_str())
            }),
    };
    // System sounds have no process ID that Windows can route.
    let can_route = app.pids.iter().any(|&pid| pid != 0);
    let mut picked = selected;
    let response = ui
        .allocate_ui_with_layout(
            vec2(ROUTE_WIDTH, 26.0),
            Layout::top_down(Align::Min),
            |ui| {
                ui.add_enabled_ui(can_route, |ui| {
                    ComboBox::from_id_salt(label)
                        .width(ROUTE_WIDTH)
                        .wrap_mode(TextWrapMode::Truncate)
                        .selected_text(format!("{label} · {name}"))
                        .show_ui(ui, |ui| {
                            ui.set_max_width(270.0);
                            ui.selectable_value(&mut picked, None, "Default");
                            for device in devices {
                                let short = short_device_name(&device.name);
                                let duplicate = devices.iter().any(|other| {
                                    other.id != device.id && short_device_name(&other.name) == short
                                });
                                let option = if duplicate {
                                    device.name.as_str()
                                } else {
                                    short
                                };
                                ui.selectable_value(&mut picked, Some(device.id.as_str()), option)
                                    .on_hover_text(&device.name);
                            }
                        })
                        .response
                })
                .inner
            },
        )
        .inner;
    if can_route {
        response.on_hover_text(full_name);
    } else {
        response.on_disabled_hover_text("The system manages this app’s output.");
    }
    if picked != selected {
        audio::send(Command::AppDevice {
            key: app.key.clone(),
            flow,
            device: picked.map(str::to_owned),
        });
    }
}
