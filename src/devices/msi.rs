//! MSI Mystic Light motherboards using the 185-byte feature report
//! (e.g. MPG X570 Gaming Pro Carbon WiFi, 1462:7B93).
//!
//! Strategy: read-modify-write. We read the board's current 185-byte state,
//! change only the colour (and, if needed, the effect) of the zones we
//! control, and write the whole packet back. Unknown flag bytes are left
//! exactly as the board reported them.
//!
//! Packet layout (report id 0x52):
//!   off  len  zone
//!     1   10  JRGB1
//!    11   10  JPIPE1
//!    21   10  JPIPE2
//!    31   11  JRAINBOW1   (+1 byte: LED count)
//!    42   11  JRAINBOW2   (+1 byte: LED count)
//!    53   11  JCORSAIR    (different layout, not touched)
//!    64   10  JCORSAIR outer LL120 (not touched)
//!    74  100  On-board LEDs, 10 x 10
//!   174   10  JRGB2
//!   184    1  save flag
//!
//! Zone data (10 bytes): effect, R, G, B, speed|brightness, R2, G2, B2,
//! colour flags, padding.

use super::{Rgb, RgbDevice, Zone};
use anyhow::{bail, Context, Result};
use hidapi::{HidApi, HidDevice};
use std::path::PathBuf;

pub(super) const MSI_VID: u16 = 0x1462;
const REPORT_ID: u8 = 0x52;
pub const PACKET_LEN: usize = 185;

const EFFECT_STATIC: u8 = 0x01;
/// Brightness 100% (level 10 << 2), speed 0.
const DEFAULT_SPEED_BRIGHTNESS: u8 = 10 << 2;

/// Boards confirmed on real hardware. Other MSI boards whose controller
/// declares the same 185-byte report 0x52 are driven too, marked
/// experimental (OpenRGB likewise picks the protocol by report size).
const CONFIRMED_PIDS: &[(u16, &str)] = &[(0x7B93, "MPG X570 Gaming Pro Carbon WiFi")];

struct MsiZone {
    name: &'static str,
    /// Offsets of every 10-byte zone block this UI zone drives.
    blocks: Vec<usize>,
}

fn zone_map() -> Vec<MsiZone> {
    let mut zones = vec![
        // ONBOARD0 carries the onboard sync flag (0x81); JPIPE1/2 are the
        // board's light pipes. ONBOARD1..9 are unused slots on the X570.
        MsiZone { name: "Onboard LEDs", blocks: vec![74, 11, 21] },
        MsiZone { name: "JRGB1 (12V RGB header)", blocks: vec![1] },
    ];
    // No JRGB2 zone: where it lives in the packet differs per model (e.g. an
    // onboard block on some Z590 boards), so it waits for a per-model table.
    zones.push(MsiZone { name: "JRAINBOW1 (5V ARGB header)", blocks: vec![31] });
    zones.push(MsiZone { name: "JRAINBOW2 (5V ARGB header)", blocks: vec![42] });
    zones
}

/// Boards that need a minimum controller (APROM) firmware for these writes
/// (from OpenRGB's board table).
const MIN_FIRMWARE: &[(u16, u8)] = &[(0x7C56, 6)];

/// Read the controller's APROM firmware version: output report 0x01 with
/// command 0xB0, answer byte 2. None if it doesn't answer.
fn read_aprom(dev: &HidDevice) -> Option<u8> {
    let mut req = [0xCCu8; 64];
    req[0] = 0x01;
    req[1] = 0xB0;
    dev.write(&req).ok()?;
    let mut resp = [0u8; 64];
    for _ in 0..4 {
        let n = dev.read_timeout(&mut resp, 500).ok()?;
        if n == 0 {
            return None;
        }
        if resp[0] == 0x01 && resp[1] == 0xB0 {
            return Some(resp[2]);
        }
    }
    None
}

/// Does this HID interface declare the 185-byte Mystic Light report?
fn declares_185(dev: &HidDevice) -> bool {
    let mut buf = [0u8; 4096];
    let Ok(n) = dev.get_report_descriptor(&mut buf) else { return false };
    super::hid_descriptor::parse(&buf[..n]).is_ok_and(|reports| {
        reports.iter().any(|r| {
            r.id == REPORT_ID && r.kind == super::hid_descriptor::Kind::Feature && r.len() == PACKET_LEN
        })
    })
}

pub fn read_packet(dev: &HidDevice) -> Result<[u8; PACKET_LEN]> {
    let mut buf = [0u8; PACKET_LEN];
    buf[0] = REPORT_ID;
    let n = dev.get_feature_report(&mut buf).context("reading Mystic Light state")?;
    if n < PACKET_LEN - 1 {
        bail!("unexpected Mystic Light report size {n} (expected {PACKET_LEN})");
    }
    if buf[0] != REPORT_ID {
        bail!("unexpected report id 0x{:02X}", buf[0]);
    }
    Ok(buf)
}

pub fn backup_dir() -> Option<PathBuf> {
    crate::config::app_dir()
}

