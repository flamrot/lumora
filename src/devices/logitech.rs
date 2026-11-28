//! Logitech gaming mice over HID++ 2.0.
//!
//! Lighting uses feature 0x8070 (ColorLedEffects). We discover the feature
//! index through the root feature, read each zone's effect list, pick the
//! "fixed colour" effect and send `setZoneEffect` with our RGB values.
//!
//! Only long reports (id 0x11, 20 bytes) are used: on Windows each HID
//! collection only accepts its own report size, and every HID++ 2.0 device
//! accepts long reports for any request.

use super::{Rgb, RgbDevice, Zone};
use anyhow::{anyhow, bail, Context, Result};
use hidapi::{HidApi, HidDevice};
use std::time::{Duration, Instant};

const LOGITECH_VID: u16 = 0x046D;
const HIDPP_USAGE_PAGE: u16 = 0xFF00;
const HIDPP_LONG_USAGE: u16 = 0x0002;
const REPORT_LONG: u8 = 0x11;
const REPORT_LONG_LEN: usize = 20;
/// Wired devices answer on index 0xFF.
const WIRED_INDEX: u8 = 0xFF;
/// Our software id (low nibble of byte 3); lets us recognise our replies.
const SW_ID: u8 = 0x0E;

const FEATURE_ROOT_INDEX: u8 = 0x00;
const FEATURE_DEVICE_NAME: u16 = 0x0005;
const FEATURE_COLOR_LED_EFFECTS: u16 = 0x8070;

const EFFECT_ID_FIXED: u16 = 0x0001;
const TIMEOUT: Duration = Duration::from_millis(500);

struct HidPP {
    dev: HidDevice,
    index: u8,
}

