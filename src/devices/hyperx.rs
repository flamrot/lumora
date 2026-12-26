//! HyperX mice, keyboards, microphones and mouse mats over USB HID (VID
//! 0x0951 for Kingston-era products, 0x03F0 for HP-era ones).
//!
//! Protocol facts from OpenRGB's HyperX controllers; this is an independent
//! implementation, marked experimental (no HyperX device here to test with).
//! One colour per zone.
//!
//! Covered:
//! - Pulsefire Surge: 32-LED strip + logo, 264-byte feature report 7, `14`
//!   direct packet (R block at 0x08, G at 0x28, B at 0x48, logo at 0x6C).
//! - Pulsefire FPS Pro and Core: logo, feature report 7, `0A` direct.
//! - Pulsefire Raid: 2 LEDs, feature report 7, `0A RGB RGB .. A0`.
//! - Pulsefire Haste: logo, 65-byte feature report 0: setup `04 F2` then
//!   colour `81 R G B`.
//! - Pulsefire Dart (wired and wireless): scroll wheel and logo, 65-byte
//!   output report 0: `D2 <led> 00 08 RGB RGB <brightness> <speed>`.
//! - Alloy Origins (and HP): one zone for the whole keyboard, feature
//!   report 0: `04 F2 .. 09` then nine 16-key packets of `81 R G B`.
//! - QuadCast S / DuoCast microphones: top and bottom, feature report 0
//!   `81 RGB 81 RGB` then apply `04 F2 .. 00 01`.
//! - Fury Ultra / Pulsefire Mat mouse mats: one zone, `04 F2 .. 02` then two
//!   16-LED packets.
//!
//! The Surge, FPS Pro/Core, Haste, QuadCast and mats fall back to their own
//! rainbow when no packet arrives for a few seconds, so their colours are
//! re-sent every second (see `refresh_interval`).
//!
//! Not covered yet: Alloy FPS RGB / Elite / Elite 2 / Origins Core / 60 / 65
//! (per-key tables), headsets, RAM.
//!
//! Nothing is ever saved to the device's memory.

use super::hid_descriptor::{self as hd, Kind, Report};
use super::{Rgb, RgbDevice, Zone};
use anyhow::{bail, Context, Result};
use hidapi::{HidApi, HidDevice};
use std::time::Duration;

const VID_KINGSTON: u16 = 0x0951;
const VID_HP: u16 = 0x03F0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Proto {
    Surge,
    FpsPro,
    Raid,
    Haste,
    Dart,
    AlloyOrigins,
    QuadCast,
    Mat,
}

struct Model {
    vid: u16,
    pid: u16,
    name: &'static str,
    proto: Proto,
    /// USB interface OpenRGB opens (None: any).
    interface: Option<i32>,
    usage_page: Option<u16>,
}

const fn m(vid: u16, pid: u16, name: &'static str, proto: Proto, interface: Option<i32>, usage_page: Option<u16>) -> Model {
    Model { vid, pid, name, proto, interface, usage_page }
}

const K: u16 = VID_KINGSTON;
const H: u16 = VID_HP;

