//! SteelSeries mice, keyboards and mouse mats over USB HID (VID 0x1038).
//!
//! Protocol facts from OpenRGB's SteelSeries controllers; this is an
//! independent implementation, marked experimental (no SteelSeries device
//! here to test with). One colour per zone.
//!
//! Covered:
//! - Rival 100 / 105 / 106 / 110 (+ DotA 2): 1 zone. Output report 0:
//!   `05 00 R G B`; effect "direct" (`07 00 01`) on the first write.
//! - Rival 300 family (incl. CS:GO / Dota / HP / Acer Predator): logo and
//!   wheel. `08 <zone+1> R G B`; effect `07 <zone+1> 01` on the first write.
//! - Rival 310, Sensei TEN, Sensei 310: logo (0) and wheel (1), 65-byte
//!   `5B 00 <zone> ...` with a static-colour flag.
//! - Rival 600 (+ Dota 2): wheel (0), logo (1), sides (2..7). Report 0x1C:
//!   `1C 27 00 <1<<led> R G B`.
//! - Rival 3 (both firmwares): front/middle/rear/logo (1..4). `05 00 <zone>
//!   R G B <brightness>`; effect "direct" (`06 00 04`) on the first write.
//! - Aerox 3 (wired, 0x1836): front/middle/rear, 65-byte `21 <1<<zone>
//!   R G B at 3+zone*3`. OpenRGB also sends a `2D` packet at start that
//!   resets the DPI presets; it is not sent here.
//! - Apex 3 (10 zones, 33-byte `0A 00 <brightness>` then `0B 00 RGB*10`) and
//!   Apex 3 TKL (8 zones, 65-byte `21 FF RGB*8`, brightness `23 <b>` once).
//! - QcK Prism Cloth mats: top and bottom, 525-byte feature report `0E 00 02
//!   ...` followed by a 65-byte `0D` output report (as OpenRGB's direct mode).
//!
//! Not covered yet: Rival 650/700/710, Rival 5, Aerox 5/9 and the wireless
//! Aerox/Rival models, Apex 5/7/9/Pro (per-key), Apex M750, Arctis headsets.
//!
//! Nothing is ever saved to the device's memory (no save packets are sent).

use super::hid_descriptor::{self as hd, Kind, Report};
use super::{Rgb, RgbDevice, Zone};
use anyhow::{bail, Context, Result};
use hidapi::{HidApi, HidDevice};
use std::time::Duration;

const VID: u16 = 0x1038;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Proto {
    Rival100,
    Rival300,
    Sensei,
    Rival600,
    Rival3,
    Aerox3,
    ApexTZone,
    Apex8Zone,
    QckMat,
}

struct Model {
    pid: u16,
    name: &'static str,
    proto: Proto,
    /// USB interface OpenRGB opens.
    interface: i32,
    /// Vendor usage page, where OpenRGB requires one.
    usage_page: Option<u16>,
}

const fn m(pid: u16, name: &'static str, proto: Proto, interface: i32, usage_page: Option<u16>) -> Model {
    Model { pid, name, proto, interface, usage_page }
}

