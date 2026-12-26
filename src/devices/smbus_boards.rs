//! Motherboard lighting over SMBus: older ASUS Aura boards (ENE mainboard
//! controllers) and 2018-era Gigabyte RGB Fusion 2 boards (ITE IT8295). AMD or Intel chipset SMBus (PawnIO's SmbusPIIX4 or SmbusI801
//! module on Windows, i2c-dev on Linux), admin only.
//!
//! Protocol facts from OpenRGB's ENE and Gigabyte RGB Fusion 2 SMBus
//! controllers; this is an independent implementation.
//!
//! Safety, because a wrong SMBus write can upset other hardware:
//! - Nothing touches the bus unless the BIOS names an ASUS board (registry
//!   BaseBoardManufacturer contains "ASUSTeK") or one of the Gigabyte boards
//!   listed below. Every other board returns at once without opening the bus.
//! - Only the fixed addresses where ASUS mainboard ENE controllers live are
//!   probed (0x40, 0x4E, 0x4F). 0x77 (write-only RAM controllers that hang
//!   the bus on reads) is never used, and smbus.rs refuses SPD and SPD page
//!   addresses anyway. The ENE "remap from 0x77" sequence used for RAM is
//!   not used.
//! - Detection is read-only: the ENE register signature (raw reads of
//!   0xA0..=0xAF answer 0..=15), not a Micron part, and a known mainboard
//!   firmware name at register 0x1000. DRAM and GPU ENE firmware is refused.
//!   One exception, approved by the user: Gigabyte RGB Fusion 2 has nothing
//!   readable to identify it, so it is found the way OpenRGB finds it, with
//!   an SMBus quick write (an address with no register or data) to 0x68.
//!   That probe is only sent when the BIOS board name exactly matches
//!   OpenRGB's list of Fusion 2 SMBus boards, the vendor is Gigabyte, and the
//!   SMBus controller's PCI subsystem vendor is Gigabyte (0x1458), so the
//!   address is pinned to that one controller on those boards.
//! - Direct mode is switched on at the first colour write (discovery changes
//!   nothing) and switched off again on drop, which hands the lights back to
//!   the board's own effect. Nothing is ever saved (the 0xAA "save" value is
//!   never written).
//!
//! ASRock Polychrome over SMBus (controller at 0x6A) is not supported yet:
//! its identity check reads the firmware version with an SMBus block read,
//! which smbus.rs doesn't offer, and writing without that check would break
//! the rule above.

use super::ene_ram;
use super::{Rgb, RgbDevice, Zone};
use crate::smbus::Smbus;
use anyhow::{bail, Result};
use std::time::Duration;

/// A motherboard string as the firmware reports it (Linux: DMI in sysfs).
#[cfg(not(windows))]
fn board_string(linux: &str, _windows: &str) -> Option<String> {
    std::fs::read_to_string(format!("/sys/class/dmi/id/{linux}")).ok().map(|s| s.trim().to_string())
}

/// A motherboard string as the BIOS reports it, e.g. "ASUSTeK COMPUTER INC.".
#[cfg(windows)]
fn board_string(_linux: &str, windows: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let key = crate::pawnio::wide(r"HARDWARE\DESCRIPTION\System\BIOS");
    let value = crate::pawnio::wide(windows);
    let mut buf = [0u16; 256];
    let mut size = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if rc != 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]).trim().to_string())
}

