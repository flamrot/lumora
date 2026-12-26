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

pub(super) const LOGITECH_VID: u16 = 0x046D;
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

/// DPI levels and button bindings of a mouse's active onboard profile
/// (feature 0x8100), as libratbag/Piper edit them. Only the DPI list and the
/// buttons the user changed are touched; every other byte of the profile
/// (lighting, report rate, macros) is written back as the mouse gave it.
pub mod settings {
    use super::{HidPP, HIDPP_LONG_USAGE, HIDPP_USAGE_PAGE, LOGITECH_VID, RECEIVER_PIDS, RECEIVER_SLOTS, TIMEOUT, WIRED_INDEX};
    use anyhow::{bail, Context, Result};
    use std::time::Duration;

    const FEATURE_ONBOARD_PROFILES: u16 = 0x8100;
    const FEATURE_ADJUSTABLE_DPI: u16 = 0x2201;
    const FEATURE_REPORT_RATE: u16 = 0x8060;
    /// Profile bytes: report interval (ms), starting DPI stage, DPI-shift stage, then the DPI list.
    const INTERVAL_OFFSET: usize = 0;
    const START_STAGE_OFFSET: usize = 1;
    const DPI_OFFSET: usize = 3;
    const BUTTONS_OFFSET: usize = 32;
    /// Profile directory sector; user profiles sit at 0x0001.., ROM at 0x0100..
    const DIRECTORY: u16 = 0x0000;

    #[derive(Clone, Debug, PartialEq)]
    pub struct Profile {
        /// Active onboard profile, 1-based.
        pub number: u8,
        /// Report interval in ms (1 = 1000 Hz), as stored.
        pub interval_ms: u8,
        /// The DPI stage the mouse starts in, 0-based, as stored (odd values are kept as they are).
        pub start_stage: u8,
        /// 0 = level turned off.
        pub dpi: [u16; 5],
        pub buttons: Vec<[u8; 4]>,
        pub dpi_range: (u16, u16),
        /// Report intervals this mouse supports, in ms.
        pub intervals: Vec<u8>,
    }

    /// Wireless requests cross the receiver and the radio, and a flash write must not time out halfway.
    const WIRELESS_TIMEOUT: Duration = Duration::from_secs(2);

    /// Logitech mice, wired ("logitech:046d:pid[:serial]") or behind a receiver
    /// ("logitech:046d:receiver-pid:slot[:serial]", as `discover` names them).
    pub fn supported(id: &str) -> bool {
        parse_id(id).is_some()
    }

    /// (product id, HID++ device index, serial).
    fn parse_id(id: &str) -> Option<(u16, u8, Option<&str>)> {
        let mut parts = id.strip_prefix("logitech:046d:")?.splitn(2, ':');
        let pid = u16::from_str_radix(parts.next()?, 16).ok()?;
        if !RECEIVER_PIDS.contains(&pid) {
            return Some((pid, WIRED_INDEX, parts.next()));
        }
        let mut rest = parts.next()?.splitn(2, ':');
        let slot = rest.next()?.parse().ok().filter(|s| RECEIVER_SLOTS.contains(s))?;
        Some((pid, slot, rest.next()))
    }

    /// Plain words for what a wireless mouse's first answer (or silence) means.
    fn wireless_error(e: anyhow::Error) -> anyhow::Error {
        let msg = format!("{e:#}");
        if msg.contains("timed out") || msg.contains("1.0 error 0x09") || msg.contains("1.0 error 0x08") {
            // 0x09 resource error: the receiver can't reach the mouse; 0x08: nothing paired in that slot.
            anyhow::anyhow!("the mouse didn't answer; turn the mouse on (or wake it) and try again")
        } else if msg.contains("1.0 error 0x01") {
            // HID++ 1.0 mice (G602, G700) don't know the 2.0 root feature.
            anyhow::anyhow!("this mouse has no onboard profiles")
        } else {
            e
        }
    }

    struct Mouse {
        hid: HidPP,
        feature: u8,
        sector_size: usize,
        button_count: usize,
    }