const MODELS: &[Model] = &[
    m(0x1702, "Rival 100", Proto::Rival100, 0, None),
    m(0x170C, "Rival 100 DotA 2 Edition", Proto::Rival100, 0, None),
    m(0x1814, "Rival 105", Proto::Rival100, 0, None),
    m(0x1816, "Rival 106", Proto::Rival100, 0, None),
    m(0x1729, "Rival 110", Proto::Rival100, 0, None),
    m(0x1710, "Rival 300", Proto::Rival300, 0, None),
    m(0x1714, "Rival 300 (Acer Predator)", Proto::Rival300, 0, None),
    m(0x1394, "Rival 300 CS:GO Fade Edition", Proto::Rival300, 0, None),
    m(0x1716, "Rival 300 CS:GO Fade Edition", Proto::Rival300, 0, None),
    m(0x171A, "Rival 300 CS:GO Hyperbeast Edition", Proto::Rival300, 0, None),
    m(0x1392, "Rival 300 Dota 2 Edition", Proto::Rival300, 0, None),
    m(0x1718, "Rival 300 HP Omen Edition", Proto::Rival300, 0, None),
    m(0x1720, "Rival 310", Proto::Sensei, 0, None),
    m(0x171E, "Rival 310 CS:GO Howl Edition", Proto::Sensei, 0, None),
    m(0x1736, "Rival 310 PUBG Edition", Proto::Sensei, 0, None),
    m(0x1832, "Sensei TEN", Proto::Sensei, 0, None),
    m(0x1834, "Sensei TEN CS:GO Neon Rider Edition", Proto::Sensei, 0, None),
    m(0x1722, "Sensei 310", Proto::Sensei, 0, None),
    m(0x1724, "Rival 600", Proto::Rival600, 0, None),
    m(0x172E, "Rival 600 Dota 2 Edition", Proto::Rival600, 0, None),
    m(0x1824, "Rival 3", Proto::Rival3, 3, None),
    m(0x184C, "Rival 3", Proto::Rival3, 3, None),
    m(0x1836, "Aerox 3", Proto::Aerox3, 3, Some(0xFFC0)),
    m(0x161A, "Apex 3", Proto::ApexTZone, 3, None),
    m(0x1622, "Apex 3 TKL", Proto::Apex8Zone, 1, Some(0xFFC0)),
    m(0x150A, "QcK Prism Cloth Medium", Proto::QckMat, 0, None),
    m(0x150D, "QcK Prism Cloth XL", Proto::QckMat, 0, None),
    m(0x151E, "QcK Prism Cloth XL Destiny Edition", Proto::QckMat, 0, None),
    m(0x1520, "QcK Prism Cloth XL Destiny 2 Lightfall Edition", Proto::QckMat, 0, None),
    m(0x1514, "QcK Prism Cloth XL CS:GO Neon Rider Edition", Proto::QckMat, 0, None),
    m(0x151C, "QcK Prism Cloth XL CS:GO Neo Noir Edition", Proto::QckMat, 0, None),
    m(0x1516, "QcK Prism Cloth 3XL", Proto::QckMat, 0, None),
    m(0x1518, "QcK Prism Cloth 4XL", Proto::QckMat, 0, None),
    m(0x151A, "QcK Prism Cloth 5XL", Proto::QckMat, 0, None),
];

#[cfg(test)]
pub(super) fn usb_ids() -> Vec<(u16, u16)> {
    MODELS.iter().map(|m| (VID, m.pid)).collect()
}

/// Zones: (name, LED ids the zone drives). The ids mean what each
/// protocol's packets expect.
fn zones_for(proto: Proto) -> Vec<(&'static str, Vec<u8>)> {
    match proto {
        Proto::Rival100 => vec![("Logo", vec![0])],
        Proto::Rival300 | Proto::Sensei => vec![("Logo", vec![0]), ("Scroll wheel", vec![1])],
        Proto::Rival600 => vec![("Logo", vec![1]), ("Scroll wheel", vec![0]), ("Sides", (2..=7).collect())],
        Proto::Rival3 => vec![("Front", vec![1]), ("Middle", vec![2]), ("Rear", vec![3]), ("Logo", vec![4])],
        Proto::Aerox3 => vec![("Front", vec![0]), ("Middle", vec![1]), ("Rear", vec![2])],
        Proto::ApexTZone => (0..10u8).map(|i| (ZONE_NAMES[i as usize], vec![i])).collect(),
        Proto::Apex8Zone => (0..8u8).map(|i| (ZONE_NAMES[i as usize], vec![i])).collect(),
        Proto::QckMat => vec![("Top", vec![0]), ("Bottom", vec![1])],
    }
}

const ZONE_NAMES: [&str; 10] =
    ["Zone 1", "Zone 2", "Zone 3", "Zone 4", "Zone 5", "Zone 6", "Zone 7", "Zone 8", "Zone 9", "Zone 10"];

/// The report a protocol writes colours with: (report id, kind).
fn colour_report(proto: Proto) -> (u8, Kind) {
    match proto {
        Proto::Rival600 => (0x1C, Kind::Output),
        Proto::QckMat => (0x00, Kind::Feature),
        _ => (0x00, Kind::Output),
    }
}

pub struct SteelSeries {
    dev: HidDevice,
    proto: Proto,
    id: String,
    name: String,
    zones: Vec<Zone>,
    leds: Vec<Vec<u8>>,
    /// Report used for colours, and (QcK) the 65-byte output report.
    report: Report,
    output: Option<Report>,
    /// Current colour per zone (protocols that send all zones at once).
    colors: Vec<Rgb>,
    /// Mode switch / brightness sent (first colour write).
    ready: bool,
}

