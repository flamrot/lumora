//! Windows Dynamic Lighting devices: the standard HID LampArray interface
//! (HID usage page 0x59, spec HUTRR84), spoken directly over HID so it works
//! from the tray. (Windows' own LampArray API only lets the foreground app
//! change lights.)
//!
//! Many newer mice, keyboards, headsets and some boards expose this. Report
//! layouts differ per device, so every field is found through the report
//! descriptor (see hid_descriptor.rs).
//!
//! Lamps are grouped into zones by their declared purpose (keys, accents,
//! logo, status, lighting), or one zone per lamp when there are only a few.
//! Control is taken (autonomous mode off) on the first colour write, not on
//! open, so listing or rescanning never flips a device; it is handed back to
//! the device on drop and on quit (`release_all`).

use super::hid_descriptor::{self as hd, Field, Kind, Report};
use super::{Rgb, RgbDevice, Zone};
use anyhow::{bail, Context, Result};
use hidapi::{HidApi, HidDevice};
use std::ffi::CString;
use std::sync::Mutex;
use std::time::Duration;

const PAGE: u16 = 0x59;
const U_LAMP_ARRAY: u16 = 0x01;
const U_ATTRIBUTES_REPORT: u16 = 0x02;
const U_LAMP_COUNT: u16 = 0x03;
const U_KIND: u16 = 0x07;
const U_MIN_UPDATE_US: u16 = 0x08;
const U_ATTR_REQUEST_REPORT: u16 = 0x20;
const U_LAMP_ID: u16 = 0x21;
const U_ATTR_RESPONSE_REPORT: u16 = 0x22;
const U_PURPOSES: u16 = 0x26;
const U_RED_LEVELS: u16 = 0x28;
const U_GREEN_LEVELS: u16 = 0x29;
const U_BLUE_LEVELS: u16 = 0x2A;
const U_INTENSITY_LEVELS: u16 = 0x2B;
const U_IS_PROGRAMMABLE: u16 = 0x2C;
const U_POSITION_X: u16 = 0x23;
const U_POSITION_Y: u16 = 0x24;
const U_INPUT_BINDING: u16 = 0x2D;
const U_MULTI_UPDATE_REPORT: u16 = 0x50;
const U_RED: u16 = 0x51;
const U_GREEN: u16 = 0x52;
const U_BLUE: u16 = 0x53;
const U_INTENSITY: u16 = 0x54;
const U_UPDATE_FLAGS: u16 = 0x55;
const U_CONTROL_REPORT: u16 = 0x70;
const U_AUTONOMOUS: u16 = 0x71;

/// Arrays with more lamps than this aren't taken over at all (rather than
/// leaving part of the device stuck on its last colour).
const MAX_LAMPS: u32 = 512;
/// Up to this many lamps get a zone each; more are grouped by purpose.
const LAMPS_PER_ZONE_LIMIT: usize = 8;

struct Lamp {
    purposes: u32,
    /// Level counts: red, green, blue, intensity (the highest allowed value).
    levels: [u32; 4],
    /// Colour lamp (false: fixed colour, only intensity works).
    programmable: bool,
    /// Position in micrometres (x, y).
    pos: (u32, u32),
    /// HID keyboard usage of the key this lamp sits under (0 = none).
    key: u32,
}

/// Devices Lumora currently controls (HID path, control report), so they can
/// be handed back even when the process exits without running Drop. Once
/// `closing` is set, no device may be taken over any more.
struct Owned {
    closing: bool,
    list: Vec<(CString, Report)>,
}
static OWNED: Mutex<Owned> = Mutex::new(Owned { closing: false, list: Vec::new() });

pub struct LampArray {
    dev: HidDevice,
    path: CString,
    id: String,
    name: String,
    zones: Vec<Zone>,
    /// Lamp ids per zone.
    zone_lamps: Vec<Vec<u16>>,
    lamps: Vec<Lamp>,
    multi: Report,
    control: Option<Report>,
    min_interval: Duration,
    taken: bool,
    /// One-shot CLI change: keep our colours after exit (no hand-back).
    keep: bool,
    /// When the last complete update was sent (the device's minimum
    /// interval applies between complete updates).
    last_complete: Option<std::time::Instant>,
    /// Per-lamp layout (from the lamps' own positions and key bindings).
    layout: Option<super::LedLayout>,
}