/// (devices, warnings). Needs admin (PawnIO); returns nothing otherwise.
pub fn discover() -> (Vec<Box<dyn RgbDevice>>, Vec<String>) {
    let mut devices: Vec<Box<dyn RgbDevice>> = Vec::new();
    let mut warnings = Vec::new();
    let vendor = board_string("board_vendor", "BaseBoardManufacturer").unwrap_or_default();
    let board = board_string("board_name", "BaseBoardProduct").unwrap_or_default();
    if fusion2_supported(&vendor, &board) {
        devices.extend(Fusion2Board::detect(board).map(|d| Box::new(d) as Box<dyn RgbDevice>));
        return (devices, warnings);
    }
    if !vendor.contains("ASUSTeK") {
        return (devices, warnings); // not an ASUS board: never open the bus
    }
    let Ok(bus) = Smbus::open() else { return (devices, warnings) };
    let found: Vec<(u8, EneFound)> =
        ENE_MAINBOARD_ADDRESSES.iter().filter_map(|&a| ene_identify(&bus, a).map(|f| (a, f))).collect();
    drop(bus);
    for (addr, f) in found {
        // Each device keeps its own handle (like the RAM backends).
        match Smbus::open().and_then(|b| EneBoard::new(b, addr, f)) {
            Ok(d) => devices.push(Box::new(d)),
            Err(e) => warnings.push(format!("ASUS Aura (SMBus 0x{addr:02X}): {e:#}")),
        }
    }
    (devices, warnings)
}

/// Where ASUS mainboard ENE controllers live (OpenRGB's mainboard list).
const ENE_MAINBOARD_ADDRESSES: &[u8] = &[0x40, 0x4E, 0x4F];

const ENE_REG_MICRON_CHECK: u16 = 0x1030;
const ENE_REG_COLORS_DIRECT_V1: u16 = 0x8000; // 15 bytes; effect colours follow at 0x8010
const ENE_REG_COLORS_DIRECT_V2: u16 = 0x8100; // 96 bytes; effect colours follow at 0x8160
const ENE_REG_DIRECT: u16 = 0x8020;
const ENE_REG_APPLY: u16 = 0x80A0;
const ENE_APPLY: u8 = 0x01;
const ENE_CONFIG_LED_COUNT: usize = 0x02;
const ENE_CONFIG_ZONE_LEDS: usize = 0x03;
const ENE_CONFIG_CHANNEL_V1: usize = 0x13;
const ENE_CONFIG_CHANNEL_V2: usize = 0x1B;
const ENE_CONFIG_ZONES: usize = 8;

/// Mainboard controller firmware (OpenRGB): (name, second generation).
/// DRAM ("DIMM_LED", "AUDA0") and GPU ("AUMA0-E6K5-0107", "-11xx") firmware
/// is deliberately not listed.
const ENE_MAINBOARD_FIRMWARE: &[(&str, bool)] = &[
    ("LED-0116", false),
    ("AUMA0-E8K4-0101", false),
    ("AUMA0-E6K5-0104", true),
    ("AUMA0-E6K5-0105", true),
    ("AUMA0-E6K5-0106", true),
];

struct EneFound {
    firmware: String,
    v2: bool,
    config: Vec<u8>,
}

/// Read-only identity check for an ENE mainboard controller at `addr`.
fn ene_identify(bus: &Smbus, addr: u8) -> Option<EneFound> {
    if addr == crate::smbus::NO_READ_ADDR || crate::smbus::is_forbidden(addr) {
        return None;
    }
    let (ok, _) = ene_ram::signature(bus, addr)?;
    if !ok {
        return None;
    }
    let micron = ene_ram::read_bytes(bus, addr, ENE_REG_MICRON_CHECK, 16).ok()?;
    if micron.starts_with(b"Micron") {
        return None;
    }
    let firmware = ene_ram::device_name(bus, addr).ok()?.trim().to_string();
    let &(_, v2) = ENE_MAINBOARD_FIRMWARE.iter().find(|(n, _)| firmware == *n)?;
    let config = ene_ram::read_bytes(bus, addr, ene_ram::REG_CONFIG_TABLE, 64).ok()?;
    Some(EneFound { firmware, v2, config })
}

fn ene_channel_name(id: u8) -> &'static str {
    match id {
        0x84 => "Audio",
        0x88 => "Backplate",
        0x85 => "Back I/O",
        0x82 | 0x83 => "Center",
        0x8A | 0x05 | 0x0E => "DRAM",
        0x8B => "PCIe",
        0x86 | 0x91 => "RGB Header",
        0x87 => "RGB Header 2",
        _ => "Lights",
    }
}

