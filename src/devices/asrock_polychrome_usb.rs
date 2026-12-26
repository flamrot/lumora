//! ASRock Polychrome RGB motherboard lighting over USB HID (VID 0x26CE).
//!
//! Protocol facts as documented by the OpenRGB project; this is an
//! independent implementation. Every message is a 64-byte output report
//! (report id 0) and the controller answers each one with a 64-byte input
//! report:
//!   read config   [1]=0x14, [3]=table   -> answer [4..]: table data
//!     table 0x02: LED count per zone (8 bytes; 0x1E = zone not present)
//!     table 0x03: R/G swap bit per zone
//!     table 0x01: availability bit per zone
//!   read zone     [1]=0x11, [3]=zone    -> answer [4]=mode, [5..8]=c1 c2 B, [8]=speed
//!   set zone      [1]=0x10, [3]=zone, [4]=mode, [5]/[6]=colour (G,R order
//!                 unless the zone's swap bit is set, then R,G), [7]=B,
//!                 [8]=speed, [9]=0xFF, [0x10]=apply-to-all flag (0)
//!   commit        [1]=0x12  (saves to flash: never sent by Lumora)
//!
//! Zones (bit / index order): RGB header 1, RGB header 2, ARGB header 1,
//! ARGB header 2, PCH, IO cover, PCB, ARGB header 3 / audio.
//!
//! Lumora only reads the config tables and sets per-zone static colours.
//! It never writes config headers (LED counts, R/G swap) and never commits,
//! so the board's own settings and saved lighting stay untouched; after a
//! power cycle the board shows its saved effect again.

use super::{Rgb, RgbDevice, Zone};
use anyhow::{bail, Context, Result};
use hidapi::{HidApi, HidDevice};
use std::time::Duration;

const ASROCK_VID: u16 = 0x26CE;
/// Product IDs known to use this protocol (OpenRGB's detector list).
const SUPPORTED_PIDS: &[(u16, &str)] = &[
    (0x01A2, "motherboard"),
    (0x01A6, "DeskMini LED strip"),
];

#[cfg(test)]
pub(super) fn usb_ids() -> Vec<(u16, u16)> {
    SUPPORTED_PIDS.iter().map(|&(pid, _)| (ASROCK_VID, pid)).collect()
}

const CMD_SET_ZONE: u8 = 0x10;
const CMD_READ_ZONE: u8 = 0x11;
const CMD_READ_HEADER: u8 = 0x14;

const TABLE_AVAILABLE: u8 = 0x01;
const TABLE_LED_COUNT: u8 = 0x02;
const TABLE_RG_SWAP: u8 = 0x03;

const ZONE_NOT_PRESENT: u8 = 0x1E;
const MODE_STATIC: u8 = 0x01;
const SPEED_DEFAULT: u8 = 0xE0;

const ZONE_NAMES: [&str; 8] = [
    "RGB header 1",
    "RGB header 2",
    "ARGB header 1",
    "ARGB header 2",
    "PCH",
    "IO cover",
    "PCB",
    "ARGB header 3 / Audio",
];

/// How long to wait for the controller's answer to each message.
const READ_TIMEOUT_MS: i32 = 250;

struct PolyZone {
    /// Hardware zone index (0..8).
    index: u8,
    /// The zone expects R before G (its swap bit is set).
    rg_swap: bool,
    /// Effect speed to keep when switching to static.
    speed: u8,
}

pub struct Polychrome {
    dev: HidDevice,
    id: String,
    name: String,
    zones: Vec<Zone>,
    hw: Vec<PolyZone>,
}

/// Send one 64-byte message (with leading report id 0) and read the answer.
fn transact(dev: &HidDevice, msg: &[u8; 65]) -> Result<[u8; 64]> {
    dev.write(msg).context("ASRock Polychrome write")?;
    let mut ans = [0u8; 64];
    let n = dev.read_timeout(&mut ans, READ_TIMEOUT_MS).context("ASRock Polychrome read")?;
    // Config answers carry data up to byte 12; a short or missing answer
    // means the exchange is out of step, so give up instead of guessing.
    if n < 12 {
        bail!("no full answer from the ASRock Polychrome controller ({n} bytes)");
    }
    Ok(ans)
}

fn read_table(dev: &HidDevice, table: u8) -> Result<[u8; 64]> {
    let mut msg = [0u8; 65];
    msg[1] = CMD_READ_HEADER;
    msg[3] = table;
    transact(dev, &msg)
}

