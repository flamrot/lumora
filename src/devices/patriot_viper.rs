//! Patriot Viper RGB DDR4 (the original Viper RGB, SPD tag "MICSYS_D") over
//! SMBus (PawnIO, needs admin).
//!
//! Worked out from Patriot's own ViperRGB app (MsIo32_Patriot.dll) and
//! checked against OpenRGB's notes; this is an independent implementation.
//! The controller sits at SMBus 0x77 and is write-only: never read it (see
//! smbus.rs). Every stick listens on 0x77, so all sticks show the same
//! colours. Each register write is two byte-data writes: (reg, R), then
//! (G, B), i.e. the green value is sent as the second write's command byte.
//!
//! Direct mode: start frame (0xFF), static (0x01 <- 4), mode (0x03 <- 7).
//! Then LED n's colour goes to register 0x3B + n (5 LEDs).
//!
//! The kit is recognised by its SPD (see `identify`), so these writes only
//! go to Patriot sticks that report this controller.

use super::{Rgb, RgbDevice, Zone};
use crate::smbus::Smbus;
use anyhow::{bail, Result};
use std::time::{Duration, Instant};

const ADDR: u8 = 0x77;
const REG_START: u8 = 0xFF;
const REG_STATIC: u8 = 0x01;
const REG_MODE: u8 = 0x03;
const MODE_DIRECT: u8 = 0x07;
const REG_LED0: u8 = 0x3B;
const LEDS: usize = 5;
/// Re-send the direct-mode frame this often while writing, so the sticks
/// come back after sleep or another app changing their mode.
const REINIT: Duration = Duration::from_secs(30);

/// Which Patriot RGB kit the SPD says is installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kit {
    /// Viper RGB ("MICSYS_D").
    Viper,
    /// Viper Steel RGB ("PDA1").
    ViperSteel,
}

/// Cached `identify` result: it switches SPD pages, so automatic reconnect
/// rescans reuse it. Cleared by `forget_identity` (manual Rescan).
static IDENTIFIED: std::sync::Mutex<Option<Option<Kit>>> = std::sync::Mutex::new(None);

pub fn identify(bus: &Smbus) -> Option<Kit> {
    *IDENTIFIED.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(|| identify_uncached(bus))
}

pub fn forget_identity() {
    *IDENTIFIED.lock().unwrap_or_else(|p| p.into_inner()) = None;
}

/// Read the DDR4 SPDs on the bus and look for Patriot's RGB tags (module
/// maker 0x8502 at bytes 320-321; tag at maker data bytes 353-360).
/// Read-only on the EEPROMs. None if no Patriot RGB sticks are found.
fn identify_uncached(bus: &Smbus) -> Option<Kit> {
    let offsets: Vec<u8> = [0x40, 0x41].into_iter().chain(0x61..=0x68).collect();
    for addr in 0x50..=0x57u8 {
        // Byte 2 = memory type; 0x0C = DDR4 (the only kind with these kits).
        if bus.read_spd_byte(addr, 2).ok() != Some(0x0C) {
            continue;
        }
        let Ok(b) = bus.read_spd_page1(addr, &offsets) else { continue };
        if b[..2] != [0x85, 0x02] {
            continue;
        }
        if &b[2..] == b"MICSYS_D" {
            return Some(Kit::Viper);
        }
        if &b[2..6] == b"PDA1" && b[6..].iter().all(|&c| c == 0) {
            return Some(Kit::ViperSteel);
        }
    }
    None
}

pub struct Viper {
    bus: Smbus,
    zones: Vec<Zone>,
    last_init: Instant,
}

impl Viper {
    pub fn open(bus: Smbus) -> Result<Self> {
        if !bus.probe(ADDR) {
            bail!("no Viper RGB lighting controller answered at SMBus 0x{ADDR:02X}");
        }
        let zones = (1..=LEDS).map(|i| Zone { name: format!("LED {i}") }).collect();
        let mut dev = Self { bus, zones, last_init: Instant::now() };
        dev.direct_mode()?;
        Ok(dev)
    }

    /// (reg, v0) then (v1, v2), as one locked pair.
    fn write(&self, reg: u8, v0: u8, v1: u8, v2: u8) -> Result<()> {
        self.bus.write_byte_data_pair(ADDR, (reg, v0), (v1, v2))
    }

    fn direct_mode(&mut self) -> Result<()> {
        self.write(REG_START, 0xFF, 0xFF, 0xFF)?;
        self.write(REG_STATIC, 0x04, 0x00, 0x00)?;
        self.write(REG_MODE, MODE_DIRECT, 0x00, 0x00)?;
        self.last_init = Instant::now();
        Ok(())
    }
}

impl RgbDevice for Viper {
    fn id(&self) -> String {
        "patriot:viper-rgb".into()
    }
    fn name(&self) -> String {
        "Patriot Viper RGB (all sticks)".into()
    }
    fn zones(&self) -> &[Zone] {
        &self.zones
    }
    fn refresh_interval(&self) -> Option<Duration> {
        Some(REINIT)
    }
    fn set_zone_color(&mut self, zone: usize, c: Rgb) -> Result<()> {
        if zone >= LEDS {
            bail!("no LED {zone}");
        }
        if self.last_init.elapsed() >= REINIT {
            self.direct_mode()?;
        }
        self.write(REG_LED0 + zone as u8, c.r, c.g, c.b)
    }
}
