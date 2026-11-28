//! Patriot Viper Steel RGB DDR4 over SMBus (PawnIO, needs admin).
//!
//! Protocol (as documented by the OpenRGB project; this is an independent
//! implementation): the lighting controller sits at SMBus address 0x77 and
//! is write-only. Every stick listens on 0x77, so all sticks show the same
//! colours. Each stick has 5 LEDs at registers 0x17..=0x1B; one LED is set
//! with two byte-data writes: (command = register, data = red), then
//! (command = green, data = blue).
//!
//! Only enabled when the user's config says the RAM is a Viper Steel kit,
//! so these writes are never sent to another brand's controller.

use super::{Rgb, RgbDevice, Zone};
use crate::smbus::Smbus;
use anyhow::{bail, Result};

const ADDR: u8 = 0x77;
const REG_LED0: u8 = 0x17;
const LEDS: usize = 5;

/// Set one LED: (register, red) then (green, blue), as one locked pair so no
/// other SMBus user can split the update.
pub fn write_led(bus: &Smbus, led: usize, c: Rgb) -> Result<()> {
    if led >= LEDS {
        bail!("no LED {led}");
    }
    bus.write_byte_data_pair(ADDR, (REG_LED0 + led as u8, c.r), (c.g, c.b))
}

pub struct ViperSteel {
    bus: Smbus,
    zones: Vec<Zone>,
}

impl ViperSteel {
    pub fn open() -> Result<Self> {
        let bus = Smbus::open()?;
        // The controller acknowledges its address (it doesn't answer reads).
        // Retry a few times: another program may briefly hold the bus at
        // startup, and one failed probe shouldn't hide the RAM until rescan.
        let found = (0..5).any(|attempt| {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
            bus.probe(ADDR)
        });
        if !found {
            bail!("no Viper Steel lighting controller answered at SMBus 0x{ADDR:02X}");
        }
        let zones = (1..=LEDS).map(|i| Zone { name: format!("LED {i}") }).collect();
        Ok(Self { bus, zones })
    }

    fn write_led(&self, led: usize, c: Rgb) -> Result<()> {
        write_led(&self.bus, led, c)
    }
}

impl RgbDevice for ViperSteel {
    fn id(&self) -> String {
        "patriot:viper-steel-rgb".into()
    }
    fn name(&self) -> String {
        "Patriot Viper Steel RGB (all sticks)".into()
    }
    fn zones(&self) -> &[Zone] {
        &self.zones
    }
    fn set_zone_color(&mut self, zone: usize, color: Rgb) -> Result<()> {
        if zone >= LEDS {
            bail!("no LED {zone}");
        }
        self.write_led(zone, color)
    }
}