/// The report for a LampArray collection, as feature (or, for updates,
/// output) report.
fn report(reports: &[Report], usage: u16, allow_output: bool) -> Option<Report> {
    let matches = |r: &&Report| r.collection_usage == (PAGE, usage);
    reports
        .iter()
        .filter(matches)
        .find(|r| r.kind == Kind::Feature)
        .or_else(|| reports.iter().filter(matches).find(|r| allow_output && r.kind == Kind::Output))
        .cloned()
}

fn field<'a>(r: &'a Report, usage: u16) -> Result<(&'a Field, u32)> {
    r.find(PAGE, usage).with_context(|| format!("LampArray report 0x{:02X} has no usage 0x{usage:02X}", r.id))
}

/// Every (field, index) holding `usage`, in report order: one per lamp slot.
fn positions(r: &Report, usage: u16) -> Vec<(&Field, u32)> {
    r.fields
        .iter()
        .filter(|f| f.usage_page == PAGE)
        .flat_map(|f| (0..f.count).filter(move |&i| f.usage(i) == usage).map(move |i| (f, i)))
        .collect()
}

fn get_feature(dev: &HidDevice, r: &Report) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; r.len()];
    buf[0] = r.id;
    let n = dev.get_feature_report(&mut buf)?;
    buf.truncate(n.max(1));
    buf.resize(r.len(), 0);
    Ok(buf)
}

fn send(dev: &HidDevice, r: &Report, buf: &[u8]) -> Result<()> {
    match r.kind {
        Kind::Output => {
            dev.write(buf)?;
        }
        _ => dev.send_feature_report(buf)?,
    }
    Ok(())
}

fn autonomous_report(control: &Report, on: bool) -> Result<Vec<u8>> {
    let (f, i) = field(control, U_AUTONOMOUS)?;
    let mut buf = vec![0u8; control.len()];
    buf[0] = control.id;
    hd::put(&mut buf, f, i, on as u32);
    Ok(buf)
}

fn kind_name(kind: u32) -> &'static str {
    match kind {
        1 => "keyboard",
        2 => "mouse",
        3 => "game controller",
        4 => "peripheral",
        5 => "scene",
        6 => "notification",
        7 => "chassis",
        8 => "wearable",
        9 => "furniture",
        10 => "art",
        _ => "lights",
    }
}

fn purpose_name(bit: u32) -> &'static str {
    match bit {
        0x01 => "Keys",
        0x02 => "Accent",
        0x04 => "Logo",
        0x08 => "Status",
        0x10 => "Lighting",
        0x20 => "Effects",
        _ => "Other",
    }
}

/// Per-lamp layout from the lamps' own positions (micrometres) and key
/// bindings. None for single-lamp devices or when no positions are given.
fn lamp_layout(lamps: &[Lamp], zone_lamps: &[Vec<u16>]) -> Option<super::LedLayout> {
    if lamps.len() < 2 || lamps.iter().all(|l| l.pos == (0, 0)) {
        return None;
    }
    let mut zone_of = vec![0usize; lamps.len()];
    for (z, ids) in zone_lamps.iter().enumerate() {
        for &i in ids {
            zone_of[i as usize] = z;
        }
    }
    // A key cap is about 18 mm wide; lamps are drawn as such caps around
    // their position (in key units: 19.05 mm pitch).
    const KEY_UM: f32 = 19_050.0;
    let min_x = lamps.iter().map(|l| l.pos.0).min().unwrap_or(0) as f32;
    let min_y = lamps.iter().map(|l| l.pos.1).min().unwrap_or(0) as f32;
    // Size the paint targets to the real spacing (dense strips get small
    // dots, keyboards get key-sized caps), so each lamp is its own target.
    let pts: Vec<(f32, f32)> = lamps
        .iter()
        .map(|l| ((l.pos.0 as f32 - min_x) / KEY_UM, (l.pos.1 as f32 - min_y) / KEY_UM))
        .collect();
    let mut nearest = f32::MAX;
    for (i, a) in pts.iter().enumerate() {
        for b in &pts[i + 1..] {
            let d = (a.0 - b.0).abs().max((a.1 - b.1).abs());
            if d > 0.01 {
                nearest = nearest.min(d);
            }
        }
    }
    let size = if nearest == f32::MAX { 0.9 } else { (nearest * 0.85).clamp(0.15, 0.9) };
    // Lamps at the same spot (differing only in depth) are spread out in a
    // row so each can still be painted.
    let mut placed: Vec<(f32, f32)> = Vec::new();
    let rects = lamps
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let name = super::key_layout::by_usage(l.key as u8)
                .filter(|_| l.key > 0 && l.key < 0x100)
                .map(|k| k.0.to_string())
                .unwrap_or_else(|| format!("Light {}", i + 1));
            let (mut x, y) = pts[i];
            while placed.iter().any(|p| (p.0 - x).abs() < size && (p.1 - y).abs() < size) {
                x += size * 1.1;
            }
            placed.push((x, y));
            (name, x, y, size, size, zone_of[i])
        })
        .collect();
    Some(super::LedLayout::from_rects(rects))
}