impl SteelSeries {
    /// Build a report buffer: report id, then `data` (padded to the report).
    fn buf(report: &Report, data: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; report.len().max(data.len() + 1)];
        b[0] = report.id;
        b[1..1 + data.len()].copy_from_slice(data);
        b
    }

    fn send(&self, report: &Report, data: &[u8]) -> Result<()> {
        let b = Self::buf(report, data);
        match report.kind {
            Kind::Feature => {
                self.dev.send_feature_report(&b)?;
            }
            _ => {
                self.dev.write(&b)?;
            }
        }
        Ok(())
    }

    /// One-time setup before the first colour, so discovery and `--list`
    /// change nothing.
    fn ensure_ready(&mut self) -> Result<()> {
        if self.ready {
            return Ok(());
        }
        let r = self.report.clone();
        match self.proto {
            Proto::Rival100 => self.send(&r, &[0x07, 0x00, 0x01])?,
            Proto::Rival300 => {
                self.send(&r, &[0x07, 0x01, 0x01])?;
                self.send(&r, &[0x07, 0x02, 0x01])?;
            }
            Proto::Rival3 => self.send(&r, &[0x06, 0x00, 0x04])?,
            Proto::Apex8Zone => self.send(&r, &[0x23, 0x10])?,
            _ => {}
        }
        self.ready = true;
        Ok(())
    }

    /// Send one LED's colour (protocols with per-LED packets).
    fn send_led(&self, led: u8, c: Rgb) -> Result<()> {
        let r = &self.report;
        match self.proto {
            Proto::Rival100 => self.send(r, &[0x05, 0x00, c.r, c.g, c.b]),
            Proto::Rival300 => self.send(r, &[0x08, led + 1, c.r, c.g, c.b]),
            Proto::Sensei => {
                let mut d = [0u8; 64];
                d[0x00] = 0x5B;
                d[0x02] = led;
                d[0x13] = 0x01; // static colour
                d[0x1B] = 0x01; // one colour
                d[0x1C..0x1F].copy_from_slice(&[c.r, c.g, c.b]);
                d[0x1F..0x22].copy_from_slice(&[c.r, c.g, c.b]);
                self.send(r, &d)
            }
            // Report id 0x1C is the first byte; data follows it.
            Proto::Rival600 => self.send(r, &[0x27, 0x00, 1 << led, c.r, c.g, c.b]),
            Proto::Rival3 => self.send(r, &[0x05, 0x00, led, c.r, c.g, c.b, 0x64]),
            Proto::Aerox3 => {
                let mut d = [0u8; 64];
                d[0] = 0x21;
                d[1] = 1 << led;
                let o = 2 + led as usize * 3;
                d[o..o + 3].copy_from_slice(&[c.r, c.g, c.b]);
                self.send(r, &d)
            }
            Proto::ApexTZone | Proto::Apex8Zone | Proto::QckMat => Ok(()),
        }
    }

    /// Send every zone at once (protocols with whole-device packets).
    fn send_all(&self) -> Result<()> {
        let r = &self.report;
        let cs = &self.colors;
        match self.proto {
            Proto::ApexTZone => {
                self.send(r, &[0x0A, 0x00, 0x64])?;
                let mut d = vec![0x0B, 0x00];
                for c in cs.iter().take(10) {
                    d.extend_from_slice(&[c.r, c.g, c.b]);
                }
                self.send(r, &d)
            }
            Proto::Apex8Zone => {
                let mut d = vec![0x21, 0xFF];
                for c in cs.iter().take(8) {
                    d.extend_from_slice(&[c.r, c.g, c.b]);
                }
                self.send(r, &d)
            }
            Proto::QckMat => {
                let (top, bottom) = (cs[0], cs[1]);
                let mut d = vec![0u8; 524];
                d[0x00] = 0x0E;
                d[0x02] = 0x02;
                d[0x04..0x07].copy_from_slice(&[top.r, top.g, top.b]);
                d[0x07..0x0A].copy_from_slice(&[0xFF, 0x32, 0xC8]);
                d[0x0D] = 0x01;
                d[0x10..0x13].copy_from_slice(&[bottom.r, bottom.g, bottom.b]);
                d[0x13..0x16].copy_from_slice(&[0xFF, 0x32, 0xC8]);
                d[0x18] = 0x01;
                d[0x19] = 0x01;
                d[0x1B] = 0x01;
                self.send(r, &d)?;
                if let Some(o) = &self.output {
                    self.send(o, &[0x0D])?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn whole_device(&self) -> bool {
        matches!(self.proto, Proto::ApexTZone | Proto::Apex8Zone | Proto::QckMat)
    }
}

impl RgbDevice for SteelSeries {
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
        self.ensure_ready()?;
        self.colors[zone] = color;
        if self.whole_device() {
            return self.send_all();
        }
        for led in self.leds[zone].clone() {
            self.send_led(led, color)?;
        }
        Ok(())
    }
    fn set_zones(&mut self, colors: &[Rgb]) -> Result<()> {
        self.ensure_ready()?;
        for (z, &c) in colors.iter().enumerate().take(self.zones.len()) {
            self.colors[z] = c;
        }
        if self.whole_device() {
            return self.send_all();
        }
        for z in 0..self.zones.len() {
            for led in self.leds[z].clone() {
                self.send_led(led, self.colors[z])?;
            }
        }
        Ok(())
    }
    fn min_interval(&self) -> Duration {
        match self.proto {
            // Several packets per update.
            Proto::Rival600 | Proto::QckMat | Proto::ApexTZone => Duration::from_millis(50),
            _ => Duration::from_millis(33),
        }
    }
    fn experimental(&self) -> bool {
        true
    }
}

/// Does `info` sit on the interface OpenRGB uses? Single-interface devices
/// report -1 on Windows, which counts as interface 0.
fn interface_matches(info: &hidapi::DeviceInfo, model: &Model) -> bool {
    let iface = info.interface_number();
    let iface_ok = iface == model.interface || (model.interface == 0 && iface == -1);
    iface_ok && model.usage_page.is_none_or(|p| info.usage_page() == p)
}

/// Open `info` and return the reports it declares, if it has the colour
/// report this protocol needs.
fn open_with(api: &HidApi, info: &hidapi::DeviceInfo, proto: Proto) -> Result<Option<(HidDevice, Report, Option<Report>)>> {
    let dev = info.open_device(api).context("open")?;
    let mut buf = [0u8; 4096];
    let Ok(n) = dev.get_report_descriptor(&mut buf) else { return Ok(None) };
    let reports = hd::parse(&buf[..n])?;
    let (id, kind) = colour_report(proto);
    let Some(report) = reports.iter().find(|r| r.id == id && r.kind == kind).cloned() else {
        return Ok(None);
    };
    let output = if proto == Proto::QckMat {
        match reports.iter().find(|r| r.id == 0 && r.kind == Kind::Output).cloned() {
            Some(o) => Some(o),
            None => return Ok(None),
        }
    } else {
        None
    };
    Ok(Some((dev, report, output)))
}

pub fn discover(api: &HidApi) -> Result<Vec<Box<dyn RgbDevice>>> {
    let mut out: Vec<Box<dyn RgbDevice>> = Vec::new();
    let mut errors = Vec::new();
    // One device per physical unit: remember which (pid, serial) we took.
    let mut taken: Vec<(u16, String)> = Vec::new();
    for info in api.device_list().filter(|d| d.vendor_id() == VID) {
        let Some(model) = MODELS.iter().find(|m| m.pid == info.product_id()) else { continue };
        if !interface_matches(info, model) {
            continue;
        }
        let serial = info.serial_number().unwrap_or("").trim().to_string();
        if taken.contains(&(model.pid, serial.clone())) {
            continue;
        }
        match open_with(api, info, model.proto) {
            Ok(Some((dev, report, output))) => {
                let zl = zones_for(model.proto);
                let zones = zl.iter().map(|(n, _)| Zone { name: n.to_string() }).collect();
                let leds = zl.into_iter().map(|(_, l)| l).collect::<Vec<_>>();
                let id = if serial.is_empty() {
                    format!("steelseries:{VID:04x}:{:04x}", model.pid)
                } else {
                    format!("steelseries:{VID:04x}:{:04x}:{serial}", model.pid)
                };
                taken.push((model.pid, serial));
                out.push(Box::new(SteelSeries {
                    dev,
                    proto: model.proto,
                    id,
                    name: format!("SteelSeries {}", model.name),
                    colors: vec![Rgb::default(); leds.len()],
                    zones,
                    leds,
                    report,
                    output,
                    ready: false,
                }));
            }
            // Another collection of the same interface may carry the report.
            Ok(None) => {}
            Err(e) => errors.push(format!("{:04x}: {e:#}", model.pid)),
        }
    }
    if out.is_empty() && !errors.is_empty() {
        bail!(errors.join("; "));
    }
    Ok(out)
}
