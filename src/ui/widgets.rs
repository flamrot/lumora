use super::{ACCENT, BORDER, INSET, MUTED, SELECTED, SURFACE, TEXT};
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

fn color32(color: Rgb) -> Color32 {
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
    label: &str,
    selected: bool,
    colors: &[Rgb],
) -> (Response, Response) {
    let text_width = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(12.0), TEXT)
        .size()
        .x
        .ceil();
    let (_, rect) = ui.allocate_space(vec2((text_width + 40.0).min(150.0), 24.0));
    let split = rect.right() - 16.0;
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
        button_surface(ui, surface_response, rect, selected);
        let swatch =
            Rect::from_center_size(pos2(rect.left() + 13.0, rect.center().y), vec2(12.0, 10.0));
        scene_swatch(ui, swatch, colors, 3);
        let text_rect = Rect::from_min_max(
            pos2(swatch.right() + 5.0, rect.top()),
            apply_rect.right_bottom(),
        );
        paint_label(ui, text_rect, label, TEXT, Align2::LEFT_CENTER);
        if apply.hovered() || options.hovered() || apply.has_focus() || options.has_focus() {
            let color = if options.hovered() || options.has_focus() {
                ACCENT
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
        paint_label_sized(
            ui,
            label_rect,
            label,
            if selected { ACCENT } else { TEXT },
            Align2::LEFT_CENTER,
            16.0,
        );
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
            ui.painter().rect_filled(rect, 6, INSET);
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
    let min_width = label_width(ui, EffectKind::ALL.map(EffectKind::label)) + 16.0;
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
                let (rect, response) = ui.allocate_exact_size(vec2(width, 55.0), Sense::click());
                response.widget_info(|| {
                    WidgetInfo::selected(
                        WidgetType::RadioButton,
                        ui.is_enabled(),
                        selected,
                        kind.label(),
                    )
                });
                button_surface(ui, &response, rect, selected);
                let color = Rgb::new(ACCENT.r(), ACCENT.g(), ACCENT.b());
                let effect = Effect {
                    kind,
                    color,
                    ..Effect::default()
                };
                for bar in 0..5 {
                    let x = rect.center().x + (bar as f32 - 2.0) * 6.0;
                    let position = bar as f32 / 5.0;
                    let sample_time = match kind {
                        EffectKind::Static | EffectKind::RainbowWave => 0.0,
                        EffectKind::Breathing => bar as f32 * 0.65 + 0.5,
                        EffectKind::ColorCycle => bar as f32 * 0.9 + 4.0,
                    };
                    let height = if kind == EffectKind::Breathing {
                        [4.0, 8.0, 13.0, 8.0, 4.0][bar]
                    } else {
                        8.0
                    };
                    let bar_rect =
                        Rect::from_center_size(pos2(x, rect.top() + 17.0), vec2(4.0, height));
                    ui.painter().rect_filled(
                        bar_rect,
                        2,
                        color32(effect.color_at(sample_time, position)),
                    );
                }
                let label_rect = Rect::from_min_max(
                    pos2(rect.left() + 6.0, rect.center().y),
                    rect.right_bottom() - vec2(6.0, 5.0),
                );
                paint_label(
                    ui,
                    label_rect,
                    kind.label(),
                    if selected { ACCENT } else { TEXT },
                    Align2::CENTER_CENTER,
                );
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
const COLOUR_SIZE: egui::Vec2 = vec2(78.0, 26.0);

pub fn color_controls(ui: &mut Ui, color: Rgb) -> Option<Rgb> {
    let count = PRESETS.len() as f32;
    let presets_width = count * PRESET_SIZE.x + (count - 1.0) * PRESET_GAP;
    let custom = |ui: &mut Ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            color_tile(ui, COLOUR_SIZE, "Colour", "Colour", color, true)
        })
        .inner
    };
    if ui.available_width() >= presets_width + ui.spacing().item_spacing.x + COLOUR_SIZE.x {
        ui.horizontal(|ui| {
            let preset = presets(ui, Some(color));
            custom(ui).or(preset)
        })
        .inner
    } else {
        let preset = presets(ui, Some(color));
        ui.horizontal(custom).inner.or(preset)
    }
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

pub const COLOR_TILE_INSET: f32 = 36.0;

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
        ui.painter()
            .rect_filled(rect, ui.style().noninteractive().corner_radius, INSET);
    }
    let chip = Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), vec2(16.0, 16.0));
    paint_swatch(ui, chip, color, 4);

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

pub fn label_width<'a>(ui: &Ui, labels: impl IntoIterator<Item = &'a str>) -> f32 {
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

pub(super) fn button_surface(ui: &Ui, response: &Response, rect: Rect, selected: bool) {
    let hovered = response.hovered();
    let focused = response.has_focus() || response.is_pointer_button_down_on();
    let (fill, stroke) = if selected {
        (SELECTED, ACCENT)
    } else if focused || hovered {
        (
            ui.visuals().widgets.hovered.bg_fill,
            if focused { ACCENT } else { MUTED },
        )
    } else {
        (SURFACE, BORDER)
    };
    let width: f32 = if focused { 2.0 } else { 1.0 };
    ui.painter().rect(
        rect,
        ui.style().interact(response).corner_radius,
        fill,
        Stroke::new(width, stroke),
        StrokeKind::Inside,
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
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
