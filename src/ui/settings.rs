use super::{card, section_heading, selectable_button, widgets, ACCENT, INSET, MUTED, TEXT};
use crate::config::RamKit;
use crate::overlay::{self, Corner, Layout, OverlayConfig, Size, When};
use crate::shared::Handle;
use eframe::egui::{self, RichText, Ui, WidgetInfo, WidgetType};

const LABEL_WIDTH: f32 = 64.0;

pub fn overlay(ui: &mut Ui, before: OverlayConfig, shared: &Handle) {
    let mut overlay = before;
    super::section_strip(ui, "Performance overlay", |ui| {
        if overlay::hotkey_registered() {
            ui.label(
                RichText::new(overlay::HOTKEY_LABEL)
                    .font(super::label_font(12.0))
                    .color(MUTED),
            )
            .on_hover_text("Toggle overlay");
        }
    });
    card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        let show = overlay.enabled.then_some(overlay.when);
        if let Some(show) = segments(
            ui,
            "Show",
            show,
            &[
                ("Never", None),
                ("In games", Some(When::InGames)),
                ("Always", Some(When::Always)),
            ],
        ) {
            overlay.enabled = show.is_some();
            if let Some(when) = show {
                overlay.when = when;
            }
        }
        if let Some(layout) = segments(
            ui,
            "Layout",
            overlay.layout,
            &[
                ("Horizontal", Layout::Horizontal),
                ("Vertical", Layout::Vertical),
            ],
        ) {
            overlay.layout = layout;
        }
        if let Some(size) = segments(
            ui,
            "Size",
            overlay.size,
            &[
                ("Small", Size::Small),
                ("Medium", Size::Medium),
                ("Large", Size::Large),
            ],
        ) {
            overlay.size = size;
        }

        ui.horizontal(|ui| {
            let label = label_column(ui, egui::Label::new("Corner"));
            egui::ComboBox::from_id_salt("overlay_corner")
                .width(140.0)
                .truncate()
                .selected_text(corner_label(overlay.corner))
                .show_ui(ui, |ui| {
                    for corner in [
                        Corner::TopLeft,
                        Corner::TopRight,
                        Corner::BottomLeft,
                        Corner::BottomRight,
                    ] {
                        ui.selectable_value(&mut overlay.corner, corner, corner_label(corner));
                    }
                })
                .response
                .labelled_by(label.id);
        });

        ui.horizontal(|ui| {
            let label = label_column(ui, egui::Label::new("Opacity"));
            ui.spacing_mut().slider_width = (ui.available_width() - 64.0).max(24.0);
            ui.spacing_mut().interact_size.x = 52.0;
            ui.visuals_mut().selection.bg_fill = ACCENT;
            ui.add(
                egui::Slider::new(&mut overlay.opacity, 0.3..=1.0)
                    .custom_formatter(|value, _| format!("{:.0}%", value * 100.0))
                    .custom_parser(|value| {
                        value
                            .trim()
                            .trim_end_matches('%')
                            .trim()
                            .parse::<f64>()
                            .ok()
                            .map(|percent| percent / 100.0)
                    }),
            )
            .labelled_by(label.id);
        });
        // MangoHud reads the setting when a game starts, from the login session.
        if cfg!(target_os = "linux") {
            ui.label(
                RichText::new("It appears in games you start after logging out and back in. For OpenGL games, also add mangohud %command% to their Steam launch options.")
                    .size(12.0)
                    .color(MUTED),
            );
        }
    });
    ui.add_space(10.0);
    section_heading(ui, "Stats");
    card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        // macOS has no game FPS and no CPU clock reading on Apple silicon.
        let mac = cfg!(target_os = "macos");
        if !mac {
            stat_row(
                ui,
                "FPS",
                &mut overlay.show_fps,
                &mut [("Low/high", &mut overlay.fps_range)],
            );
        }
        let mut cpu_details = vec![("Usage", &mut overlay.cpu_usage), ("Temp", &mut overlay.cpu_temp)];
        if !mac {
            cpu_details.push(("Clock", &mut overlay.cpu_clock));
        }
        stat_row(ui, "CPU", &mut overlay.show_cpu, &mut cpu_details);
        stat_row(
            ui,
            "GPU",
            &mut overlay.show_gpu,
            &mut [
                ("Usage", &mut overlay.gpu_usage),
                ("Temp", &mut overlay.gpu_temp),
                ("VRAM", &mut overlay.gpu_vram),
            ],
        );
        stat_row(ui, "RAM", &mut overlay.show_ram, &mut []);
    });

    if overlay != before {
        shared.lock().update(|cfg| {
            // The global hotkey can update enabled while this view is being drawn.
            let enabled = if overlay.enabled != before.enabled {
                overlay.enabled
            } else {
                cfg.overlay.enabled
            };
            cfg.overlay = OverlayConfig { enabled, ..overlay };
        });
    }
}

