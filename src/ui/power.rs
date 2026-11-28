use super::widgets::{button_surface, column_width, paint_label_sized};
use super::{card, section_heading, ACCENT, ERROR, INSET, MUTED, SELECTED, TEXT};
use crate::power::{self, Mode, State};
use crate::shared::Handle;
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, Layout, Pos2, Rect, RichText, Sense, Shape, Stroke,
    StrokeKind, Ui, WidgetInfo, WidgetType,
};
use std::time::{Duration, Instant};

const REFRESH_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct PowerPanel {
    state: State,
    refreshed_at: Option<Instant>,
    change_failed: bool,
}

impl PowerPanel {
    pub(super) fn show(&mut self, ui: &mut Ui, gaming: bool, shared: &Handle) {
        if self
            .refreshed_at
            .is_none_or(|at| at.elapsed() >= REFRESH_INTERVAL)
        {
            self.refresh();
        }

        let mut picked = None;
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                section_heading(ui, "Power");
                if self.change_failed {
                    ui.label(
                        RichText::new("Windows couldn't switch plans.")
                            .small()
                            .color(ERROR),
                    );
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.state.game_boost {
                        egui::Frame::new()
                            .fill(SELECTED)
                            .corner_radius(6)
                            .inner_margin(egui::Margin::symmetric(7, 2))
                            .show(ui, |ui| {
                                ui.label(RichText::new("Game boost on").small().color(ACCENT));
                            });
                    } else {
                        ui.allocate_space(vec2(0.0, 20.0));
                    }
                });
            });

            let columns = if ui.available_width() >= 316.0 { 3 } else { 1 };
            let width = column_width(ui, columns);
            for row in Mode::ALL.chunks(columns) {
                ui.horizontal(|ui| {
                    for &mode in row {
                        if mode_tile(ui, width, mode, self.state.mode == Some(mode)) {
                            picked = Some(mode);
                        }
                    }
                });
            }

            let (status, response) =
                ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover());
            if self.state.mode.is_none() {
                let plan = if self.state.plan_name.is_empty() {
                    "Windows plan unavailable".to_owned()
                } else {
                    format!("Using plan: {}", self.state.plan_name)
                };
                paint_label_sized(ui, status, &plan, MUTED, Align2::LEFT_CENTER, 12.0);
                response
                    .widget_info(|| WidgetInfo::labeled(WidgetType::Label, ui.is_enabled(), &plan));
                response.on_hover_text(plan);
            }

            if gaming_toggle(ui, gaming) {
                let mut shared = shared.lock();
                shared.update(|cfg| cfg.performance_while_gaming = !gaming);
                shared.save_now();
                drop(shared);
                self.refresh();
                ui.ctx().request_repaint();
            }
        });
        if let Some(mode) = picked {
            self.change_failed = !power::set(mode);
            self.refresh();
            ui.ctx().request_repaint();
        }
    }

    fn refresh(&mut self) {
        self.state = power::current();
        self.refreshed_at = Some(Instant::now());
    }
}

fn mode_tile(ui: &mut Ui, width: f32, mode: Mode, selected: bool) -> bool {
    let subtitle = match mode {
        Mode::Saver => "Cool and quiet",
        Mode::Balanced => "Everyday use",
        Mode::Performance => "Max game speed",
    };
    let (rect, response) = ui.allocate_exact_size(vec2(width, 84.0), Sense::click());
    response.widget_info(|| {
        WidgetInfo::selected(
            WidgetType::RadioButton,
            ui.is_enabled(),
            selected,
            mode.label(),
        )
    });
    if ui.is_rect_visible(rect) {
        button_surface(ui, &response, rect, selected);
        let ink = if selected { ACCENT } else { TEXT };
        mode_icon(ui, pos2(rect.center().x, rect.top() + 19.0), mode, ink);
        let text_row = |offset, height| {
            Rect::from_min_size(
                rect.min + vec2(6.0, offset),
                vec2(rect.width() - 12.0, height),
            )
        };
        paint_label_sized(
            ui,
            text_row(34.0, 20.0),
            mode.label(),
            ink,
            Align2::CENTER_CENTER,
            15.0,
        );
        paint_label_sized(
            ui,
            text_row(55.0, 18.0),
            subtitle,
            MUTED,
            Align2::CENTER_CENTER,
            12.0,
        );
    }
    response.clicked()
}

fn mode_icon(ui: &Ui, center: Pos2, mode: Mode, ink: Color32) {
    let painter = ui.painter();
    let point = |x, y| center + vec2(x, y);
    let stroke = Stroke::new(1.5_f32, ink);
    match mode {
        Mode::Saver => {
            painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                [
                    point(-5.0, 5.0),
                    point(-13.0, -5.0),
                    point(0.0, -7.0),
                    point(8.0, -8.0),
                ],
                false,
                Color32::TRANSPARENT,
                stroke,
            ));
            painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                [
                    point(8.0, -8.0),
                    point(7.0, 2.0),
                    point(4.0, 9.0),
                    point(-5.0, 5.0),
                ],
                false,
                Color32::TRANSPARENT,
                stroke,
            ));
            painter.line_segment([point(-8.0, 8.0), point(2.0, -2.0)], stroke);
        }
        Mode::Balanced => {
            for y in [-3.0, 3.0] {
                painter.line_segment([point(-7.0, y), point(7.0, y)], stroke);
            }
        }
        Mode::Performance => {
            painter.add(Shape::closed_line(
                vec![
                    point(2.0, -9.0),
                    point(-7.0, 2.0),
                    point(-1.0, 2.0),
                    point(-2.0, 9.0),
                    point(7.0, -2.0),
                    point(1.0, -2.0),
                ],
                stroke,
            ));
        }
    }
}

fn gaming_toggle(ui: &mut Ui, gaming: bool) -> bool {
    const LABEL: &str = "Performance while gaming";
    let (rect, mut response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
    let clicked = response.clicked();
    let enabled = gaming ^ clicked;
    if clicked {
        response.mark_changed();
    }
    response.widget_info(|| {
        WidgetInfo::selected(WidgetType::Checkbox, ui.is_enabled(), enabled, LABEL)
    });

    if ui.is_rect_visible(rect) {
        button_surface(ui, &response, rect, false);
        let track =
            Rect::from_center_size(pos2(rect.right() - 32.0, rect.center().y), vec2(44.0, 24.0));
        let (track_fill, track_border, knob_fill, offset) = if enabled {
            (ACCENT, ACCENT, INSET, 10.0)
        } else {
            (INSET, MUTED, MUTED, -10.0)
        };
        ui.painter().rect(
            track,
            12,
            track_fill,
            Stroke::new(1.0_f32, track_border),
            StrokeKind::Inside,
        );
        ui.painter()
            .circle_filled(track.center() + vec2(offset, 0.0), 8.0, knob_fill);
        let label = Rect::from_min_max(
            rect.min + vec2(10.0, 0.0),
            pos2(track.left() - 8.0, rect.bottom()),
        );
        paint_label_sized(ui, label, LABEL, TEXT, Align2::LEFT_CENTER, 14.0);
    }
    clicked
}
