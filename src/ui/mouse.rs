//! "Mouse" expander on a mouse's device card: DPI levels and button bindings
//! stored in the mouse's own memory (so they work in every game and OS).

use super::{selectable_button, MUTED};
use crate::devices::logitech::settings::{self, Profile};
use eframe::egui::{self, RichText, Ui};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct State {
    busy: bool,
    loaded: Option<Profile>,
    edit: Option<Profile>,
    status: Option<String>,
}

type Shared = Arc<Mutex<State>>;

const BUTTON_NAMES: [&str; 5] = ["Left button", "Right button", "Middle button", "Back button", "Forward button"];

/// Run `job` off the UI thread; it fills in the shared state when done.
fn run(ui: &Ui, state: &Shared, job: impl FnOnce() -> (Option<Profile>, String) + Send + 'static) {
    state.lock().unwrap_or_else(|e| e.into_inner()).busy = true;
    let (state, ctx) = (state.clone(), ui.ctx().clone());
    std::thread::spawn(move || {
        let (profile, status) = job();
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        s.busy = false;
        if profile.is_some() {
            s.loaded = profile.clone();
            s.edit = profile;
        }
        s.status = Some(status);
        ctx.request_repaint();
    });
}

fn load(ui: &Ui, state: &Shared, id: &str) {
    let id = id.to_owned();
    run(ui, state, move || match settings::load(&id) {
        Ok(p) => {
            let msg = format!("Profile {} (the one the mouse is using now)", p.number);
            (Some(p), msg)
        }
        Err(e) => (None, format!("Couldn't read the mouse: {e:#}")),
    });
}

pub fn expander(ui: &mut Ui, device_id: &str) {
    if !settings::supported(device_id) {
        return;
    }
    let id = ui.id().with("mouse");
    let mut open = ui.data(|d| d.get_temp::<bool>(id).unwrap_or(false));
    let state: Shared = ui.data_mut(|d| d.get_temp_mut_or_default::<Shared>(id.with("state")).clone());
    if ui.add(selectable_button("Mouse", open)).on_hover_text("DPI and buttons").clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_temp(id, open));
        let s = state.lock().unwrap_or_else(|e| e.into_inner());
        if open && s.loaded.is_none() && !s.busy {
            drop(s);
            load(ui, &state, device_id);
        }
    }
    if !open {
        return;
    }

    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
    let busy = s.busy;
    if busy {
        ui.spinner();
    }
    if let Some(msg) = &s.status {
        ui.label(RichText::new(msg).size(12.0).color(MUTED));
    }
    let Some(edit) = s.edit.as_mut() else { return };
    let (lo, hi) = edit.dpi_range;

    ui.add_enabled_ui(!busy, |ui| {
        ui.label(RichText::new("DPI levels (0 = off)").size(12.0).color(MUTED));
        ui.horizontal_wrapped(|ui| {
            for dpi in edit.dpi.iter_mut() {
                let mut v = *dpi as u32;
                ui.add(egui::DragValue::new(&mut v).range(0..=hi as u32).speed(50))
                    .on_hover_text(format!("{lo}–{hi} DPI"));
                // Snap to the sensor's steps of 50 and its lowest value.
                let v = if v == 0 { 0 } else { (v.max(lo as u32) / 50 * 50).max(lo as u32) };
                *dpi = v as u16;
            }
        });

        ui.label(RichText::new("Buttons").size(12.0).color(MUTED));
        let actions = settings::actions();
        egui::Grid::new("mouse_buttons").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
            for (i, binding) in edit.buttons.iter_mut().enumerate() {
                let name = BUTTON_NAMES.get(i).map_or_else(|| format!("Button {}", i + 1), |n| n.to_string());
                ui.label(RichText::new(name).size(12.0));
                egui::ComboBox::from_id_salt(("mouse_button", i))
                    .width(170.0)
                    .truncate()
                    .selected_text(RichText::new(settings::label(*binding)).small())
                    .show_ui(ui, |ui| {
                        for (label, action) in &actions {
                            ui.selectable_value(binding, *action, label);
                        }
                    });
                ui.end_row();
            }
        });
    });

    let changed = s.edit != s.loaded;
    let mut save = false;
    let mut reload = false;
    ui.horizontal(|ui| {
        save = ui.add_enabled(changed && !busy, egui::Button::new("Save to mouse")).clicked();
        reload = ui.add_enabled(!busy, egui::Button::new("Reload")).clicked();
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
                let msg = format!("Saved to profile {}", p.number);
                (Some(p), msg)
            }
            Err(e) => (None, format!("Not saved: {e:#}")),
        });
    }
}
