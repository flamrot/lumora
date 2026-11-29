use super::{selectable_button, widgets, ERROR, MUTED};
use crate::config::{Config, Scene};
use crate::devices::Rgb;
use crate::effects::EffectKind;
use crate::shared::Handle;
use crate::worker::DeviceMeta;
use eframe::egui::{
    self, popup::PopupCloseBehavior, vec2, Align, Button, Layout, RichText, TextEdit, Ui,
    WidgetInfo, WidgetType,
};

#[derive(Default)]
pub struct ScenesPanel {
    edit: Option<Edit>,
}

enum Edit {
    Save(String),
    Rename { old: String, name: String },
    Replace(String),
    Delete(String),
}

impl ScenesPanel {
    pub fn show(&mut self, ui: &mut Ui, cfg: &mut Config, shared: &Handle, devices: &[DeviceMeta]) {
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 7.0);
            ui.spacing_mut().interact_size.y = 24.0;
            ui.spacing_mut().button_padding.y = 2.0;
            let focus_editor = chips(ui, cfg, shared, devices, &mut self.edit);
            if self.edit.is_some() {
                self.editor(ui, cfg, shared);
            }
            gaming(ui, cfg, shared);
            if focus_editor {
                let id = name_id(ui);
                egui::text_edit::TextEditState::default().store(ui.ctx(), id);
                ui.memory_mut(|memory| memory.request_focus(id));
            }
        });
    }

    fn editor(&mut self, ui: &mut Ui, cfg: &mut Config, shared: &Handle) {
        let Some(mut edit) = self.edit.take() else {
            return;
        };
        let (submit, cancel) = match &mut edit {
            Edit::Save(name) => name_input(ui, "Save current as scene", name, "Save", |_| false),
            Edit::Rename { old, name } => name_input(ui, "Rename scene", name, "Rename", |name| {
                name != old && cfg.scene(name).is_some()
            }),
            Edit::Replace(name) => confirm(
                ui,
                format!("Replace ‘{name}’ with your current lighting?"),
                "Replace",
            ),
            Edit::Delete(name) => confirm(ui, format!("Delete ‘{name}’?"), "Delete"),
        };
        if cancel {
            return;
        }
        if !submit {
            self.edit = Some(edit);
            return;
        }

        let mut state = shared.lock();
        match edit {
            Edit::Save(name) if state.config.scene(name.trim()).is_some() => {
                self.edit = Some(Edit::Replace(name.trim().to_owned()));
                return;
            }
            Edit::Save(name) | Edit::Replace(name) => state.update(|cfg| cfg.save_scene(&name)),
            Edit::Rename { old, name } => {
                if name.trim() != old && state.config.scene(name.trim()).is_some() {
                    self.edit = Some(Edit::Rename { old, name });
                    return;
                }
                state.update(|cfg| {
                    cfg.rename_scene(&old, &name);
                });
            }
            Edit::Delete(name) => state.update(|cfg| cfg.delete_scene(&name)),
        }
        *cfg = state.config.clone();
    }
}

fn name_id(ui: &Ui) -> egui::Id {
    ui.make_persistent_id("scene_name")
}

fn name_input(
    ui: &mut Ui,
    title: &str,
    name: &mut String,
    action: &str,
    is_taken: impl Fn(&str) -> bool,
) -> (bool, bool) {
    let id = name_id(ui);
    let (submit, cancel, taken) = ui
        .horizontal_wrapped(|ui| {
            let label = ui.label(title);
            let input = ui
                .add(
                    TextEdit::singleline(name)
                        .id(id)
                        .desired_width(160.0)
                        .hint_text("Scene name"),
                )
                .labelled_by(label.id);
            let enter = input.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let taken = is_taken(name.trim());
            let valid = !name.trim().is_empty() && !taken;
            let clicked = ui.add_enabled(valid, Button::new(action)).clicked();
            (
                valid && (clicked || enter),
                ui.button("Cancel").clicked(),
                taken,
            )
        })
        .inner;
    if taken {
        ui.label(RichText::new("That name is already in use.").color(ERROR));
    }
    (submit, cancel)
}

