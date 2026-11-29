use super::{
    self as desk, card, section_heading, ACCENT, BORDER, ERROR, INSET, MUTED, TEXT, WARNING,
};
use crate::config::Config;
use crate::fans::{self, FanProfile, FanSetting, TempSource, MIN_DUTY};
use crate::sensors::Snapshot;
use crate::shared::Handle;
use eframe::egui::{self, pos2, vec2, Align, Layout, Mesh, RichText, Sense, Shape, Stroke, Ui};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const HISTORY: Duration = Duration::from_secs(60);
const DUTY_TOOLTIP: &str = "PWM duty requested by the BIOS fan curve";
const DUTY_WIDTH: f32 = 50.0;
const DASH: &str = "—";

#[derive(Default)]
pub struct SystemPanel {
    power: super::power::PowerPanel,
    show_disconnected: bool,
    fan_name_edit: Option<FanNameEdit>,
    temperatures: VecDeque<TemperatureSample>,
    last_temperature_at: Option<Instant>,
    history_paused: bool,
}

struct FanNameEdit {
    index: usize,
    name: String,
}

impl FanNameEdit {
    fn id(&self) -> egui::Id {
        egui::Id::new(("fan_name_edit", self.index))
    }
}

struct TemperatureSample {
    time: Instant,
    cpu: Option<f32>,
    gpu: Option<f32>,
    starts_segment: bool,
}

impl SystemPanel {
    pub fn record_temperatures(&mut self, snapshot: &Snapshot) {
        let now = Instant::now();
        if let Some(time) = snapshot.taken_at.filter(|&time| {
            self.last_temperature_at != Some(time) && now.duration_since(time) <= HISTORY
        }) {
            self.last_temperature_at = Some(time);
            self.temperatures.push_back(TemperatureSample {
                time,
                cpu: snapshot.cpu_temp,
                gpu: snapshot.gpu_temp,
                starts_segment: std::mem::take(&mut self.history_paused),
            });
        }
        self.temperatures
            .retain(|sample| now.duration_since(sample.time) <= HISTORY);
    }

    pub fn pause_history(&mut self) {
        self.history_paused = true;
    }

    pub fn finish_fan_name(&mut self, ctx: &egui::Context, shared: &Handle) {
        let Some(edit) = self.fan_name_edit.take() else {
            return;
        };
        ctx.memory_mut(|memory| memory.surrender_focus(edit.id()));
        if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            return;
        }

