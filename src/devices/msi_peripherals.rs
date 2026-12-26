//! MSI gaming peripherals on VID 0x0DB0: Vigor GK30 keyboard and Clutch
//! GM11 mouse.
//!
//! Protocol facts from OpenRGB's MSIVigorGK30 and MSIClutchGM11 controllers;
//! an independent implementation, marked experimental until confirmed here.
//! Both devices only know 7 colours (red, green, blue and their mixes) in
//! their effect modes; the GM11's static mode takes one free RGB colour.
//!
//! - GK30: 8-byte feature report 7, `07 FF 70 <6 nibbles> .. <brightness>`;
//!   custom mode (0x70) gives each of its 6 zones one palette colour.
//! - GM11: 8-byte feature report 0 with checksum `FF - sum`: handshake,
//!   mode trigger, brightness, then a 33-byte output report carrying the
//!   palette (slot 7 = our colour) and "use slot 7". It has no live colour
//!   mode and stops tracking movement while it takes a new mode, so animated
//!   effects are the mouse's own (one write), never frames from here.

use super::{Rgb, RgbDevice, Zone};
use crate::effects::{Effect, EffectKind};
use anyhow::{bail, Context, Result};
use hidapi::{HidApi, HidDevice};
use std::time::Duration;

const MSI_VID: u16 = 0x0DB0;
const GK30_PID: u16 = 0x0B30;
const GM11_PID: u16 = 0x0D11;

#[cfg(test)]
pub(super) fn usb_ids() -> Vec<(u16, u16)> {
    vec![(MSI_VID, GK30_PID), (MSI_VID, GM11_PID)]
}

/// Palette index for a colour: which of R, G, B are at the maximum.
/// 0 red, 1 yellow, 2 green, 3 cyan, 4 blue, 5 magenta, 6 white ([r][g][b]
/// table from OpenRGB). There is no "off" colour.
fn palette_index(c: Rgb) -> u8 {
    const TABLE: [[[u8; 2]; 2]; 2] = [[[0x00, 0x04], [0x02, 0x03]], [[0x00, 0x05], [0x01, 0x06]]];
    let max = c.r.max(c.g).max(c.b);
    if max == 0 {
        return 0; // as OpenRGB does
    }
    TABLE[(c.r == max) as usize][(c.g == max) as usize][(c.b == max) as usize]
}

/// Custom-mode packet for the GK30 (or the "off" packet when all are black).
// shortcut: a single black zone shows red (the palette has no off), upgrade if the firmware turns out to have a per-zone off.
fn gk30_packet(colors: &[Rgb]) -> [u8; 8] {
    let mut p = [0x07, 0xFF, 0x70, 0, 0, 0, 0x03, 0];
    if colors.iter().all(|c| *c == Rgb::default()) {
        return [0x07, 0xFF, 0x00, 0, 0, 0, 0, 0];
    }
    for (i, c) in colors.iter().take(6).enumerate() {
        let idx = palette_index(*c);
        p[3 + i / 2] |= if i % 2 == 0 { idx << 4 } else { idx };
    }
    p
}

/// GM11 command: report id 0, 7 bytes, then `FF - sum`.
fn gm11_packet(cmd: [u8; 7]) -> [u8; 9] {
    let sum = cmd.iter().fold(0u8, |a, b| a.wrapping_add(*b));
    let mut p = [0u8; 9];
    p[1..8].copy_from_slice(&cmd);
    p[8] = 0xFF_u8.wrapping_sub(sum);
    p
}

const GM11_HANDSHAKE: [u8; 7] = [0x03, 0x03, 0x0F, 0xF2, 0x40, 0, 0];

