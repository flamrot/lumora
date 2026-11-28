//! Device abstraction. Every lighting backend (Logitech, MSI board, RAM, ...)
//! implements [`RgbDevice`] and is discovered through [`discover_all`].

pub mod ene_ram;
pub mod logitech;
pub mod msi;
pub mod patriot_viper_steel;

use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

#[derive(Clone, Debug)]
pub struct Zone {
    pub name: String,
}

pub trait RgbDevice: Send {
    /// Stable identifier used to store settings (e.g. "logitech:046d:c08b").
    fn id(&self) -> String;
    /// Human-friendly name shown in the UI.
    fn name(&self) -> String;
    fn zones(&self) -> &[Zone];
    fn set_zone_color(&mut self, zone: usize, color: Rgb) -> Result<()>;

    fn set_all(&mut self, color: Rgb) -> Result<()> {
        let colors = vec![color; self.zones().len()];
        self.set_zones(&colors)
    }

    /// Set every zone at once. Devices that write whole-state packets
    /// (e.g. MSI) override this to send a single write.
    fn set_zones(&mut self, colors: &[Rgb]) -> Result<()> {
        // Try every zone even if one fails; report the first error.
        let mut first_err = None;
        for (z, &c) in colors.iter().enumerate() {
            if let Err(e) = self.set_zone_color(z, c) {
                first_err.get_or_insert(e);
            }
        }
        first_err.map_or(Ok(()), Err)
    }

    /// Ask the device to also store colours in its own memory, where it
    /// supports that (used by one-shot CLI changes, not by the app).
    fn set_persistent(&mut self, _persist: bool) {}

    /// Shortest time between writes the device copes with (animations are
    /// thinned out for slow controllers). Zero = every frame.
    fn min_interval(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}

/// Probe every backend and return the devices that answered.
/// Errors from individual backends are collected as warnings so one broken
/// backend never hides the others.
/// `ram_kit`: which RAM lighting to drive (from the caller's current config,
/// not the file on disk, which may not be saved yet).
pub fn discover_all(ram_kit: crate::config::RamKit) -> (Vec<Box<dyn RgbDevice>>, Vec<String>) {
    let mut devices: Vec<Box<dyn RgbDevice>> = Vec::new();
    let mut warnings = Vec::new();

    match hidapi::HidApi::new() {
        Ok(api) => {
            match msi::discover(&api) {
                Ok(found) => devices.extend(found),
                Err(e) => warnings.push(format!("MSI: {e:#}")),
            }
            match logitech::discover(&api) {
                Ok(found) => devices.extend(found),
                Err(e) => warnings.push(format!("Logitech: {e:#}")),
            }
        }
        Err(e) => warnings.push(format!("HID init failed: {e:#}")),
    }

    // RAM lighting is brand-specific and written blind (the controllers don't
    // identify themselves), so it's only used when the kit is set explicitly.
    match ram_kit {
        crate::config::RamKit::None => {}
        crate::config::RamKit::PatriotViperSteel => match patriot_viper_steel::ViperSteel::open() {
            Ok(d) => devices.push(Box::new(d)),
            Err(e) => warnings.push(format!("RAM: {e:#}")),
        },
    }

    (devices, warnings)
}