        let FanNameEdit { index, name } = edit;
        let name =
            (!name.trim().is_empty() && name != format!("Fan {}", index + 1)).then_some(name);
        let mut shared = shared.lock();
        if shared.config.fan_names.get(&index) != name.as_ref() {
            shared.update(|cfg| {
                if let Some(name) = name {
                    cfg.fan_names.insert(index, name);
                } else {
                    cfg.fan_names.remove(&index);
                }
            });
        }
    }

    pub fn show(&mut self, ui: &mut Ui, snapshot: &Snapshot, cfg: &Config, shared: &Handle) {
        ui.spacing_mut().item_spacing.y = 8.0;
        let caps = crate::platform::caps();
        if caps.power {
            self.power.show(ui, cfg.performance_while_gaming, shared);
        }
        if ui.available_width() >= 370.0 {
            ui.columns(2, |columns| {
                self.cpu(&mut columns[0], snapshot);
                self.gpu(&mut columns[1], snapshot);
            });
        } else {
            self.cpu(ui, snapshot);
            self.gpu(ui, snapshot);
        }

        section_heading(ui, "RAM");
        card().show(ui, |ui| {
            ui.spacing_mut().interact_size.y = 0.0;
            reading(
                ui,
                "RAM usage",
                memory(snapshot.ram_used_gb, snapshot.ram_total_gb),
            );
        });
        for warning in &snapshot.warnings {
            ui.label(RichText::new(warning).small().color(MUTED));
        }
        if snapshot
            .warnings
            .iter()
            .any(|warning| warning.contains("needs administrator rights"))
        {
            ui.label(
                RichText::new(
                    "Turn on Start with Windows in Settings to run Lumora as administrator.",
                )
                .small()
                .color(MUTED),
            );
        }

        if caps.fans {
            self.fans(ui, snapshot, cfg, shared);
        }
    }

    fn cpu(&self, ui: &mut Ui, s: &Snapshot) {
        section_heading(ui, "CPU");
        card().show(ui, |ui| {
            let spacing = ui.spacing_mut();
            spacing.interact_size.y = 0.0;
            spacing.item_spacing.y = 6.0;
            temperature_readout(ui, s.cpu_temp);
            reading(ui, "Usage", value(s.cpu_usage, |v| format!("{v:.0}%")));
            reading(
                ui,
                "Max core",
                value(s.cpu_usage_max_core, |v| format!("{v:.0}%")),
            );
            reading(
                ui,
                "Avg clock",
                value(s.cpu_clock_avg_ghz, |v| format!("{v:.2} GHz")),
            );
            reading(
                ui,
                "Max clock",
                value(s.cpu_clock_max_ghz, |v| format!("{v:.2} GHz")),
            );
            self.temperature_chart(ui, |s| s.cpu);
        });
    }

    fn gpu(&self, ui: &mut Ui, s: &Snapshot) {
        section_heading(ui, "GPU");
        card().show(ui, |ui| {
            let spacing = ui.spacing_mut();
            spacing.interact_size.y = 0.0;
            spacing.item_spacing.y = 6.0;
            temperature_readout(ui, s.gpu_temp);
            reading(ui, "Usage", value(s.gpu_usage, |v| format!("{v:.0}%")));
            reading(ui, "Hotspot", value(s.gpu_hotspot, temperature));
            reading(ui, "Clock", value(s.gpu_clock_mhz, |v| format!("{v} MHz")));
            reading(ui, "VRAM", memory(s.vram_used_gb, s.vram_total_gb));
            self.temperature_chart(ui, |s| s.gpu);
        });
    }

    fn temperature_chart(&self, ui: &mut Ui, read: impl Fn(&TemperatureSample) -> Option<f32>) {
        let reading = |sample: &TemperatureSample| read(sample).filter(|temp| temp.is_finite());
        let range = self
            .temperatures
            .iter()
            .filter_map(reading)
            .fold(None::<(f32, f32)>, |range, temp| {
                Some(range.map_or((temp, temp), |(lo, hi)| (lo.min(temp), hi.max(temp))))
            });

        ui.add_space(2.0);
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::hover());
        response.on_hover_text("Temperature history from the last 60 seconds");
        if ui.is_rect_visible(rect) {
            let painter = ui.painter_at(rect);
            let plot = rect.shrink(3.0);
            for y in [plot.top(), plot.center().y, plot.bottom()] {
                painter.hline(plot.x_range(), y, Stroke::new(1.0_f32, BORDER));
            }

            if let (Some((lo, hi)), Some(first), Some(last)) =
                (range, self.temperatures.front(), self.temperatures.back())
            {
                let padding = ((hi - lo) * 0.15).max(5.0);
                let y_range = hi - lo + 2.0 * padding;
                let span = last.time.duration_since(first.time).as_secs_f32();
                let stroke = Stroke::new(1.5_f32, ACCENT);
                let fill_slot = painter.add(Shape::Noop);
                let mut fill = Mesh::default();
                let mut previous = None;
                for sample in &self.temperatures {
                    let Some(temp) = reading(sample) else {
                        previous = None;
                        continue;
                    };
                    let fraction = if span > 0.0 {
                        sample.time.duration_since(first.time).as_secs_f32() / span
                    } else {
                        1.0
                    };
                    let point = pos2(
                        plot.left() + fraction * plot.width(),
                        plot.bottom() - ((temp - lo + padding) / y_range) * plot.height(),
                    );
                    if let Some(previous) = previous.filter(|_| !sample.starts_segment) {
                        let i = fill.vertices.len() as u32;
                        for top in [previous, point] {
                            fill.colored_vertex(top, ACCENT.gamma_multiply(0.22));
                            fill.colored_vertex(
                                pos2(top.x, plot.bottom()),
                                ACCENT.gamma_multiply(0.04),
                            );
                        }
                        fill.add_triangle(i, i + 1, i + 2);
                        fill.add_triangle(i + 2, i + 1, i + 3);
                        painter.line_segment([previous, point], stroke);
                    } else {
                        painter.circle_filled(point, 2.5, ACCENT);
                    }
                    previous = Some(point);
                }
                if !fill.is_empty() {
                    painter.set(fill_slot, Shape::mesh(fill));
                }
            }
        }

        ui.horizontal(|ui| {
            let Some((lo, hi)) = range else {
                ui.label(RichText::new("No temperature samples").small().color(MUTED));
                return;
            };
            ui.label(desk::numeric(format!("Low {}", temperature(lo)), 12.0).color(MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(desk::numeric(format!("High {}", temperature(hi)), 12.0).color(MUTED));
            });
        });
    }

    fn fans(&mut self, ui: &mut Ui, snapshot: &Snapshot, cfg: &Config, shared: &Handle) {
        section_heading(ui, "Fans");
        let status = fans::status();
        let mut editor = None;
        let mut next_edit = None;
        card().show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.set_min_width(ui.available_width());
            if status.critical || status.error.is_some() {
                card().fill(INSET)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        if status.critical {
                            ui.label(
                                RichText::new("Overheat protection: all controlled fans at 100 %")
                                    .small()
                                    .color(WARNING)
                                    .strong(),
                            );
                        }
                        if let Some(error) = &status.error {
                            ui.label(RichText::new(error).small().color(ERROR));
                        }
                    });
            }
            ui.label(
                RichText::new(format!("Fan curves use at least {MIN_DUTY}%. Leave pumps on BIOS."))
                    .small()
                    .color(MUTED),
            ).on_hover_text("Lumora hands fans back to the BIOS if temperatures can't be read, if a fan stops, and when it quits.");
            ui.checkbox(&mut self.show_disconnected, "Show disconnected fans");
            let any_configured =
                cfg.fan_control.values().any(|s| s.profile != FanProfile::Bios);
            if snapshot.fans.is_empty() {
                ui.label(
                    RichText::new("No fan readings available.")
                        .small()
                        .color(MUTED),
                );
                // Configured fans still get rows below so they can be set
                // back to BIOS; otherwise there's nothing to show.
                if !any_configured {
                    return;
                }
            }
            // A fan with a profile always stays visible (even at 0 RPM) so its
            // profile can be switched back to BIOS.
            let configured = |index: usize| {
                cfg.fan_control.get(&index).is_some_and(|s| s.profile != FanProfile::Bios)
            };
            // (fan, reading missing). Configured headers with no reading at all
            // still get a row, with "—" for speed, so they can be set to BIOS.
            let mut rows: Vec<(crate::sensors::superio::Fan, bool)> = snapshot
                .fans
                .iter()
                .filter(|fan| self.show_disconnected || fan.rpm > 0 || configured(fan.index))
                .map(|fan| (fan.clone(), false))
                .collect();
            for (&index, setting) in &cfg.fan_control {
                if setting.profile != FanProfile::Bios && !snapshot.fans.iter().any(|f| f.index == index) {
                    rows.push((crate::sensors::superio::Fan { index, rpm: 0, duty: None }, true));
                }
            }
            rows.sort_by_key(|(f, _)| f.index);
            let fans = rows.iter();
            if rows.is_empty() {
                ui.label(
                    RichText::new("All reported fans are at 0 RPM.")
                        .small()
                        .color(MUTED),
                );
                return;
            }

            ui.separator();
            ui.horizontal(|ui| {
                ui.label(RichText::new("FAN").font(desk::label_font(12.0)).color(MUTED));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    fan_cell(ui, DUTY_WIDTH, RichText::new("Duty").small().color(MUTED))
                        .on_hover_text("PWM duty requested by the BIOS or applied by Lumora");
                    fan_cell(ui, 76.0, RichText::new("Speed").small().color(MUTED));
                });
            });
            for (fan, missing) in fans {
                let missing = *missing;
                let number = fan.index + 1;
                ui.horizontal(|ui| {
                    fan_cell(ui, 26.0, desk::numeric(format!("#{number}"), 12.0).color(MUTED));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(duty) = status.controlled.get(&fan.index) {
                            ui.with_layout(Layout::top_down(Align::Max), |ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                fan_cell(
                                    ui,
                                    DUTY_WIDTH,
                                    desk::numeric(format!("{duty}%"), 13.0),
                                );
                                fan_cell(
                                    ui,
                                    DUTY_WIDTH,
                                    RichText::new("Lumora").small().color(MUTED),
                                );
                            });
                        } else {
                            let duty = value(fan.duty, |v| format!("{v}%"));
                            fan_cell(ui, DUTY_WIDTH, desk::numeric(duty, 13.0))
                                .on_hover_text(DUTY_TOOLTIP);
                        }
                        fan_cell(
                            ui,
                            76.0,
                            desk::numeric(if missing { "— RPM".to_string() } else { format!("{} RPM", fan.rpm) }, 13.0),
                        );

                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let default_name = format!("Fan {number}");
                            if let Some(edit) = self
                                .fan_name_edit
                                .as_mut()
                                .filter(|edit| edit.index == fan.index)
                            {
                                let id = edit.id();
                                editor = Some(
                                    ui.add_sized(
                                        vec2(ui.available_width(), 26.0),
                                        egui::TextEdit::singleline(&mut edit.name)
                                            .id(id)
                                            .hint_text(&default_name),
                                    ),
                                );
                            } else {
                                let name = cfg
                                    .fan_names
                                    .get(&fan.index)
                                    .filter(|name| !name.is_empty())
                                    .map_or(default_name.as_str(), String::as_str);
                                if fan_name_label(ui, name) {
                                    next_edit = Some(FanNameEdit {
                                        index: fan.index,
                                        name: name.to_owned(),
                                    });
                                }
                            }
                        });
                    });
                });
                if fan.rpm > 0 || configured(fan.index) {
                    let setting = cfg.fan_control.get(&fan.index).copied().unwrap_or_default();
                    if let Some(setting) = fan_controls(ui, fan.index, setting) {
                        shared.lock().update(|cfg| {
                            if setting == FanSetting::default() {
                                cfg.fan_control.remove(&fan.index);
                            } else {
                                cfg.fan_control.insert(fan.index, setting);
                            }
                        });
                    }
                }
                if let Some(reason) = status.safeguards.get(&fan.index) {
                    let retry = if fan.rpm > 0 {
                        "Change the profile to re-enable control."
                    } else {
                        "Once the fan is spinning, change the profile to re-enable control."
                    };
                    ui.label(
                        RichText::new(format!("{reason}. {retry}"))
                            .small()
                            .color(WARNING),
                    );
                }
            }
        });

        let finish_edit = self.fan_name_edit.is_some()
            && (next_edit.is_some()
                || ui.input(|input| input.key_pressed(egui::Key::Escape))
                || editor.map_or_else(
                    || {
                        ui.input(|input| {
                            input.pointer.any_click() || input.key_pressed(egui::Key::Enter)
                        })
                    },
                    |response| response.lost_focus() || response.clicked_elsewhere(),
                ));
        if finish_edit {
            self.finish_fan_name(ui.ctx(), shared);
            ui.ctx().request_repaint();
        }
        if let Some(edit) = next_edit {
            ui.memory_mut(|memory| memory.request_focus(edit.id()));
            self.fan_name_edit = Some(edit);
            ui.ctx().request_repaint();
        }
    }
}