fn confirm(ui: &mut Ui, question: String, action: &str) -> (bool, bool) {
    ui.add(egui::Label::new(question).wrap());
    ui.horizontal(|ui| (ui.button(action).clicked(), ui.button("Cancel").clicked()))
        .inner
}

fn chips(
    ui: &mut Ui,
    cfg: &mut Config,
    shared: &Handle,
    devices: &[DeviceMeta],
    edit: &mut Option<Edit>,
) -> bool {
    let current = cfg.current_scene();
    let mut apply = None;
    let mut focus_editor = false;
    super::section_strip(ui, "Scenes", |ui| {
        let save = ui.add_enabled(edit.is_none(), Button::new("+").min_size(vec2(26.0, 22.0)));
        save.widget_info(|| {
            WidgetInfo::labeled(WidgetType::Button, save.enabled(), "Save current as scene")
        });
        if save.on_hover_text("Save current as scene").clicked() {
            *edit = Some(Edit::Save(String::new()));
            focus_editor = true;
        }
    });
    let columns = widgets::fit_columns(ui, 65.0, 5);
    let width = widgets::column_width(ui, columns);
    for row in cfg.scenes.chunks(columns) {
        ui.horizontal(|ui| {
            for scene in row {
                let (chip, options) = widgets::scene_chip(
                    ui,
                    width,
                    &scene.name,
                    current == Some(&scene.name),
                    &preview(scene, devices),
                );
                if chip.clicked() {
                    apply = Some(scene.name.as_str());
                }
                if let Some(action) = scene_menu(ui, chip, options, &scene.name) {
                    focus_editor = matches!(action, Edit::Rename { .. });
                    *edit = Some(action);
                }
            }
        });
    }
    if let Some(updated) = apply_scene(shared, apply) {
        *cfg = updated;
    }
    focus_editor
}

fn scene_menu(ui: &Ui, chip: egui::Response, options: egui::Response, name: &str) -> Option<Edit> {
    let options_clicked = options.clicked();
    let response = chip.union(options);
    let popup_id = response.id.with("menu");
    if options_clicked || response.secondary_clicked() {
        ui.memory_mut(|memory| memory.toggle_popup(popup_id));
    }

    let action = egui::popup::popup_below_widget(
        ui,
        popup_id,
        &response,
        PopupCloseBehavior::CloseOnClickOutside,
        |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            if ui.button("Rename").clicked() {
                Some(Edit::Rename {
                    old: name.to_owned(),
                    name: name.to_owned(),
                })
            } else if ui.button("Replace with current…").clicked() {
                Some(Edit::Replace(name.to_owned()))
            } else if ui.button("Delete…").clicked() {
                Some(Edit::Delete(name.to_owned()))
            } else {
                None
            }
        },
    )
    .flatten();
    if action.is_some() {
        ui.memory_mut(|memory| memory.close_popup());
    }
    action
}

pub fn pick(ui: &mut Ui, cfg: &mut Config, shared: &Handle, devices: &[DeviceMeta]) {
    let columns = widgets::fit_columns(ui, 160.0, 2);
    let width = widgets::column_width(ui, columns);
    let current = cfg.current_scene();
    let mut apply = None;
    if cfg.scenes.is_empty() {
        ui.label(RichText::new("No saved scenes. You can save a look in Lighting.").color(MUTED));
    }
    for row in cfg.scenes.chunks(columns) {
        ui.horizontal(|ui| {
            for scene in row {
                let width = if row.len() == 1 {
                    ui.available_width()
                } else {
                    width
                };
                if ui
                    .push_id(&scene.name, |ui| {
                        widgets::scene_tile(
                            ui,
                            width,
                            &scene.name,
                            current == Some(&scene.name),
                            &preview(scene, devices),
                        )
                        .clicked()
                    })
                    .inner
                {
                    apply = Some(scene.name.as_str());
                }
            }
        });
    }
    if let Some(updated) = apply_scene(shared, apply) {
        *cfg = updated;
    }
    gaming(ui, cfg, shared);
}

