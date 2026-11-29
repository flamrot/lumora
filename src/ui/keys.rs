use super::{selectable_button, widgets, CONTROL_RADIUS, INSET, MUTED, TEXT};
use crate::devices::{Led, LedLayout, Rgb};
use eframe::egui::{
    pos2, vec2, Align2, Color32, Event, Id, PointerButton, Pos2, Rect, Sense, Stroke, StrokeKind,
    Ui,
};
use std::collections::BTreeMap;

pub type KeyColors = BTreeMap<String, Rgb>;

const PRESETS: &[(&str, &[&str])] = &[
    ("WASD", &["W", "A", "S", "D"]),
    ("Arrows", &["Up", "Down", "Left", "Right"]),
    (
        "Numbers",
        &["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"],
    ),
];

#[derive(Clone, Copy)]
struct Brush {
    color: Rgb,
    erase: bool,
}

#[derive(Clone, Copy)]
struct StrokePoint {
    button: PointerButton,
    pos: Pos2,
}

pub fn expander(
    ui: &mut Ui,
    layout: &LedLayout,
    painted: Option<&KeyColors>,
    initial_color: Rgb,
    scene_color: impl Fn(usize, &Led) -> Rgb,
) -> Option<KeyColors> {
    if layout.leds.is_empty() || !layout.aspect.is_finite() || layout.aspect <= 0.0 {
        return None;
    }
    let id = ui.id().with("keys");
    let mut open = ui.data(|data| data.get_temp::<bool>(id).unwrap_or(false));
    if ui.add(selectable_button("Keys", open)).clicked() {
        open = !open;
        ui.data_mut(|data| data.insert_temp(id, open));
    }
    if !open {
        return None;
    }

    let brush_id = id.with("brush");
    let mut brush = ui.data(|data| data.get_temp(brush_id)).unwrap_or(Brush {
        color: initial_color,
        erase: false,
    });
    let mut edits = Edits {
        painted,
        changed: None,
    };
    ui.horizontal_wrapped(|ui| {
        if let Some(color) = widgets::colour_button(ui, brush.color) {
            brush.color = color;
            brush.erase = false;
        }
        if ui.add(selectable_button("Eraser", brush.erase)).clicked() {
            brush.erase = !brush.erase;
        }
    });
    if let Some(color) = widgets::presets(ui, Some(brush.color)) {
        brush.color = color;
        brush.erase = false;
    }
    ui.data_mut(|data| data.insert_temp(brush_id, brush));

    ui.horizontal_wrapped(|ui| {
        for &(label, names) in PRESETS {
            let matches = |led: &&Led| names.iter().any(|name| led.name.eq_ignore_ascii_case(name));
            let mut group = layout.leds.iter().filter(matches).peekable();
            if ui
                .add_enabled(group.peek().is_some(), selectable_button(label, false))
                .clicked()
            {
                for led in group {
                    edits.set(&led.name, Some(brush.color));
                }
            }
        }
        let can_clear = edits.colors().is_some_and(|colors| !colors.is_empty());
        if ui
            .add_enabled(can_clear, selectable_button("Clear", false))
            .clicked()
        {
            edits.changed = Some(KeyColors::new());
        }
    });

    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, width / layout.aspect), Sense::hover());
    let clip = rect.intersect(ui.clip_rect());
    if clip.is_positive() {
        let caps: Vec<_> = layout.leds.iter().map(|led| cap_rect(rect, led)).collect();
        paint_stroke(
            ui,
            id.with("stroke"),
            clip,
            &caps,
            layout,
            brush,
            &mut edits,
        );
        let painter = ui.painter_at(rect);
        for (index, (led, cap)) in layout.leds.iter().zip(caps).enumerate() {
            if !clip.intersects(cap) {
                continue;
            }
            let response = ui.interact(cap, id.with(index), Sense::hover());
            let hovered = response.hovered();
            response.on_hover_text(&led.name);
            let fill = edits.get(&led.name).map_or_else(
                || widgets::color32(scene_color(index, led)).gamma_multiply(0.38),
                widgets::color32,
            );
            let outline = if hovered {
                TEXT
            } else {
                MUTED.gamma_multiply(0.45)
            };
            painter.rect(
                cap,
                CONTROL_RADIUS,
                fill,
                Stroke::new(1.0_f32, outline),
                StrokeKind::Inside,
            );

            let luminance =
                fill.r() as f32 * 0.299 + fill.g() as f32 * 0.587 + fill.b() as f32 * 0.114;
            let text = if luminance > 135.0 {
                INSET
            } else {
                Color32::WHITE
            };
            let font = super::semibold((cap.height() * 0.55).clamp(8.0, 11.0));
            let legend = painter.layout_no_wrap(led.name.clone(), font, text);
            if legend.size().x + 3.0 <= cap.width() && legend.size().y <= cap.height() {
                painter.galley(
                    Align2::CENTER_CENTER
                        .align_size_within_rect(legend.size(), cap)
                        .min,
                    legend,
                    text,
                );
            }
        }
    } else {
        ui.data_mut(|data| data.remove::<StrokePoint>(id.with("stroke")));
    }
    edits.changed
}

fn cap_rect(layout: Rect, led: &Led) -> Rect {
    let size = vec2(layout.width() * led.w, layout.height() * led.h);
    let min = pos2(
        layout.left() + layout.width() * led.x,
        layout.top() + layout.height() * led.y,
    );
    Rect::from_min_size(min, size).shrink(1.0_f32.min(size.min_elem() * 0.15))
}