const MODELS: &[Model] = &[
    m(K, 0x16D3, "Pulsefire Surge", Proto::Surge, Some(1), Some(0xFF01)),
    m(H, 0x0490, "Pulsefire Surge", Proto::Surge, Some(1), Some(0xFF01)),
    m(K, 0x16D7, "Pulsefire FPS Pro", Proto::FpsPro, Some(1), Some(0xFF01)),
    m(K, 0x16DE, "Pulsefire Core", Proto::FpsPro, Some(1), Some(0xFF01)),
    m(H, 0x0D8F, "Pulsefire Core", Proto::FpsPro, Some(1), Some(0xFF01)),
    m(K, 0x16E4, "Pulsefire Raid", Proto::Raid, Some(1), Some(0xFF01)),
    m(K, 0x1727, "Pulsefire Haste", Proto::Haste, None, Some(0xFF90)),
    m(H, 0x0F8F, "Pulsefire Haste", Proto::Haste, None, Some(0xFF90)),
    m(K, 0x16E1, "Pulsefire Dart", Proto::Dart, Some(2), Some(0xFF00)),
    m(H, 0x068E, "Pulsefire Dart", Proto::Dart, Some(2), Some(0xFF00)),
    m(K, 0x16E2, "Pulsefire Dart", Proto::Dart, Some(1), Some(0xFF13)),
    m(H, 0x088E, "Pulsefire Dart", Proto::Dart, Some(1), Some(0xFF13)),
    m(K, 0x16E5, "Alloy Origins", Proto::AlloyOrigins, None, None),
    m(H, 0x0591, "Alloy Origins", Proto::AlloyOrigins, None, None),
    m(K, 0x171F, "QuadCast S", Proto::QuadCast, Some(0), None),
    m(H, 0x0F8B, "QuadCast S", Proto::QuadCast, Some(0), None),
    m(H, 0x068C, "QuadCast S", Proto::QuadCast, Some(0), None),
    m(H, 0x0294, "QuadCast S", Proto::QuadCast, Some(0), None),
    m(H, 0x028C, "QuadCast S", Proto::QuadCast, Some(0), None),
    m(H, 0x048C, "QuadCast S", Proto::QuadCast, Some(0), None),
    m(H, 0x0D8B, "QuadCast S", Proto::QuadCast, Some(0), None),
    m(H, 0x098C, "DuoCast", Proto::QuadCast, Some(0), None),
    m(K, 0x1705, "Fury Ultra", Proto::Mat, Some(0), None),
    m(H, 0x0F8D, "Pulsefire Mat", Proto::Mat, Some(1), Some(0xFF90)),
    m(K, 0x1741, "Pulsefire Mat XL", Proto::Mat, Some(1), Some(0xFF90)),
];

#[cfg(test)]
pub(super) fn usb_ids() -> Vec<(u16, u16)> {
    MODELS.iter().map(|m| (m.vid, m.pid)).collect()
}

fn zone_names(proto: Proto) -> Vec<&'static str> {
    match proto {
        Proto::Surge => vec!["LED strip", "Logo"],
        Proto::FpsPro | Proto::Haste => vec!["Logo"],
        Proto::Raid => vec!["Light 1", "Light 2"],
        Proto::Dart => vec!["Scroll wheel", "Logo"],
        Proto::AlloyOrigins => vec!["Keyboard"],
        Proto::QuadCast => vec!["Top", "Bottom"],
        Proto::Mat => vec!["Mat"],
    }
}

/// The colour report: (report id, kind).
fn colour_report(proto: Proto) -> (u8, Kind) {
    match proto {
        Proto::Surge | Proto::FpsPro | Proto::Raid => (0x07, Kind::Feature),
        Proto::Dart => (0x00, Kind::Output),
        _ => (0x00, Kind::Feature),
    }
}

pub struct HyperX {
    dev: HidDevice,
    proto: Proto,
    id: String,
    name: String,
    zones: Vec<Zone>,
    report: Report,
    colors: Vec<Rgb>,
}

impl HyperX {
    /// Report id, then `data`, padded to the report's size.
    fn send(&self, data: &[u8]) -> Result<()> {
        let r = &self.report;
        let mut b = vec![0u8; r.len().max(data.len() + 1)];
        b[0] = r.id;
        b[1..1 + data.len()].copy_from_slice(data);
        match r.kind {
            Kind::Feature => {
                self.dev.send_feature_report(&b)?;
            }
            _ => {
                self.dev.write(&b)?;
            }
        }
        Ok(())
    }

