//! Peripherals page: a mouse's DPI stages and button bindings, stored in the
//! mouse's own memory (so they work in every game and OS). Layout from a
//! Codex design pass: DPI stage chips, two columns of bindings, grouped
//! action menu, status and save row at the bottom.

use super::{display, label_font, plate, ACCENT, ERROR, MUTED, RAISED, TEXT};
use crate::devices::logitech::settings::{self, Profile};
use eframe::egui::{self, vec2, Align, Align2, Layout, RichText, Sense, Stroke, Ui};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct State {
    busy: bool,
    loaded: Option<Profile>,
    edit: Option<Profile>,
    /// Message and whether it's an error.
    status: Option<(String, bool)>,
}

type Shared = Arc<Mutex<State>>;

const BUTTON_NAMES: [&str; 5] = ["Left button", "Right button", "Middle button", "Back button", "Forward button"];
/// Buttons 6..11 of a G502, by where they sit (not what they're bound to).
const G502_NAMES: [&str; 6] = ["DPI shift", "DPI down", "DPI up", "G9 profile", "Wheel tilt right", "Wheel tilt left"];

fn button_name(i: usize, g502: bool) -> String {
    match (BUTTON_NAMES.get(i), g502.then(|| G502_NAMES.get(i.wrapping_sub(5))).flatten()) {
        (Some(n), _) | (None, Some(n)) => n.to_string(),
        _ => format!("Button {}", i + 1),
    }
}

/// Action menu groups, in order.
const GROUPS: [&str; 6] = ["Mouse", "DPI", "Profile", "Media", "Modifiers", "Keys"];

fn group_of(a: [u8; 4]) -> usize {
    match a {
        [0x80, 0x01, ..] | [0xFF, ..] | [0x90, 0x01 | 0x02, ..] => 0,
        [0x90, 0x03..=0x07, ..] => 1,
        [0x90, ..] => 2,
        [0x80, 0x03, ..] => 3,
        [0x80, 0x02, _, 0] => 4,
        _ => 5,
    }
}

/// Run `job` off the UI thread; it fills in the shared state when done.
fn run(ui: &Ui, state: &Shared, job: impl FnOnce() -> (Option<Profile>, String, bool) + Send + 'static) {
    state.lock().unwrap_or_else(|e| e.into_inner()).busy = true;
    let (state, ctx) = (state.clone(), ui.ctx().clone());
    std::thread::spawn(move || {
        let (profile, status, error) = job();
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        s.busy = false;
        if profile.is_some() {
            s.loaded = profile.clone();
            s.edit = profile;
        }
        s.status = Some((status, error));
        ctx.request_repaint();
    });
}

fn load(ui: &Ui, state: &Shared, id: &str) {
    let id = id.to_owned();
    run(ui, state, move || match settings::load(&id) {
        Ok(p) => (Some(p), "Loaded from the mouse".into(), false),
        Err(e) => (None, format!("Couldn't read the mouse: {e:#}"), true),
    });
}

pub use settings::supported;

fn small_label(ui: &mut Ui, text: impl Into<String>) {
    ui.label(RichText::new(text).font(label_font(12.0)).color(MUTED));
}

