use super::{card, section_heading, ACCENT, MUTED};
use crate::config::RamKit;
use crate::overlay::{self, Corner, OverlayConfig};
use crate::shared::Handle;
use eframe::egui::{self, RichText, Ui};

pub fn overlay(ui: &mut Ui, before: OverlayConfig, shared: &Handle, in_setup: bool) {
    let mut overlay = before;
    card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        if !in_setup {
            section_heading(ui, "Performance overlay");
        }
        ui.checkbox(&mut overlay.enabled, "Show performance overlay");
        if overlay::hotkey_registered() {
            ui.label(
                RichText::new(format!("Toggle with {}", overlay::HOTKEY_LABEL))
                    .small()
                    .color(MUTED),
            );
        }
        ui.separator();

        ui.horizontal(|ui| {
            let label = ui.label("Corner");
            egui::ComboBox::from_id_salt("overlay_corner")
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

        ui.label(RichText::new("Stats to show").small().color(MUTED));
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(
                &mut overlay.show_fps,
                if in_setup { "Frame rate" } else { "FPS" },
            );
            ui.checkbox(
                &mut overlay.show_cpu,
                if in_setup { "Processor" } else { "CPU" },
            );
            ui.checkbox(
                &mut overlay.show_gpu,
                if in_setup { "Graphics" } else { "GPU" },
            );
            ui.checkbox(
                &mut overlay.show_ram,
                if in_setup { "Memory" } else { "RAM" },
            );
        });

        ui.horizontal(|ui| {
            let label = ui.label("Opacity");
            ui.spacing_mut().slider_width = (ui.available_width() - 64.0).max(24.0);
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

pub fn ram_lighting(ui: &mut Ui, current: RamKit) -> Option<RamKit> {
    let mut kit = current;
    card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        section_heading(ui, "RAM lighting");
        ui.weak("If your memory sticks have lights, choose your kit to help Lumora find them.");
        let label = ui.label("RAM kit");
        egui::ComboBox::from_id_salt("ram_kit")
            .selected_text(kit_label(kit))
            .show_ui(ui, |ui| {
                for option in [RamKit::None, RamKit::PatriotViperSteel] {
                    ui.selectable_value(&mut kit, option, kit_label(option));
                }
            })
            .response
            .labelled_by(label.id);
        ui.label(
            RichText::new("RAM lighting needs administrator permission.")
                .small()
                .color(MUTED),
        );
    });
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
        RamKit::None => "None",
        RamKit::PatriotViperSteel => "Patriot Viper Steel RGB",
    }
}