pub struct MsiBoard {
    dev: HidDevice,
    id: String,
    name: String,
    state: [u8; PACKET_LEN],
    map: Vec<MsiZone>,
    zones: Vec<Zone>,
    /// Model confirmed on real hardware (others are experimental).
    confirmed: bool,
}

impl MsiBoard {
    fn apply_block(&mut self, off: usize, c: Rgb) {
        let b = &mut self.state[off..off + 10];
        // Any other effect (off, rainbow, breathing, ...) becomes static.
        if b[0] != EFFECT_STATIC {
            b[0] = EFFECT_STATIC;
            if b[4] == 0 {
                b[4] = DEFAULT_SPEED_BRIGHTNESS;
            }
        }
        b[1] = c.r;
        b[2] = c.g;
        b[3] = c.b;
        // The board mirrors the colour into colour 2 for static mode.
        b[5] = c.r;
        b[6] = c.g;
        b[7] = c.b;
    }

    fn write(&mut self) -> Result<()> {
        // Byte 184 asks the controller to commit the state to flash. Never
        // set it for live/animation writes (OpenRGB clears it too).
        self.state[PACKET_LEN - 1] = 0;
        self.dev.send_feature_report(&self.state).context("writing Mystic Light state")?;
        Ok(())
    }
}

impl RgbDevice for MsiBoard {
    fn id(&self) -> String {
        self.id.clone()
    }
    fn name(&self) -> String {
        format!("MSI {}", self.name)
    }
    fn zones(&self) -> &[Zone] {
        &self.zones
    }
    fn set_zone_color(&mut self, zone: usize, c: Rgb) -> Result<()> {
        let Some(z) = self.map.get(zone) else { bail!("no zone {zone}") };
        for off in z.blocks.clone() {
            self.apply_block(off, c);
        }
        self.write()
    }
    fn set_zones(&mut self, colors: &[Rgb]) -> Result<()> {
        let plan: Vec<(usize, Rgb)> = self
            .map
            .iter()
            .zip(colors)
            .flat_map(|(z, &c)| z.blocks.iter().map(move |&off| (off, c)))
            .collect();
        for (off, c) in plan {
            self.apply_block(off, c);
        }
        self.write()
    }
    /// Each write is a whole 185-byte state report; at 30 per second the
    /// controller can drop off USB, so animations run at ~15 per second.
    fn min_interval(&self) -> std::time::Duration {
        std::time::Duration::from_millis(66)
    }
    fn experimental(&self) -> bool {
        !self.confirmed
    }
}

/// Find the Mystic Light HID interface (the one that declares and answers
/// the 185-byte report 0x52). Returns (device, pid, model, confirmed).
pub fn open_raw(api: &HidApi) -> Result<Option<(HidDevice, u16, String, bool)>> {
    for info in api.device_list().filter(|d| d.vendor_id() == MSI_VID) {
        let pid = info.product_id();
        let confirmed = CONFIRMED_PIDS.iter().find(|(p, _)| *p == pid);
        let Ok(dev) = info.open_device(api) else { continue };
        if !declares_185(&dev) {
            continue;
        }
        if let Some(&(_, min)) = MIN_FIRMWARE.iter().find(|(p, _)| *p == pid) {
            match read_aprom(&dev) {
                Some(v) if v >= min => {}
                v => {
                    crate::log::line(&format!(
                        "MSI 1462:{pid:04x}: firmware {v:?} is older than the {min} this board needs; not controlling it"
                    ));
                    continue;
                }
            }
        }
        if read_packet(&dev).is_ok() {
            let model = match confirmed {
                Some((_, name)) => name.to_string(),
                None => format!("Mystic Light board (MS-{pid:04X})"),
            };
            return Ok(Some((dev, pid, model, confirmed.is_some())));
        }
    }
    Ok(None)
}

pub fn discover(api: &HidApi) -> Result<Vec<Box<dyn RgbDevice>>> {
    let Some((dev, pid, model, confirmed)) = open_raw(api)? else { return Ok(vec![]) };
    let state = read_packet(&dev)?;

    // Keep a copy of the board's original state the first time we see it,
    // so it can always be restored (`lumora --msi-restore`).
    if let Some(dir) = backup_dir() {
        let path = dir.join(format!("msi-{pid:04x}-original.bin"));
        if !path.exists() {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(&path, state);
        }
    }

    let map = zone_map();
    let zones = map.iter().map(|z| Zone { name: z.name.to_string() }).collect();
    let serial = api
        .device_list()
        .find(|d| d.vendor_id() == MSI_VID && d.product_id() == pid)
        .and_then(|d| d.serial_number().map(str::to_string))
        .filter(|s| !s.is_empty());
    let id = match serial {
        Some(s) => format!("msi:{MSI_VID:04x}:{pid:04x}:{s}"),
        None => format!("msi:{MSI_VID:04x}:{pid:04x}"),
    };
    Ok(vec![Box::new(MsiBoard {
        dev,
        id,
        name: model,
        confirmed,
        state,
        map,
        zones,
    })])
}
