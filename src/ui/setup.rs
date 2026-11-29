use super::{
    panel, selectable_button, settings, widgets, ACCENT, BACKGROUND, BORDER, INSET, MUTED,
    SELECTED, SURFACE, TEXT,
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
    const ALL: [Self; 3] = [Self::Gear, Self::Look, Self::Extras];

    pub fn show(self, ctx: &egui::Context, content: impl FnOnce(&mut Ui)) -> Outcome {
        let mut outcome = Outcome::Stay;
        let index = self as usize;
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
                            outcome = Self::ALL
                                .get(index + 1)
                                .copied()
                                .map_or(Outcome::Finish, Outcome::Go);
                        }
                        if index > 0
                            && ui
                                .add(Button::new("Back").min_size(vec2(68.0, 36.0)))
                                .clicked()
                        {
                            outcome = Outcome::Go(Self::ALL[index - 1]);
                        }
                    });
                });
            });

        let (title, subtitle, body_height) = match self {
            Self::Gear => (
                "Your gear",
                "Lumora checks which lights it can control.",
                340.0,
            ),
            Self::Look => (
                "Pick a look",
                "Tap a scene to try it on your lights.",
                388.0,
            ),
            Self::Extras => ("Extras", "Turn on what you want.", 268.0),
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
                            for i in 0..Self::ALL.len() {
                                let rect = ui.allocate_space(vec2(21.0, 4.0)).1;
                                ui.painter().rect_filled(
                                    rect,
                                    2,
                                    if i <= index { ACCENT } else { BORDER },
                                );
                            }
                            ui.label(
                                RichText::new(format!("{} / {}", index + 1, Self::ALL.len()))
                                    .small()
                                    .color(MUTED),
                            );
                        });
                        ui.heading(RichText::new(title).size(36.0).strong());
                        ui.label(RichText::new(subtitle).color(MUTED));
                        let space = (ui.available_height() - body_height) * 0.42;
                        ui.add_space(space.clamp(8.0, 90.0));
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
        ui.painter().rect(
            rect,
            10,
            SURFACE,
            Stroke::new(1.0_f32, BORDER),
            StrokeKind::Inside,
        );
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
            ui.label(RichText::new(monitored(snapshot)).color(MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if scanning { "Scanning…" } else { "Rescan" };
                ui.add_enabled(!scanning, Button::new(label).min_size(vec2(84.0, 30.0)))
                    .clicked()
            })
            .inner
        })
        .inner;
    let kit = if kit == RamKit::PatriotViperSteel || devices.iter().any(|d| d.id.starts_with("patriot:")) {
        ui.horizontal(|ui| settings::ram_kit(ui, kit)).inner
    } else {
        None
    };
    if needs_attention {
        ui.label(
            RichText::new("Some lights need attention. See Lighting after setup.")
                .small()
                .color(MUTED),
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
    painter.rect(
        rect,
        10,
        SURFACE,
        Stroke::new(1.0_f32, BORDER),
        StrokeKind::Inside,
    );
    let icon = rect.min + vec2(36.0, 35.0);
    painter.rect_filled(Rect::from_center_size(icon, vec2(42.0, 42.0)), 8, SELECTED);
    device_icon(ui, icon, &device.id);
    let check = rect.right_top() + vec2(-24.0, 24.0);
    painter.circle_filled(check, 10.0, SELECTED);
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

fn device_icon(ui: &Ui, center: egui::Pos2, id: &str) {
    let p = ui.painter();
    let stroke = Stroke::new(1.5_f32, ACCENT);
    let outline = |width, height, radius| {
        p.rect_stroke(
            Rect::from_center_size(center, vec2(width, height)),
            radius,
            stroke,
            StrokeKind::Inside,
        );
    };
    let line = |x1, y1, x2, y2| {
        p.line_segment([center + vec2(x1, y1), center + vec2(x2, y2)], stroke);
    };
    if id.starts_with("msi:") {
        outline(24.0, 24.0, 3);
        p.rect_stroke(
            Rect::from_min_size(center + vec2(-7.0, -7.0), vec2(9.0, 9.0)),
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
        p.circle_stroke(center, 5.0, stroke);
    }
}

pub fn toggle(ui: &mut Ui, label: &str, subtitle: &str, enabled: &mut bool) -> bool {
    let (rect, mut response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 110.0), Sense::click());
    if response.clicked() {
        *enabled = !*enabled;
        response.mark_changed();
    }
    response.widget_info(|| {
        WidgetInfo::selected(WidgetType::Checkbox, ui.is_enabled(), *enabled, label)
    });
    let painter = ui.painter();
    let (fill, border) = if response.hovered() || response.has_focus() {
        (ui.visuals().widgets.hovered.bg_fill, ACCENT)
    } else {
        (SURFACE, BORDER)
    };
    painter.rect(
        rect,
        10,
        fill,
        Stroke::new(if response.has_focus() { 2.0_f32 } else { 1.0 }, border),
        StrokeKind::Inside,
    );
    let x = rect.left() + 18.0;
    let y = rect.center().y;
    painter.text(
        pos2(x, y - 10.0),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(20.0),
        TEXT,
    );
    painter.text(
        pos2(x, y + 15.0),
        Align2::LEFT_CENTER,
        subtitle,
        FontId::proportional(14.0),
        MUTED,
    );
    let track = Rect::from_center_size(pos2(rect.right() - 43.0, y), vec2(48.0, 26.0));
    let (track_fill, track_border, knob, offset) = if *enabled {
        (ACCENT, ACCENT, INSET, 11.0)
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