/// Scale 0..=255 to 0..=levels (a level count of N allows values 0..=N).
fn scale(v: u8, levels: u32) -> u32 {
    (v as u32 * levels + 127) / 255
}

impl LampArray {
    fn open(api: &HidApi, info: &hidapi::DeviceInfo) -> Result<Self> {
        let dev = info.open_device(api).context("open")?;
        let mut buf = [0u8; 4096];
        let n = dev.get_report_descriptor(&mut buf).context("report descriptor")?;
        let reports = hd::parse(&buf[..n])?;
        let attrs = report(&reports, U_ATTRIBUTES_REPORT, false).context("no LampArray attributes report")?;
        let request = report(&reports, U_ATTR_REQUEST_REPORT, false).context("no lamp request report")?;
        let response = report(&reports, U_ATTR_RESPONSE_REPORT, false).context("no lamp response report")?;
        let multi = report(&reports, U_MULTI_UPDATE_REPORT, true).context("no lamp update report")?;
        let control = report(&reports, U_CONTROL_REPORT, true);

        let a = get_feature(&dev, &attrs)?;
        let count = hd::get(&a, field(&attrs, U_LAMP_COUNT)?.0, 0);
        if count == 0 {
            bail!("device reports no lamps");
        }
        if count > MAX_LAMPS {
            bail!("{count} lamps is more than Lumora supports yet");
        }
        let kind = attrs.find(PAGE, U_KIND).map(|(f, i)| hd::get(&a, f, i)).unwrap_or(0);
        let min_us = attrs.find(PAGE, U_MIN_UPDATE_US).map(|(f, i)| hd::get(&a, f, i)).unwrap_or(0);

        // Each lamp's purpose and colour depth: ask for lamp n, read its answer.
        let (req_field, req_i) = field(&request, U_LAMP_ID)?;
        let mut lamps = Vec::with_capacity(count as usize);
        for id in 0..count {
            let mut q = vec![0u8; request.len()];
            q[0] = request.id;
            hd::put(&mut q, req_field, req_i, id);
            dev.send_feature_report(&q)?;
            let r = get_feature(&dev, &response)?;
            let val = |u: u16| response.find(PAGE, u).map(|(f, i)| hd::get(&r, f, i));
            lamps.push(Lamp {
                purposes: val(U_PURPOSES).unwrap_or(0),
                levels: [
                    val(U_RED_LEVELS).unwrap_or(0),
                    val(U_GREEN_LEVELS).unwrap_or(0),
                    val(U_BLUE_LEVELS).unwrap_or(0),
                    val(U_INTENSITY_LEVELS).unwrap_or(0),
                ],
                programmable: val(U_IS_PROGRAMMABLE).unwrap_or(1) != 0,
                pos: (val(U_POSITION_X).unwrap_or(0), val(U_POSITION_Y).unwrap_or(0)),
                key: val(U_INPUT_BINDING).unwrap_or(0),
            });
        }

        // Zones: one per lamp when few, else by purpose.
        let (zones, zone_lamps): (Vec<Zone>, Vec<Vec<u16>>) = if lamps.len() <= LAMPS_PER_ZONE_LIMIT {
            let z = (0..lamps.len()).map(|i| Zone { name: format!("Light {}", i + 1) }).collect();
            (z, (0..lamps.len() as u16).map(|i| vec![i]).collect())
        } else {
            let mut groups: Vec<(u32, Vec<u16>)> = Vec::new();
            for (i, l) in lamps.iter().enumerate() {
                // Lowest purpose bit decides the group.
                let bit = if l.purposes == 0 { 0x40 } else { l.purposes & l.purposes.wrapping_neg() };
                match groups.iter_mut().find(|g| g.0 == bit) {
                    Some(g) => g.1.push(i as u16),
                    None => groups.push((bit, vec![i as u16])),
                }
            }
            groups.sort_by_key(|g| g.0);
            let z = groups.iter().map(|g| Zone { name: purpose_name(g.0).to_string() }).collect();
            (z, groups.into_iter().map(|g| g.1).collect())
        };

        let layout = lamp_layout(&lamps, &zone_lamps);

        let product = info.product_string().unwrap_or("").trim().to_string();
        let maker = info.manufacturer_string().unwrap_or("").trim().to_string();
        // Virtual (driver-made) arrays report "Microsoft"/"HID VHF Driver".
        let generic = product.is_empty() || product.contains("VHF") || maker == "Microsoft";
        let name = if generic {
            format!("Dynamic Lighting {} ({:04x}:{:04x})", kind_name(kind), info.vendor_id(), info.product_id())
        } else {
            product
        };
        let id = format!("lamparray:{:04x}:{:04x}:{}", info.vendor_id(), info.product_id(), info.serial_number().unwrap_or(""));

        Ok(Self {
            dev,
            path: info.path().to_owned(),
            id,
            name,
            zones,
            zone_lamps,
            lamps,
            multi,
            control,
            min_interval: Duration::from_micros(min_us as u64),
            taken: false,
            keep: false,
            last_complete: None,
            layout,
        })
    }

