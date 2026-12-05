use super::{
    self as ui, ACCENT, BORDER, INSET, MUTED, RAISED, SELECTED, SELECTED_TILE, SURFACE, TEXT,
};
use crate::devices::Rgb;
use crate::effects::{Effect, EffectKind};
use crate::worker::DeviceMeta;
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, FontId, Rect, Response, Sense, Stroke, StrokeKind, Ui,
    WidgetInfo, WidgetType,
};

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

pub(super) fn color32(color: Rgb) -> Color32 {
    Color32::from_rgb(color.r, color.g, color.b)
}

fn hex(color: Rgb) -> String {
    format!("#{:02X}{:02X}{:02X}", color.r, color.g, color.b)
}

pub fn fit_columns(ui: &Ui, min_width: f32, limit: usize) -> usize {
    let gap = ui.spacing().item_spacing.x;
    let fit = ((ui.available_width() + gap) / (min_width + gap)) as usize;
    fit.clamp(1, limit.max(1))
}

pub fn column_width(ui: &Ui, columns: usize) -> f32 {
    let gap = ui.spacing().item_spacing.x;
    (ui.available_width() - (columns - 1) as f32 * gap) / columns as f32
}

pub fn scene_chip(
    ui: &mut Ui,
    width: f32,
    label: &str,
    selected: bool,
    colors: &[Rgb],
) -> (Response, Response) {
    let (_, rect) = ui.allocate_space(vec2(width, 36.0));
    let split = rect.right() - 14.0;
    let apply_rect = Rect::from_min_max(rect.min, pos2(split, rect.bottom()));
    let options_rect = Rect::from_min_max(pos2(split, rect.top()), rect.max);
    let id = ui.make_persistent_id(("scene", label));
    let apply = ui.interact(apply_rect, id, Sense::click());
    // Keep the menu hit area reserved so revealing it never moves the chips.
    let options = ui.interact(options_rect, id.with("options"), Sense::click());
    apply.widget_info(|| {
        WidgetInfo::selected(
            WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    let options_label = format!("Options for {label}");
    options
        .widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), &options_label));
    if ui.is_rect_visible(rect) {
        let surface_response = if options.hovered() { &options } else { &apply };
        control_surface(
            ui,
            surface_response,
            rect,
            if selected { SELECTED } else { SURFACE },
        );
        if selected {
            underline(ui, rect);
        }
        let swatch =
            Rect::from_center_size(pos2(rect.left() + 10.0, rect.center().y), vec2(9.0, 10.0));
        scene_swatch(ui, swatch, colors, 3);
        let text_rect = Rect::from_min_max(
            pos2(swatch.right() + 5.0, rect.top()),
            apply_rect.right_bottom(),
        );
        paint_label(ui, text_rect, label, TEXT, Align2::LEFT_CENTER);
        if apply.hovered() || options.hovered() || apply.has_focus() || options.has_focus() {
            let color = if selected || options.hovered() || options.has_focus() {
                TEXT
            } else {
                MUTED
            };
            paint_label(ui, options_rect, "…", color, Align2::CENTER_CENTER);
        }
    }
    (
        apply.on_hover_text(label),
        options.on_hover_text(options_label),
    )
}

pub fn scene_tile(
    ui: &mut Ui,
    width: f32,
    label: &str,
    selected: bool,
    colors: &[Rgb],
) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(width, 102.0), Sense::click());
    response.widget_info(|| {
        WidgetInfo::selected(WidgetType::RadioButton, ui.is_enabled(), selected, label)
    });
    if ui.is_rect_visible(rect) {
        button_surface(ui, &response, rect, selected);
        let swatch = Rect::from_min_max(rect.min + vec2(8.0, 8.0), rect.max - vec2(8.0, 34.0));
        scene_swatch(ui, swatch, colors, 4);
        let label_rect = Rect::from_min_max(
            pos2(rect.left() + 12.0, swatch.bottom()),
            rect.max - vec2(12.0, 0.0),
        );
        paint_label_sized(ui, label_rect, label, TEXT, Align2::LEFT_CENTER, 16.0);
    }
    response.on_hover_text(label)
}

fn scene_swatch(ui: &Ui, swatch: Rect, colors: &[Rgb], radius: u8) {
    if let [color] = colors {
        paint_swatch(ui, swatch, *color, radius);
    } else {
        let mut mesh = egui::Mesh::default();
        for (index, color) in colors.iter().enumerate() {
            let x = swatch.left() + swatch.width() * index as f32 / (colors.len() - 1) as f32;
            mesh.colored_vertex(pos2(x, swatch.top()), color32(*color));
            mesh.colored_vertex(pos2(x, swatch.bottom()), color32(*color));
            if index > 0 {
                let i = (index * 2) as u32;
                mesh.add_triangle(i - 2, i - 1, i);
                mesh.add_triangle(i, i - 1, i + 1);
            }
        }
        ui.painter().add(egui::Shape::mesh(mesh));
    }
}

