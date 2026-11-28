use super::{card, panel, section_heading, selectable_button, BACKGROUND, MUTED, SURFACE};
use crate::config::Config;
use crate::sensors::Snapshot;
use crate::worker::DeviceMeta;
use eframe::egui::{self, vec2, Align, Layout, Margin, RichText, Ui};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
    #[default]
    Welcome,
    Hardware,
    Lighting,
    Overlay,
    Startup,
    Done,
}

impl Step {
    const ALL: [Self; 6] = [
        Self::Welcome,
        Self::Hardware,
        Self::Lighting,
        Self::Overlay,
        Self::Startup,
        Self::Done,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Welcome => "Welcome to Lumora",
            Self::Hardware => "What we found",
            Self::Lighting => "Pick a look",
            Self::Overlay => "Performance overlay",
            Self::Startup => "Start with Windows",
            Self::Done => "You’re ready to go",
        }
    }

    pub fn show(self, ctx: &egui::Context, content: impl FnOnce(&mut Ui)) -> Outcome {
        let mut outcome = Outcome::Stay;
        let index = self as usize;
        egui::TopBottomPanel::bottom("setup_navigation")
            .frame(panel(SURFACE, Margin::symmetric(20, 8)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui.link("Skip setup").clicked() {
                        outcome = Outcome::Skip;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let label = if self == Self::Done {
                            "Open Lumora"
                        } else {
                            "Next"
                        };
                        if ui
                            .add(selectable_button(label, true).min_size(vec2(100.0, 28.0)))
                            .clicked()
                        {
                            outcome = Self::ALL
                                .get(index + 1)
                                .copied()
                                .map_or(Outcome::Open, Outcome::Go);
                        }
                        if ui
                            .add_enabled(
                                index > 0,
                                egui::Button::new("Back").min_size(vec2(58.0, 28.0)),
                            )
                            .clicked()
                        {
                            outcome = Outcome::Go(Self::ALL[index - 1]);
                        }
                    });
                });
            });
        egui::CentralPanel::default()
            .frame(panel(BACKGROUND, Margin::symmetric(20, 12)))
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!("Step {} of {}", index + 1, Self::ALL.len()))
                        .small()
                        .color(MUTED),
                );
                ui.heading(RichText::new(self.title()).size(24.0).strong());
                ui.add_space(6.0);
                let scrollbar_width = ui.spacing().scroll.bar_width;
                ui.spacing_mut().scroll.floating_allocated_width = 0.0;
                egui::ScrollArea::vertical()
                    .id_salt(("setup_step", index))
                    .auto_shrink([false, false])
                    .drag_to_scroll(false)
                    .show(ui, |ui| {
                        ui.set_width((ui.available_width() - scrollbar_width).max(0.0));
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
    Open,
}

pub fn hardware(
    ui: &mut Ui,
    devices: &[DeviceMeta],
    scanning: bool,
    snapshot: &Snapshot,
    cfg: &Config,
    rescan: impl FnOnce(&mut Ui),
) {
    card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            section_heading(ui, "Lighting devices");
            ui.with_layout(Layout::right_to_left(Align::Center), rescan);
        });
        if devices.is_empty() {
            ui.weak(if scanning {
                "Looking for lighting devices…"
            } else {
                "No lighting devices found. You can rescan here or later in Lighting."
            });
        }
        for device in devices {
            ui.add(egui::Label::new(&device.name).wrap());
        }
    });
    card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        if snapshot.taken_at.is_none() {
            section_heading(ui, "Sensors and fans");
            ui.weak("Checking for readings…");
            return;
        }

        section_heading(ui, "Sensors");
        let percent = |value: f32| format!("{value:.0}%");
        let temperature = |value: f32| format!("{value:.0} °C");
        let readings = [
            ("Processor temperature", snapshot.cpu_temp.map(temperature)),
            ("Graphics temperature", snapshot.gpu_temp.map(temperature)),
            ("Processor usage", snapshot.cpu_usage.map(percent)),
            ("Graphics usage", snapshot.gpu_usage.map(percent)),
            (
                "Memory usage",
                snapshot.ram_used_gb.map(|v| format!("{v:.1} GB")),
            ),
        ];
        if readings.iter().all(|(_, value)| value.is_none()) {
            ui.weak("No sensor readings yet. You can check again in System.");
        }
        for (name, value) in readings {
            if let Some(value) = value {
                reading(ui, name, &value);
            }
        }
        ui.separator();
        section_heading(ui, "Fans");
        let mut fans = snapshot.fans.iter().filter(|fan| fan.rpm > 0).peekable();
        if fans.peek().is_none() {
            ui.weak("No fan speeds available. You can check again in System.");
        }
        for fan in fans {
            let name = cfg
                .fan_names
                .get(&fan.index)
                .cloned()
                .unwrap_or_else(|| format!("Fan {}", fan.index + 1));
            reading(ui, &name, &format!("{} RPM", fan.rpm));
        }
    });
}

fn reading(ui: &mut Ui, name: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(value).monospace());
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(egui::Label::new(name).truncate());
            });
        });
    });
}