/// The GM11's own version of an effect: mode, brightness, then speed (1..=3,
/// high nibble) with the breathing colour or wave direction. None = it has
/// none. A colour cycle becomes the wave, its only smooth multi-colour mode;
/// breathing uses the nearest of its 7 colours.
fn gm11_effect(e: &Effect) -> Option<[[u8; 7]; 3]> {
    let (mode, option) = match e.kind {
        EffectKind::Static => return None,
        EffectKind::Breathing if e.color == Rgb::default() => return None,
        EffectKind::Breathing => (0x03, palette_index(e.color) + 1),
        EffectKind::ColorCycle | EffectKind::RainbowWave => (0x01, 0x01),
    };
    let speed = e.speed.round().clamp(1.0, 3.0) as u8;
    let brightness = (e.brightness.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some([
        [0x85, mode, 0, 0, 0, 0, 0],
        [0x05, mode, 0x00, brightness, 0, 0, 0],
        [0x05, mode, 0x08, (speed << 4) | option, 0, 0, 0],
    ])
}

#[derive(Clone, Copy, PartialEq)]
enum Model {
    Gk30,
    Gm11,
}

pub struct MsiPeripheral {
    dev: HidDevice,
    model: Model,
    id: String,
    name: String,
    zones: Vec<Zone>,
    colors: Vec<Rgb>,
}

impl MsiPeripheral {
    fn gm11_send(&self, cmd: [u8; 7]) -> Result<()> {
        self.dev.send_feature_report(&gm11_packet(cmd))?;
        std::thread::sleep(Duration::from_millis(5));
        Ok(())
    }

    fn gm11_write(&self, c: Rgb) -> Result<()> {
        let send = |cmd| self.gm11_send(cmd);
        send(GM11_HANDSHAKE)?;
        if c == Rgb::default() {
            return send([0x05, 0, 0, 0, 0, 0, 0]); // lights off
        }
        send([0x85, 0x02, 0, 0, 0, 0, 0])?; // static mode
        send([0x05, 0x02, 0x00, 0xFF, 0, 0, 0])?; // full brightness
        send([0x10, 0x00, 0x18, 0, 0, 0, 0])?; // palette follows
        let mut palette = [0u8; 33];
        // Report id 0, then the 7 fixed colours; slot 7 holds ours.
        palette[1..22].copy_from_slice(&[
            0xFF, 0, 0, 0xFF, 0xFF, 0, 0, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0xFF, 0xFF, 0xFF, 0xFF,
        ]);
        palette[22..25].copy_from_slice(&[c.r, c.g, c.b]);
        palette[32] = 0xD0;
        self.dev.write(&palette)?;
        std::thread::sleep(Duration::from_millis(5));
        send([0x05, 0x02, 0x08, 0x07, 0, 0, 0]) // use slot 7
    }
}

impl RgbDevice for MsiPeripheral {
    fn id(&self) -> String {
        self.id.clone()
    }
    fn name(&self) -> String {
        self.name.clone()
    }
    fn zones(&self) -> &[Zone] {
        &self.zones
    }
    fn set_zone_color(&mut self, zone: usize, color: Rgb) -> Result<()> {
        let mut colors = self.colors.clone();
        *colors.get_mut(zone).context("no such zone")? = color;
        self.set_zones(&colors)
    }
    fn set_zones(&mut self, colors: &[Rgb]) -> Result<()> {
        match self.model {
            Model::Gk30 => {
                self.dev.send_feature_report(&gk30_packet(colors))?;
            }
            Model::Gm11 => self.gm11_write(colors.first().copied().unwrap_or_default())?,
        }
        self.colors = colors.to_vec();
        Ok(())
    }
    fn plays_effect(&self, effect: &Effect) -> bool {
        self.model == Model::Gm11 && gm11_effect(effect).is_some()
    }
    fn play_effect(&mut self, effect: &Effect) -> Result<()> {
        let packets = gm11_effect(effect).context("no such effect on this mouse")?;
        self.gm11_send(GM11_HANDSHAKE)?;
        packets.into_iter().try_for_each(|p| self.gm11_send(p))
    }
    // shortcut: both may save each change to their own memory (OpenRGB marks the GK30 "automatic save"), so writes are thinned to protect flash; lower it once confirmed they don't.
    fn min_interval(&self) -> Duration {
        Duration::from_millis(500)
    }
    fn experimental(&self) -> bool {
        true
    }
}

pub fn discover(api: &HidApi) -> Result<Vec<Box<dyn RgbDevice>>> {
    let mut out: Vec<Box<dyn RgbDevice>> = Vec::new();
    let mut errors = Vec::new();
    for info in api.device_list().filter(|d| d.vendor_id() == MSI_VID) {
        // The lighting interface OpenRGB opens for each model.
        let (model, name, zones) = match (info.product_id(), info.interface_number(), info.usage_page()) {
            (GK30_PID, 1, 0xFF01) => (Model::Gk30, "MSI Vigor GK30", (1..=6).map(|i| format!("Zone {i}")).collect()),
            (GM11_PID, 2, 0xFF00) => (Model::Gm11, "MSI Clutch GM11", vec!["Mouse".to_string()]),
            _ => continue,
        };
        let id = match info.serial_number().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => format!("msi:0db0:{:04x}:{s}", info.product_id()),
            None => format!("msi:0db0:{:04x}", info.product_id()),
        };
        if out.iter().any(|d| d.id() == id) {
            continue;
        }
        match info.open_device(api) {
            Ok(dev) => out.push(Box::new(MsiPeripheral {
                dev,
                model,
                id,
                name: name.into(),
                colors: vec![Rgb::default(); zones.len()],
                zones: zones.into_iter().map(|name| Zone { name }).collect(),
            })),
            Err(e) if cfg!(target_os = "linux") => {
                errors.push(format!("{name}: {e} (Linux needs a udev rule giving you access to it: select Set up device access)"))
            }
            Err(e) => errors.push(format!("{name}: {e}")),
        }
    }
    if out.is_empty() && !errors.is_empty() {
        bail!(errors.join("; "));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_match_openrgb() {
        assert_eq!(palette_index(Rgb::new(255, 0, 0)), 0);
        assert_eq!(palette_index(Rgb::new(255, 255, 0)), 1);
        assert_eq!(palette_index(Rgb::new(0, 0, 200)), 4);
        assert_eq!(palette_index(Rgb::new(10, 10, 10)), 6);
        let red_blue = [Rgb::new(255, 0, 0), Rgb::new(0, 0, 255), Rgb::default(), Rgb::default(), Rgb::default(), Rgb::new(0, 255, 0)];
        assert_eq!(gk30_packet(&red_blue), [0x07, 0xFF, 0x70, 0x04, 0x00, 0x02, 0x03, 0]);
        assert_eq!(gk30_packet(&[Rgb::default(); 6])[2], 0x00);
        let p = gm11_packet(GM11_HANDSHAKE);
        assert_eq!(p[1..].iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0xFF);
    }

    #[test]
    fn gm11_plays_effects_itself() {
        let effect = |kind, color, speed| Effect { kind, color, speed, brightness: 1.0 };
        let red = Rgb::new(255, 0, 0);
        assert_eq!(
            gm11_effect(&effect(EffectKind::RainbowWave, red, 1.0)),
            Some([[0x85, 1, 0, 0, 0, 0, 0], [0x05, 1, 0, 0xFF, 0, 0, 0], [0x05, 1, 8, 0x11, 0, 0, 0]])
        );
        assert_eq!(gm11_effect(&effect(EffectKind::Breathing, red, 3.0)).unwrap()[2], [0x05, 3, 8, 0x31, 0, 0, 0]);
        // Speeds below the mouse's slowest still give a valid speed.
        assert_eq!(gm11_effect(&effect(EffectKind::ColorCycle, red, 0.2)).unwrap()[2][3], 0x11);
        // Static colours, and breathing in black, go through the static path.
        assert_eq!(gm11_effect(&effect(EffectKind::Static, red, 1.0)), None);
        assert_eq!(gm11_effect(&effect(EffectKind::Breathing, Rgb::default(), 1.0)), None);
    }
}