    /// Turn autonomous mode off before the first write, and wait the
    /// device's minimum update interval as the spec asks.
    fn take(&mut self) -> Result<()> {
        if self.taken {
            return Ok(());
        }
        if let Some(c) = &self.control {
            // Under the lock, so a quit in progress either sees this device
            // (and hands it back) or stops the takeover.
            let mut owned = OWNED.lock().unwrap_or_else(|p| p.into_inner());
            if owned.closing {
                bail!("Lumora is closing");
            }
            send(&self.dev, c, &autonomous_report(c, false)?)?;
            if !self.keep {
                owned.list.retain(|(p, _)| p != &self.path);
                owned.list.push((self.path.clone(), c.clone()));
            }
        }
        self.taken = true;
        std::thread::sleep(self.min_interval.min(Duration::from_secs(1)));
        Ok(())
    }

    /// Send colours for (lamp id, colour) pairs in as few update reports as
    /// the device's multi-update report allows; the last carries "complete".
    fn send_colors(&mut self, items: &[(u16, Rgb)]) -> Result<()> {
        self.take()?;
        let m = &self.multi;
        let (count_f, count_i) = field(m, U_LAMP_COUNT)?;
        let flags = m.find(PAGE, U_UPDATE_FLAGS);
        let ids = positions(m, U_LAMP_ID);
        let chans = [positions(m, U_RED), positions(m, U_GREEN), positions(m, U_BLUE), positions(m, U_INTENSITY)];
        if ids.is_empty() {
            bail!("update report has no lamp ids");
        }
        let chunks: Vec<&[(u16, Rgb)]> = items.chunks(ids.len()).collect();
        for (n, chunk) in chunks.iter().enumerate() {
            let mut buf = vec![0u8; m.len()];
            buf[0] = m.id;
            hd::put(&mut buf, count_f, count_i, chunk.len() as u32);
            if let Some((f, i)) = flags {
                hd::put(&mut buf, f, i, (n + 1 == chunks.len()) as u32);
            }
            for (slot, &(lamp, c)) in chunk.iter().enumerate() {
                let (f, i) = ids[slot];
                hd::put(&mut buf, f, i, lamp as u32);
                let l = &self.lamps[lamp as usize];
                let vals = if l.programmable {
                    [scale(c.r, l.levels[0]), scale(c.g, l.levels[1]), scale(c.b, l.levels[2]), l.levels[3]]
                } else {
                    // Fixed-colour lamp: only brightness (0 = off) applies.
                    [0, 0, 0, scale(c.r.max(c.g).max(c.b), l.levels[3])]
                };
                for (ch, v) in chans.iter().zip(vals) {
                    if let Some(&(f, i)) = ch.get(slot) {
                        hd::put(&mut buf, f, i, v);
                    }
                }
            }
            let complete = n + 1 == chunks.len();
            if complete {
                // The device's minimum interval applies between complete updates.
                if let Some(last) = self.last_complete {
                    let min = self.min_interval.min(Duration::from_secs(1));
                    let since = last.elapsed();
                    if since < min {
                        std::thread::sleep(min - since);
                    }
                }
            }
            send(&self.dev, m, &buf)?;
            if complete {
                self.last_complete = Some(std::time::Instant::now());
            }
        }
        Ok(())
    }
}