pub fn preview_slots(ui: &mut Ui, count: usize) -> Vec<Rect> {
    let columns = fit_columns(ui, 110.0, count);
    let width = column_width(ui, columns);
    let mut slots = Vec::with_capacity(count);
    for first in (0..count).step_by(columns) {
        ui.horizontal(|ui| {
            for _ in first..(first + columns).min(count) {
                slots.push(ui.allocate_space(vec2(width, 42.0)).1);
            }
        });
    }
    slots
}

pub fn preview<'a>(
    ui: &Ui,
    groups: impl Iterator<Item = (Rect, &'a DeviceMeta)>,
    effect: Effect,
    time: f32,
    total: usize,
    animate: bool,
) {
    let mut offset = 0;
    let mut visible = false;
    for (rect, device) in groups {
        let count = device.zones.len();
        if ui.is_rect_visible(rect) {
            visible |= count > 0;
            ui::plate(ui.painter(), rect, SURFACE, Stroke::NONE);
            let track = rect.shrink(6.0);
            let label = if device.name.starts_with("MSI ") {
                "MSI board"
            } else if device.name.starts_with("Logitech G502") {
                "G502"
            } else {
                &device.name
            };
            let label = match device.id.split_once('#') {
                Some((_, number)) => format!("{label} #{number}"),
                None => label.to_owned(),
            };
            let label_rect = Rect::from_min_size(track.min, vec2(track.width(), 13.0));
            paint_label(ui, label_rect, &label, MUTED, Align2::LEFT_CENTER);
            let pitch = track.width() / count.max(1) as f32;
            let gap = (pitch / 3.0).min(3.0);
            for zone in 0..count {
                let start = track.left() + zone as f32 * pitch;
                let end = start + pitch - if zone + 1 == count { 0.0 } else { gap };
                let segment = Rect::from_min_max(
                    pos2(start, label_rect.bottom() + 3.0),
                    pos2(end, track.bottom()),
                );
                let color = effect.color_at(time, (offset + zone) as f32 / total.max(1) as f32);
                paint_swatch(ui, segment, color, 3);
            }
        }
        offset += count;
    }
    if visible && animate && effect.is_animated() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(33));
    }
}

pub fn effect_picker(ui: &mut Ui, current: EffectKind) -> EffectKind {
    let mut picked = current;
    let min_width = label_width(ui, EffectKind::ALL.map(EffectKind::label)) + 10.0;
    let columns = match fit_columns(ui, min_width, 4) {
        4 => 4,
        2 | 3 => 2,
        _ => 1,
    };
    let width = column_width(ui, columns);
    for row in EffectKind::ALL.chunks(columns) {
        ui.horizontal(|ui| {
            for &kind in row {
                let selected = current == kind;
                let (rect, response) = ui.allocate_exact_size(vec2(width, 65.0), Sense::click());
                response.widget_info(|| {
                    WidgetInfo::selected(
                        WidgetType::RadioButton,
                        ui.is_enabled(),
                        selected,
                        kind.label(),
                    )
                });
                button_surface(ui, &response, rect, selected);
                effect_icon(ui, pos2(rect.center().x, rect.top() + 22.0), kind);
                let label_rect = Rect::from_min_max(
                    pos2(rect.left() + 5.0, rect.center().y + 3.0),
                    rect.right_bottom() - vec2(6.0, 5.0),
                );
                paint_label(ui, label_rect, kind.label(), TEXT, Align2::CENTER_CENTER);
                if response.on_hover_text(kind.label()).clicked() {
                    picked = kind;
                }
            }
        });
    }
    picked
}

const PRESET_SIZE: egui::Vec2 = vec2(22.0, 25.0);
const PRESET_GAP: f32 = 5.0;
pub const COLOUR_SIZE: egui::Vec2 = vec2(78.0, 26.0);

pub fn colour_button(ui: &mut Ui, color: Rgb) -> Option<Rgb> {
    color_tile(ui, COLOUR_SIZE, "Colour", "Colour", color, true)
}

pub fn presets(ui: &mut Ui, selected: Option<Rgb>) -> Option<Rgb> {
    let mut picked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = PRESET_GAP;
        for &(name, color) in PRESETS {
            let is_selected = selected == Some(color);
            let (rect, response) = ui.allocate_exact_size(PRESET_SIZE, Sense::click());
            response.widget_info(|| {
                WidgetInfo::selected(
                    WidgetType::SelectableLabel,
                    ui.is_enabled(),
                    is_selected,
                    name,
                )
            });
            button_surface(ui, &response, rect, is_selected);
            paint_swatch(ui, rect.shrink(4.0), color, 3);
            if response
                .on_hover_text(format!("{name}  {}", hex(color)))
                .clicked()
            {
                picked = Some(color);
            }
        }
    });
    picked
}

