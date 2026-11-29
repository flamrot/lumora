//! Logitech gaming devices over HID++ 2.0, wired or behind a Lightspeed /
//! Unifying receiver.
//!
//! Lighting features, tried in this order:
//! - 0x8081 PerKeyLighting v2 (G915/G815/G513 keyboards): one "Keyboard"
//!   zone, plus a per-key layout from the key bitmap (GetInfo pages);
//!   per-key frames use range and individual updates, then a frame end.
//! - 0x8070 ColorLedEffects (most G mice, e.g. the G502 HERO): read each
//!   zone's effect list, pick "fixed colour", `setZoneEffect` with RGB.
//! - 0x8071 RGBEffects (newer devices, e.g. G502 X): the same per cluster,
//!   after claiming software control (released again on drop).
//!
//! Only long reports (id 0x11, 20 bytes) are used: on Windows each HID
//! collection only accepts its own report size, and every HID++ 2.0 device
//! accepts long reports for any request.
//!
//! The wired 0x8070 path is confirmed on real hardware (G502 HERO); wireless
//! devices and the 0x8071 / 0x8081 paths are marked experimental.
//! Nothing here changes a device's mode during discovery, and nothing is
//! written to flash unless `set_persistent(true)` (one-shot CLI changes).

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

/// Lightspeed / Unifying receivers: paired devices sit at indices 1..=6.
const RECEIVER_PIDS: &[u16] = &[0xC52B, 0xC539, 0xC53A, 0xC53F, 0xC541, 0xC545, 0xC547, 0xC548];
const RECEIVER_SLOTS: std::ops::RangeInclusive<u8> = 1..=6;

const FEATURE_ROOT_INDEX: u8 = 0x00;
const FEATURE_DEVICE_NAME: u16 = 0x0005;
const FEATURE_COLOR_LED_EFFECTS: u16 = 0x8070;
const FEATURE_RGB_EFFECTS: u16 = 0x8071;
const FEATURE_PER_KEY_V2: u16 = 0x8081;

const EFFECT_ID_FIXED: u16 = 0x0001;
const TIMEOUT: Duration = Duration::from_millis(500);
/// Shorter wait when probing receiver slots (empty or asleep slots).
const PROBE_TIMEOUT: Duration = Duration::from_millis(300);

struct HidPP {
    dev: HidDevice,
    index: u8,
    timeout: Duration,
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

