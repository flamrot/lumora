use super::{card, section_heading, selectable_button, ACCENT, MUTED, TEXT, WARNING};
use crate::{
    config::Config,
    deck_sup::{self, Firewall},
    shared::Handle,
};
use eframe::egui::{self, vec2, Color32, RichText, Ui};
use qrcodegen::{QrCode, QrCodeEcc};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct DeckPanel {
    port: String,
    folder: String,
    editing_port: bool,
    editing_folder: bool,
    confirm: Option<(String, Instant)>,
    pairing: Option<(String, Instant)>,
}

impl DeckPanel {
    pub fn show(&mut self, ui: &mut Ui, cfg: &Config, shared: &Handle) {
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        let status = deck_sup::status();
        section_heading(ui, "Deck");
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let mut enabled = cfg.deck.enabled;
            if ui.checkbox(&mut enabled, "Deck").changed() {
                let mut s = shared.lock();
                s.update(|c| c.deck.enabled = enabled);
                s.save_now();
            }
            if !enabled {
                ui.label(RichText::new("Use a phone or tablet as a button deck.").color(MUTED));
                // E.g. the firewall rule could not be removed: the Status card below is hidden while off.
                if let Some(error) = &status.error {
                    ui.label(RichText::new(error).color(WARNING));
                }
            }
        });
        if !cfg.deck.enabled {
            return;
        }

        ui.add_space(10.0);
        section_heading(ui, "Status");
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if let Some(error) = &status.error {
                ui.label(RichText::new(error).color(WARNING));
            } else if let Some(host) = &status.host {
                if host.state == "blocked" {
                    ui.label(
                        RichText::new(host.reason.as_deref().unwrap_or("Deck is blocked."))
                            .color(WARNING),
                    );
                    if let Some(hint) = &host.hint {
                        ui.label(RichText::new(hint).color(MUTED));
                    }
                } else if host.state == "running" {
                    if let Some(url) = &host.url {
                        ui.label(RichText::new("Open this on your phone").color(MUTED));
                        ui.add(egui::Label::new(url).selectable(true));
                        if let Ok(qr) = QrCode::encode_text(url, QrCodeEcc::Medium) {
                            let (rect, _) =
                                ui.allocate_exact_size(vec2(184.0, 184.0), egui::Sense::hover());
                            ui.painter().rect_filled(rect, 0, Color32::WHITE);
                            for module in qr_rects(&qr, rect) {
                                ui.painter().rect_filled(module, 0, Color32::BLACK);
                            }
                        }
                    } else {
                        ui.label(RichText::new("Starting").color(MUTED));
                    }
                } else {
                    ui.label(RichText::new("Starting").color(MUTED));
                }
            } else {
                ui.label(RichText::new("Starting").color(MUTED));
            }
            if let Firewall::NeedsRule { command } = &status.firewall {
                ui.add_space(7.0);
                ui.label(RichText::new("Windows Firewall is blocking Deck.").color(WARNING));
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(command).monospace().color(MUTED));
                    if ui.add(selectable_button("Copy", false)).clicked() {
                        ui.ctx().copy_text(command.clone());
                    }
                });
            }
        });

        ui.add_space(10.0);
        section_heading(ui, "Pairing");
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if let Some(pair) = status.host.as_ref().and_then(|h| h.pairing.as_ref()) {
                let now = Instant::now();
                let reported = now + Duration::from_secs(pair.expires_in.into());
                let entry = self
                    .pairing
                    .get_or_insert_with(|| (pair.pin.clone(), reported));
                if entry.0 != pair.pin {
                    *entry = (pair.pin.clone(), reported);
                } else {
                    entry.1 = entry.1.min(reported);
                }
                let seconds = entry
                    .1
                    .saturating_duration_since(now)
                    .as_secs()
                    .saturating_add(1)
                    .min(pair.expires_in.into());
                ui.label(
                    RichText::new(group_pin(&pair.pin))
                        .monospace()
                        .size(36.0)
                        .color(TEXT),
                );
                ui.label(
                    RichText::new(format!("{seconds} s · {} tries left", pair.tries_left))
                        .color(MUTED),
                );
                if ui.add(selectable_button("Cancel", false)).clicked() {
                    deck_sup::close_pairing();
                }
            } else {
                self.pairing = None;
                let running = status.host.as_ref().is_some_and(|h| h.state == "running");
                if ui
                    .add_enabled(running, selectable_button("Pair a device", false))
                    .clicked()
                {
                    deck_sup::open_pairing();
                }
            }
        });

        ui.add_space(10.0);
        section_heading(ui, "Devices");
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let devices = status
                .host
                .as_ref()
                .map(|h| h.devices.as_slice())
                .unwrap_or_default();
            // No host between restarts: its pairings are not lost, just not reported.
            if status.host.is_none() {
                ui.label(RichText::new("Deck is not running.").color(MUTED));
            } else if devices.is_empty() {
                ui.label(RichText::new("No devices yet.").color(MUTED));
            }
            for device in devices {
                ui.horizontal(|ui| {
                    let (dot, response) =
                        ui.allocate_exact_size(vec2(8.0, 8.0), egui::Sense::hover());
                    ui.painter().circle_filled(
                        dot.center(),
                        3.0,
                        if device.online { ACCENT } else { MUTED },
                    );
                    response.on_hover_text(if device.online { "Online" } else { "Offline" });
                    ui.vertical(|ui| {
                        ui.label(RichText::new(&device.name).font(super::semibold(14.0)));
                        ui.label(
                            RichText::new(format!(
                                "paired {} · last seen {}",
                                date(&device.paired_at),
                                date(&device.last_seen)
                            ))
                            .color(MUTED)
                            .small(),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let confirming = self
                            .confirm
                            .as_ref()
                            .is_some_and(|(id, until)| id == &device.id && Instant::now() < *until);
                        if ui
                            .add(selectable_button(
                                if confirming { "Remove?" } else { "Remove" },
                                false,
                            ))
                            .clicked()
                        {
                            if confirming {
                                deck_sup::revoke(&device.id);
                                self.confirm = None;
                            } else {
                                self.confirm = Some((
                                    device.id.clone(),
                                    Instant::now() + Duration::from_secs(3),
                                ));
                            }
                        }
                    });
                });
            }
        });

        ui.add_space(10.0);
        section_heading(ui, "Settings");
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if !self.editing_port {
                self.port = cfg.deck.port.to_string();
            }
            if !self.editing_folder {
                self.folder = cfg.deck.photos_dir.clone().unwrap_or_default();
            }
            ui.horizontal(|ui| {
                ui.label("Port");
                let response =
                    ui.add(egui::TextEdit::singleline(&mut self.port).desired_width(80.0));
                self.editing_port = response.has_focus();
                if response.lost_focus() {
                    if let Some(port) = parse_port(&self.port) {
                        let mut s = shared.lock();
                        s.update(|c| c.deck.port = port);
                        s.save_now();
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label("Photo folder");
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.folder)
                        .hint_text("Pictures")
                        .desired_width(280.0),
                );
                self.editing_folder = response.has_focus();
                if response.lost_focus() {
                    let folder = self.folder.trim().to_owned();
                    let mut s = shared.lock();
                    s.update(|c| c.deck.photos_dir = (!folder.is_empty()).then_some(folder));
                    s.save_now();
                }
            });
        });
    }
}