const COLOR_TILE_INSET: f32 = 24.0;

pub fn color_tile(
    ui: &mut Ui,
    size: egui::Vec2,
    label: &str,
    name: &str,
    color: Rgb,
    editable: bool,
) -> Option<Rgb> {
    let sense = if editable {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let value = hex(color);
    let description = format!("{name}  {value}");
    if editable {
        response.widget_info(|| {
            WidgetInfo::labeled(WidgetType::ColorButton, ui.is_enabled(), &description)
        });
    }

    let popup = response.id.with("colour");
    if response.clicked() {
        ui.memory_mut(|memory| memory.toggle_popup(popup));
    }
    let open = editable && ui.memory(|memory| memory.is_popup_open(popup));
    if !ui.is_rect_visible(rect) {
        if open {
            ui.memory_mut(|memory| memory.close_popup());
        }
        return None;
    }

    if editable {
        button_surface(ui, &response, rect, open);
    } else {
        ui::plate(ui.painter(), rect, INSET, Stroke::NONE);
    }
    let chip = Rect::from_center_size(pos2(rect.left() + 10.0, rect.center().y), vec2(9.0, 9.0));
    paint_swatch(ui, chip, color, 2);

    let text_rect = Rect::from_min_max(
        pos2(rect.left() + COLOR_TILE_INSET - 6.0, rect.top()),
        rect.right_bottom() - vec2(6.0, 0.0),
    );
    paint_label(ui, text_rect, label, TEXT, Align2::LEFT_CENTER);

    let response = response.on_hover_text(description);
    if !open {
        return None;
    }
    let mut edited = color32(color);
    let popup_changed = egui::popup::popup_below_widget(
        ui,
        popup,
        &response,
        egui::popup::PopupCloseBehavior::CloseOnClickOutside,
        |ui| {
            ui.spacing_mut().slider_width = 218.0;
            ui.label(egui::RichText::new(name).strong().size(14.0));
            egui::color_picker::color_picker_color32(
                ui,
                &mut edited,
                egui::color_picker::Alpha::Opaque,
            )
        },
    );
    (popup_changed == Some(true)).then(|| Rgb::new(edited.r(), edited.g(), edited.b()))
}

fn label_width<'a>(ui: &Ui, labels: impl IntoIterator<Item = &'a str>) -> f32 {
    ui.fonts(|fonts| {
        labels
            .into_iter()
            .map(|label| {
                fonts
                    .layout_no_wrap(label.to_owned(), FontId::proportional(12.0), TEXT)
                    .size()
                    .x
            })
            .fold(0.0, f32::max)
    })
}

fn paint_label(ui: &Ui, rect: Rect, label: &str, color: Color32, align: Align2) {
    paint_label_sized(ui, rect, label, color, align, 12.0);
}

pub(super) fn paint_label_sized(
    ui: &Ui,
    rect: Rect,
    label: &str,
    color: Color32,
    align: Align2,
    size: f32,
) {
    if rect.width() <= 0.0 {
        return;
    }
    let mut job = egui::text::LayoutJob::simple_singleline(
        label.to_owned(),
        FontId::proportional(size),
        color,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width());
    let galley = ui.painter().layout_job(job);
    let position = align.align_size_within_rect(galley.size(), rect).min;
    ui.painter()
        .with_clip_rect(rect)
        .galley(position, galley, color);
}

/// Width of `label` in the segment font at `font` points.
pub fn segment_text_width(ui: &Ui, label: &str, font: f32) -> f32 {
    ui.fonts(|f| f.layout_no_wrap(label.to_owned(), ui::label_font(font), TEXT).size().x)
}

/// Text sizes to try, largest first, and the extra width each tab gets, so that all `labels`
/// fit in `available`: (font, extra per tab). Tabs are as wide as their own label plus the extra.
pub fn fit_tabs(widths: impl Fn(f32) -> f32, count: usize, gap: f32, available: f32) -> (f32, f32) {
    const PAD: f32 = 12.0; // least room around a label
    let room = |font: f32| (available - widths(font) - gap * count.saturating_sub(1) as f32) / count.max(1) as f32;
    let font = [15.0, 14.0, 13.0, 12.0, 11.0].into_iter().find(|f| room(*f) >= PAD).unwrap_or(11.0);
    (font, room(font).max(4.0))
}

pub fn segment_sized(ui: &mut Ui, size: egui::Vec2, label: &str, selected: bool, font: f32) -> Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| {
        WidgetInfo::selected(
            WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    control_surface(
        ui,
        &response,
        rect,
        if selected { SELECTED } else { SURFACE },
    );
    if selected {
        ui.painter().hline(
            rect.left()..=(rect.right() - 8.0),
            rect.top() + 1.0,
            Stroke::new(2.0_f32, ACCENT),
        );
    }
    ui.painter_at(rect).text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        ui::label_font(font),
        TEXT,
    );
    response
}