fn label_column(ui: &mut Ui, widget: impl egui::Widget) -> egui::Response {
    ui.allocate_ui_with_layout(
        egui::vec2(LABEL_WIDTH, ui.spacing().interact_size.y),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(LABEL_WIDTH);
            ui.add(widget)
        },
    )
    .inner
}

fn segments<T: Copy + PartialEq>(
    ui: &mut Ui,
    label: &str,
    current: T,
    options: &[(&str, T)],
) -> Option<T> {
    ui.horizontal(|ui| {
        let label = label_column(ui, egui::Label::new(label));
        let width = widgets::column_width(ui, options.len());
        let mut picked = None;
        for &(name, value) in options {
            let selected = value == current;
            let text = RichText::new(name).color(TEXT);
            let response = ui
                .add(
                    selectable_button(text, selected)
                        .min_size(egui::vec2(width, 0.0))
                        .truncate(),
                )
                .labelled_by(label.id);
            response.widget_info(|| {
                WidgetInfo::selected(WidgetType::RadioButton, ui.is_enabled(), selected, name)
            });
            if response.clicked() {
                picked = Some(value);
            }
        }
        picked
    })
    .inner
}

fn stat_row(ui: &mut Ui, name: &str, show: &mut bool, details: &mut [(&str, &mut bool)]) {
    ui.horizontal(|ui| {
        let group = label_column(ui, egui::Checkbox::new(show, name));
        for (label, value) in details {
            let selected = **value;
            let color = if *show && selected { TEXT } else { MUTED };
            let text = RichText::new(*label).small().color(color);
            let mut chip = selectable_button(text, selected).min_size(egui::vec2(62.0, 26.0));
            if selected && !*show {
                chip = chip.fill(INSET).stroke(egui::Stroke::new(1.0_f32, MUTED));
            }
            let response = ui.add_enabled(*show, chip).labelled_by(group.id);
            if response.clicked() {
                **value = !selected;
            }
            response.widget_info(|| {
                WidgetInfo::selected(WidgetType::Checkbox, response.enabled(), **value, *label)
            });
        }
    });
}

pub fn ram_lighting(ui: &mut Ui, current: RamKit) -> Option<RamKit> {
    section_heading(ui, "RAM lighting");
    card()
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let kit = ui.horizontal(|ui| ram_kit(ui, current)).inner;
            ui.label(
                RichText::new("RAM lighting needs administrator permission.")
                    .small()
                    .color(MUTED),
            );
            kit
        })
        .inner
}

pub fn ram_kit(ui: &mut Ui, current: RamKit) -> Option<RamKit> {
    let mut kit = current;
    let label = label_column(ui, egui::Label::new("RAM kit"));
    egui::ComboBox::from_id_salt("ram_kit")
        .width(184.0)
        .truncate()
        .selected_text(kit_label(kit))
        .show_ui(ui, |ui| {
            for option in [RamKit::Auto, RamKit::None, RamKit::PatriotViperSteel] {
                ui.selectable_value(&mut kit, option, kit_label(option));
            }
        })
        .response
        .labelled_by(label.id);
    (kit != current).then_some(kit)
}

