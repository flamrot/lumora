use super::{card, section_heading, selectable_button, ACCENT, MUTED, TEXT, WARNING};
use crate::{
    config::Config,
    deck_setup,
    deck_sup::{self, DeckStatus, Firewall},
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
    /// The last network answer from a host that had settled (running or blocked).
    last_network: bool,
    confirm: Option<(String, Instant)>,
    /// The last Remove reached no host, so the device is still paired.
    revoke_failed: bool,
    pairing: Option<(String, Instant)>,
    show_command: bool,
}

impl DeckPanel {
    pub fn show(&mut self, ui: &mut Ui, cfg: &Config, shared: &Handle) {
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        let status = deck_sup::status();
        // The setup runs for the port and state it started with: neither changes meanwhile.
        let busy = deck_setup::state().running;
        section_heading(ui, "Deck");
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let mut enabled = cfg.deck.enabled;
            if ui.add_enabled(!busy, egui::Checkbox::new(&mut enabled, "Deck")).changed() {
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
            self.last_network = false;
            return;
        }

        ui.add_space(10.0);
        section_heading(ui, "Status");
        let mut needs = deck_setup::needs(&status);
        // A (re)starting host has not looked at the network yet: keep the last answer so the
        // setup and its outcome message stay while it shows Starting.
        if status.host.as_ref().map_or(true, |h| h.state == "starting") {
            needs.network = self.last_network;
        }
        self.last_network = needs.network;
        let mut start_setup = false;
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if needs.any() {
                start_setup = self.setup(ui, needs, &status);
            }
            if let Some(error) = &status.error {
                ui.label(RichText::new(error).color(WARNING));
            } else if let Some(host) = &status.host {
                if host.state == "blocked" {
                    // The Public-network block is what the setup above fixes.
                    if !needs.network {
                        ui.label(
                            RichText::new(host.reason.as_deref().unwrap_or("Deck is blocked."))
                                .color(WARNING),
                        );
                        if let Some(hint) = &host.hint {
                            ui.label(RichText::new(drawable(hint)).color(MUTED));
                        }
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
            if self.revoke_failed {
                ui.label(RichText::new("Deck was not connected, so the device was not removed. Try again.").color(WARNING));
            }
            for device in devices {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        // The status dot sits on the name's line.
                        ui.horizontal(|ui| {
                            let (dot, response) =
                                ui.allocate_exact_size(vec2(8.0, 8.0), egui::Sense::hover());
                            ui.painter().circle_filled(
                                dot.center(),
                                3.0,
                                if device.online { ACCENT } else { MUTED },
                            );
                            response.on_hover_text(if device.online { "Online" } else { "Offline" });
                            ui.label(RichText::new(&device.name).font(super::semibold(14.0)));
                        });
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
                                self.revoke_failed = !deck_sup::revoke(&device.id);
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
            // One label column, so the two fields line up.
            let label = |ui: &mut Ui, text: &str| {
                let height = ui.spacing().interact_size.y;
                ui.allocate_ui_with_layout(vec2(90.0, height), egui::Layout::left_to_right(egui::Align::Center), |ui| ui.label(text));
            };
            ui.horizontal(|ui| {
                label(ui, "Port");
                let response =
                    ui.add_enabled(!busy, egui::TextEdit::singleline(&mut self.port).desired_width(80.0));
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
                label(ui, "Photo folder");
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
        if start_setup {
            // After the port field: a port still being edited is committed first (the click
            // takes its focus), so the rule names the port Deck will actually use.
            let mut s = shared.lock();
            if let Some(port) = parse_port(&self.port).filter(|_| self.editing_port) {
                s.update(|c| c.deck.port = port);
                s.save_now();
            }
            deck_setup::start(needs, s.config.deck.port, shared.clone());
        }
    }
}

impl DeckPanel {
    /// "Deck needs one-time setup.": one button for the firewall rule and/or the Public network.
    /// True when the button was clicked; `show` starts the setup once the port field has run.
    fn setup(&mut self, ui: &mut Ui, needs: deck_setup::Needs, status: &DeckStatus) -> bool {
        let state = deck_setup::state();
        ui.label(RichText::new("Deck needs one-time setup.").color(WARNING));
        if let Some(what) = deck_setup::explain(needs) {
            ui.label(RichText::new(what).color(MUTED));
        }
        ui.add_space(4.0);
        let label = if state.running { "Setting up\u{2026}" } else { "Set up Deck" };
        let clicked = ui
            .add_enabled(!state.running, selectable_button(label, true))
            .clicked();
        if let Some(message) = state.message {
            ui.label(RichText::new(message).color(WARNING));
        }
        let toggle = if self.show_command { "Hide the command" } else { "Show the command" };
        if ui.link(RichText::new(toggle).small().color(MUTED)).clicked() {
            self.show_command = !self.show_command;
        }
        if self.show_command {
            if let Firewall::NeedsRule { command } = &status.firewall {
                let shell = if cfg!(windows) { "In an admin PowerShell:" } else { "In a terminal:" };
                ui.label(RichText::new(shell).small().color(MUTED));
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(command).monospace().color(MUTED));
                    if ui.add(selectable_button("Copy", false)).clicked() {
                        ui.ctx().copy_text(command.clone());
                    }
                });
            }
            let hint = status.host.as_ref().and_then(|h| h.hint.as_ref());
            if let Some(hint) = hint.filter(|_| needs.network) {
                ui.label(RichText::new(drawable(hint)).small().color(MUTED));
            }
        }
        ui.add_space(7.0);
        clicked
    }
}

/// The UI font has no arrow glyph; the host's hints use one for menu paths.
fn drawable(text: &str) -> String {
    text.replace('\u{2192}', ">")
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
    fn arrows_become_drawable() {
        assert_eq!(drawable("Settings \u{2192} Network"), "Settings > Network");
    }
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