        let deadline = Instant::now() + self.timeout;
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

/// How this device's lights are driven.
enum Lights {
    /// 0x8070 zones (the confirmed path, unchanged).
    Zones8070 { feature: u8, zones: Vec<LedZone> },
    /// 0x8071 clusters; software control is claimed on the first write.
    Clusters8071 { feature: u8, clusters: Vec<LedZone>, claimed: bool },
    /// 0x8081 per-key keyboard. `rgb` is the 0x8071 index used to claim
    /// software control, when the device has it. `keys`: the key (zone) ids
    /// the keyboard reports, in `led_layout` order (empty if unknown).
    PerKey8081 { feature: u8, rgb: Option<u8>, claimed: bool, keys: Vec<u8> },
}

/// 0x8081 key ids present on the keyboard: GetInfo pages 0..3, each a
/// 14-byte LSB-first bitmap of 112 ids (id = page * 112 + bit; id 0 unused).
/// Ids above 255 can't be addressed by the Set* functions and are dropped.
fn keys_8081(hid: &HidPP, feature: u8) -> Vec<u8> {
    let mut keys = Vec::new();
    for page in 0u8..3 {
        // getInfo(typeOfInfo = page) -> [type_hi, type_lo, bitmap x14]
        // A page that can't be read: no per-key layout at all (the keyboard
        // stays on full-keyboard writes rather than leave keys unmanaged).
        let Ok(r) = hid.request(feature, 0, &[0x00, page, 0x00]) else { return Vec::new() };
        for bit in usize::from(page == 0)..112 {
            if r[2 + bit / 8] & (1 << (bit % 8)) != 0 {
                let id = page as usize * 112 + bit;
                if id <= 255 {
                    keys.push(id as u8);
                }
            }
        }
    }
    keys
}

/// Name and position of a 0x8081 key id (Solaar's KEYCODES numbering): ids
/// 1..=103 are HID keyboard usages minus 3, 104..=111 the modifiers (usage
/// 0xE0..=0xE7); the rest are Logitech extras.
fn key_8081(id: u8) -> (String, Option<(f32, f32, f32)>) {
    let usage = match id {
        1..=103 => Some(id + 3),
        104..=111 => Some(id - 104 + 0xE0),
        _ => None,
    };
    if let Some(&(name, _, x, y, w)) = usage.and_then(super::key_layout::by_usage) {
        return (name.to_string(), Some((x, y, w)));
    }
    let name = match id {
        153 => "Brightness".to_string(),
        155 => "Play/Pause".to_string(),
        156 => "Mute".to_string(),
        157 => "Next".to_string(),
        158 => "Previous".to_string(),
        180..=184 => format!("G{}", id - 179),
        210 => "Logo".to_string(),
        _ => format!("Key {id}"),
    };
    (name, None)
}

/// Per-key layout for the reported 0x8081 key ids (all in zone 0). Keys
/// without a standard position (G-keys, media, logo, ...) go in a row below.
fn layout_8081(keys: &[u8]) -> super::LedLayout {
    let mut extra_x = 0.0f32;
    let rects = keys
        .iter()
        .map(|&id| match key_8081(id) {
            (name, Some((x, y, w))) => (name, x, y, w, 1.0, 0),
            (name, None) => {
                let r = (name, extra_x, 6.5, 1.0, 1.0, 0);
                extra_x += 1.0;
                r
            }
        })
        .collect();
    super::LedLayout::from_rects(rects)
}

pub struct LogitechMouse {
    hid: HidPP,
    id: String,
    name: String,
    lights: Lights,
    zones: Vec<Zone>,
    /// Per-key layout (0x8081 keyboards whose key list could be read).
    layout: Option<super::LedLayout>,
    /// Write to flash too (one-shot CLI changes). The app keeps this off:
    /// it re-applies colours itself and animations must not wear flash.
    persist: bool,
    experimental: bool,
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

/// 0x8070: zones with a "fixed colour" effect.
fn zones_8070(hid: &HidPP, feature: u8) -> Result<(Vec<LedZone>, Vec<Zone>)> {
    // getInfo -> [zone_count, ...]
    let zone_count = hid.request(feature, 0, &[])?[0];
    let mut led_zones = Vec::new();
    let mut zones = Vec::new();
    for z in 0..zone_count {
        // getZoneInfo(z) -> [zone, location_hi, location_lo, effect_count]
        let zi = hid.request(feature, 1, &[z])?;
        let location = u16::from_be_bytes([zi[1], zi[2]]);
        let effect_count = zi[3];
        // getZoneEffectInfo(z, e) -> [zone, effect, id_hi, id_lo, ...]
        let fixed = (0..effect_count).find(|&e| {
            hid.request(feature, 2, &[z, e])
                .map(|r| u16::from_be_bytes([r[2], r[3]]) == EFFECT_ID_FIXED)
                .unwrap_or(false)
        });
        if let Some(fixed_effect_index) = fixed {
            zones.push(Zone { name: location_name(location, zones.len()) });
            led_zones.push(LedZone { zone_index: z, fixed_effect_index });
        }
    }
    Ok((led_zones, zones))
}

/// 0x8071: clusters with a "fixed colour" (static) effect. All requests use
/// function 0 (getInfo) with different selectors, as the spec describes.
fn clusters_8071(hid: &HidPP, feature: u8) -> Result<(Vec<LedZone>, Vec<Zone>)> {
    // getInfo(0xFF, 0xFF) -> [.., .., cluster_count, ...]
    let count = hid.request(feature, 0, &[0xFF, 0xFF, 0x00])?[2];
    let mut led = Vec::new();
    let mut zones = Vec::new();
    for c in 0..count.min(16) {
        // getInfo(cluster, 0xFF) -> [.., .., loc_hi, loc_lo, effect_count]
        let Ok(ci) = hid.request(feature, 0, &[c, 0xFF]) else { continue };
        let location = u16::from_be_bytes([ci[2], ci[3]]);
        let effects = ci[4];
        // getInfo(cluster, effect) -> [.., .., id_hi, id_lo, ...]
        let fixed = (0..effects).find(|&e| {
            hid.request(feature, 0, &[c, e, 0x00, 0x00])
                .map(|r| u16::from_be_bytes([r[2], r[3]]) == EFFECT_ID_FIXED)
                .unwrap_or(false)
        });
        if let Some(fixed_effect_index) = fixed {
            zones.push(Zone { name: location_name(location, zones.len()) });
            led.push(LedZone { zone_index: c, fixed_effect_index });
        }
    }
    Ok((led, zones))
}

impl LogitechMouse {
    /// `wireless`: reached through a receiver (experimental).
    fn open(hid: HidPP, info: &hidapi::DeviceInfo, id: String, wireless: bool) -> Result<Option<Self>> {
        let mut layout = None;
        let (lights, zones, new_path) = if let Some(f) = hid.feature_index(FEATURE_PER_KEY_V2)? {
            let rgb = hid.feature_index(FEATURE_RGB_EFFECTS).ok().flatten();
            // Read-only: which keys exist (for the per-key layout).
            let keys = keys_8081(&hid, f);
            if !keys.is_empty() {
                layout = Some(layout_8081(&keys));
            }
            (Lights::PerKey8081 { feature: f, rgb, claimed: false, keys }, vec![Zone { name: "Keyboard".into() }], true)
        } else if let Some(f) = hid.feature_index(FEATURE_COLOR_LED_EFFECTS)? {
            let (led, zones) = zones_8070(&hid, f)?;
            (Lights::Zones8070 { feature: f, zones: led }, zones, false)
        } else if let Some(f) = hid.feature_index(FEATURE_RGB_EFFECTS)? {
            let (led, zones) = clusters_8071(&hid, f)?;
            (Lights::Clusters8071 { feature: f, clusters: led, claimed: false }, zones, true)
        } else {
            return Ok(None); // Logitech device without RGB (e.g. receiver, plain keyboard)
        };
        if zones.is_empty() {
            return Ok(None);
        }

        let name = hid
            .device_name()
            .or_else(|| info.product_string().map(str::to_string))
            .unwrap_or_else(|| format!("Logitech {:04x}", info.product_id()));
        // Back to the normal timeout once the device has answered.
        let hid = HidPP { timeout: TIMEOUT, ..hid };
        Ok(Some(Self { hid, id, name, lights, zones, layout, persist: false, experimental: wireless || new_path }))
    }