    fn open(id: &str) -> Result<Mouse> {
        let (pid, index, serial) = parse_id(id).context("not a Logitech mouse")?;
        let wireless = index != WIRED_INDEX;
        let api = hidapi::HidApi::new().context("HID init failed")?;
        let info = api
            .device_list()
            .find(|d| {
                d.vendor_id() == LOGITECH_VID
                    && d.product_id() == pid
                    && d.usage_page() == HIDPP_USAGE_PAGE
                    && d.usage() == HIDPP_LONG_USAGE
                    && serial.is_none_or(|s| d.serial_number() == Some(s))
            })
            .with_context(|| if wireless { "receiver not found; is it plugged in?" } else { "mouse not found; is it plugged in?" })?;
        // shortcut: a second handle next to the lighting one; replies are told apart by feature index, which is enough while lighting only uses its own feature.
        let timeout = if wireless { WIRELESS_TIMEOUT } else { TIMEOUT };
        let hid = HidPP { dev: info.open_device(&api).context("could not open the mouse")?, index, timeout };
        let feature = match hid.feature_index(FEATURE_ONBOARD_PROFILES) {
            Err(e) if wireless => return Err(wireless_error(e)),
            r => r?,
        }
        .context("this mouse has no onboard profiles")?;
        let desc = hid.request(feature, 0, &[])?;
        // [memory model, profile format, macro format, profiles, rom profiles, buttons, sectors, size hi, size lo, ...]
        if desc[0] != 1 || !(1..=5).contains(&desc[1]) {
            bail!("unknown onboard memory layout ({}, {})", desc[0], desc[1]);
        }
        let sector_size = u16::from_be_bytes([desc[7], desc[8]]) as usize;
        if !(BUTTONS_OFFSET + 64 + 2..=4096).contains(&sector_size) {
            bail!("unexpected profile size {sector_size}");
        }
        Ok(Mouse { hid, feature, sector_size, button_count: (desc[5] as usize).min(16) })
    }

    impl Mouse {
        fn read_sector(&self, sector: u16) -> Result<Vec<u8>> {
            let mut data = vec![0u8; self.sector_size];
            let mut offset = 0;
            while offset < self.sector_size {
                // The firmware refuses reads past the end, so the last chunk overlaps.
                let at = offset.min(self.sector_size - 16);
                let s = sector.to_be_bytes();
                let o = (at as u16).to_be_bytes();
                let chunk = self.hid.request(self.feature, 5, &[s[0], s[1], o[0], o[1]])?;
                data[at..at + 16].copy_from_slice(&chunk);
                offset += 16;
            }
            Ok(data)
        }

        fn write_sector(&self, sector: u16, data: &[u8]) -> Result<()> {
            let s = sector.to_be_bytes();
            let n = (data.len() as u16).to_be_bytes();
            self.hid.request(self.feature, 6, &[s[0], s[1], 0, 0, n[0], n[1]])?;
            for chunk in data.chunks(16) {
                let mut p = [0u8; 16];
                p[..chunk.len()].copy_from_slice(chunk);
                self.hid.request(self.feature, 7, &p)?;
            }
            self.hid.request(self.feature, 8, &[])?;
            Ok(())
        }

        /// The active profile's number and the user sector it lives in.
        fn active(&self) -> Result<(u8, u16)> {
            if self.hid.request(self.feature, 2, &[])?[0] != 1 {
                bail!("the mouse is in host mode (another app controls it), so onboard settings don't apply");
            }
            let number = self.hid.request(self.feature, 4, &[])?[1];
            let dir = self.read_sector(DIRECTORY)?;
            if !crc_ok(&dir) {
                bail!("the mouse still uses its factory profiles; save them once in G HUB or Piper, then try again");
            }
            let at = 4 * (number as usize).checked_sub(1).context("no active profile")?;
            let sector = u16::from_be_bytes([dir[at], dir[at + 1]]);
            if sector == DIRECTORY || sector >= 0x0100 {
                bail!("profile {number} is not stored in user memory (sector {sector:#06x})");
            }
            Ok((number, sector))
        }