pub(super) fn rename_label(ui: &mut Ui, name: &str) -> bool {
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

pub fn plain_button(ui: &mut Ui, size: egui::Vec2, label: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));
    control_surface(ui, &response, rect, INSET);
    paint_label(
        ui,
        rect,
        label,
        if ui.is_enabled() { TEXT } else { MUTED },
        Align2::CENTER_CENTER,
    );
    response
}

pub(super) fn button_surface(ui: &Ui, response: &Response, rect: Rect, selected: bool) {
    control_surface(
        ui,
        response,
        rect,
        if selected { SELECTED_TILE } else { RAISED },
    );
    if selected {
        underline(ui, rect);
    }
}

fn underline(ui: &Ui, rect: Rect) {
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 1.0,
        Stroke::new(2.0_f32, ACCENT),
    );
}

fn control_surface(ui: &Ui, response: &Response, rect: Rect, fill: Color32) {
    let focused = response.has_focus() || response.is_pointer_button_down_on();
    let fill = if response.hovered() && fill != SELECTED && fill != SELECTED_TILE {
        if fill == RAISED {
            SURFACE
        } else {
            RAISED
        }
    } else {
        fill
    };
    let stroke = if focused {
        Stroke::new(1.0_f32, TEXT)
    } else {
        Stroke::NONE
    };
    ui::plate(ui.painter(), rect, fill, stroke);
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

fn effect_icon(ui: &Ui, center: egui::Pos2, kind: EffectKind) {
    use std::f32::consts::PI;
    let painter = ui.painter();
    let stroke = Stroke::new(1.5_f32, TEXT);
    let p = |x, y| center + vec2(x, y);
    match kind {
        EffectKind::Static => {
            for x in [-9.0, -3.0, 3.0, 9.0] {
                painter.line_segment([p(x, -4.0), p(x, 4.0)], stroke);
            }
        }
        EffectKind::Breathing => {
            let points = [
                (-12.0, 0.0),
                (-8.0, 0.0),
                (-4.0, -5.0),
                (0.0, 5.0),
                (4.0, -5.0),
                (8.0, 0.0),
                (12.0, 0.0),
            ];
            painter.add(egui::Shape::line(
                points.map(|(x, y)| p(x, y)).to_vec(),
                stroke,
            ));
        }
        EffectKind::ColorCycle => {
            for direction in [-1.0, 1.0] {
                let points = (0..=12)
                    .map(|i| {
                        let angle = 0.3 + i as f32 / 12.0 * (PI - 0.6);
                        p(
                            direction * angle.cos() * 10.0,
                            direction * angle.sin() * 5.0,
                        )
                    })
                    .collect();
                painter.add(egui::Shape::line(points, stroke));
                painter.add(egui::Shape::line(
                    vec![
                        p(-10.0 * direction, 6.0 * direction),
                        p(-10.0 * direction, 1.0 * direction),
                        p(-5.0 * direction, 1.0 * direction),
                    ],
                    stroke,
                ));
            }
        }
        EffectKind::RainbowWave => {
            for y in [-2.0, 2.0] {
                let points = (0..=24)
                    .map(|i| {
                        let x = i as f32 - 12.0;
                        p(x, y + 2.6 * (x * PI / 9.0).sin())
                    })
                    .collect();
                painter.add(egui::Shape::line(points, stroke));
            }
        }
    }
}

fn paint_swatch(ui: &Ui, rect: Rect, color: Rgb, radius: u8) {
    ui.painter().rect(
        rect,
        radius,
        color32(color),
        Stroke::new(1.0_f32, BORDER),
        StrokeKind::Inside,
    );
}

#[cfg(test)]
mod tests {
    use super::fit_tabs;

    #[test]
    fn tabs_shrink_their_text_before_a_label_is_cut() {
        // 8 labels, 7 px per letter-ish: text width scales with the font.
        let text = |font: f32| 26.0 * font;
        // Plenty of room: full size, and the tabs fill the width exactly.
        let (font, extra) = fit_tabs(text, 8, 8.0, 700.0);
        assert_eq!(font, 15.0);
        assert!((text(font) + 8.0 * extra + 7.0 * 8.0 - 700.0).abs() < 0.01);
        // The default 520 px window (484 inside): smaller text, still at least 12 px around each label.
        let (font, extra) = fit_tabs(text, 8, 8.0, 484.0);
        assert!(font < 15.0 && extra >= 12.0, "{font} {extra}");
        // Far too narrow: smallest text, never a negative width.
        assert_eq!(fit_tabs(text, 8, 8.0, 200.0), (11.0, 4.0));
    }
}