pub struct EneBoard {
    bus: Smbus,
    addr: u8,
    direct_reg: u16,
    zones: Vec<Zone>,
    /// LED indices of each zone.
    zone_leds: Vec<Vec<usize>>,
    /// Current colour of every LED.
    leds: Vec<Rgb>,
    direct: bool,
}

impl EneBoard {
    fn new(bus: Smbus, addr: u8, found: EneFound) -> Result<Self> {
        let c = &found.config;
        let (direct_reg, channel_cfg, max_leds) = if found.v2 {
            (ENE_REG_COLORS_DIRECT_V2, ENE_CONFIG_CHANNEL_V2, 32)
        } else {
            (ENE_REG_COLORS_DIRECT_V1, ENE_CONFIG_CHANNEL_V1, 5)
        };
        let total = (c[ENE_CONFIG_LED_COUNT] as usize).min(max_leds);
        if total == 0 {
            bail!("controller ({}) reports no LEDs", found.firmware);
        }
        // LEDs are numbered in config-zone order; zones with the same channel
        // name are merged, the way the vendor software shows them.
        let mut groups: Vec<(&'static str, Vec<usize>)> = Vec::new();
        let mut next = 0usize;
        for z in 0..ENE_CONFIG_ZONES {
            let n = c[ENE_CONFIG_ZONE_LEDS + z] as usize;
            if n == 0 {
                continue;
            }
            let leds: Vec<usize> = (next..(next + n).min(total)).collect();
            next += n;
            if leds.is_empty() {
                continue;
            }
            let name = ene_channel_name(c[channel_cfg + z]);
            match groups.iter_mut().find(|g| g.0 == name) {
                Some(g) => g.1.extend(leds),
                None => groups.push((name, leds)),
            }
        }
        if groups.is_empty() {
            // No usable zone table: drive every LED as one zone.
            groups.push(("Lights", (0..total).collect()));
        }
        let zones = groups.iter().map(|g| Zone { name: g.0.to_string() }).collect();
        let zone_leds = groups.into_iter().map(|g| g.1).collect();
        Ok(Self { bus, addr, direct_reg, zones, zone_leds, leds: vec![Rgb::default(); total], direct: false })
    }

    fn write_reg(&self, reg: u16, val: u8) -> Result<()> {
        ene_ram::write_reg(&self.bus, self.addr, reg, val)
    }

    /// Direct (software) mode on, once, at the first colour write.
    fn enter_direct(&mut self) -> Result<()> {
        if self.direct {
            return Ok(());
        }
        // Under the lock, so a quit in progress either sees this board (and
        // hands it back) or stops the takeover.
        let mut owned = OWNED.lock().unwrap_or_else(|p| p.into_inner());
        if owned.0 {
            bail!("Lumora is closing");
        }
        // Tracked before the first write, so even a half-done switch gets
        // cleaned up on quit.
        if !owned.1.contains(&self.addr) {
            owned.1.push(self.addr);
        }
        let r = self.write_reg(ENE_REG_DIRECT, 1).and_then(|_| self.write_reg(ENE_REG_APPLY, ENE_APPLY));
        // A failed switch is retried next write (OWNED still covers quit cleanup).
        self.direct = r.is_ok();
        r
    }

    /// Write one LED's colour (stored R, B, G) into the direct colour area.
    fn write_led(&self, led: usize) -> Result<()> {
        let c = self.leds[led];
        let data = [c.r, c.b, c.g];
        let reg = self.direct_reg + (3 * led) as u16;
        if ene_ram::write_block(&self.bus, self.addr, reg, &data).is_ok() {
            return Ok(());
        }
        // Some controllers refuse block writes: write the bytes one by one.
        for (i, &b) in data.iter().enumerate() {
            self.write_reg(reg + i as u16, b)?;
        }
        Ok(())
    }

    fn paint(&mut self, zone: usize, c: Rgb) -> Vec<usize> {
        let leds = self.zone_leds[zone].clone();
        for &l in &leds {
            self.leds[l] = c;
        }
        leds
    }
}

impl Drop for EneBoard {
    fn drop(&mut self) {
        // Hand the lights back to the board's own effect.
        if self.direct {
            let restored = self.write_reg(ENE_REG_DIRECT, 0).is_ok()
                && self.write_reg(ENE_REG_APPLY, ENE_APPLY).is_ok();
            // Keep it tracked when the restore failed, so quit retries it.
            if restored {
                if let Ok(mut owned) = OWNED.lock() {
                    owned.1.retain(|&a| a != self.addr);
                }
            }
        }
    }
}

/// (closing, addresses in direct mode): lets quit paths that exit without
/// running Drop hand the boards back to their own effects.
static OWNED: std::sync::Mutex<(bool, Vec<u8>)> = std::sync::Mutex::new((false, Vec::new()));

/// Turn direct mode off on every board Lumora controls (quit paths).
pub fn release_all() {
    let mut owned = OWNED.lock().unwrap_or_else(|p| p.into_inner());
    owned.0 = true;
    let addrs = std::mem::take(&mut owned.1);
    if addrs.is_empty() {
        return;
    }
    let Ok(bus) = Smbus::open() else { return };
    for addr in addrs {
        let _ = ene_ram::write_reg(&bus, addr, ENE_REG_DIRECT, 0);
        let _ = ene_ram::write_reg(&bus, addr, ENE_REG_APPLY, ENE_APPLY);
    }
}

impl RgbDevice for EneBoard {
    fn id(&self) -> String {
        format!("asus-smbus:{:02x}", self.addr)
    }
    fn name(&self) -> String {
        "ASUS Aura (motherboard, SMBus)".into()
    }
    fn zones(&self) -> &[Zone] {
        &self.zones
    }
    fn set_zone_color(&mut self, zone: usize, color: Rgb) -> Result<()> {
        if zone >= self.zone_leds.len() {
            bail!("no zone {zone}");
        }
        self.enter_direct()?;
        for l in self.paint(zone, color) {
            self.write_led(l)?;
        }
        Ok(())
    }
    fn set_zones(&mut self, colors: &[Rgb]) -> Result<()> {
        self.enter_direct()?;
        let mut changed = Vec::new();
        for (z, &c) in colors.iter().enumerate().take(self.zone_leds.len()) {
            changed.extend(self.paint(z, c));
        }
        for l in changed {
            self.write_led(l)?;
        }
        Ok(())
    }
    /// One SMBus transaction per LED (about a millisecond each).
    fn min_interval(&self) -> Duration {
        Duration::from_millis(50)
    }
    fn experimental(&self) -> bool {
        true
    }
}

/// Boards with the RGB Fusion 2 SMBus controller: OpenRGB's list, matched
/// exactly against the BIOS board name ("-CF" suffixes included).
const FUSION2_BOARDS: &[&str] = &[
    "B450 AORUS ELITE",
    "B450 AORUS ELITE V2",
    "B450 AORUS M",
    "B450 AORUS PRO WIFI-CF",
    "B450 AORUS PRO-CF",
    "B450 AORUS PRO-CF4",
    "B450 I AORUS PRO WIFI-CF",
    "B450M DS3H-CF",
    "X299 DESIGNARE EX-CF",
    "X399 AORUS XTREME-CF",
    "X399 DESIGNARE EX-CF",
    "X470 AORUS GAMING 5 WIFI",
    "X470 AORUS GAMING 5 WIFI-CF",
    "X470 AORUS GAMING 7 WIFI-CF",
    "X470 AORUS GAMING 7 WIFI-50-CF",
    "X470 AORUS ULTRA GAMING",
    "X470 AORUS ULTRA GAMING-CF",
    "B360M AORUS Gaming 3-CF",
    "B360 AORUS GAMING 3 WIFI-CF",
    "Z370 AORUS Gaming 5-CF",
    "Z370 AORUS Ultra Gaming-CF",
];
const FUSION2_VENDOR: &str = "Gigabyte Technology Co., Ltd.";
const GIGABYTE_SUBSYSTEM_VENDOR: u16 = 0x1458;
const FUSION2_ADDR: u8 = 0x68;
const FUSION2_REG_APPLY: u8 = 0x17;
const FUSION2_APPLY: u16 = 0x01FF;
const FUSION2_REG_SLOTS: u8 = 0x20;
const FUSION2_MODE_STATIC: u8 = 0x04;
const FUSION2_BRIGHTNESS_MAX: u8 = 0x64;
const FUSION2_SLOT_COUNT: usize = 10;

fn fusion2_supported(vendor: &str, board: &str) -> bool {
    vendor == FUSION2_VENDOR && FUSION2_BOARDS.contains(&board)
}

/// The chipset SMBus is the board's own (OpenRGB also skips "dmdc" buses).
fn fusion2_bus_ok(subsystem_vendor: Option<u16>, bus_name: &str) -> bool {
    subsystem_vendor == Some(GIGABYTE_SUBSYSTEM_VENDOR) && !bus_name.contains("dmdc")
}

/// (slot, name) per board; slots not listed stay dark. OpenRGB's layouts.
fn fusion2_layout(board: &str) -> &'static [(usize, &'static str)] {
    match board {
        "Z370 AORUS Ultra Gaming-CF" => &[
            (0, "CPU"),
            (1, "DRAM"),
            (2, "Accent"),
            (3, "PCIe"),
            (4, "LED C1/C2 (12V)"),
            (7, "Digital LED C1"),
            (8, "Digital LED C2"),
        ],
        _ => &[
            (0, "CPU"),
            (1, "Slot 2"),
            (2, "Motherboard Logo"),
            (3, "Case Rear"),
            (4, "Case"),
            (5, "Slot 6"),
            (6, "Slot 7"),
            (7, "ARGB Header 1"),
            (8, "ARGB Header 2"),
            (9, "Slot 10"),
        ],
    }
}