impl HidPP {
    /// Send a long request and wait for the matching reply.
    fn request(&self, feature_idx: u8, function: u8, params: &[u8]) -> Result<[u8; 16]> {
        let mut buf = [0u8; REPORT_LONG_LEN];
        buf[0] = REPORT_LONG;
        buf[1] = self.index;
        buf[2] = feature_idx;
        buf[3] = (function << 4) | SW_ID;
        let n = params.len().min(16);
        buf[4..4 + n].copy_from_slice(&params[..n]);
        self.dev.write(&buf).context("HID write failed")?;

        let deadline = Instant::now() + TIMEOUT;
        let mut rx = [0u8; 64];
        while Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            let len = self
                .dev
                .read_timeout(&mut rx, left.as_millis().max(1) as i32)
                .context("HID read failed")?;
            if len < 7 || rx[1] != self.index {
                continue;
            }
            // HID++ 2.0 error: [id, dev, 0xFF, feature_idx, fn|sw, code]
            if rx[2] == 0xFF && rx[3] == feature_idx && rx[4] == buf[3] {
                bail!("HID++ error 0x{:02X} (feature idx {feature_idx}, fn {function})", rx[5]);
            }
            // HID++ 1.0 error: [id, dev, 0x8F, sub_id, addr, code]
            if rx[2] == 0x8F && rx[3] == feature_idx {
                bail!("HID++ 1.0 error 0x{:02X}", rx[5]);
            }
            if rx[2] == feature_idx && rx[3] == buf[3] {
                let mut out = [0u8; 16];
                let avail = len.saturating_sub(4).min(16);
                out[..avail].copy_from_slice(&rx[4..4 + avail]);
                return Ok(out);
            }
        }
        bail!("timed out waiting for HID++ reply")
    }

    /// Root.getFeature(id) -> feature index, or None if unsupported.
    fn feature_index(&self, feature: u16) -> Result<Option<u8>> {
        let r = self.request(FEATURE_ROOT_INDEX, 0, &feature.to_be_bytes())?;
        Ok((r[0] != 0).then_some(r[0]))
    }

    fn device_name(&self) -> Option<String> {
        let idx = self.feature_index(FEATURE_DEVICE_NAME).ok()??;
        let len = self.request(idx, 0, &[]).ok()?[0] as usize;
        let mut name = Vec::with_capacity(len);
        while name.len() < len {
            let chunk = self.request(idx, 1, &[name.len() as u8]).ok()?;
            let take = (len - name.len()).min(16);
            name.extend_from_slice(&chunk[..take]);
        }
        let s = String::from_utf8_lossy(&name).trim_end_matches('\0').trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

struct LedZone {
    zone_index: u8,
    fixed_effect_index: u8,
}

pub struct LogitechMouse {
    hid: HidPP,
    id: String,
    name: String,
    led_feature: u8,
    led_zones: Vec<LedZone>,
    zones: Vec<Zone>,
    /// Write to flash too (one-shot CLI changes). The app keeps this off:
    /// it re-applies colours itself and animations must not wear flash.
    persist: bool,
}

fn location_name(loc: u16, n: usize) -> String {
    match loc {
        0x0001 => "Primary".into(),
        0x0002 => "Logo".into(),
        0x0003 => "Left side".into(),
        0x0004 => "Right side".into(),
        _ => format!("Zone {}", n + 1),
    }
}

impl LogitechMouse {
    fn open(api: &HidApi, info: &hidapi::DeviceInfo) -> Result<Option<Self>> {
        let dev = info.open_device(api).context("could not open HID++ interface")?;
        let hid = HidPP { dev, index: WIRED_INDEX };

        let Some(led_feature) = hid.feature_index(FEATURE_COLOR_LED_EFFECTS)? else {
            return Ok(None); // Logitech device without RGB (e.g. receiver, keyboard)
        };

        // getInfo -> [zone_count, ...]
        let zone_count = hid.request(led_feature, 0, &[])?[0];
        let mut led_zones = Vec::new();
        let mut zones = Vec::new();
        for z in 0..zone_count {
            // getZoneInfo(z) -> [zone, location_hi, location_lo, effect_count]
            let zi = hid.request(led_feature, 1, &[z])?;
            let location = u16::from_be_bytes([zi[1], zi[2]]);
            let effect_count = zi[3];
            // getZoneEffectInfo(z, e) -> [zone, effect, id_hi, id_lo, ...]
            let fixed = (0..effect_count).find(|&e| {
                hid.request(led_feature, 2, &[z, e])
                    .map(|r| u16::from_be_bytes([r[2], r[3]]) == EFFECT_ID_FIXED)
                    .unwrap_or(false)
            });
            if let Some(fixed_effect_index) = fixed {
                zones.push(Zone { name: location_name(location, zones.len()) });
                led_zones.push(LedZone { zone_index: z, fixed_effect_index });
            }
        }
        if led_zones.is_empty() {
            return Ok(None);
        }

        let name = hid
            .device_name()
            .or_else(|| info.product_string().map(str::to_string))
            .unwrap_or_else(|| format!("Logitech {:04x}", info.product_id()));
        let id = match info.serial_number().filter(|s| !s.is_empty()) {
            Some(s) => format!("logitech:{:04x}:{:04x}:{s}", info.vendor_id(), info.product_id()),
            None => format!("logitech:{:04x}:{:04x}", info.vendor_id(), info.product_id()),
        };

        Ok(Some(Self { hid, id, name, led_feature, led_zones, zones, persist: false }))
    }
}

impl RgbDevice for LogitechMouse {
    fn id(&self) -> String {
        self.id.clone()
    }
    fn name(&self) -> String {
        format!("Logitech {}", self.name.trim_start_matches("Logitech").trim())
    }
    fn zones(&self) -> &[Zone] {
        &self.zones
    }
    fn set_persistent(&mut self, persist: bool) {
        self.persist = persist;
    }
    fn set_zone_color(&mut self, zone: usize, c: Rgb) -> Result<()> {
        let z = self.led_zones.get(zone).ok_or_else(|| anyhow!("no zone {zone}"))?;
        // setZoneEffect: zone, effect index, 10 effect params, persistence.
        // Fixed-colour params: R, G, B, ramp(0 = default).
        // Persistence: 0 = RAM only, 1 = RAM and flash (see libratbag).
        let mut p = [0u8; 13];
        p[0] = z.zone_index;
        p[1] = z.fixed_effect_index;
        p[2] = c.r;
        p[3] = c.g;
        p[4] = c.b;
        p[12] = u8::from(self.persist);
        self.hid.request(self.led_feature, 3, &p)?;
        Ok(())
    }
}

pub fn discover(api: &HidApi) -> Result<Vec<Box<dyn RgbDevice>>> {
    let mut out: Vec<Box<dyn RgbDevice>> = Vec::new();
    let mut errors = Vec::new();
    for info in api.device_list().filter(|d| {
        d.vendor_id() == LOGITECH_VID
            && d.usage_page() == HIDPP_USAGE_PAGE
            && d.usage() == HIDPP_LONG_USAGE
    }) {
        match LogitechMouse::open(api, info) {
            Ok(Some(m)) => out.push(Box::new(m)),
            Ok(None) => {}
            Err(e) => errors.push(format!("{:04x}: {e:#}", info.product_id())),
        }
    }
    if out.is_empty() && !errors.is_empty() {
        bail!(errors.join("; "));
    }
    Ok(out)
}