    /// Send every zone's current colour.
    fn send_all(&self) -> Result<()> {
        let cs = &self.colors;
        match self.proto {
            Proto::Surge => {
                let (strip, logo) = (cs[0], cs[1]);
                let mut d = vec![0u8; 263];
                d[0] = 0x14;
                d[2] = 0xA0;
                for i in 0..32 {
                    d[0x07 + i] = strip.r;
                    d[0x27 + i] = strip.g;
                    d[0x47 + i] = strip.b;
                }
                d[0x6B..0x6E].copy_from_slice(&[logo.r, logo.g, logo.b]);
                self.send(&d)
            }
            Proto::FpsPro => {
                let c = cs[0];
                let mut d = vec![0u8; 263];
                d[0] = 0x0A;
                d[1..4].copy_from_slice(&[c.r, c.g, c.b]);
                d[7] = 0xA0;
                self.send(&d)
            }
            Proto::Raid => {
                let mut d = vec![0u8; 263];
                d[0] = 0x0A;
                for (i, c) in cs.iter().take(2).enumerate() {
                    d[1 + 3 * i..4 + 3 * i].copy_from_slice(&[c.r, c.g, c.b]);
                }
                d[7] = 0xA0;
                self.send(&d)?;
                std::thread::sleep(Duration::from_millis(10));
                Ok(())
            }
            Proto::Haste => {
                let c = cs[0];
                let mut setup = [0u8; 64];
                setup[0] = 0x04;
                setup[1] = 0xF2;
                setup[7] = 0x02;
                self.send(&setup)?;
                let mut d = [0u8; 64];
                d[0] = 0x81;
                d[1..4].copy_from_slice(&[c.r, c.g, c.b]);
                d[7] = 0x02;
                self.send(&d)
            }
            Proto::Dart => {
                // LED ids: 0x10 scroll wheel, 0x00 logo. Mode 0 static,
                // brightness 0x64 (max), speed 0.
                for (led, c) in [(0x10u8, cs[0]), (0x00u8, cs[1])] {
                    let mut d = [0u8; 64];
                    d[0] = 0xD2;
                    d[1] = led;
                    d[2] = 0x00;
                    d[3] = 0x08;
                    d[4..7].copy_from_slice(&[c.r, c.g, c.b]);
                    d[7..10].copy_from_slice(&[c.r, c.g, c.b]);
                    d[10] = 0x64;
                    d[11] = 0x00;
                    self.send(&d)?;
                    std::thread::sleep(Duration::from_millis(2));
                }
                Ok(())
            }
            Proto::AlloyOrigins => {
                let c = cs[0];
                let mut init = [0u8; 64];
                init[0] = 0x04;
                init[1] = 0xF2;
                init[8] = 0x09;
                self.send(&init)?;
                // Nine packets of 16 keys (unused positions get the colour
                // too, which they ignore).
                let mut d = [0u8; 64];
                for i in 0..16 {
                    d[i * 4..i * 4 + 4].copy_from_slice(&[0x81, c.r, c.g, c.b]);
                }
                for _ in 0..9 {
                    self.send(&d)?;
                }
                Ok(())
            }
            Proto::QuadCast => {
                let (top, bottom) = (cs[0], cs[1]);
                let mut d = [0u8; 64];
                d[0..4].copy_from_slice(&[0x81, top.r, top.g, top.b]);
                d[4..8].copy_from_slice(&[0x81, bottom.r, bottom.g, bottom.b]);
                self.send(&d)?;
                std::thread::sleep(Duration::from_millis(15));
                let mut apply = [0u8; 64];
                apply[0] = 0x04;
                apply[1] = 0xF2;
                apply[7] = 0x00;
                apply[8] = 0x01;
                self.send(&apply)
            }
            Proto::Mat => {
                let c = cs[0];
                let mut setup = [0u8; 64];
                setup[0] = 0x04;
                setup[1] = 0xF2;
                setup[8] = 0x02;
                self.send(&setup)?;
                let mut d = [0u8; 64];
                for i in 0..16 {
                    d[i * 4..i * 4 + 4].copy_from_slice(&[0x81, c.r, c.g, c.b]);
                }
                self.send(&d)?;
                self.send(&d)
            }
        }
    }
}