fn read_zone_speed(dev: &HidDevice, zone: u8) -> Result<u8> {
    let mut msg = [0u8; 65];
    msg[1] = CMD_READ_ZONE;
    msg[3] = zone;
    transact(dev, &msg).map(|ans| ans[8])
}

impl Polychrome {
    fn open(api: &HidApi, info: &hidapi::DeviceInfo, model: &str) -> Result<Self> {
        let dev = info.open_device(api).context("open")?;
        let counts = read_table(&dev, TABLE_LED_COUNT)?;
        let swap = read_table(&dev, TABLE_RG_SWAP)?[4];
        let available = read_table(&dev, TABLE_AVAILABLE)?[4];

        let mut hw = Vec::new();
        for z in 0..8u8 {
            let count = counts[4 + z as usize];
            if count == ZONE_NOT_PRESENT || (available >> z) & 1 == 0 {
                continue;
            }
            // Keep the zone's speed byte; fall back to the default.
            let speed = Some(read_zone_speed(&dev, z)?).filter(|&s| s != 0).unwrap_or(SPEED_DEFAULT);
            hw.push(PolyZone { index: z, rg_swap: (swap >> z) & 1 != 0, speed });
        }
        if hw.is_empty() {
            bail!("controller reports no lighting zones");
        }

        let zones = hw.iter().map(|z| Zone { name: ZONE_NAMES[z.index as usize].to_string() }).collect();
        let serial = info.serial_number().map(str::trim).filter(|s| !s.is_empty());
        let id = match serial {
            Some(s) => format!("asrock:{:04x}:{:04x}:{s}", info.vendor_id(), info.product_id()),
            None => format!("asrock:{:04x}:{:04x}", info.vendor_id(), info.product_id()),
        };
        let product = info.product_string().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(model);
        Ok(Self { dev, id, name: format!("ASRock Polychrome ({product})"), zones, hw })
    }

    fn write_zone(&self, z: &PolyZone, c: Rgb) -> Result<()> {
        let mut msg = [0u8; 65];
        msg[1] = CMD_SET_ZONE;
        msg[3] = z.index;
        msg[4] = MODE_STATIC;
        let (first, second) = if z.rg_swap { (c.r, c.g) } else { (c.g, c.r) };
        msg[5] = first;
        msg[6] = second;
        msg[7] = c.b;
        msg[8] = z.speed;
        msg[9] = 0xFF;
        msg[0x10] = 0; // this zone only
        transact(&self.dev, &msg).map(|_| ())
    }
}

impl RgbDevice for Polychrome {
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
        let Some(z) = self.hw.get(zone) else { bail!("no zone {zone}") };
        self.write_zone(z, color)
    }
    fn set_zones(&mut self, colors: &[Rgb]) -> Result<()> {
        // Stop at the first failure: a controller that stops answering would
        // otherwise cost a reply timeout per zone and stall other devices.
        for (z, &c) in self.hw.iter().zip(colors) {
            self.write_zone(z, c)?;
        }
        Ok(())
    }
    /// One message plus answer per zone (up to 8): animations run at ~20/s.
    fn min_interval(&self) -> Duration {
        Duration::from_millis(50)
    }
    fn experimental(&self) -> bool {
        true
    }
}

/// Find ASRock Polychrome USB controllers. Each candidate interface must
/// answer the config-table reads before it is used.
pub fn discover(api: &HidApi) -> Result<Vec<Box<dyn RgbDevice>>> {
    let mut found: Vec<Box<dyn RgbDevice>> = Vec::new();
    let mut errors = Vec::new();
    let mut seen: Vec<(u16, String)> = Vec::new();
    for info in api.device_list().filter(|d| d.vendor_id() == ASROCK_VID) {
        let Some(&(pid, model)) = SUPPORTED_PIDS.iter().find(|(p, _)| *p == info.product_id()) else {
            continue;
        };
        // One controller per physical device (it may list several interfaces).
        let key = (pid, info.serial_number().unwrap_or("").to_string());
        if seen.contains(&key) {
            continue;
        }
        match Polychrome::open(api, info, model) {
            Ok(d) => {
                seen.push(key);
                found.push(Box::new(d));
            }
            Err(e) => errors.push(format!("{pid:04x}: {e:#}")),
        }
    }
    if found.is_empty() && !errors.is_empty() {
        bail!("{}", errors.join("; "));
    }
    Ok(found)
}
