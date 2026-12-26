//! Gigabyte RGB Fusion 2 motherboard lighting over USB HID (ITE IT8297 /
//! IT5702 / IT5711 / IT8950 controllers, and the 0414:A100 variant).
//!
//! Protocol facts as documented by the OpenRGB project; this is an
//! independent implementation. Every command is a 64-byte feature report
//! with report ID 0xCC on the vendor interface (usage page 0xFF89, usage
//! 0xCC):
//!   - info: send `CC 60`, then read feature report CC: product, device
//!     number, firmware, LED counts, support flags, product name (28 chars).
//!   - per-zone effect: header 0x20+n (LED n < 8) or 0x90+(n-8) (LED 8..10),
//!     zone mask 1<<n, effect 1 = static, max brightness, colour as B,G,R,0.
//!   - apply: `CC 28` + the mask of zones just set.
//!   - setup: `CC 48 00` (leave Windows Dynamic Lighting mode, when the
//!     controller supports it), clear effects 0x20..0x27 (+0x90..0x92 on
//!     IT5711), fast apply, `CC 31 00` (no audio beat mode), and `CC 32 00`
//!     so ARGB headers follow the effect engine (one colour per header).
//! Nothing is ever saved to flash (`CC 5E` is never sent).
//!
//! Zones come from OpenRGB's generic layout for each controller, since the
//! exact per-board layout needs the board's name. Writing to a zone a board
//! doesn't wire up does nothing.

use super::{Rgb, RgbDevice, Zone};
use anyhow::{bail, Context, Result};
use hidapi::{HidApi, HidDevice};
use std::time::Duration;

const ITE_VID: u16 = 0x048D;
const GC_VID: u16 = 0x0414;
/// (vid, pid) pairs OpenRGB detects.
const SUPPORTED: &[(u16, u16)] = &[
    (ITE_VID, 0x8297),
    (ITE_VID, 0x8950),
    (ITE_VID, 0x5702),
    (ITE_VID, 0x5711),
    (GC_VID, 0xA100),
];

#[cfg(test)]
pub(super) fn usb_ids() -> Vec<(u16, u16)> {
    SUPPORTED.to_vec()
}
const USAGE_PAGE: u16 = 0xFF89;
const USAGE: u16 = 0xCC;
const REPORT_ID: u8 = 0xCC;
const LEN: usize = 64;
const EFFECT_STATIC: u8 = 1;

/// One zone: its LED index (-1 = every zone at once) and name.
struct GbZone {
    led: i32,
    name: String,
}

pub struct Fusion2 {
    dev: HidDevice,
    pid: u16,
    /// Info report flags (bit 1: has a Dynamic Lighting mode to leave).
    support_flags: u8,
    /// Setup sent (on the first colour write).
    ready: bool,
    id: String,
    name: String,
    map: Vec<GbZone>,
    zones: Vec<Zone>,
}

fn cmd(dev: &HidDevice, a: u8, b: u8, c: u8) -> Result<()> {
    let mut buf = [0u8; LEN];
    buf[0] = REPORT_ID;
    buf[1] = a;
    buf[2] = b;
    buf[3] = c;
    dev.send_feature_report(&buf).with_context(|| format!("RGB Fusion command 0x{a:02X}"))?;
    Ok(())
}

/// The generic zone layout OpenRGB uses for each controller.
fn layout(pid: u16, device_num: u8) -> Vec<GbZone> {
    let z = |led: i32, name: &str| GbZone { led, name: name.to_string() };
    let leds = |range: &[i32]| range.iter().map(|&n| z(n, &format!("LED {}", n + 1))).collect::<Vec<_>>();
    match (pid, device_num) {
        // Controller with a single combined output: one zone for everything.
        (0xA100, _) => vec![z(-1, "All lights")],
        (0x5711, 1) => leds(&[0, 1, 2, 3, 4, 8, 9, 10]),
        (0x5711, _) => {
            let mut v = vec![z(5, "ARGB 1"), z(6, "ARGB 2"), z(7, "ARGB 3"), z(8, "ARGB 4")];
            // LED 9 shares its slot with ARGB 4 on this layout.
            v.extend(leds(&[0, 1, 2, 3, 4, 9, 10]));
            v
        }
        (0x8950, n) if n != 1 => vec![z(2, "ARGB 1"), z(3, "ARGB 2")],
        (_, 1) => leds(&[0, 1, 2, 3, 4, 5, 6, 7]),
        _ => {
            let mut v = vec![z(5, "ARGB 1 (D_LED1)"), z(6, "ARGB 2 (D_LED2)")];
            v.extend(leds(&[0, 1, 2, 3, 4, 7]));
            v
        }
    }
}

