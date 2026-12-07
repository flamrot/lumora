use super::{
    self as desk, panel, selectable_button, settings, widgets, ACCENT, BACKGROUND, INSET, MUTED,
    MUTED_ON_TILE, RAISED, SURFACE, TEXT, WARNING,
};
use crate::config::RamKit;
use crate::sensors::Snapshot;
use crate::worker::DeviceMeta;
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Button, FontId, Layout, Margin, Rect, RichText, Sense, Stroke,
    StrokeKind, Ui, WidgetInfo, WidgetType,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
    #[default]
    Gear,
    Look,
    Extras,
}

impl Step {
    /// The steps to walk through: no lighting gear means nothing to pick a
    /// look for, so that step is left out.
    fn steps(has_lights: bool) -> &'static [Self] {
        if has_lights {
            &[Self::Gear, Self::Look, Self::Extras]
        } else {
            &[Self::Gear, Self::Extras]
        }
    }

    pub fn show(self, ctx: &egui::Context, has_lights: bool, content: impl FnOnce(&mut Ui)) -> Outcome {
        let mut outcome = Outcome::Stay;
        let all = Self::steps(has_lights);
        // A Look step left over from before the lights went away shows as Gear.
        let index = all.iter().position(|s| *s == self).unwrap_or(0);
        egui::TopBottomPanel::bottom("setup_navigation")
            .frame(panel(SURFACE, Margin::symmetric(24, 12)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            Button::new(RichText::new("Skip").color(MUTED))
                                .frame(false)
                                .min_size(vec2(44.0, 36.0)),
                        )
                        .clicked()
                    {
                        outcome = Outcome::Skip;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let label = if self == Self::Extras {
                            "Finish"
                        } else {
                            "Next"
                        };
                        if ui
                            .add(selectable_button(label, true).min_size(vec2(112.0, 36.0)))
                            .clicked()
                        {
                            outcome = all
                                .get(index + 1)
                                .copied()
                                .map_or(Outcome::Finish, Outcome::Go);
                        }
                        if index > 0
                            && ui
                                .add(Button::new("Back").min_size(vec2(68.0, 36.0)))
                                .clicked()
                        {
                            outcome = Outcome::Go(all[index - 1]);
                        }
                    });
                });
            });

        let title = match self {
            Self::Gear => "Your gear",
            Self::Look => "Pick a look",
            Self::Extras => "Extras",
        };
        egui::CentralPanel::default()
            .frame(panel(BACKGROUND, Margin::symmetric(24, 24)))
            .show(ctx, |ui| {
                let gutter = ui.spacing().scroll.bar_width;
                ui.spacing_mut().scroll.floating_allocated_width = 0.0;
                egui::ScrollArea::vertical()
                    .id_salt(("setup_step", index))
                    .auto_shrink([false, false])
                    .drag_to_scroll(false)
                    .show(ui, |ui| {
                        ui.set_width((ui.available_width() - gutter).max(0.0));
                        ui.spacing_mut().item_spacing = vec2(10.0, 10.0);
                        ui.horizontal(|ui| {
                            let width = widgets::column_width(ui, all.len());
                            for (i, step) in all.iter().enumerate() {
                                let name = match step {
                                    Self::Gear => "GEAR",
                                    Self::Look => "LOOK",
                                    Self::Extras => "EXTRAS",
                                };
                                let rect = ui.allocate_space(vec2(width, 36.0)).1;
                                let fill = if i == index { desk::SELECTED } else { SURFACE };
                                desk::plate(ui.painter(), rect, fill, Stroke::NONE);
                                ui.painter_at(rect).text(
                                    rect.center(),
                                    Align2::CENTER_CENTER,
                                    name,
                                    desk::label_font(15.0),
                                    if i == index { TEXT } else { MUTED },
                                );
                            }
                        });
                        ui.add_space(10.0);
                        desk::section_strip(ui, title, |ui| {
                            ui.label(
                                desk::numeric(format!("{} / {}", index + 1, all.len()), 13.0)
                                    .color(MUTED),
                            );
                        });
                        content(ui);
                    });
            });
        outcome
    }
}

pub enum Outcome {
    Stay,
    Go(Step),
    Skip,
    Finish,
}

pub fn gear(
    ui: &mut Ui,
    devices: &[DeviceMeta],
    scanning: bool,
    snapshot: Option<&Snapshot>,
    kit: RamKit,
    needs_attention: bool,
) -> (bool, Option<RamKit>) {
    if devices.is_empty() {
        let rect = ui.allocate_space(vec2(ui.available_width(), 116.0)).1;
        desk::plate(ui.painter(), rect, SURFACE, Stroke::NONE);
        let message = if scanning {
            "Looking for lights…"
        } else {
            "No lights found. Try Rescan."
        };
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            message,
            FontId::proportional(18.0),
            TEXT,
        );
    } else {
        let columns = widgets::fit_columns(ui, 160.0, 2);
        let width = widgets::column_width(ui, columns);
        for row in devices.chunks(columns) {
            ui.horizontal(|ui| {
                for device in row {
                    let width = if row.len() == 1 {
                        ui.available_width()
                    } else {
                        width
                    };
                    device_tile(ui, device, width);
                }
            });
        }
    }

    let rescan = ui
        .horizontal(|ui| {
            ui.add(
                egui::Label::new(desk::numeric(monitored(snapshot), 14.0).color(MUTED)).truncate(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if scanning { "Scanning…" } else { "Rescan" };
                ui.add_enabled(!scanning, Button::new(label).min_size(vec2(92.0, 30.0)))
                    .clicked()
            })
            .inner
        })
        .inner;
    let kit = if kit == RamKit::PatriotViperSteel
        || devices.iter().any(|d| d.id.starts_with("patriot:"))
    {
        ui.horizontal(|ui| settings::ram_kit(ui, kit)).inner
    } else {
        None
    };
    if needs_attention {
        ui.label(
            RichText::new("Some lights need attention. See Lighting after setup.")
                .small()
                .color(WARNING),
        );
    }
    (rescan, kit)
}