    /// 0x8081: claim software control (via 0x8071, if present) once.
    fn claim_8081(&mut self) -> Result<()> {
        if let Lights::PerKey8081 { rgb, claimed: false, .. } = self.lights {
            if let Some(f) = rgb {
                self.sw_control(f, true)?;
            }
            if let Lights::PerKey8081 { claimed, .. } = &mut self.lights {
                *claimed = true;
            }
        }
        Ok(())
    }

    /// 0x8071 software control: [set, mode, flags]. Mode 3 with flags 5
    /// (effect control + NV config) on claim; 0/0 hands back to firmware.
    fn sw_control(&self, rgb_feature: u8, on: bool) -> Result<()> {
        let p = if on { [0x01, 0x03, 0x05] } else { [0x01, 0x00, 0x00] };
        self.hid.request(rgb_feature, 5, &p)?;
        Ok(())
    }
}

impl Drop for LogitechMouse {
    fn drop(&mut self) {
        // Hand 0x8071 devices back to their own effects.
        let feature = match self.lights {
            Lights::Clusters8071 { feature, claimed: true, .. } => Some(feature),
            Lights::PerKey8081 { rgb: Some(f), claimed: true, .. } => Some(f),
            _ => None,
        };
        if let Some(f) = feature {
            let _ = self.sw_control(f, false);
        }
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
    fn experimental(&self) -> bool {
        self.experimental
    }
    fn set_zone_color(&mut self, zone: usize, c: Rgb) -> Result<()> {
        let persist = u8::from(self.persist);
        match &self.lights {
            Lights::Zones8070 { feature, zones } => {
                let z = zones.get(zone).ok_or_else(|| anyhow!("no zone {zone}"))?;
                // setZoneEffect: zone, effect index, 10 effect params, persistence.
                // Fixed-colour params: R, G, B, ramp(0 = default).
                // Persistence: 0 = RAM only, 1 = RAM and flash (see libratbag).
                let mut p = [0u8; 13];
                p[0] = z.zone_index;
                p[1] = z.fixed_effect_index;
                p[2] = c.r;
                p[3] = c.g;
                p[4] = c.b;
                p[12] = persist;
                self.hid.request(*feature, 3, &p)?;
            }
            Lights::Clusters8071 { feature, clusters, claimed } => {
                let (feature, claimed) = (*feature, *claimed);
                let z = clusters.get(zone).ok_or_else(|| anyhow!("no zone {zone}"))?;
                let (ci, ei) = (z.zone_index, z.fixed_effect_index);
                if !claimed {
                    self.sw_control(feature, true)?;
                    if let Lights::Clusters8071 { claimed, .. } = &mut self.lights {
                        *claimed = true;
                    }
                }
                // setEffectByIndex: cluster, effect, R, G, B, 0x02 ("fixed
                // colour" marker, left 0 for black), ..., persistence at [12].
                let mut p = [0u8; 13];
                p[0] = ci;
                p[1] = ei;
                p[2] = c.r;
                p[3] = c.g;
                p[4] = c.b;
                if c != Rgb::default() {
                    p[5] = 0x02;
                }
                p[12] = persist;
                self.hid.request(feature, 1, &p)?;
            }
            Lights::PerKey8081 { feature, .. } => {
                let feature = *feature;
                if zone != 0 {
                    bail!("no zone {zone}");
                }
                self.claim_8081()?;
                // setRangeRgbZones: [first key, last key, R, G, B]; key ids
                // start at 1. Then frameEnd shows the frame.
                self.hid.request(feature, 5, &[0x01, 0xFF, c.r, c.g, c.b])?;
                self.hid.request(feature, 7, &[0u8; 4])?;
            }
        }
        Ok(())
    }

    fn led_layout(&self) -> Option<&super::LedLayout> {
        self.layout.as_ref()
    }

    /// 0x8081 per-key frame: runs of 3+ keys (in layout order) with the same
    /// colour use setRangeRgbZones [first, last, R, G, B] (ids in between
    /// that aren't in the run are absent keys, so the range is safe); the
    /// rest go 4 keys per setIndividualRgbZones [id, R, G, B] x4. Then
    /// frameEnd shows the frame.
    fn set_leds(&mut self, colors: &[Rgb]) -> Result<()> {
        let (feature, keys) = match &self.lights {
            Lights::PerKey8081 { feature, keys, .. } if !keys.is_empty() => (*feature, keys.clone()),
            _ => bail!("this device has no per-key control"),
        };
        self.claim_8081()?;
        let items: Vec<(u8, Rgb)> = keys.iter().copied().zip(colors.iter().copied()).collect();
        let mut singles: Vec<(u8, Rgb)> = Vec::new();
        let mut i = 0;
        while i < items.len() {
            let c = items[i].1;
            let mut j = i + 1;
            while j < items.len() && items[j].1 == c {
                j += 1;
            }
            if j - i >= 3 {
                let (first, last) = (items[i].0, items[j - 1].0);
                self.hid.request(feature, 5, &[first, last, c.r, c.g, c.b])?;
            } else {
                singles.extend_from_slice(&items[i..j]);
            }
            i = j;
        }
        for chunk in singles.chunks(4) {
            let mut p = [0u8; 16];
            for (k, &(id, c)) in chunk.iter().enumerate() {
                p[k * 4..k * 4 + 4].copy_from_slice(&[id, c.r, c.g, c.b]);
            }
            self.hid.request(feature, 1, &p[..chunk.len() * 4])?;
        }
        self.hid.request(feature, 7, &[0u8; 4])?;
        Ok(())
    }
}

fn serial_of(info: &hidapi::DeviceInfo) -> Option<&str> {
    info.serial_number().filter(|s| !s.is_empty())
}

pub fn discover(api: &HidApi) -> Result<Vec<Box<dyn RgbDevice>>> {
    let mut wired: Vec<LogitechMouse> = Vec::new();
    let mut wireless: Vec<LogitechMouse> = Vec::new();
    let mut errors = Vec::new();
    for info in api.device_list().filter(|d| {
        d.vendor_id() == LOGITECH_VID
            && d.usage_page() == HIDPP_USAGE_PAGE
            && d.usage() == HIDPP_LONG_USAGE
    }) {
        let pid = info.product_id();
        if RECEIVER_PIDS.contains(&pid) {
            // Each paired device answers on its own slot; empty or sleeping
            // slots just don't answer and are skipped.
            for slot in RECEIVER_SLOTS {
                let Ok(dev) = info.open_device(api) else { break };
                let hid = HidPP { dev, index: slot, timeout: PROBE_TIMEOUT };
                let id = match serial_of(info) {
                    Some(s) => format!("logitech:046d:{pid:04x}:{slot}:{s}"),
                    None => format!("logitech:046d:{pid:04x}:{slot}"),
                };
                if let Ok(Some(m)) = LogitechMouse::open(hid, info, id, true) {
                    wireless.push(m);
                }
            }
            continue;
        }
        let opened = info
            .open_device(api)
            .context("could not open HID++ interface")
            .and_then(|dev| {
                let id = match serial_of(info) {
                    Some(s) => format!("logitech:{:04x}:{:04x}:{s}", info.vendor_id(), pid),
                    None => format!("logitech:{:04x}:{:04x}", info.vendor_id(), pid),
                };
                LogitechMouse::open(HidPP { dev, index: WIRED_INDEX, timeout: TIMEOUT }, info, id, false)
            });
        match opened {
            Ok(Some(m)) => wired.push(m),
            Ok(None) => {}
            Err(e) => errors.push(format!("{pid:04x}: {e:#}")),
        }
    }
    // A device plugged in by cable can also show up through its receiver:
    // keep the wired one (matched by name).
    wireless.retain(|w| !wired.iter().any(|d| d.name == w.name));
    let mut out: Vec<Box<dyn RgbDevice>> = Vec::new();
    out.extend(wired.into_iter().map(|d| Box::new(d) as Box<dyn RgbDevice>));
    out.extend(wireless.into_iter().map(|d| Box::new(d) as Box<dyn RgbDevice>));
    if out.is_empty() && !errors.is_empty() {
        bail!(errors.join("; "));
    }
    Ok(out)
}