impl Fusion2 {
    fn open(api: &HidApi, info: &hidapi::DeviceInfo) -> Result<Self> {
        let dev = info.open_device(api).context("open")?;
        let pid = info.product_id();

        // Info report: must answer with the full IT8297 report.
        cmd(&dev, 0x60, 0, 0)?;
        let mut r = [0u8; LEN];
        r[0] = REPORT_ID;
        let n = dev.get_feature_report(&mut r).context("reading controller info")?;
        if n < LEN || r[0] != REPORT_ID {
            bail!("controller info report too short ({n} bytes)");
        }
        let device_num = r[2];
        let support_flags = r[11];
        let product: String = r[12..40].iter().take_while(|&&b| b != 0).map(|&b| b as char).collect();
        let product = product.trim().to_string();

        let map = layout(pid, device_num);
        let zones = map.iter().map(|z| Zone { name: z.name.clone() }).collect();
        let serial = info.serial_number().unwrap_or("").trim().to_string();
        let id = if serial.is_empty() {
            format!("gigabyte:{:04x}:{pid:04x}", info.vendor_id())
        } else {
            format!("gigabyte:{:04x}:{pid:04x}:{serial}", info.vendor_id())
        };
        let shown = if product.is_empty() { "motherboard".to_string() } else { product };
        Ok(Self {
            dev,
            pid,
            id,
            name: format!("Gigabyte RGB Fusion ({shown})"),
            map,
            zones,
            support_flags,
            ready: false,
        })
    }

    /// Setup, as the vendor tool does (never saves to flash). Run on the
    /// first colour write, so discovery and `--list` never change lighting.
    fn ensure_ready(&mut self) -> Result<()> {
        if self.ready {
            return Ok(());
        }
        let (dev, pid) = (&self.dev, self.pid);
        if self.support_flags & 0x02 != 0 {
            cmd(dev, 0x48, 0, 0)?; // leave Dynamic Lighting mode
        }
        for reg in 0x20..=0x27u8 {
            cmd(dev, reg, 0, 0)?;
        }
        if pid == 0x5711 {
            for reg in 0x90..=0x92u8 {
                cmd(dev, reg, 0, 0)?;
            }
        }
        cmd(dev, 0x28, 0xFF, if pid == 0x5711 { 0x07 } else { 0x00 })?;
        cmd(dev, 0x31, 0, 0)?; // no audio beat mode
        cmd(dev, 0x32, 0, 0)?; // ARGB headers follow the effect engine
        std::thread::sleep(Duration::from_millis(50));
        self.ready = true;
        Ok(())
    }

    /// Static effect with colour `c` on one zone; returns its zone mask.
    fn set_effect(&self, led: i32, c: Rgb) -> Result<u32> {
        let mut p = [0u8; LEN];
        p[0] = REPORT_ID;
        let (header, mask) = if led < 0 || self.pid == 0xA100 {
            (0x20u8, if self.pid == 0x5711 { 0x07FFu32 } else { 0xFF })
        } else if led < 8 {
            (0x20 + led as u8, 1u32 << led)
        } else if led < 11 {
            (0x90 + (led - 8) as u8, 1u32 << led)
        } else {
            bail!("no LED {led}");
        };
        p[1] = header;
        p[2..6].copy_from_slice(&mask.to_le_bytes());
        p[11] = EFFECT_STATIC;
        p[12] = 0xFF; // max brightness
        p[13] = 0x00; // min brightness
        p[14] = c.b;
        p[15] = c.g;
        p[16] = c.r;
        self.dev.send_feature_report(&p).context("RGB Fusion effect")?;
        Ok(mask)
    }

    fn apply(&self, mask: u32) -> Result<()> {
        let mut p = [0u8; LEN];
        p[0] = REPORT_ID;
        p[1] = 0x28;
        p[2..6].copy_from_slice(&mask.to_le_bytes());
        self.dev.send_feature_report(&p).context("RGB Fusion apply")?;
        Ok(())
    }
}

impl RgbDevice for Fusion2 {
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
        self.ensure_ready()?;
        let Some(z) = self.map.get(zone) else { bail!("no zone {zone}") };
        let mask = self.set_effect(z.led, color)?;
        self.apply(mask)
    }
    fn set_zones(&mut self, colors: &[Rgb]) -> Result<()> {
        self.ensure_ready()?;
        let mut mask = 0u32;
        for (z, &c) in self.map.iter().zip(colors) {
            mask |= self.set_effect(z.led, c)?;
        }
        self.apply(mask)
    }
    /// Each update is one report per zone plus an apply.
    fn min_interval(&self) -> Duration {
        Duration::from_millis(50)
    }
    fn experimental(&self) -> bool {
        true
    }
}

pub fn discover(api: &HidApi) -> Result<Vec<Box<dyn RgbDevice>>> {
    let mut found: Vec<Box<dyn RgbDevice>> = Vec::new();
    let mut errors = Vec::new();
    for info in api.device_list().filter(|d| {
        SUPPORTED.contains(&(d.vendor_id(), d.product_id())) && d.usage_page() == USAGE_PAGE && d.usage() == USAGE
    }) {
        match Fusion2::open(api, info) {
            Ok(d) => found.push(Box::new(d)),
            Err(e) => errors.push(format!("{:04x}:{:04x}: {e:#}", info.vendor_id(), info.product_id())),
        }
    }
    if found.is_empty() && !errors.is_empty() {
        bail!("{}", errors.join("; "));
    }
    Ok(found)
}