        /// 0x2201 getSensorDpiList: values, with 0xE000+step between a range's ends.
        fn dpi_range(&self) -> (u16, u16) {
            let fallback = (100, 25600);
            let Ok(Some(f)) = self.hid.feature_index(FEATURE_ADJUSTABLE_DPI) else { return fallback };
            let Ok(r) = self.hid.request(f, 1, &[0]) else { return fallback };
            let values: Vec<u16> = r[1..]
                .chunks(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .take_while(|&v| v != 0)
                .filter(|&v| v < 0xE000)
                .collect();
            match (values.first(), values.last()) {
                (Some(&lo), Some(&hi)) if lo < hi => (lo, hi),
                _ => fallback,
            }
        }

        /// 0x8060 getReportRateList: bit n set = an interval of n+1 ms.
        fn intervals(&self) -> Vec<u8> {
            let fallback = vec![1, 2, 4, 8];
            let Ok(Some(f)) = self.hid.feature_index(FEATURE_REPORT_RATE) else { return fallback };
            let Ok(r) = self.hid.request(f, 0, &[]) else { return fallback };
            let list = intervals_of(r[0]);
            if list.is_empty() {
                fallback
            } else {
                list
            }
        }
    }

    fn intervals_of(bits: u8) -> Vec<u8> {
        (0..8).filter(|n| bits & (1 << n) != 0).map(|n| n + 1).collect()
    }

    /// CRC-CCITT (seed 0xFFFF) over all but the last two bytes, stored big-endian there.
    fn crc(data: &[u8]) -> u16 {
        let mut crc: u16 = 0xFFFF;
        for &b in data {
            let temp = (crc >> 8) ^ b as u16;
            crc <<= 8;
            let mut quick = temp ^ (temp >> 4);
            crc ^= quick;
            quick <<= 5;
            crc ^= quick;
            quick <<= 7;
            crc ^= quick;
        }
        crc
    }

    fn crc_ok(sector: &[u8]) -> bool {
        let n = sector.len() - 2;
        crc(&sector[..n]) == u16::from_be_bytes([sector[n], sector[n + 1]])
    }

    fn apply(sector: &mut [u8], p: &Profile) {
        sector[INTERVAL_OFFSET] = p.interval_ms;
        sector[START_STAGE_OFFSET] = p.start_stage;
        for (i, dpi) in p.dpi.iter().enumerate() {
            sector[DPI_OFFSET + 2 * i..DPI_OFFSET + 2 * i + 2].copy_from_slice(&dpi.to_le_bytes());
        }
        for (i, b) in p.buttons.iter().enumerate() {
            sector[BUTTONS_OFFSET + 4 * i..BUTTONS_OFFSET + 4 * i + 4].copy_from_slice(b);
        }
        let n = sector.len() - 2;
        let c = crc(&sector[..n]);
        sector[n..].copy_from_slice(&c.to_be_bytes());
    }

    fn parse(number: u8, sector: &[u8], button_count: usize, dpi_range: (u16, u16), intervals: Vec<u8>) -> Profile {
        let mut dpi = [0u16; 5];
        for (i, d) in dpi.iter_mut().enumerate() {
            *d = u16::from_le_bytes([sector[DPI_OFFSET + 2 * i], sector[DPI_OFFSET + 2 * i + 1]]);
        }
        let buttons = (0..button_count)
            .map(|i| sector[BUTTONS_OFFSET + 4 * i..BUTTONS_OFFSET + 4 * i + 4].try_into().unwrap())
            .collect();
        Profile {
            number,
            interval_ms: sector[INTERVAL_OFFSET],
            start_stage: sector[START_STAGE_OFFSET],
            dpi,
            buttons,
            dpi_range,
            intervals,
        }
    }