/// One slot's 16 bytes in static mode: mode, brightness, then blue, green, red.
fn fusion2_slot(c: Rgb) -> [u8; 16] {
    let mut s = [0u8; 16];
    s[1] = FUSION2_MODE_STATIC;
    s[2] = FUSION2_BRIGHTNESS_MAX;
    s[4] = c.b;
    s[5] = c.g;
    s[6] = c.r;
    s
}

/// Slots are written in pairs: the register and 32-byte block holding `slot`.
fn fusion2_block(slots: &[[u8; 16]; FUSION2_SLOT_COUNT], slot: usize) -> (u8, [u8; 32]) {
    let first = slot & !1;
    let mut b = [0u8; 32];
    b[..16].copy_from_slice(&slots[first]);
    b[16..].copy_from_slice(&slots[first + 1]);
    (FUSION2_REG_SLOTS + first as u8, b)
}

pub struct Fusion2Board {
    bus: Smbus,
    zones: Vec<Zone>,
    zone_slots: Vec<usize>,
    slots: [[u8; 16]; FUSION2_SLOT_COUNT],
    /// The controller can't be read back, so until the first write succeeds
    /// every write sends all slots (zones not yet set go dark).
    written: bool,
}

impl Fusion2Board {
    /// Call only after `fusion2_supported`: this sends the quick-write probe.
    fn detect(board: String) -> Option<Self> {
        let bus = Smbus::open().ok()?;
        // shortcut: only the chipset's main port is probed (OpenRGB tries every Gigabyte-subsystem bus); add port 1 if a board turns up there.
        let (name, _) = bus.identity().ok()?;
        if !fusion2_bus_ok(bus.pci_subsystem_vendor(), &name) || !bus.probe(FUSION2_ADDR) {
            return None;
        }
        let layout = fusion2_layout(&board);
        Some(Self {
            bus,
            zones: layout.iter().map(|&(_, n)| Zone { name: n.to_string() }).collect(),
            zone_slots: layout.iter().map(|&(s, _)| s).collect(),
            slots: [fusion2_slot(Rgb::default()); FUSION2_SLOT_COUNT],
            written: false,
        })
    }