fn corner_label(corner: Corner) -> &'static str {
    match corner {
        Corner::TopLeft => "Top left",
        Corner::TopRight => "Top right",
        Corner::BottomLeft => "Bottom left",
        Corner::BottomRight => "Bottom right",
    }
}

fn kit_label(kit: RamKit) -> &'static str {
    match kit {
        RamKit::Auto => "Automatic",
        RamKit::None => "Off",
        RamKit::PatriotViperSteel => "Patriot Viper Steel RGB",
    }
}

/// "How to use" and "About" at the bottom of Settings.
pub fn about(ui: &mut Ui) {
    let line = |ui: &mut Ui, title: &str, text: &str| {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(title).font(super::semibold(13.0)).color(TEXT));
            ui.label(RichText::new(text).size(13.0).color(MUTED));
        });
    };
    let tray = if cfg!(target_os = "macos") { "menu bar" } else { "tray" };

    section_heading(ui, "How to use");
    card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        line(ui, "Lighting", "pick a scene, or turn off Sync all and click a zone to colour it. Keyboards with per-key lighting have a Keys editor.");
        line(ui, "Peripherals", "DPI stages and button bindings for Logitech mice, saved in the mouse itself so they work everywhere.");
        line(ui, "System", "live temperatures, fan curves and power modes.");
        line(ui, "Audio", "volume, mute and output for each app.");
        line(ui, "Games", "Lumora notices games you play; give one a profile to switch lighting, power and the overlay while it runs.");
        line(ui, "Clips", "keeps the last moments of your game so you can save them as a clip.");
        line(ui, "Deck", "turns a phone or tablet into a button panel for your PC.");
        // Only the hotkeys that work on this PC right now.
        let clips = crate::clips::status().hotkeys_ok;
        let hotkeys: Vec<_> = [
            (overlay::hotkey_registered(), overlay::HOTKEY_LABEL, "show or hide the performance overlay"),
            (clips, super::clips::SAVE_KEY, "save a clip"),
            (clips, super::clips::RECORD_KEY, "start or stop recording"),
            (crate::toast::mic_hotkey_registered(), crate::toast::MIC_HOTKEY_LABEL, "mute or unmute your mic"),
        ]
        .into_iter()
        .filter(|(live, ..)| *live)
        .collect();
        if !hotkeys.is_empty() {
            ui.add_space(4.0);
            ui.label(RichText::new("Hotkeys").font(super::semibold(13.0)).color(TEXT));
        }
        for (_, keys, what) in hotkeys {
            ui.horizontal(|ui| {
                ui.add_sized([110.0, 18.0], egui::Label::new(super::numeric(keys, 13.0).color(ACCENT)));
                ui.label(RichText::new(what).size(13.0).color(MUTED));
            });
        }
        ui.add_space(4.0);
        ui.label(
            RichText::new(format!(
                "Tabs only show up when your PC supports them. Closing the window keeps Lumora running in the {tray}; quit it from there."
            ))
            .size(12.0)
            .color(MUTED),
        );
    });

    ui.add_space(10.0);
    section_heading(ui, "About");
    card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.label(RichText::new(format!("Lumora {}", env!("CARGO_PKG_VERSION"))).font(super::semibold(15.0)).color(TEXT));
        ui.label(
            RichText::new(
                "One small app for your gaming PC instead of a pile of vendor apps: RGB lighting, mouse settings, \
                 a performance overlay, clips, fans, per-app audio, power modes and game profiles.",
            )
            .size(13.0)
            .color(MUTED),
        );
        ui.horizontal(|ui| {
            ui.hyperlink_to("GitHub", "https://github.com/flamrot/lumora");
            ui.label(RichText::new("·").color(MUTED));
            ui.hyperlink_to("Releases", "https://github.com/flamrot/lumora/releases");
            ui.label(RichText::new("·").color(MUTED));
            ui.label(RichText::new("MIT License").size(12.0).color(MUTED));
        });
    });
}