    /// What `save` refuses before it touches the mouse. `stored` is the profile as the mouse has it.
    fn check(p: &Profile, stored: &[u8]) -> Result<()> {
        let (lo, hi) = p.dpi_range;
        if p.dpi.iter().any(|&d| d != 0 && !(lo..=hi).contains(&d)) || p.dpi.iter().all(|&d| d == 0) {
            bail!("DPI must be between {lo} and {hi}, with at least one level on");
        }
        // The mouse would start on a level that's off (Piper refuses this too).
        if p.dpi.get(p.start_stage as usize) == Some(&0) {
            bail!("stage {} is the one the mouse starts in, so it can't be off", p.start_stage + 1);
        }
        // Values the mouse had already are kept; new ones must be ones it supports.
        if p.interval_ms != stored[INTERVAL_OFFSET] && !p.intervals.contains(&p.interval_ms) {
            bail!("the mouse doesn't support a {} ms report interval", p.interval_ms);
        }
        if p.start_stage != stored[START_STAGE_OFFSET] && p.start_stage as usize >= p.dpi.len() {
            bail!("there is no stage {}", p.start_stage + 1);
        }
        Ok(())
    }

    pub fn load(id: &str) -> Result<Profile> {
        let m = open(id)?;
        let (number, sector) = m.active()?;
        let data = m.read_sector(sector)?;
        if !crc_ok(&data) {
            bail!("profile {number} failed its checksum; not touching it");
        }
        Ok(parse(number, &data, m.button_count, m.dpi_range(), m.intervals()))
    }

    /// Write `p` into the mouse's flash. Fails without writing if the active
    /// profile changed since `load` or the stored profile looks damaged.
    /// The mouse then shows the profile's own lighting until Lumora's is sent again.
    pub fn save(id: &str, p: &Profile) -> Result<()> {
        let m = open(id)?;
        let (number, sector) = m.active()?;
        if number != p.number {
            bail!("the mouse switched to profile {number}; reload first");
        }
        let mut data = m.read_sector(sector)?;
        if !crc_ok(&data) {
            bail!("profile {number} failed its checksum; not touching it");
        }
        if p.buttons.len() != m.button_count {
            bail!("button count changed; reload first");
        }
        check(p, &data)?;
        apply(&mut data, p);
        m.write_sector(sector, &data)?;
        if m.read_sector(sector)? != data {
            bail!("the mouse didn't keep the new profile");
        }
        // Re-selecting the profile makes the mouse load the new settings.
        m.hid.request(m.feature, 3, &[0, number])?;
        Ok(())
    }

    const KEYS: &[(&str, u8)] = &[
        ("A", 0x04), ("B", 0x05), ("C", 0x06), ("D", 0x07), ("E", 0x08), ("F", 0x09), ("G", 0x0A),
        ("H", 0x0B), ("I", 0x0C), ("J", 0x0D), ("K", 0x0E), ("L", 0x0F), ("M", 0x10), ("N", 0x11),
        ("O", 0x12), ("P", 0x13), ("Q", 0x14), ("R", 0x15), ("S", 0x16), ("T", 0x17), ("U", 0x18),
        ("V", 0x19), ("W", 0x1A), ("X", 0x1B), ("Y", 0x1C), ("Z", 0x1D), ("1", 0x1E), ("2", 0x1F),
        ("3", 0x20), ("4", 0x21), ("5", 0x22), ("6", 0x23), ("7", 0x24), ("8", 0x25), ("9", 0x26),
        ("0", 0x27), ("Enter", 0x28), ("Esc", 0x29), ("Backspace", 0x2A), ("Tab", 0x2B),
        ("Space", 0x2C), ("F1", 0x3A), ("F2", 0x3B), ("F3", 0x3C), ("F4", 0x3D), ("F5", 0x3E),
        ("F6", 0x3F), ("F7", 0x40), ("F8", 0x41), ("F9", 0x42), ("F10", 0x43), ("F11", 0x44),
        ("F12", 0x45), ("Delete", 0x4C), ("Right", 0x4F), ("Left", 0x50), ("Down", 0x51), ("Up", 0x52),
    ];

