//! Device abstraction. Every lighting backend (Logitech, MSI board, RAM, ...)
//! implements [`RgbDevice`] and is discovered through [`discover_all`].

pub mod asrock_polychrome_usb;
pub mod asus_aura_usb;
pub mod corsair_peripheral;
pub mod ene_ram;
pub mod gigabyte_fusion2;
pub mod hid_descriptor;
pub mod hyperx;
pub mod key_layout;
pub mod lamparray;
pub mod logitech;
pub mod msi;
pub mod msi_peripherals;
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

/// One individually addressable LED (a key, a mouse light, a strip LED).
/// Position and size are fractions of the device's layout box (0..1).
#[derive(Clone, Debug, PartialEq)]
pub struct Led {
    /// Stable name, used to store per-key colours ("W", "Esc", "Logo").
    pub name: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// A device's per-LED layout, for spatial effects and the per-key editor.
#[derive(Clone, Debug, PartialEq)]
pub struct LedLayout {
    pub leds: Vec<Led>,
    /// The zone each LED belongs to (zone colours fill their LEDs).
    pub zone_of: Vec<usize>,
    /// Width / height of the layout box, for drawing it in proportion.
    pub aspect: f32,
}

/// The most common colour in a frame (the scene's base colour), for lights
/// a backend writes but its layout doesn't list: they follow the scene
/// instead of going dark.
pub fn base_color(colors: &[Rgb]) -> Rgb {
    let mut counts: Vec<(Rgb, usize)> = Vec::new();
    for &c in colors {
        match counts.iter_mut().find(|e| e.0 == c) {
            Some(e) => e.1 += 1,
            None => counts.push((c, 1)),
        }
    }
    counts.into_iter().max_by_key(|e| e.1).map_or(Rgb::default(), |e| e.0)
}

impl LedLayout {
    /// Build from rectangles in any unit (e.g. key units); normalised here.
    pub fn from_rects(rects: Vec<(String, f32, f32, f32, f32, usize)>) -> Self {
        let max_x = rects.iter().map(|r| r.1 + r.3).fold(0.0f32, f32::max).max(1e-3);
        let max_y = rects.iter().map(|r| r.2 + r.4).fold(0.0f32, f32::max).max(1e-3);
        // LED names are the keys painted colours are stored under, so they
        // must be unique: a repeated name gets " 2", " 3", ...
        let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let leds = rects
            .iter()
            .map(|(n, x, y, w, h, _)| {
                let count = seen.entry(n.clone()).or_insert(0);
                *count += 1;
                let name = if *count == 1 { n.clone() } else { format!("{n} {count}") };
                Led { name, x: x / max_x, y: y / max_y, w: w / max_x, h: h / max_y }
            })
            .collect();
        let zone_of = rects.iter().map(|r| r.5).collect();
        Self { leds, zone_of, aspect: max_x / max_y }
    }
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

    /// Can the device play this animated effect by itself? Then the worker
    /// calls `play_effect` once instead of sending every frame.
    fn plays_effect(&self, _effect: &crate::effects::Effect) -> bool {
        false
    }

    /// Start an effect the device plays by itself. Only called when
    /// `plays_effect` says yes.
    fn play_effect(&mut self, _effect: &crate::effects::Effect) -> Result<()> {
        anyhow::bail!("this device has no effects of its own")
    }

    /// Re-send unchanged colours this often (None = only on change), for
    /// controllers that lose their state on sleep or to other apps.
    fn refresh_interval(&self) -> Option<std::time::Duration> {
        None
    }

    /// Per-LED layout, for devices that can colour each LED (keyboards with
    /// per-key lighting, mice with several LEDs). None = zones only.
    fn led_layout(&self) -> Option<&LedLayout> {
        None
    }

    /// Set every LED at once, in `led_layout().leds` order. Only called
    /// when `led_layout()` is Some.
    fn set_leds(&mut self, _colors: &[Rgb]) -> Result<()> {
        anyhow::bail!("this device has no per-LED control")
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
                ("MSI peripherals", msi_peripherals::discover(&api)),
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

#[cfg(test)]
mod tests {
    /// SPD chips (and their page and write-protect commands) hold the RAM's
    /// timings: a write there can stop a PC from booting.
    #[test]
    fn spd_addresses_are_never_touched() {
        for addr in (0x30..=0x37).chain(0x50..=0x57) {
            assert!(crate::smbus::is_forbidden(addr), "{addr:#x}");
        }
        for addr in [0x2f, 0x38, 0x4f, 0x58, 0x77] {
            assert!(!crate::smbus::is_forbidden(addr), "{addr:#x}");
        }
    }

    /// assets/linux/60-lumora.rules lists exactly the USB ids the backends' tables hold (plus the
    /// vendor-wide Logitech and MSI Mystic Light lines), so the two can't drift apart.
    #[test]
    fn udev_rules_match_backends() {
        use super::*;
        use std::collections::BTreeSet;
        const RULES: &str = include_str!("../../assets/linux/60-lumora.rules");
        let mut vendors = BTreeSet::new();
        let mut products = BTreeSet::new();
        let hex = |line: &str, key: &str| {
            let v = line.split(&format!("ATTRS{{{key}}}==\"")).nth(1)?;
            u16::from_str_radix(v.get(..4)?, 16).ok()
        };
        for line in RULES.lines().filter(|l| l.contains("idVendor")) {
            assert!(line.starts_with("SUBSYSTEM==\"hidraw\", ") && line.ends_with(", TAG+=\"uaccess\""), "{line}");
            let vid = hex(line, "idVendor").unwrap();
            match hex(line, "idProduct") {
                Some(pid) => assert!(products.insert((vid, pid)), "duplicate {line}"),
                None => assert!(vendors.insert(vid), "duplicate {line}"),
            }
        }
        assert_eq!(vendors, BTreeSet::from([logitech::LOGITECH_VID, msi::MSI_VID]));
        let tables: BTreeSet<(u16, u16)> = [
            asrock_polychrome_usb::usb_ids(),
            asus_aura_usb::usb_ids(),
            corsair_peripheral::usb_ids(),
            gigabyte_fusion2::usb_ids(),
            hyperx::usb_ids(),
            msi_peripherals::usb_ids(),
            razer::usb_ids(),
            steelseries::usb_ids(),
        ]
        .concat()
        .into_iter()
        .filter(|(vid, _)| !vendors.contains(vid))
        .collect();
        assert_eq!(tables.difference(&products).collect::<Vec<_>>(), Vec::<&(u16, u16)>::new(), "missing from the rules");
        assert_eq!(products.difference(&tables).collect::<Vec<_>>(), Vec::<&(u16, u16)>::new(), "not in any backend");
        for adapter in ["SMBus PIIX4 adapter*", "SMBus I801 adapter*"] {
            let line = format!("SUBSYSTEM==\"i2c-dev\", ATTR{{name}}==\"{adapter}\", TAG+=\"uaccess\"");
            assert!(RULES.lines().any(|l| l == line), "{line}");
        }
    }
}
