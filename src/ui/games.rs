use super::{card, label_font, section_heading, widgets, MUTED, SELECTED};
use crate::config::{Config, GameProfile, Scene};
use crate::power::Mode;
use crate::profiles::{self, RecentGame};
use crate::shared::Handle;
use eframe::egui::{self, vec2, Align, Layout, RichText, Ui};
use std::time::{Duration, Instant};

const REFRESH: Duration = Duration::from_secs(1);
const ROW_HEIGHT: f32 = 26.0;

#[derive(Default)]
pub struct GamesPanel {
    last_refresh: Option<Instant>,
    foreground: Option<String>,
    recent: Vec<RecentGame>,
    name_edit: Option<NameEdit>,
    new_exe: String,
}

struct NameEdit {
    exe: String,
    name: String,
}

impl NameEdit {
    fn id(&self) -> egui::Id {
        egui::Id::new(("game_name_edit", &self.exe))
    }
}

impl GamesPanel {
    pub fn pause(&mut self) {
        self.last_refresh = None;
    }

    pub fn finish_name(&mut self, ctx: &egui::Context, shared: &Handle) {
        let Some(edit) = self.name_edit.take() else {
            return;
        };
        ctx.memory_mut(|memory| memory.surrender_focus(edit.id()));
        if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            return;
        }