fn paint_stroke(
    ui: &Ui,
    id: Id,
    clip: Rect,
    caps: &[Rect],
    layout: &LedLayout,
    brush: Brush,
    edits: &mut Edits<'_>,
) {
    let mut stroke = ui.data_mut(|data| {
        let point = data.get_temp::<StrokePoint>(id);
        data.remove::<StrokePoint>(id);
        point
    });
    let mut apply = |from: StrokePoint, to: Pos2| {
        let color = (!brush.erase && from.button == PointerButton::Primary).then_some(brush.color);
        let bounds = Rect::from_two_pos(from.pos, to);
        let direction = (to - from.pos).normalized();
        for (cap, led) in caps.iter().zip(&layout.leds) {
            let visible = cap.intersect(clip);
            if visible.is_positive()
                && visible.intersects(bounds)
                && (from.pos == to
                    || (visible.intersects_ray(from.pos, direction)
                        && visible.intersects_ray(to, -direction)))
            {
                edits.set(&led.name, color);
            }
        }
    };
    // Process the path in order, including presses and releases in the same frame.
    for event in ui.input(|input| input.events.clone()) {
        match event {
            Event::PointerButton {
                pos,
                button,
                pressed: true,
                ..
            } if ui.is_enabled()
                && stroke.is_none()
                && clip.contains(pos)
                && matches!(button, PointerButton::Primary | PointerButton::Secondary)
                && ui.ctx().layer_id_at(pos) == Some(ui.layer_id()) =>
            {
                let start = StrokePoint { button, pos };
                apply(start, pos);
                stroke = Some(start);
            }
            Event::PointerMoved(pos) => {
                if let Some(point) = &mut stroke {
                    apply(*point, pos);
                    point.pos = pos;
                }
            }
            Event::PointerButton {
                pos,
                button,
                pressed: false,
                ..
            } if stroke.is_some_and(|point| point.button == button) => {
                if let Some(point) = stroke.take() {
                    apply(point, pos);
                }
            }
            Event::PointerGone => stroke = None,
            _ => {}
        }
    }
    if let Some(point) =
        stroke.filter(|point| ui.input(|input| input.pointer.button_down(point.button)))
    {
        ui.data_mut(|data| data.insert_temp(id, point));
    }
}

struct Edits<'a> {
    painted: Option<&'a KeyColors>,
    changed: Option<KeyColors>,
}

impl Edits<'_> {
    fn colors(&self) -> Option<&KeyColors> {
        self.changed.as_ref().or(self.painted)
    }

    fn get(&self, name: &str) -> Option<Rgb> {
        self.colors().and_then(|colors| colors.get(name).copied())
    }

    fn set(&mut self, name: &str, color: Option<Rgb>) {
        if self.get(name) == color {
            return;
        }
        let colors = self
            .changed
            .get_or_insert_with(|| self.painted.cloned().unwrap_or_default());
        if let Some(color) = color {
            colors.insert(name.to_owned(), color);
        } else {
            colors.remove(name);
        }
    }
}

#[cfg(debug_assertions)]
pub struct FakeKeyboard {
    layout: Option<LedLayout>,
    painted: KeyColors,
}

#[cfg(debug_assertions)]
impl FakeKeyboard {
    pub fn new() -> Self {
        let layout = (std::env::var("LUMORA_FAKE_KEYBOARD").as_deref() == Ok("1")).then(|| {
            LedLayout::from_rects(
                crate::devices::key_layout::ANSI
                    .iter()
                    .map(|&(name, _, x, y, w)| (name.to_owned(), x, y, w, 1.0, 0))
                    .collect(),
            )
        });
        Self {
            layout,
            painted: KeyColors::new(),
        }
    }

    pub fn show(&mut self, ui: &mut Ui, initial_color: Rgb) {
        let Some(layout) = &self.layout else { return };
        ui.push_id("fake:keyboard", |ui| {
            super::card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(
                    eframe::egui::RichText::new("ANSI keyboard (test)").font(super::semibold(14.0)),
                );
                if let Some(painted) =
                    expander(ui, layout, Some(&self.painted), initial_color, |_, _| {
                        Rgb::new(91, 108, 141)
                    })
                {
                    self.painted = painted;
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{CentralPanel, Context, Modifiers, RawInput};

    #[test]
    fn fast_pointer_stroke_paints_crossed_keys_and_right_click_erases() {
        let ctx = Context::default();
        let layout = LedLayout::from_rects(
            ["A", "S", "D"]
                .into_iter()
                .enumerate()
                .map(|(i, name)| (name.to_owned(), i as f32, 0.0, 1.0, 1.0, 0))
                .collect(),
        );
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(60.0, 20.0));
        let caps: Vec<_> = layout.leds.iter().map(|led| cap_rect(rect, led)).collect();
        let brush = Brush {
            color: Rgb::new(255, 0, 0),
            erase: false,
        };
        let mut painted = KeyColors::new();
        let mut run = |events| {
            let _ = ctx.run(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| {
                        let mut edits = Edits {
                            painted: Some(&painted),
                            changed: None,
                        };
                        paint_stroke(
                            ui,
                            Id::new("test stroke"),
                            rect,
                            &caps,
                            &layout,
                            brush,
                            &mut edits,
                        );
                        if let Some(changed) = edits.changed {
                            painted = changed;
                        }
                    });
                },
            );
            painted.clone()
        };
        let mouse = |pos, button, pressed| Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let [a, s, d] = [caps[0].center(), caps[1].center(), caps[2].center()];
        run(vec![]);
        assert_eq!(
            run(vec![
                mouse(a, PointerButton::Primary, true),
                Event::PointerMoved(d),
                mouse(d, PointerButton::Primary, false),
            ])
            .len(),
            3
        );
        let erased = run(vec![
            mouse(s, PointerButton::Secondary, true),
            mouse(s, PointerButton::Secondary, false),
        ]);
        assert_eq!(erased.len(), 2);
        assert!(!erased.contains_key("S"));
    }
}