fn parse_port(value: &str) -> Option<u16> {
    value.trim().parse::<u16>().ok().filter(|p| *p >= 1024)
}
fn group_pin(pin: &str) -> String {
    let chars: Vec<_> = pin.chars().collect();
    if chars.len() == 6 {
        format!(
            "{}  {}",
            chars[..3].iter().collect::<String>(),
            chars[3..].iter().collect::<String>()
        )
    } else {
        pin.to_owned()
    }
}
fn date(value: &str) -> &str {
    if value.len() >= 10 && value.is_char_boundary(10) {
        &value[..10]
    } else if value.is_empty() {
        "—"
    } else {
        value
    }
}
fn qr_rects(qr: &QrCode, rect: egui::Rect) -> Vec<egui::Rect> {
    let n = qr.size();
    let cell = rect.width().min(rect.height()) / (n + 8) as f32;
    let origin = rect.min + vec2(cell * 4.0, cell * 4.0);
    let mut out = Vec::new();
    for y in 0..n {
        for x in 0..n {
            if qr.get_module(x, y) {
                out.push(egui::Rect::from_min_size(
                    origin + vec2(x as f32 * cell, y as f32 * cell),
                    vec2(cell, cell),
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn port() {
        assert_eq!(parse_port(" 7777 "), Some(7777));
        assert_eq!(parse_port("1023"), None);
        assert_eq!(parse_port("65536"), None);
    }
    #[test]
    fn pin() {
        assert_eq!(group_pin("012345"), "012  345");
        assert_eq!(group_pin("1"), "1");
    }
    #[test]
    fn dates() {
        assert_eq!(date("2026-12-05T12:00:00Z"), "2026-12-05");
        assert_eq!(date(""), "—");
    }
    #[test]
    fn qr_quiet_zone() {
        let q = QrCode::encode_text("http://192.168.1.1:7777", QrCodeEcc::Medium).unwrap();
        let r = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(184.0, 184.0));
        let cells = qr_rects(&q, r);
        let quiet = 184.0 * 4.0 / (q.size() + 8) as f32;
        assert!(!cells.is_empty());
        assert!(cells.iter().all(|c| c.left() >= quiet
            && c.top() >= quiet
            && c.right() <= 184.0 - quiet + 0.001
            && c.bottom() <= 184.0 - quiet + 0.001));
    }
}