fn apply_scene(shared: &Handle, name: Option<&str>) -> Option<Config> {
    let name = name?;
    let mut state = shared.lock();
    state.update(|cfg| {
        cfg.apply_scene(name);
    });
    Some(state.config.clone())
}

fn preview(scene: &Scene, devices: &[DeviceMeta]) -> Vec<Rgb> {
    let effect = scene.effect;
    if !scene.sync_all {
        let colors: Vec<_> = devices
            .iter()
            .flat_map(|device| {
                (0..device.zones.len()).map(move |zone| scene.zone_color(&device.id, zone))
            })
            .take(6)
            .collect();
        if !colors.is_empty() {
            return colors;
        }
        let mut saved: Vec<_> = scene.devices.iter().collect();
        saved.sort_unstable_by_key(|(id, _)| *id);
        let colors: Vec<_> = saved
            .into_iter()
            .flat_map(|(_, colors)| colors.iter().copied())
            .take(6)
            .collect();
        return if colors.is_empty() {
            vec![effect.color]
        } else {
            colors
        };
    }

    match effect.kind {
        EffectKind::RainbowWave | EffectKind::ColorCycle => (0..=6)
            .map(|i| {
                let phase = i as f32 / 6.0;
                let time = if effect.kind == EffectKind::ColorCycle {
                    phase * 10.0 / effect.speed.clamp(0.05, 5.0)
                } else {
                    0.0
                };
                effect.color_at(time, phase)
            })
            .collect(),
        EffectKind::Breathing => vec![effect.color_at(2.0 / effect.speed.clamp(0.05, 5.0), 0.0)],
        EffectKind::Static => vec![effect.color_at(0.0, 0.0)],
    }
}

#[derive(PartialEq, Eq)]
enum Gaming {
    Keep,
    Off,
    Scene(String),
}

fn gaming(ui: &mut Ui, cfg: &mut Config, shared: &Handle) {
    ui.horizontal(|ui| {
        let label = ui
            .label(RichText::new("In games").color(MUTED))
            .on_hover_text("While a game is fullscreen");
        gaming_selector(ui, cfg, shared, label.id);
    });
}

fn gaming_selector(ui: &mut Ui, cfg: &mut Config, shared: &Handle, label: egui::Id) {
    let current = if cfg.lights_off_in_games {
        Gaming::Off
    } else if let Some(scene) = cfg.game_scene() {
        Gaming::Scene(scene.name.clone())
    } else {
        Gaming::Keep
    };
    let selected_text = match &current {
        Gaming::Keep => "Keep my lighting".into(),
        Gaming::Off => "Lights off".into(),
        Gaming::Scene(name) => format!("Scene: {name}"),
    };
    let mut choice = None;
    let width = ui.available_width().min(176.0);
    let size = vec2(width, ui.spacing().interact_size.y);
    ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| {
        egui::ComboBox::from_id_salt("gaming_lighting")
            .width(width)
            .truncate()
            .selected_text(&selected_text)
            .show_ui(ui, |ui| {
                let mut option = |label: &str, value| {
                    if ui
                        .add(selectable_button(label, value == current).truncate())
                        .on_hover_text(label)
                        .clicked()
                    {
                        choice = Some(value);
                    }
                };
                option("Keep my lighting", Gaming::Keep);
                option("Lights off", Gaming::Off);
                for scene in &cfg.scenes {
                    option(
                        &format!("Scene: {}", scene.name),
                        Gaming::Scene(scene.name.clone()),
                    );
                }
            })
            .response
            .labelled_by(label)
            .on_hover_text(selected_text);
    });

    if let Some(choice) = choice.filter(|choice| *choice != current) {
        let mut state = shared.lock();
        state.update(|cfg| {
            cfg.lights_off_in_games = choice == Gaming::Off;
            match choice {
                Gaming::Keep => cfg.game_scene = None,
                Gaming::Scene(name) => cfg.game_scene = Some(name),
                // The tray switch can turn the chosen scene back on.
                Gaming::Off => {}
            }
        });
        *cfg = state.config.clone();
    }
}