fn fan_controls(ui: &mut Ui, index: usize, current: FanSetting) -> Option<FanSetting> {
    let mut setting = current;
    ui.horizontal_wrapped(|ui| {
        egui::ComboBox::from_id_salt(("fan_profile", index))
            .width(130.0)
            .truncate()
            .selected_text(RichText::new(setting.profile.label()).small())
            .show_ui(ui, |ui| {
                for profile in FanProfile::ALL {
                    ui.selectable_value(&mut setting.profile, profile, profile.label());
                }
            })
            .response
            .on_hover_text("Fan profile");

        if setting.profile != FanProfile::Bios {
            egui::ComboBox::from_id_salt(("fan_temp_source", index))
                .width(130.0)
                .truncate()
                .selected_text(
                    RichText::new(format!("Follows: {}", setting.source.label())).small(),
                )
                .show_ui(ui, |ui| {
                    for source in TempSource::ALL {
                        ui.selectable_value(&mut setting.source, source, source.label());
                    }
                })
                .response
                .on_hover_text("Temperature source");
        }
    });
    (setting != current).then_some(setting)
}

fn fan_name_label(ui: &mut Ui, name: &str) -> bool {
    let label_width = (ui.available_width() - 24.0 - ui.spacing().item_spacing.x).max(0.0);
    let label = ui
        .scope(|ui| {
            ui.set_max_width(label_width);
            ui.add(
                egui::Label::new(name)
                    .truncate()
                    .selectable(false)
                    .sense(Sense::CLICK),
            )
        })
        .inner;

    let (rect, button) = ui.allocate_exact_size(vec2(24.0, 26.0), Sense::click());
    let description = format!("Rename {name}");
    button.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &description));
    let button = button
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(description);
    let color = if button.hovered() || button.has_focus() {
        TEXT
    } else {
        MUTED
    };
    let center = rect.center();
    let stroke = Stroke::new(1.25_f32, color);
    ui.painter().add(egui::Shape::closed_line(
        vec![
            center + vec2(-5.0, 5.0),
            center + vec2(-4.0, 1.0),
            center + vec2(2.5, -5.5),
            center + vec2(5.5, -2.5),
            center + vec2(-1.0, 4.0),
        ],
        stroke,
    ));
    ui.painter()
        .line_segment([center + vec2(0.5, -3.5), center + vec2(3.5, -0.5)], stroke);
    label.double_clicked() || label.triple_clicked() || button.clicked()
}