impl Drop for LampArray {
    fn drop(&mut self) {
        // Hand the lights back to the device's own effect.
        if self.taken && !self.keep {
            if let Some(c) = &self.control {
                if let Ok(buf) = autonomous_report(c, true) {
                    let _ = send(&self.dev, c, &buf);
                }
            }
            if let Ok(mut owned) = OWNED.lock() {
                owned.list.retain(|(p, _)| p != &self.path);
            }
        }
    }
}

/// Hand every device Lumora controls back to its own effects. For quit
/// paths that exit the process without dropping the devices.
pub fn release_all() {
    // Held to the end: no device can be taken over while (or after) this runs.
    let mut owned = OWNED.lock().unwrap_or_else(|p| p.into_inner());
    owned.closing = true;
    let list = std::mem::take(&mut owned.list);
    if list.is_empty() {
        return;
    }
    let Ok(api) = HidApi::new() else { return };
    for (path, control) in list {
        if let (Ok(dev), Ok(buf)) = (api.open_path(&path), autonomous_report(&control, true)) {
            let _ = send(&dev, &control, &buf);
        }
    }
}

impl RgbDevice for LampArray {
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
        let Some(lamps) = self.zone_lamps.get(zone) else { bail!("no zone {zone}") };
        let items: Vec<(u16, Rgb)> = lamps.iter().map(|&l| (l, color)).collect();
        self.send_colors(&items)
    }
    fn set_zones(&mut self, colors: &[Rgb]) -> Result<()> {
        let items: Vec<(u16, Rgb)> = self
            .zone_lamps
            .iter()
            .zip(colors)
            .flat_map(|(lamps, &c)| lamps.iter().map(move |&l| (l, c)))
            .collect();
        self.send_colors(&items)
    }
    fn min_interval(&self) -> Duration {
        self.min_interval
    }
    fn led_layout(&self) -> Option<&super::LedLayout> {
        self.layout.as_ref()
    }
    /// One colour per lamp, in lamp order.
    fn set_leds(&mut self, colors: &[Rgb]) -> Result<()> {
        let items: Vec<(u16, Rgb)> = colors.iter().take(self.lamps.len()).enumerate().map(|(i, &c)| (i as u16, c)).collect();
        self.send_colors(&items)
    }
    /// One-shot changes (`lumora --set`) keep our colours after exit; the
    /// device returns to its own effect when it restarts.
    fn set_persistent(&mut self, persist: bool) {
        self.keep = persist;
    }
}

/// Find LampArray devices. `skip` lists (vid, pid) pairs a dedicated backend
/// already drives (e.g. the G502 over HID++), so a device isn't shown twice.
pub fn discover(api: &HidApi, skip: &[(u16, u16)]) -> (Vec<Box<dyn RgbDevice>>, Vec<String>) {
    let mut found: Vec<Box<dyn RgbDevice>> = Vec::new();
    let mut warnings = Vec::new();
    for info in api.device_list().filter(|d| d.usage_page() == PAGE && d.usage() == U_LAMP_ARRAY) {
        if skip.contains(&(info.vendor_id(), info.product_id())) {
            continue;
        }
        match LampArray::open(api, info) {
            Ok(d) => found.push(Box::new(d)),
            Err(e) => warnings.push(format!("Dynamic Lighting {:04x}:{:04x}: {e:#}", info.vendor_id(), info.product_id())),
        }
    }
    (found, warnings)
}

/// Open every LampArray, including ones a dedicated backend drives (CLI tests).
pub fn discover_all(api: &HidApi) -> (Vec<Box<dyn RgbDevice>>, Vec<String>) {
    discover(api, &[])
}