impl RgbDevice for HyperX {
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
        if zone >= self.zones.len() {
            bail!("no zone {zone}");
        }
        self.colors[zone] = color;
        self.send_all()
    }
    fn set_zones(&mut self, colors: &[Rgb]) -> Result<()> {
        for (z, &c) in colors.iter().enumerate().take(self.zones.len()) {
            self.colors[z] = c;
        }
        self.send_all()
    }
    fn min_interval(&self) -> Duration {
        match self.proto {
            // Ten packets per update.
            Proto::AlloyOrigins => Duration::from_millis(66),
            Proto::QuadCast | Proto::Mat | Proto::Raid => Duration::from_millis(50),
            _ => Duration::from_millis(33),
        }
    }
    /// These revert to their own rainbow without regular packets.
    fn refresh_interval(&self) -> Option<Duration> {
        match self.proto {
            Proto::Surge | Proto::FpsPro | Proto::Haste | Proto::QuadCast | Proto::Mat => {
                Some(Duration::from_secs(1))
            }
            _ => None,
        }
    }
    fn experimental(&self) -> bool {
        true
    }
}

fn interface_matches(info: &hidapi::DeviceInfo, model: &Model) -> bool {
    let iface = info.interface_number();
    let iface_ok = model.interface.is_none_or(|i| iface == i || (i == 0 && iface == -1));
    iface_ok && model.usage_page.is_none_or(|p| info.usage_page() == p)
}

fn open_with(api: &HidApi, info: &hidapi::DeviceInfo, proto: Proto) -> Result<Option<(HidDevice, Report)>> {
    let dev = info.open_device(api).context("open")?;
    let mut buf = [0u8; 4096];
    let Ok(n) = dev.get_report_descriptor(&mut buf) else { return Ok(None) };
    let reports = hd::parse(&buf[..n])?;
    let (id, kind) = colour_report(proto);
    // The 64-byte protocols need a report big enough for their packets.
    let min_len = match proto {
        Proto::Surge | Proto::FpsPro | Proto::Raid => 264,
        _ => 65,
    };
    Ok(reports
        .iter()
        .find(|r| r.id == id && r.kind == kind && r.len() >= min_len)
        .cloned()
        .map(|r| (dev, r)))
}

pub fn discover(api: &HidApi) -> Result<Vec<Box<dyn RgbDevice>>> {
    let mut out: Vec<Box<dyn RgbDevice>> = Vec::new();
    let mut errors = Vec::new();
    let mut taken: Vec<(u16, u16, String)> = Vec::new();
    for info in api.device_list().filter(|d| d.vendor_id() == VID_KINGSTON || d.vendor_id() == VID_HP) {
        let Some(model) = MODELS.iter().find(|m| m.vid == info.vendor_id() && m.pid == info.product_id()) else {
            continue;
        };
        if !interface_matches(info, model) {
            continue;
        }
        let serial = info.serial_number().unwrap_or("").trim().to_string();
        let key = (model.vid, model.pid, serial.clone());
        if taken.contains(&key) {
            continue;
        }
        match open_with(api, info, model.proto) {
            Ok(Some((dev, report))) => {
                let names = zone_names(model.proto);
                let id = if serial.is_empty() {
                    format!("hyperx:{:04x}:{:04x}", model.vid, model.pid)
                } else {
                    format!("hyperx:{:04x}:{:04x}:{serial}", model.vid, model.pid)
                };
                taken.push(key);
                out.push(Box::new(HyperX {
                    dev,
                    proto: model.proto,
                    id,
                    name: format!("HyperX {}", model.name),
                    colors: vec![Rgb::default(); names.len()],
                    zones: names.into_iter().map(|n| Zone { name: n.to_string() }).collect(),
                    report,
                }));
            }
            Ok(None) => {}
            Err(e) => errors.push(format!("{:04x}:{:04x}: {e:#}", model.vid, model.pid)),
        }
    }
    if out.is_empty() && !errors.is_empty() {
        bail!(errors.join("; "));
    }
    Ok(out)
}