/// One DPI stage: an angled plate with the value; click to edit it.
fn stage_chip(ui: &mut Ui, index: usize, dpi: &mut u16, (lo, hi): (u16, u16), width: f32, start: &mut u8) {
    let (rect, response) = ui.allocate_exact_size(vec2(width, 58.0), Sense::click());
    let on = *dpi != 0;
    let starts_here = *start as usize == index;
    let value = if on { dpi.to_string() } else { "OFF".into() };
    let first = if starts_here { ", the mouse starts here" } else { "" };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("Stage {}: {value}{first}", index + 1)));
    let painter = ui.painter_at(rect);
    let edge = if response.hovered() || response.has_focus() { Stroke::new(1.0_f32, MUTED) } else { Stroke::NONE };
    plate(&painter, rect, RAISED, edge);
    if on {
        painter.hline(rect.left()..=(rect.right() - 8.0), rect.top() + 1.0, Stroke::new(2.0_f32, ACCENT));
    }
    painter.text(rect.min + vec2(9.0, 6.0), Align2::LEFT_TOP, format!("STAGE {:02}", index + 1), label_font(11.0), MUTED);
    if starts_here {
        painter.text(rect.right_top() + vec2(-9.0, 6.0), Align2::RIGHT_TOP, "START", label_font(11.0), ACCENT);
    }
    painter.text(rect.left_bottom() + vec2(9.0, -6.0), Align2::LEFT_BOTTOM, &value, display(22.0), if on { TEXT } else { MUTED });
    if on {
        painter.text(rect.right_bottom() + vec2(-9.0, -9.0), Align2::RIGHT_BOTTOM, "DPI", label_font(11.0), MUTED);
    }

    let popup = ui.make_persistent_id(("dpi_stage", index));
    if response.clicked() {
        ui.memory_mut(|m| m.toggle_popup(popup));
    }
    egui::popup_below_widget(ui, popup, &response, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
        ui.set_min_width(170.0);
        let mut v = (*dpi).max(lo) as u32;
        let drag = ui.add(egui::DragValue::new(&mut v).range(lo as u32..=hi as u32).speed(50).suffix(" DPI"));
        // Snap to the sensor's 50-DPI steps only when the user changes it.
        if drag.changed() {
            *dpi = ((v / 50 * 50).max(lo as u32)) as u16;
        }
        small_label(ui, format!("{lo}–{hi} DPI"));
        if ui.add_enabled(on && !starts_here, egui::Button::new("Start in this stage")).clicked() {
            *start = index as u8;
            ui.memory_mut(|m| m.close_popup());
        }
        let off = ui.add_enabled(on && !starts_here, egui::Button::new("Turn off"));
        if off.on_disabled_hover_text("The mouse starts in this stage").clicked() {
            *dpi = 0;
            ui.memory_mut(|m| m.close_popup());
        }
    });
}

fn rate_label(interval_ms: u8) -> String {
    format!("{} Hz", 1000 / interval_ms.max(1) as u32)
}

fn binding_row(ui: &mut Ui, index: usize, name: &str, binding: &mut [u8; 4], actions: &[(String, [u8; 4])]) {
    ui.label(RichText::new(format!("{:02}", index + 1)).font(label_font(12.0)).color(MUTED));
    ui.label(RichText::new(name).size(13.0));
    egui::ComboBox::from_id_salt(("mouse_button", index))
        .width(ui.available_width().max(120.0))
        .truncate()
        .selected_text(RichText::new(settings::label(*binding)).small())
        .show_ui(ui, |ui| {
            egui::ScrollArea::vertical().id_salt(("actions", index)).max_height(320.0).show(ui, |ui| {
                for (g, title) in GROUPS.iter().enumerate() {
                    ui.label(RichText::new(*title).font(label_font(12.0)).color(MUTED));
                    for (label, action) in actions.iter().filter(|(_, a)| group_of(*a) == g) {
                        ui.selectable_value(binding, *action, label);
                    }
                }
            });
        });
    ui.end_row();
}