fn value<T>(value: Option<T>, format: impl FnOnce(T) -> String) -> String {
    value.map_or_else(|| DASH.to_owned(), format)
}

fn memory(used: Option<f32>, total: Option<f32>) -> String {
    if used.is_none() && total.is_none() {
        return DASH.to_owned();
    }
    let used = value(used, |v| format!("{v:.1}"));
    let total = value(total, |v| format!("{v:.1}"));
    format!("{used} / {total} GB")
}

fn temperature(value: f32) -> String {
    format!("{value:.0} °C")
}

fn temperature_readout(ui: &mut Ui, value: Option<f32>) {
    ui.horizontal(|ui| {
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::hover());
        let painter = ui.painter_at(rect);
        let reading = value
            .filter(|v| v.is_finite())
            .map_or_else(|| "–".to_owned(), |v| format!("{v:.0}"));
        let color = if value.is_some_and(|v| v >= 80.0) {
            desk::temperature_color(value)
        } else {
            TEXT
        };
        let digits =
            painter.layout_job(desk::numeric_job(ui, &reading, desk::display(34.0), color));
        painter.galley(
            egui::Align2::LEFT_CENTER
                .align_size_within_rect(digits.size(), rect)
                .min,
            digits,
            color,
        );
        painter.text(
            rect.left_center() + vec2(55.0, 4.0),
            egui::Align2::LEFT_CENTER,
            "°C",
            desk::label_font(15.0),
            MUTED,
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Label,
                true,
                format!("Temperature {reading} °C"),
            )
        });
        response.on_hover_text("Temperature");
    });
}

fn reading(ui: &mut Ui, label: &str, value: String) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).small().color(MUTED));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let value = desk::numeric_job(ui, &value, desk::label_font(14.0), TEXT);
            ui.add(egui::Label::new(value).truncate());
        });
    });
}

fn fan_cell(ui: &mut Ui, width: f32, text: RichText) -> egui::Response {
    ui.add_sized(vec2(width, 0.0), egui::Label::new(text).halign(Align::Max))
}