    fn write(&mut self, changed: &[usize]) -> Result<()> {
        let mut pairs: Vec<usize> = if self.written {
            changed.iter().map(|&s| s & !1).collect()
        } else {
            (0..FUSION2_SLOT_COUNT).collect()
        };
        pairs.sort_unstable();
        pairs.dedup_by_key(|s| *s & !1);
        for slot in pairs {
            let (reg, block) = fusion2_block(&self.slots, slot);
            self.bus.write_block_data(FUSION2_ADDR, reg, &block)?;
        }
        self.bus.write_word_data(FUSION2_ADDR, FUSION2_REG_APPLY, FUSION2_APPLY)?;
        self.written = true;
        Ok(())
    }
}

impl RgbDevice for Fusion2Board {
    fn id(&self) -> String {
        format!("gigabyte-smbus:{FUSION2_ADDR:02x}")
    }
    fn name(&self) -> String {
        "Gigabyte RGB Fusion 2 (motherboard, SMBus)".into()
    }
    fn zones(&self) -> &[Zone] {
        &self.zones
    }
    fn set_zone_color(&mut self, zone: usize, color: Rgb) -> Result<()> {
        let Some(&slot) = self.zone_slots.get(zone) else { bail!("no zone {zone}") };
        self.slots[slot] = fusion2_slot(color);
        self.write(&[slot])
    }
    fn set_zones(&mut self, colors: &[Rgb]) -> Result<()> {
        let mut changed = Vec::new();
        for (&slot, &c) in self.zone_slots.iter().zip(colors) {
            self.slots[slot] = fusion2_slot(c);
            changed.push(slot);
        }
        self.write(&changed)
    }
    /// Up to five 32-byte block writes and an apply.
    fn min_interval(&self) -> Duration {
        Duration::from_millis(50)
    }
    fn experimental(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fusion2_board_matching() {
        assert!(fusion2_supported(FUSION2_VENDOR, "B450 AORUS PRO-CF"));
        assert!(fusion2_supported(FUSION2_VENDOR, "Z370 AORUS Ultra Gaming-CF"));
        // Exact match only: no suffix stripping, no case folding.
        assert!(!fusion2_supported(FUSION2_VENDOR, "B450 AORUS PRO"));
        assert!(!fusion2_supported(FUSION2_VENDOR, "b450 aorus pro-cf"));
        assert!(!fusion2_supported(FUSION2_VENDOR, "B550 AORUS PRO"));
        assert!(!fusion2_supported("ASUSTeK COMPUTER INC.", "B450 AORUS PRO-CF"));
        assert!(fusion2_bus_ok(Some(0x1458), "PIIX4 /dev/i2c-8"));
        assert!(!fusion2_bus_ok(Some(0x1462), "PIIX4 /dev/i2c-8"));
        assert!(!fusion2_bus_ok(None, "i801"));
        assert!(!fusion2_bus_ok(Some(0x1458), "dmdc"));
    }

    #[test]
    fn fusion2_packets_match_openrgb() {
        // OpenRGB SetLEDEffect(static): [1] mode 4, [2] brightness 0x64, [4..=6] B G R.
        let s = fusion2_slot(Rgb { r: 0x11, g: 0x22, b: 0x33 });
        assert_eq!(s, [0, 4, 0x64, 0, 0x33, 0x22, 0x11, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // WriteLED: register 0x20 + 2 * (led / 2), 32 bytes = slots led & !1 and its pair.
        let mut slots = [fusion2_slot(Rgb::default()); FUSION2_SLOT_COUNT];
        slots[7] = s;
        let (reg, b) = fusion2_block(&slots, 7);
        assert_eq!(reg, 0x26);
        assert_eq!(&b[..16], &slots[6]);
        assert_eq!(&b[16..], &s);
        assert_eq!(fusion2_block(&slots, 0).0, 0x20);
        assert_eq!(fusion2_block(&slots, 9).0, 0x28);
        // Every layout slot fits the controller's ten.
        assert!(fusion2_layout("x").iter().chain(fusion2_layout("Z370 AORUS Ultra Gaming-CF")).all(|&(s, _)| s < FUSION2_SLOT_COUNT));
    }
}
