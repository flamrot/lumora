//! Device abstraction. Every lighting backend (Logitech, MSI board, RAM, ...)
//! implements [`RgbDevice`] and is discovered through [`discover_all`].

pub mod asrock_polychrome_usb;
pub mod asus_aura_usb;
pub mod corsair_peripheral;
pub mod ene_ram;
pub mod gigabyte_fusion2;
pub mod hid_descriptor;
pub mod hyperx;
pub mod lamparray;
pub mod logitech;
pub mod msi;
pub mod patriot_viper;
pub mod patriot_viper_steel;
pub mod razer;
pub mod smbus_boards;
pub mod steelseries;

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

    /// Re-send unchanged colours this often (None = only on change), for
    /// controllers that lose their state on sleep or to other apps.
    fn refresh_interval(&self) -> Option<std::time::Duration> {
        None
    }

    /// True for backends written from protocol documentation but not yet
    /// confirmed on this model; the UI marks them "Experimental".
    fn experimental(&self) -> bool {
        false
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
            for (brand, found) in [
                ("ASUS", asus_aura_usb::discover(&api)),
                ("Gigabyte", gigabyte_fusion2::discover(&api)),
                ("ASRock", asrock_polychrome_usb::discover(&api)),
                ("Razer", razer::discover(&api)),
                ("Corsair", corsair_peripheral::discover(&api)),
                ("SteelSeries", steelseries::discover(&api)),
                ("HyperX", hyperx::discover(&api)),
            ] {
                match found {
                    Ok(found) => devices.extend(found),
                    Err(e) => warnings.push(format!("{brand}: {e:#}")),
                }
            }
            // Windows Dynamic Lighting devices, except ones a dedicated
            // backend above already drives (ids are "brand:vid:pid[:serial]").
            let skip: Vec<(u16, u16)> = devices
                .iter()
                .filter_map(|d| {
                    let id = d.id();
                    let mut parts = id.split(':').skip(1);
                    let vid = u16::from_str_radix(parts.next()?, 16).ok()?;
                    let pid = u16::from_str_radix(parts.next()?, 16).ok()?;
                    Some((vid, pid))
                })
                .collect();
            let (found, warns) = lamparray::discover(&api, &skip);
            devices.extend(found);
            warnings.extend(warns);
        }
        Err(e) => warnings.push(format!("HID init failed: {e:#}")),
    }

    // Older motherboards that drive their lights over SMBus (admin only).
    let (found, warns) = smbus_boards::discover();
    devices.extend(found);
    warnings.extend(warns);

    // RAM lighting controllers can't be asked who they are (reading them can
    // hang the bus), so the kit is recognised from the sticks' SPD chips.
    // Without a match, the Viper Steel protocol is only used when the user
    // chose that kit.
    if ram_kit == crate::config::RamKit::None {
        return (devices, warnings); // RAM lighting turned off
    }
    let chosen_steel = ram_kit == crate::config::RamKit::PatriotViperSteel;
    match crate::smbus::Smbus::open() {
        Ok(bus) => match patriot_viper::identify(&bus) {
            Some(patriot_viper::Kit::Viper) => match patriot_viper::Viper::open(bus) {
                Ok(d) => devices.push(Box::new(d)),
                Err(e) => warnings.push(format!("RAM: {e:#}")),
            },
            Some(patriot_viper::Kit::ViperSteel) => open_steel(&mut devices, &mut warnings),
            None if chosen_steel => open_steel(&mut devices, &mut warnings),
            None => {}
        },
        // No PawnIO or not elevated: only worth a warning if a kit was chosen.
        Err(e) if chosen_steel => warnings.push(format!("RAM: {e:#}")),
        Err(_) => {}
    }

    (devices, warnings)
}

fn open_steel(devices: &mut Vec<Box<dyn RgbDevice>>, warnings: &mut Vec<String>) {
    match patriot_viper_steel::ViperSteel::open() {
        Ok(d) => devices.push(Box::new(d)),
        Err(e) => warnings.push(format!("RAM: {e:#}")),
    }
}