    /// Every binding the UI offers, in menu order.
    pub fn actions() -> Vec<(String, [u8; 4])> {
        let mut out: Vec<(String, [u8; 4])> = [
            ("Left click", [0x80, 0x01, 0x00, 0x01]),
            ("Right click", [0x80, 0x01, 0x00, 0x02]),
            ("Middle click", [0x80, 0x01, 0x00, 0x04]),
            ("Back", [0x80, 0x01, 0x00, 0x08]),
            ("Forward", [0x80, 0x01, 0x00, 0x10]),
            ("Scroll left", [0x90, 0x01, 0xFF, 0xFF]),
            ("Scroll right", [0x90, 0x02, 0xFF, 0xFF]),
            ("DPI up", [0x90, 0x03, 0xFF, 0xFF]),
            ("DPI down", [0x90, 0x04, 0xFF, 0xFF]),
            ("DPI cycle", [0x90, 0x05, 0xFF, 0xFF]),
            ("DPI shift (sniper)", [0x90, 0x07, 0xFF, 0xFF]),
            ("Next profile", [0x90, 0x08, 0xFF, 0xFF]),
            ("Cycle profile", [0x90, 0x0A, 0xFF, 0xFF]),
            ("Play / pause", [0x80, 0x03, 0x00, 0xCD]),
            ("Volume up", [0x80, 0x03, 0x00, 0xE9]),
            ("Volume down", [0x80, 0x03, 0x00, 0xEA]),
            ("Mute", [0x80, 0x03, 0x00, 0xE2]),
            ("Ctrl", [0x80, 0x02, 0x01, 0x00]),
            ("Shift", [0x80, 0x02, 0x02, 0x00]),
            ("Alt", [0x80, 0x02, 0x04, 0x00]),
            ("Disabled", [0xFF, 0x00, 0x00, 0x00]),
        ]
        .iter()
        .map(|(n, b)| (n.to_string(), *b))
        .collect();
        out.extend(KEYS.iter().map(|(n, k)| (format!("Key {n}"), [0x80, 0x02, 0x00, *k])));
        out
    }