fn monitored(snapshot: Option<&Snapshot>) -> String {
    let Some(snapshot) = snapshot.filter(|s| s.taken_at.is_some()) else {
        return "Checking sensors…".into();
    };
    let mut parts = Vec::<String>::new();
    if snapshot.cpu_usage.is_some() || snapshot.cpu_temp.is_some() {
        parts.push("CPU".into());
    }
    if snapshot.gpu_usage.is_some() || snapshot.gpu_temp.is_some() {
        parts.push("GPU".into());
    }
    if snapshot.ram_used_gb.is_some() {
        parts.push("RAM".into());
    }
    match snapshot.fans.iter().filter(|fan| fan.rpm > 0).count() {
        0 => {}
        1 => parts.push("1 fan".into()),
        count => parts.push(format!("{count} fans")),
    }
    if parts.is_empty() {
        "No sensors available".into()
    } else {
        format!("Monitoring  ·  {}", parts.join("  ·  "))
    }
}

fn device_tile(ui: &mut Ui, device: &DeviceMeta, width: f32) {
    let (rect, response) = ui.allocate_exact_size(vec2(width, 116.0), Sense::hover());
    let painter = ui.painter();
    desk::plate(painter, rect, SURFACE, Stroke::NONE);
    let icon = rect.min + vec2(32.0, 31.0);
    desk::plate(
        painter,
        Rect::from_center_size(icon, vec2(38.0, 36.0)),
        RAISED,
        Stroke::NONE,
    );
    device_icon(ui, icon, &device.id, 1.0);
    let check = rect.right_top() + vec2(-24.0, 24.0);
    painter.circle_filled(check, 10.0, RAISED);
    painter.add(egui::Shape::line(
        vec![
            check + vec2(-4.0, 0.0),
            check + vec2(-1.0, 3.0),
            check + vec2(4.0, -3.0),
        ],
        Stroke::new(1.6_f32, ACCENT),
    ));
    let mut name = egui::text::LayoutJob::simple(
        device.name.clone(),
        FontId::proportional(16.0),
        TEXT,
        width - 32.0,
    );
    name.wrap.max_rows = 2;
    painter.galley(rect.min + vec2(16.0, 62.0), painter.layout_job(name), TEXT);
    response.on_hover_text(&device.name);
}

pub(crate) fn device_icon(ui: &Ui, center: egui::Pos2, id: &str, scale: f32) {
    let p = ui.painter();
    let stroke = Stroke::new(1.5_f32, if scale < 1.0 { MUTED } else { ACCENT });
    let outline = |width, height, radius| {
        p.rect_stroke(
            Rect::from_center_size(center, vec2(width, height) * scale),
            radius,
            stroke,
            StrokeKind::Inside,
        );
    };
    let line = |x1, y1, x2, y2| {
        p.line_segment(
            [center + vec2(x1, y1) * scale, center + vec2(x2, y2) * scale],
            stroke,
        );
    };
    if id.starts_with("msi:") {
        outline(24.0, 24.0, 3);
        p.rect_stroke(
            Rect::from_min_size(center + vec2(-7.0, -7.0) * scale, vec2(9.0, 9.0) * scale),
            1,
            stroke,
            StrokeKind::Inside,
        );
        line(6.0, -7.0, 6.0, 3.0);
        line(-7.0, 6.0, 6.0, 6.0);
    } else if id.starts_with("logitech:") {
        outline(17.0, 25.0, 8);
        line(-7.0, -2.0, 7.0, -2.0);
        line(0.0, -9.0, 0.0, -2.0);
    } else if id.starts_with("patriot:") {
        outline(25.0, 13.0, 2);
        for x in [-7.0, -2.0, 3.0, 8.0] {
            line(x, -2.0, x, 2.0);
            line(x, 7.0, x, 10.0);
        }
    } else {
        outline(22.0, 22.0, 5);
        p.circle_stroke(center, 5.0 * scale, stroke);
    }
}

pub fn toggle(ui: &mut Ui, label: &str, subtitle: &str, enabled: &mut bool) -> bool {
    let (rect, mut response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 74.0), Sense::click());
    if response.clicked() {
        *enabled = !*enabled;
        response.mark_changed();
    }
    response.widget_info(|| {
        WidgetInfo::selected(WidgetType::Checkbox, ui.is_enabled(), *enabled, label)
    });
    let painter = ui.painter();
    widgets::button_surface(ui, &response, rect, *enabled);
    let x = rect.left() + 18.0;
    let y = rect.center().y;
    painter.text(
        pos2(x, y - 10.0),
        Align2::LEFT_CENTER,
        label,
        desk::semibold(17.0),
        TEXT,
    );
    painter.text(
        pos2(x, y + 15.0),
        Align2::LEFT_CENTER,
        subtitle,
        FontId::proportional(14.0),
        if *enabled { MUTED_ON_TILE } else { MUTED },
    );
    let track = Rect::from_center_size(pos2(rect.right() - 43.0, y), vec2(48.0, 26.0));
    let (track_fill, track_border, knob, offset) = if *enabled {
        (ACCENT, ACCENT, SURFACE, 11.0)
    } else {
        (INSET, MUTED, MUTED, -11.0)
    };
    painter.rect(
        track,
        13,
        track_fill,
        Stroke::new(1.0_f32, track_border),
        StrokeKind::Inside,
    );
    painter.circle_filled(track.center() + vec2(offset, 0.0), 8.0, knob);
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .changed()
}