        let name = edit.name.trim();
        let mut shared = shared.lock();
        if !name.is_empty()
            && shared
                .config
                .game_profiles
                .iter()
                .any(|profile| profile.exe == edit.exe && profile.name != name)
        {
            shared.update(|cfg| {
                if let Some(profile) = cfg.game_profiles.iter_mut().find(|p| p.exe == edit.exe) {
                    profile.name = name.to_owned();
                }
            });
        }
    }

    pub fn show(&mut self, ui: &mut Ui, cfg: &Config, shared: &Handle) {
        if self
            .last_refresh
            .is_none_or(|when| when.elapsed() >= REFRESH)
        {
            self.foreground = profiles::foreground();
            self.recent = profiles::recent();
            self.last_refresh = Some(Instant::now());
        }
        if let Some(when) = self.last_refresh {
            ui.ctx()
                .request_repaint_after(REFRESH.saturating_sub(when.elapsed()));
        }

        section_heading(ui, "Profiles");
        for profile in &cfg.game_profiles {
            ui.push_id(&profile.exe, |ui| {
                self.profile(ui, profile, &cfg.scenes, shared);
            });
        }
        self.add_by_name(ui, cfg, shared);

        ui.add_space(12.0);
        section_heading(ui, "Recent games");
        let mut empty = true;
        for game in &self.recent {
            if cfg
                .game_profiles
                .iter()
                .any(|profile| profile.exe == game.exe)
            {
                continue;
            }
            empty = false;
            ui.push_id(&game.exe, |ui| {
                card().show(ui, |ui| {
                    // A bare right-to-left layout here would claim the page's whole height.
                    ui.allocate_ui_with_layout(vec2(ui.available_width(), ROW_HEIGHT), Layout::right_to_left(Align::Center), |ui| {
                        if widgets::plain_button(ui, vec2(80.0, ROW_HEIGHT), "+ Profile").clicked()
                        {
                            add_profile(shared, game.exe.clone());
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&game.name).font(super::semibold(15.0)),
                                )
                                .truncate(),
                            );
                        });
                    });
                });
            });
        }
        if empty {
            ui.label(RichText::new("Play a game and it shows up here.").color(MUTED));
        }
    }

    fn profile(&mut self, ui: &mut Ui, profile: &GameProfile, scenes: &[Scene], shared: &Handle) {
        let playing = self.foreground.as_deref() == Some(profile.exe.as_str());
        let name = if profile.name.is_empty() {
            profiles::display_name(&profile.exe)
        } else {
            profile.name.clone()
        };
        let mut remove = false;
        let mut rename = false;
        let mut finish_name = false;
        let mut choices = profile.clone();

        card().show(ui, |ui| {
            ui.allocate_ui_with_layout(vec2(ui.available_width(), ROW_HEIGHT), Layout::right_to_left(Align::Center), |ui| {
                remove = widgets::plain_button(ui, vec2(26.0, ROW_HEIGHT), "×")
                    .on_hover_text("Remove profile")
                    .clicked();
                if playing {
                    egui::Frame::new()
                        .fill(SELECTED)
                        .corner_radius(2)
                        .inner_margin(egui::Margin::symmetric(6, 2))
                        .show(ui, |ui| {
                            ui.label(RichText::new("Playing").font(label_font(12.0)));
                        });
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    if let Some(edit) = self.name_edit.as_mut().filter(|e| e.exe == profile.exe) {
                        let id = edit.id();
                        let response = ui.add_sized(
                            vec2(ui.available_width(), ROW_HEIGHT),
                            egui::TextEdit::singleline(&mut edit.name).id(id),
                        );
                        finish_name = response.lost_focus()
                            || response.clicked_elsewhere()
                            || ui.input(|input| {
                                input.key_pressed(egui::Key::Escape)
                                    || input.key_pressed(egui::Key::Enter)
                            });
                    } else {
                        rename = widgets::rename_label(ui, &name);
                    }
                });
            });
            ui.horizontal_top(|ui| {
                // Only choices this PC can act on. macOS needs a password for
                // each power change, so profiles don't switch it there.
                let caps = crate::platform::caps();
                let power = caps.power && !cfg!(target_os = "macos");
                let width = widgets::column_width(ui, 1 + power as usize + caps.overlay as usize);
                let selected_scene = profile.scene.as_deref().unwrap_or("Normal");
                picker(ui, width, "Lighting", selected_scene, |ui| {
                    ui.selectable_value(&mut choices.scene, None, "Normal");
                    for scene in scenes {
                        ui.selectable_value(
                            &mut choices.scene,
                            Some(scene.name.clone()),
                            &scene.name,
                        );
                    }
                });
                if power {
                    picker(
                        ui,
                        width,
                        "Power",
                        profile.power.map_or("Normal", power_label),
                        |ui| {
                            ui.selectable_value(&mut choices.power, None, "Normal");
                            for mode in Mode::ALL {
                                ui.selectable_value(&mut choices.power, Some(mode), power_label(mode));
                            }
                        },
                    );
                }
                if caps.overlay {
                    picker(ui, width, "Overlay", overlay_label(profile.overlay), |ui| {
                        for value in [None, Some(true), Some(false)] {
                            ui.selectable_value(&mut choices.overlay, value, overlay_label(value));
                        }
                    });
                }
            });
        });

        if remove || choices != *profile {
            shared.lock().update(|cfg| {
                if remove {
                    cfg.game_profiles.retain(|p| p.exe != profile.exe);
                } else if let Some(saved) =
                    cfg.game_profiles.iter_mut().find(|p| p.exe == profile.exe)
                {
                    saved.scene = choices.scene;
                    saved.power = choices.power;
                    saved.overlay = choices.overlay;
                }
            });
        }
        if finish_name || rename {
            self.finish_name(ui.ctx(), shared);
            ui.ctx().request_repaint();
        }
        if rename {
            let edit = NameEdit {
                exe: profile.exe.clone(),
                name,
            };
            ui.memory_mut(|memory| memory.request_focus(edit.id()));
            self.name_edit = Some(edit);
        }
    }

    fn add_by_name(&mut self, ui: &mut Ui, cfg: &Config, shared: &Handle) {
        ui.horizontal(|ui| {
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.new_exe)
                    .hint_text(if cfg!(windows) { "game.exe" } else { "game" })
                    .desired_width(132.0),
            );
            let exe = self.new_exe.trim().to_lowercase();
            // Windows matches "game.exe"; Linux and macOS match the program's file name.
            let stem = if cfg!(windows) { exe.strip_suffix(".exe") } else { Some(exe.as_str()) };
            let valid = stem.is_some_and(|stem| !stem.trim().is_empty())
                && !exe.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
                && !exe.chars().any(char::is_control)
                && !cfg.game_profiles.iter().any(|p| p.exe == exe);
            let add = ui.add_enabled(valid, egui::Button::new("+ Add by name"));
            if add.clicked()
                || (valid && field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
            {
                add_profile(shared, exe);
                self.new_exe.clear();
            }
        });
    }
}

fn add_profile(shared: &Handle, exe: String) {
    let mut shared = shared.lock();
    if !shared.config.game_profiles.iter().any(|p| p.exe == exe) {
        shared.update(|cfg| {
            cfg.game_profiles.push(GameProfile {
                name: profiles::display_name(&exe),
                exe,
                ..GameProfile::default()
            });
        });
    }
}

fn picker(ui: &mut Ui, width: f32, label: &str, selected: &str, options: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.label(RichText::new(label).font(label_font(12.0)).color(MUTED));
        egui::ComboBox::from_id_salt(label)
            .width(width)
            .truncate()
            .selected_text(selected)
            .show_ui(ui, options)
            .response
            .on_hover_text(selected);
    });
}

fn power_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Saver => "Saver",
        _ => mode.label(),
    }
}

fn overlay_label(value: Option<bool>) -> &'static str {
    match value {
        None => "Normal",
        Some(true) => "Show",
        Some(false) => "Hide",
    }
}