    pub fn label(b: [u8; 4]) -> String {
        if b[0] == 0xFF {
            return "Disabled".into();
        }
        // Special actions: the firmware fills the unused bytes with FF or 00.
        actions()
            .into_iter()
            .find(|(_, a)| *a == b || (b[0] == 0x90 && a[..2] == b[..2]))
            .map(|(n, _)| n)
            .unwrap_or_else(|| match b {
                [0x00, ..] => "Macro".into(),
                [0x80, 0x02, m, k] => format!("Key 0x{k:02X} (mods {m:#04x})"),
                _ => format!("Other ({:02X} {:02X} {:02X} {:02X})", b[0], b[1], b[2], b[3]),
            })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn crc_matches_ccitt_false() {
            // CRC-16/CCITT-FALSE check value.
            assert_eq!(crc(b"123456789"), 0x29B1);
        }

        #[test]
        fn edit_keeps_other_bytes_and_fixes_crc() {
            let mut sector: Vec<u8> = (0..255u8).collect();
            let n = sector.len() - 2;
            let c = crc(&sector[..n]);
            sector[n..].copy_from_slice(&c.to_be_bytes());
            let mut p = parse(1, &sector, 11, (100, 25600), vec![1, 2, 4, 8]);
            assert_eq!((p.interval_ms, p.start_stage), (0, 1));
            p.dpi[0] = 800;
            p.buttons[5] = [0x90, 0x05, 0, 0];
            assert_eq!(label([0x90, 0x07, 0xFF, 0xFF]), "DPI shift (sniper)");
            assert_eq!(label([0x90, 0x07, 0x00, 0x00]), "DPI shift (sniper)");
            let mut edited = sector.clone();
            apply(&mut edited, &p);
            assert!(crc_ok(&edited));
            assert_eq!(parse(1, &edited, 11, (100, 25600), vec![1, 2, 4, 8]), p);
            let changed: Vec<usize> = (0..n).filter(|&i| edited[i] != sector[i]).collect();
            assert!(changed.iter().all(|&i| (3..5).contains(&i) || (52..56).contains(&i)), "{changed:?}");
            // Polling rate and starting stage are the first two bytes.
            p.interval_ms = 2;
            p.start_stage = 0;
            apply(&mut edited, &p);
            assert_eq!((edited[0], edited[1]), (2, 0));
            assert_eq!(parse(1, &edited, 11, (100, 25600), vec![1, 2, 4, 8]), p);
        }

        #[test]
        fn report_rates_and_save_checks() {
            // A G502 SE HERO answers 0x8b: 1, 2, 4 and 8 ms.
            assert_eq!(intervals_of(0x8b), vec![1, 2, 4, 8]);
            assert_eq!(intervals_of(0), Vec::<u8>::new());
            let mut stored = vec![0u8; 255];
            stored[0] = 1;
            stored[1] = 1;
            let mut p = parse(1, &stored, 11, (100, 25600), vec![1, 2, 4, 8]);
            p.dpi = [400, 800, 1600, 0, 0];
            assert!(check(&p, &stored).is_ok());
            // The starting stage can't be turned off.
            p.dpi[1] = 0;
            assert!(check(&p, &stored).is_err());
            p.dpi[1] = 800;
            // New intervals must be supported; a value the mouse already had is kept.
            p.interval_ms = 3;
            assert!(check(&p, &stored).is_err());
            stored[0] = 3;
            assert!(check(&p, &stored).is_ok());
            // An odd starting stage the mouse already had is kept, a new one must exist.
            stored[1] = 9;
            p.start_stage = 9;
            assert!(check(&p, &stored).is_ok());
            stored[1] = 1;
            assert!(check(&p, &stored).is_err());
        }

        #[test]
        fn ids_and_device_index() {
            assert_eq!(parse_id("logitech:046d:c08b"), Some((0xC08B, WIRED_INDEX, None)));
            assert_eq!(parse_id("logitech:046d:c08b:ABC1"), Some((0xC08B, WIRED_INDEX, Some("ABC1"))));
            // Behind a receiver: the slot is the device index, as `discover` builds the id.
            assert_eq!(parse_id("logitech:046d:c539:2"), Some((0xC539, 2, None)));
            assert_eq!(parse_id("logitech:046d:c539:2:ABC1"), Some((0xC539, 2, Some("ABC1"))));
            assert_eq!(parse_id("logitech:046d:c539"), None);
            assert_eq!(parse_id("logitech:046d:c539:0"), None);
            assert_eq!(parse_id("logitech:046d:c539:7"), None);
            assert_eq!(parse_id("logitech:046d:c539:ABC1"), None);
            assert_eq!(parse_id("razer:1532:0084"), None);
            let msg = |e: &str| wireless_error(anyhow::anyhow!("{e}")).to_string();
            assert!(msg("timed out waiting for HID++ reply").contains("turn the mouse on"));
            assert!(msg("HID++ 1.0 error 0x09").contains("turn the mouse on"));
            assert_eq!(msg("HID++ 1.0 error 0x01"), "this mouse has no onboard profiles");
            assert_eq!(msg("HID write failed"), "HID write failed");
        }

        #[test]
        #[ignore = "needs a wired G502; changes its polling rate, then puts it back"]
        fn change_and_restore_real_mouse() {
            let id = "logitech:046d:c08b";
            let before = load(id).unwrap();
            println!("{before:?}");
            let mut p = before.clone();
            p.interval_ms = if before.interval_ms == 1 { 2 } else { 1 };
            save(id, &p).unwrap();
            assert_eq!(load(id).unwrap(), p);
            save(id, &before).unwrap();
            assert_eq!(load(id).unwrap(), before);
        }

        #[test]
        #[ignore = "needs a wired G502; rewrites its active profile unchanged"]
        fn rewrite_real_mouse_unchanged() {
            let p = load("logitech:046d:c08b").unwrap();
            println!("{p:?}");
            for b in &p.buttons {
                println!("{}", label(*b));
            }
            // Writes the same bytes back: exercises write, read-back and reload.
            save("logitech:046d:c08b", &p).unwrap();
            assert_eq!(load("logitech:046d:c08b").unwrap(), p);
        }
    }
}