pub fn panel(ui: &mut Ui, device_id: &str, device_name: &str) {
    let state: Shared = ui.data_mut(|d| d.get_temp_mut_or_default::<Shared>(ui.id().with("mouse")).clone());
    let first = {
        let s = state.lock().unwrap_or_else(|e| e.into_inner());
        s.loaded.is_none() && !s.busy && s.status.is_none()
    };
    if first {
        load(ui, &state, device_id);
    }

    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
    let busy = s.busy;
    let dirty = s.edit.is_some() && s.edit != s.loaded;

    if let Some(edit) = s.edit.as_mut() {
        let (lo, hi) = edit.dpi_range;
        small_label(ui, format!("PROFILE {}  ·  STORED ON THE MOUSE", edit.number));
        ui.add_space(4.0);
        ui.add_enabled_ui(!busy, |ui| {
            super::section_strip(ui, "DPI stages", |ui| small_label(ui, format!("{lo}–{hi} DPI")));
            super::card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let columns = super::widgets::fit_columns(ui, 105.0, edit.dpi.len());
                let width = super::widgets::column_width(ui, columns);
                for first in (0..edit.dpi.len()).step_by(columns) {
                    ui.horizontal(|ui| {
                        for i in first..(first + columns).min(edit.dpi.len()) {
                            stage_chip(ui, i, &mut edit.dpi[i], (lo, hi), width, &mut edit.start_stage);
                        }
                    });
                }
                ui.horizontal(|ui| {
                    small_label(ui, "Click a stage to change it");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        egui::ComboBox::from_id_salt("report_rate")
                            .selected_text(rate_label(edit.interval_ms))
                            .show_ui(ui, |ui| {
                                for &ms in &edit.intervals {
                                    ui.selectable_value(&mut edit.interval_ms, ms, rate_label(ms));
                                }
                            });
                        small_label(ui, "POLLING RATE");
                    });
                });
            });

            ui.add_space(8.0);
            super::section_heading(ui, "Button bindings");
            super::card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let actions = settings::actions();
                let g502 = device_name.contains("G502");
                let two = ui.available_width() >= 2.0 * 300.0;
                let half = if two { edit.buttons.len().div_ceil(2) } else { edit.buttons.len() };
                let (left, right) = edit.buttons.split_at_mut(half);
                let column = |ui: &mut Ui, start: usize, buttons: &mut [[u8; 4]]| {
                    egui::Grid::new(("mouse_buttons", start)).num_columns(3).spacing([8.0, 8.0]).show(ui, |ui| {
                        for (k, binding) in buttons.iter_mut().enumerate() {
                            binding_row(ui, start + k, &button_name(start + k, g502), binding, &actions);
                        }
                    });
                };
                if two {
                    ui.columns(2, |cols| {
                        column(&mut cols[0], 0, left);
                        column(&mut cols[1], half, right);
                    });
                } else {
                    column(ui, 0, left);
                }
            });
        });
        ui.add_space(8.0);
    }

    // Status and actions.
    let mut save = false;
    let mut reload = false;
    ui.horizontal(|ui| {
        if busy {
            ui.spinner();
        }
        let (text, error) = match (&s.status, busy, dirty) {
            (_, true, _) => ("Talking to the mouse…".to_string(), false),
            (_, _, true) => ("Unsaved changes".to_string(), false),
            (Some((m, e)), ..) => (m.clone(), *e),
            _ => (String::new(), false),
        };
        ui.label(RichText::new(text).size(12.0).color(if error { ERROR } else { MUTED }));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            save = ui.add_enabled(dirty && !busy, egui::Button::new("Save to mouse")).clicked();
            let label = if dirty { "Discard & reload" } else { "Reload" };
            reload = ui.add_enabled(!busy, egui::Button::new(label)).clicked();
        });
    });
    let edit = s.edit.clone();
    drop(s);
    if reload {
        load(ui, &state, device_id);
    }
    if let (true, Some(p)) = (save, edit) {
        let id = device_id.to_owned();
        run(ui, &state, move || match settings::save(&id, &p) {
            Ok(()) => {
                // Reloading the profile brought back its own lighting: put Lumora's back.
                crate::worker::resend(&id);
                let msg = format!("Saved to profile {}", p.number);
                (Some(p), msg, false)
            }
            Err(e) => (None, format!("Not saved: {e:#}"), true),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_groups_and_g502_names() {
        assert_eq!(group_of([0x90, 0x07, 0xFF, 0xFF]), 1);
        assert_eq!(group_of([0x80, 0x02, 0x00, 0x04]), 5);
        assert_eq!(group_of([0x80, 0x02, 0x01, 0x00]), 4);
        assert_eq!(button_name(5, true), "DPI shift");
        assert_eq!(button_name(10, true), "Wheel tilt left");
        assert_eq!(button_name(5, false), "Button 6");
        assert_eq!(button_name(0, true), "Left button");
        assert_eq!(rate_label(1), "1000 Hz");
        assert_eq!(rate_label(8), "125 Hz");
    }
}
