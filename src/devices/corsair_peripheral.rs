//! Corsair mice and keyboards over USB HID (VID 0x1B1C).
//!
//! Two protocols, as documented by the OpenRGB project (independent
//! implementation):
//!
//! **V1** (older K55/K65/K68/K70/K95/Strafe keyboards; M65, Glaive,
//! Harpoon, Ironclaw, Nightsword, Scimitar, Sabre mice). Interface 1, usage
//! page 0xFFC2, 65-byte output reports (report id 0):
//! - `0E 01`: firmware info; device type at byte 0x14 (C0 keyboard, C1
//!   mouse). Some firmware answers only as a feature report (one byte later).
//! - `07 04 02` / `07 04 01`: special function control, software / hardware.
//! - `07 05 02 00 <3 kb | 1 mouse>`: lighting control, software.
//! - K55/K95 Platinum/K70 MK.2/K68 also need `07 05 08 00 01` and four
//!   `07 40 1E` key-id packets.
//! - Keyboards: per-channel 168-byte colour planes sent as `7F <n> <len>`
//!   stream packets, each plane submitted with `07 28 <channel> 03 <1|2>`.
//!   K55: `07 25 00 00` + three RGB zone colours.
//! - Mice: `07 22 <n> 00` + n x (led id, R, G, B).
//!
//! **V2** (newer K55 Pro/K60/K65/K70/K95 XT/K100 keyboards; Dark Core,
//! Harpoon Wireless, Ironclaw Wireless, Katar Pro, M55, M65 Ultra, M75,
//! Scimitar Elite V2 mice, wired). Interface 1, usage page 0xFF42, reports
//! of the device's packet size, byte 1 = 0x08 (wired write id):
//! - `08 02 <addr>`: get value; error code at byte 2.
//! - `08 01 03 00 <1 hw | 2 sw>`: render mode.
//! - `08 02 <light ctrl reg>`: lighting control init.
//! - Colours: `08 0D <1> <endpoint>` start, `08 06 01 <len lo> <len hi>`
//!   + data at offset 8, then `08 07` + data at offset 4, then `08 05 01 00`
//!   stop. Data is R..G..B.. planes, or (endpoint 2 "hardware" devices)
//!   `12 00` + RGB triplets.
//!
//! Nothing is ever saved to the devices' onboard profiles. Discovery only
//! reads; software mode starts with the first colour write, and devices go
//! back to hardware mode when Lumora lets go of them.

use super::{LedLayout, Rgb, RgbDevice, Zone};
use anyhow::{bail, Context, Result};
use hidapi::{HidApi, HidDevice};
use std::time::Duration;

const VID: u16 = 0x1B1C;

// ---------------------------------------------------------------- V1 ---

const V1_PAGE: u16 = 0xFFC2;
const V1_LEN: usize = 65;

#[derive(Clone, Copy, PartialEq)]
enum KbLayout {
    Normal,
    K95,
    K95Plat,
    K55,
    K70Mk2,
    K68,
}

#[derive(Clone, Copy)]
enum V1Kind {
    Keyboard(KbLayout),
    /// Named LED ids, or None for "all 15 ids as one zone".
    Mouse(Option<&'static [(&'static str, u8)]>),
}

const M65_ELITE_LEDS: &[(&str, u8)] = &[("Logo", 2), ("DPI", 3), ("Scroll wheel", 4)];
const SABRE_LEDS: &[(&str, u8)] = &[("Underglow", 1), ("Logo", 2), ("DPI", 3), ("Scroll wheel", 4)];
const HARPOON_PRO_LEDS: &[(&str, u8)] = &[("Logo", 3)];

const V1_DEVICES: &[(u16, &str, V1Kind)] = &[
    (0x1B3D, "K55 RGB", V1Kind::Keyboard(KbLayout::K55)),
    (0x1B17, "K65 RGB", V1Kind::Keyboard(KbLayout::Normal)),
    (0x1B37, "K65 LUX RGB", V1Kind::Keyboard(KbLayout::Normal)),
    (0x1B39, "K65 RGB RAPIDFIRE", V1Kind::Keyboard(KbLayout::Normal)),
    (0x1B4F, "K68 RGB", V1Kind::Keyboard(KbLayout::K68)),
    (0x1B13, "K70 RGB", V1Kind::Keyboard(KbLayout::Normal)),
    (0x1B33, "K70 LUX RGB", V1Kind::Keyboard(KbLayout::K70Mk2)),
    (0x1B38, "K70 RGB RAPIDFIRE", V1Kind::Keyboard(KbLayout::K70Mk2)),
    (0x1B49, "K70 RGB MK.2", V1Kind::Keyboard(KbLayout::K70Mk2)),
    (0x1B6B, "K70 RGB MK.2 SE", V1Kind::Keyboard(KbLayout::K70Mk2)),
    (0x1B55, "K70 RGB MK.2 Low Profile", V1Kind::Keyboard(KbLayout::K70Mk2)),
    (0x1BC6, "K70 RGB PRO Optomechanical", V1Kind::Keyboard(KbLayout::Normal)),
    (0x1B11, "K95 RGB", V1Kind::Keyboard(KbLayout::K95)),
    (0x1B2D, "K95 RGB PLATINUM", V1Kind::Keyboard(KbLayout::K95Plat)),
    (0x1B82, "K95 RGB PLATINUM SE", V1Kind::Keyboard(KbLayout::Normal)),
    (0x1B20, "Strafe", V1Kind::Keyboard(KbLayout::Normal)),
    (0x1B44, "Strafe Red", V1Kind::Keyboard(KbLayout::Normal)),
    (0x1B48, "Strafe MK.2", V1Kind::Keyboard(KbLayout::K70Mk2)),
    (0x1B34, "Glaive RGB", V1Kind::Mouse(None)),
    (0x1B74, "Glaive RGB PRO", V1Kind::Mouse(None)),
    (0x1B3C, "Harpoon RGB", V1Kind::Mouse(None)),
    (0x1B75, "Harpoon RGB PRO", V1Kind::Mouse(Some(HARPOON_PRO_LEDS))),
    (0x1B5D, "Ironclaw RGB", V1Kind::Mouse(Some(M65_ELITE_LEDS))),
    (0x1B12, "M65", V1Kind::Mouse(None)),
    (0x1B2E, "M65 PRO", V1Kind::Mouse(None)),
    (0x1B5A, "M65 RGB Elite", V1Kind::Mouse(Some(M65_ELITE_LEDS))),
    (0x1B5C, "Nightsword", V1Kind::Mouse(None)),
    (0x1B1E, "Scimitar RGB", V1Kind::Mouse(None)),
    (0x1B3E, "Scimitar PRO RGB", V1Kind::Mouse(None)),
    (0x1B8B, "Scimitar Elite RGB", V1Kind::Mouse(None)),
    (0x1B2F, "Sabre RGB", V1Kind::Mouse(Some(SABRE_LEDS))),
    (0x1B32, "Sabre RGB Optical", V1Kind::Mouse(None)),
];

/// K95 Platinum light bar positions in the 168-byte colour planes.
const K95_PLAT_LIGHTBAR: [u8; 19] =
    [144, 145, 146, 158, 160, 147, 148, 149, 150, 151, 152, 153, 154, 155, 159, 162, 161, 156, 157];

/// Key ids the K55/K95 Platinum/K70 MK.2/K68 setup packets skip.
const SKIP_K95_PLAT_ANSI: &[u8] = &[0x31, 0x3f, 0x41, 0x42, 0x51, 0x53, 0x55, 0x6f, 0x7e, 0x7f, 0x80, 0x81];
const SKIP_K95_PLAT_ISO: &[u8] = &[0x3f, 0x41, 0x42, 0x50, 0x53, 0x55, 0x6f, 0x78, 0x7e, 0x7f, 0x80, 0x81];
const SKIP_K70_MK2_ISO: &[u8] =
    &[0x3f, 0x41, 0x42, 0x50, 0x53, 0x55, 0x6f, 0x78, 0x79, 0x7a, 0x7b, 0x7c, 0x7d, 0x7e, 0x7f, 0x80, 0x81];
const LAYOUT_ISO: u8 = 0x01;

#[derive(Clone)]
enum V1Zones {
    /// One colour for the whole keyboard (plus the light bar on K95 Platinum).
    Keyboard { lightbar: bool },
    K55,
    /// LED ids per zone.
    Mouse(Vec<Vec<u8>>),
}

struct V1 {
    dev: HidDevice,
    layout: Option<KbLayout>,
    physical_iso: bool,
    zones: V1Zones,
    software: bool,
}

fn v1_packet(bytes: &[u8]) -> [u8; V1_LEN] {
    let mut b = [0u8; V1_LEN];
    b[1..1 + bytes.len()].copy_from_slice(bytes);
    b
}

/// Firmware info: returns (device type byte, physical layout byte).
fn v1_firmware(dev: &HidDevice) -> Result<(u8, u8)> {
    for _ in 0..3 {
        dev.write(&v1_packet(&[0x0E, 0x01]))?;
        let mut buf = [0u8; V1_LEN];
        let n = dev.read_timeout(&mut buf, 1000)?;
        // hidapi strips report id 0 from input reports; OpenRGB's offsets
        // count from the payload start, so `buf` lines up with them.
        let (ty, layout) = if n > 0x17 {
            (buf[0x14], buf[0x17])
        } else {
            let mut f = v1_packet(&[0x0E, 0x01]);
            dev.send_feature_report(&f)?;
            f = [0u8; V1_LEN];
            let n = dev.get_feature_report(&mut f)?;
            if n <= 0x18 {
                continue;
            }
            (f[0x15], f[0x18])
        };
        if matches!(ty, 0xC0 | 0xC1) {
            return Ok((ty, layout));
        }
    }
    bail!("no firmware answer")
}

impl V1 {
    fn write(&self, bytes: &[u8]) -> Result<()> {
        self.dev.write(&v1_packet(bytes)).context("Corsair write")?;
        Ok(())
    }

    fn needs_setup(&self) -> bool {
        matches!(self.layout, Some(KbLayout::K55 | KbLayout::K95Plat | KbLayout::K70Mk2 | KbLayout::K68))
    }

    fn enter_software(&mut self) -> Result<()> {
        if self.software {
            return Ok(());
        }
        let keyboard = self.layout.is_some();
        if !keyboard || self.needs_setup() {
            self.write(&[0x07, 0x04, 0x02])?;
        }
        self.write(&[0x07, 0x05, 0x02, 0x00, if keyboard { 0x03 } else { 0x01 }])?;
        if self.needs_setup() {
            self.write(&[0x07, 0x05, 0x08, 0x00, 0x01])?;
            let skip: &[u8] = if self.physical_iso {
                if self.layout == Some(KbLayout::K70Mk2) {
                    SKIP_K70_MK2_ISO
                } else {
                    SKIP_K95_PLAT_ISO
                }
            } else {
                SKIP_K95_PLAT_ANSI
            };
            let mut id: u8 = 0;
            for _ in 0..4 {
                let mut p = vec![0x07, 0x40, 0x1E, 0x00];
                for _ in 0..30 {
                    while skip.contains(&id) {
                        id = id.wrapping_add(1);
                    }
                    p.push(id);
                    p.push(0xC0);
                    id = id.wrapping_add(1);
                }
                self.write(&p)?;
            }
        }
        self.software = true;
        Ok(())
    }

    fn stream(&self, id: u8, data: &[u8]) -> Result<()> {
        let mut p = vec![0x7F, id, data.len() as u8, 0x00];
        p.extend_from_slice(data);
        self.write(&p)
    }

    /// Send the three 168-byte colour planes (R, G, B) of a full keyboard.
    fn send_planes(&mut self, planes: &[[u8; 168]; 3]) -> Result<()> {
        self.enter_software()?;
        let last = if matches!(self.layout, Some(KbLayout::K95 | KbLayout::K95Plat)) { 48 } else { 24 };
        for (ch, plane) in planes.iter().enumerate() {
            self.stream(1, &plane[0..60])?;
            self.stream(2, &plane[60..120])?;
            self.stream(3, &plane[120..120 + last])?;
            let finish = if ch == 2 { 2 } else { 1 };
            self.write(&[0x07, 0x28, ch as u8 + 1, 0x03, finish])?;
        }
        Ok(())
    }

    /// Mouse LEDs as (led id, colour).
    fn send_mouse(&mut self, leds: &[(u8, Rgb)]) -> Result<()> {
        self.enter_software()?;
        let mut p = vec![0x07, 0x22, leds.len() as u8, 0x00];
        for &(id, c) in leds {
            p.extend_from_slice(&[id, c.r, c.g, c.b]);
        }
        self.write(&p)
    }

    fn send(&mut self, colors: &[Rgb]) -> Result<()> {
        self.enter_software()?;
        match self.zones.clone() {
            V1Zones::Keyboard { lightbar } => {
                let main = colors.first().copied().unwrap_or_default();
                let bar = colors.get(1).copied().unwrap_or(main);
                let mut planes = [[0u8; 168]; 3];
                for i in 0..168 {
                    let c = if lightbar && K95_PLAT_LIGHTBAR.contains(&(i as u8)) { bar } else { main };
                    planes[0][i] = c.r;
                    planes[1][i] = c.g;
                    planes[2][i] = c.b;
                }
                self.send_planes(&planes)?;
            }
            V1Zones::K55 => {
                let mut p = vec![0x07, 0x25, 0x00, 0x00];
                for i in 0..3 {
                    let c = colors.get(i).copied().unwrap_or_default();
                    p.extend_from_slice(&[c.r, c.g, c.b]);
                }
                self.write(&p)?;
            }
            V1Zones::Mouse(zones) => {
                let mut leds: Vec<(u8, Rgb)> = Vec::new();
                for (ids, c) in zones.iter().zip(colors) {
                    leds.extend(ids.iter().map(|&id| (id, *c)));
                }
                self.send_mouse(&leds)?;
            }
        }
        Ok(())
    }
}

impl Drop for V1 {
    fn drop(&mut self) {
        if self.software {
            let _ = self.write(&[0x07, 0x04, 0x01]); // back to hardware lighting
        }
    }
}

// ---------------------------------------------------------------- V2 ---

const V2_PAGE: u16 = 0xFF42;
const V2_WRITE_WIRED: u8 = 0x08;
const V2_MODE_HW: u8 = 0x01;
const V2_MODE_SW: u8 = 0x02;
const V2_TIMEOUT_MS: i32 = 50;

#[derive(Clone, Copy)]
enum V2Kind {
    /// Linear zones in table order: (name, LED count).
    Mouse(&'static [(&'static str, u8)]),
    /// Whole keyboard as one zone over this many LED slots.
    Keyboard(u16),
}

struct V2Info {
    pid: u16,
    name: &'static str,
    kind: V2Kind,
    /// "Hardware" controller (may use RGB triplets on endpoint 2).
    hardware: bool,
    light_ctrl_reg: u8,
    pkt_size: usize,
    /// Pinned to lighting endpoint 2 (no probing).
    pinned: bool,
}

const DARK_CORE: &[(&str, u8)] =
    &[("Scroll wheel", 1), ("Side buttons", 4), ("Rear left", 1), ("Logo", 1), ("Rear right", 1), ("DPI", 4)];
const IRONCLAW_W: &[(&str, u8)] = &[("Logo", 1), ("Scroll wheel", 1), ("Buttons", 1), ("Side", 3)];
const SCROLL_DPI: &[(&str, u8)] = &[("Scroll wheel", 1), ("DPI", 1)];

const fn v2(
    pid: u16,
    name: &'static str,
    kind: V2Kind,
    hardware: bool,
    light_ctrl_reg: u8,
    pkt_size: usize,
    pinned: bool,
) -> V2Info {
    V2Info { pid, name, kind, hardware, light_ctrl_reg, pkt_size, pinned }
}

/// Keyboard slot counts are the highest LED value of each layout + 1.
const V2_DEVICES: &[V2Info] = &[
    v2(0x1BA4, "K55 RGB PRO", V2Kind::Keyboard(6), false, 0x5F, 65, false),
    v2(0x1BA0, "K60 RGB PRO", V2Kind::Keyboard(123), false, 0x5F, 65, false),
    v2(0x1B8D, "K60 RGB PRO SE", V2Kind::Keyboard(123), false, 0x5F, 65, false),
    v2(0x1BAD, "K60 RGB PRO Low Profile", V2Kind::Keyboard(123), false, 0x5F, 65, false),
    v2(0x1BC7, "K60 RGB PRO TKL", V2Kind::Keyboard(123), true, 0x5F, 65, false),
    v2(0x1BED, "K60 RGB PRO TKL", V2Kind::Keyboard(123), true, 0x5F, 65, false),
    v2(0x1BAF, "K65 Mini", V2Kind::Keyboard(123), true, 0x6E, 1025, true),
    v2(0x1BFD, "K70 Core RGB", V2Kind::Keyboard(123), true, 0x5F, 65, false),
    v2(0x2B01, "K70 Core RGB TKL", V2Kind::Keyboard(123), true, 0x5F, 65, false),
    v2(0x1BB6, "K70 PRO MINI WIRELESS", V2Kind::Keyboard(123), true, 0x5F, 1025, true),
    v2(0x1BD3, "K70 PRO MINI WIRELESS", V2Kind::Keyboard(123), true, 0x5F, 1025, true),
    v2(0x1BC4, "K70 RGB PRO", V2Kind::Keyboard(142), true, 0x5F, 129, false),
    v2(0x1BB3, "K70 RGB PRO V2", V2Kind::Keyboard(142), true, 0x5F, 1025, false),
    v2(0x1B73, "K70 RGB TKL", V2Kind::Keyboard(129), true, 0x5F, 65, false),
    v2(0x1BB9, "K70 RGB TKL Champion Series", V2Kind::Keyboard(129), true, 0x5F, 65, false),
    v2(0x1B89, "K95 RGB PLATINUM XT", V2Kind::Keyboard(156), true, 0x5F, 65, false),
    v2(0x1B7C, "K100 RGB Optical", V2Kind::Keyboard(193), true, 0x5F, 1025, true),
    v2(0x1BC5, "K100 RGB Optical", V2Kind::Keyboard(193), true, 0x5F, 65, true),
    v2(0x1B7D, "K100 MX Red", V2Kind::Keyboard(193), true, 0x5F, 65, true),
    v2(0x1B4B, "Dark Core RGB SE", V2Kind::Mouse(DARK_CORE), true, 0x5F, 65, false),
    v2(0x1B7E, "Dark Core RGB Pro SE", V2Kind::Mouse(DARK_CORE), true, 0x5F, 65, false),
    v2(0x1B5E, "Harpoon Wireless", V2Kind::Mouse(&[("Indicator", 1), ("Logo", 1)]), false, 0x5F, 65, false),
    v2(0x1B4C, "Ironclaw Wireless", V2Kind::Mouse(IRONCLAW_W), false, 0x5F, 65, false),
    v2(0x2B32, "Ironclaw Wireless SE", V2Kind::Mouse(IRONCLAW_W), false, 0x5F, 65, false),
    v2(0x1B93, "Katar Pro", V2Kind::Mouse(SCROLL_DPI), true, 0x5F, 65, false),
    v2(0x1BBA, "Katar Pro V2", V2Kind::Mouse(SCROLL_DPI), true, 0x5F, 65, false),
    v2(0x1BAC, "Katar Pro XT", V2Kind::Mouse(SCROLL_DPI), true, 0x5F, 65, false),
    v2(0x1B70, "M55 RGB PRO", V2Kind::Mouse(&[("Middle button", 1), ("Logo", 1)]), false, 0x5F, 65, false),
    v2(0x1B9E, "M65 RGB Ultra", V2Kind::Mouse(&[("Logo", 1), ("Scroll wheel", 1), ("Indicator", 1)]), false, 0x5F, 65, false),
    v2(0x1BB5, "M65 RGB Ultra Wireless", V2Kind::Mouse(&[("Logo", 1), ("DPI", 1)]), true, 0x5F, 65, false),
    v2(0x1BF0, "M75 Gaming Mouse", V2Kind::Mouse(&[("Logo", 1), ("Scroll wheel", 1)]), true, 0x5F, 65, false),
    v2(0x1BF1, "M75 Wireless", V2Kind::Mouse(&[("Logo", 1), ("Bottom", 1)]), true, 0x5F, 65, false),
    v2(
        0x1BE3,
        "Scimitar Elite RGB",
        V2Kind::Mouse(&[("Logo", 1), ("Scroll wheel", 1), ("Front right", 1), ("Side buttons", 1), ("Front left", 1)]),
        true,
        0x5F,
        65,
        false,
    ),
];

#[cfg(test)]
pub(super) fn usb_ids() -> Vec<(u16, u16)> {
    V1_DEVICES.iter().map(|d| d.0).chain(V2_DEVICES.iter().map(|d| d.pid)).map(|pid| (VID, pid)).collect()
}

struct V2 {
    dev: HidDevice,
    info: &'static V2Info,
    /// Lighting endpoint: 1 (colour planes) or 2 (triplets on hardware devices).
    endpoint: u8,
    software: bool,
}

impl V2 {
    fn packet(&self, bytes: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; self.info.pkt_size];
        b[1] = V2_WRITE_WIRED;
        b[2..2 + bytes.len()].copy_from_slice(bytes);
        b
    }

    /// Write and read the answer; returns the answer's status byte.
    fn transact(&self, bytes: &[u8]) -> Result<u8> {
        self.dev.write(&self.packet(bytes)).context("Corsair write")?;
        let mut r = vec![0u8; self.info.pkt_size];
        let n = self.dev.read_timeout(&mut r, V2_TIMEOUT_MS)?;
        // Status at byte 2 (same offsets as OpenRGB, which also reads
        // through hidapi).
        Ok(if n > 2 { r[2] } else { 0 })
    }

    /// Read a value; Err when the device doesn't answer or reports an error.
    fn get(dev: &HidDevice, pkt: usize, addr: u8) -> Result<u32> {
        let mut b = vec![0u8; pkt];
        b[1] = V2_WRITE_WIRED;
        b[2] = 0x02;
        b[3] = addr;
        dev.write(&b)?;
        let mut r = vec![0u8; pkt];
        let n = dev.read_timeout(&mut r, V2_TIMEOUT_MS * 4)?;
        if n < 7 {
            bail!("no answer");
        }
        // Status at byte 2, value at bytes 3..7 (OpenRGB's offsets).
        if r[2] != 0 {
            bail!("error {}", r[2]);
        }
        Ok(u32::from_le_bytes([r[3], r[4], r[5], r[6]]))
    }

    fn start(&self, opt: u8) -> Result<u8> {
        self.transact(&[0x0D, opt, self.endpoint])
    }

    fn stop(&self) -> Result<()> {
        self.transact(&[0x05, 0x01, 0x00])?;
        Ok(())
    }

    fn enter_software(&mut self) -> Result<()> {
        if self.software {
            return Ok(());
        }
        // Pick the lighting endpoint: 2 unless the device refuses it.
        if !self.info.pinned {
            self.endpoint = 2;
            if self.start(0)? > 0 {
                self.endpoint = 1;
                self.start(0)?;
            }
            self.stop()?;
        }
        self.transact(&[0x01, 0x03, 0x00, V2_MODE_SW])?;
        self.transact(&[0x02, self.info.light_ctrl_reg])?;
        self.software = true;
        Ok(())
    }

    fn slots(&self) -> usize {
        match self.info.kind {
            V2Kind::Keyboard(n) => n as usize,
            V2Kind::Mouse(z) => z.iter().map(|(_, n)| *n as usize).sum(),
        }
    }

    fn send(&mut self, colors: &[Rgb]) -> Result<()> {
        // Colour per LED slot.
        let mut leds: Vec<Rgb> = Vec::with_capacity(self.slots());
        match self.info.kind {
            V2Kind::Keyboard(n) => leds.resize(n as usize, colors.first().copied().unwrap_or_default()),
            V2Kind::Mouse(zones) => {
                for (i, (_, n)) in zones.iter().enumerate() {
                    let c = colors.get(i).copied().unwrap_or_default();
                    leds.extend(std::iter::repeat_n(c, *n as usize));
                }
            }
        }
        self.send_buffer(&leds)
    }

    /// Send one colour per LED slot (`slots()` long).
    fn send_buffer(&mut self, leds: &[Rgb]) -> Result<()> {
        self.enter_software()?;
        let data: Vec<u8> = if self.info.hardware && self.endpoint == 2 {
            let mut d = vec![0x12, 0x00];
            for c in leds {
                d.extend_from_slice(&[c.r, c.g, c.b]);
            }
            d
        } else {
            let mut d = Vec::with_capacity(leds.len() * 3);
            d.extend(leds.iter().map(|c| c.r));
            d.extend(leds.iter().map(|c| c.g));
            d.extend(leds.iter().map(|c| c.b));
            d
        };
        self.write_block(&data)
    }

    fn write_block(&self, data: &[u8]) -> Result<()> {
        let pkt = self.info.pkt_size;
        self.start(1)?;
        let mut first = vec![0u8; pkt];
        first[1] = V2_WRITE_WIRED;
        first[2] = 0x06;
        first[3] = 0x01;
        first[4] = (data.len() & 0xFF) as u8;
        first[5] = (data.len() >> 8) as u8;
        let n = data.len().min(pkt - 8);
        first[8..8 + n].copy_from_slice(&data[..n]);
        self.dev.write(&first)?;
        let mut r = vec![0u8; pkt];
        if self.dev.read_timeout(&mut r, 3)? == 0 {
            std::thread::sleep(Duration::from_millis(2));
        }
        let mut sent = n;
        while sent < data.len() {
            let mut p = vec![0u8; pkt];
            p[1] = V2_WRITE_WIRED;
            p[2] = 0x07;
            let n = (data.len() - sent).min(pkt - 4);
            p[4..4 + n].copy_from_slice(&data[sent..sent + n]);
            self.dev.write(&p)?;
            std::thread::sleep(Duration::from_millis(2));
            sent += n;
        }
        self.stop()
    }
}

impl Drop for V2 {
    fn drop(&mut self) {
        if self.software {
            // Back to the device's own lighting (some keyboards otherwise
            // stop sending media-key events until replugged).
            let _ = self.transact(&[0x01, 0x03, 0x00, V2_MODE_HW]);
        }
    }
}

// ---------------------------------------------------- per-LED layouts ---
//
// Key positions come from the standard ANSI table (key_layout::ANSI) by
// key name; extras (media keys, logos, G-keys, light bars) get their own
// spots around the keyboard. ISO-only keys sit in a row below so ISO boards
// still light every key. LED -> buffer slot maps follow OpenRGB's tables.

/// (name, x, y, w, h, zone, slot) before normalisation.
type Entry = (String, f32, f32, f32, f32, usize, u16);

fn ansi_pos(name: &str) -> Option<(f32, f32, f32)> {
    super::key_layout::ANSI.iter().find(|k| k.0 == name).map(|k| (k.2, k.3, k.4))
}

/// Shift everything so the top-left LED sits at 0,0; returns the layout and
/// the slot of each LED in layout order.
fn build(entries: Vec<Entry>) -> (LedLayout, Vec<u16>) {
    let min_x = entries.iter().map(|e| e.1).fold(f32::INFINITY, f32::min);
    let min_y = entries.iter().map(|e| e.2).fold(f32::INFINITY, f32::min);
    let slots = entries.iter().map(|e| e.6).collect();
    let rects = entries.into_iter().map(|(n, x, y, w, h, z, _)| (n, x - min_x, y - min_y, w, h, z)).collect();
    (LedLayout::from_rects(rects), slots)
}

/// Adds keys by name: ANSI position when known, else the next spot in the
/// row below the keyboard.
struct Keys {
    entries: Vec<Entry>,
    extra_x: f32,
}

impl Keys {
    fn new() -> Self {
        Self { entries: Vec::new(), extra_x: 0.0 }
    }
    fn key(&mut self, name: &str, slot: u16) {
        match ansi_pos(name) {
            Some((x, y, w)) => self.entries.push((name.to_string(), x, y, w, 1.0, 0, slot)),
            None => self.extra(name, slot),
        }
    }
    fn at(&mut self, name: &str, x: f32, y: f32, w: f32, h: f32, zone: usize, slot: u16) {
        self.entries.push((name.to_string(), x, y, w, h, zone, slot));
    }
    /// Below the keyboard (ISO keys, anything without a known spot).
    fn extra(&mut self, name: &str, slot: u16) {
        self.entries.push((name.to_string(), self.extra_x, 6.5, 1.0, 1.0, 0, slot));
        self.extra_x += 1.0;
    }
}

/// V1: the 111 keys every full layout shares, in OpenRGB's LED order, with
/// their colour-plane slot. Media keys, brightness and Windows lock carry
/// their own positions in the row above the function keys.
const V1_BASE: [(&str, u8); 111] = [
    ("Esc", 0x00), ("`", 0x01), ("Tab", 0x02), ("Caps", 0x03), ("Left Shift", 0x04), ("Left Ctrl", 0x05),
    ("F12", 0x06), ("=", 0x07), ("Win Lock", 0x08), ("Num 7", 0x09), ("F1", 0x0C), ("1", 0x0D), ("Q", 0x0E),
    ("A", 0x0F), ("Left Win", 0x11), ("PrtSc", 0x12), ("Mute", 0x14), ("Num 8", 0x15), ("F2", 0x18),
    ("2", 0x19), ("W", 0x1A), ("S", 0x1B), ("Z", 0x1C), ("Left Alt", 0x1D), ("ScrLk", 0x1E),
    ("Backspace", 0x1F), ("Stop", 0x20), ("Num 9", 0x21), ("F3", 0x24), ("3", 0x25), ("E", 0x26), ("D", 0x27),
    ("X", 0x28), ("Pause", 0x2A), ("Delete", 0x2B), ("Previous", 0x2C), ("F4", 0x30), ("4", 0x31), ("R", 0x32),
    ("F", 0x33), ("C", 0x34), ("Space", 0x35), ("Insert", 0x36), ("End", 0x37), ("Play/Pause", 0x38),
    ("Num 4", 0x39), ("F5", 0x3C), ("5", 0x3D), ("T", 0x3E), ("G", 0x3F), ("V", 0x40), ("Home", 0x42),
    ("PgDn", 0x43), ("Next", 0x44), ("Num 5", 0x45), ("F6", 0x48), ("6", 73), ("Y", 74), ("H", 75), ("B", 76),
    ("PgUp", 78), ("Right Shift", 79), ("NumLock", 80), ("Num 6", 81), ("F7", 84), ("7", 85), ("U", 86),
    ("J", 87), ("N", 88), ("Right Alt", 89), ("]", 90), ("Right Ctrl", 91), ("Num /", 92), ("Num 1", 93),
    ("F8", 96), ("8", 97), ("I", 98), ("K", 99), ("M", 100), ("Right Win", 101), ("\\", 102), ("Up", 103),
    ("Num *", 104), ("Num 2", 105), ("F9", 108), ("9", 109), ("O", 110), ("L", 111), (",", 112), ("Menu", 113),
    ("Left", 115), ("Num -", 116), ("Num 3", 117), ("F10", 120), ("0", 121), ("P", 122), (";", 123),
    (".", 124), ("Enter", 126), ("Down", 127), ("Num +", 128), ("Num 0", 129), ("F11", 132), ("-", 133),
    ("[", 134), ("'", 135), ("/", 136), ("Brightness", 137), ("Right", 139), ("Num Enter", 140), ("Num .", 141),
];

/// Spots for the V1 keys that aren't on a plain ANSI board.
fn v1_special(name: &str) -> Option<(f32, f32)> {
    Some(match name {
        "Brightness" => (15.25, -1.25),
        "Win Lock" => (16.25, -1.25),
        "Mute" => (21.5, -1.25),
        "Stop" => (18.5, 0.0),
        "Previous" => (19.5, 0.0),
        "Play/Pause" => (20.5, 0.0),
        "Next" => (21.5, 0.0),
        _ => return None,
    })
}

fn v1_keyboard_layout(layout: KbLayout) -> Option<(LedLayout, Vec<u16>)> {
    if layout == KbLayout::K55 {
        return None; // three zones, no per-key control
    }
    let mut k = Keys::new();
    for &(name, slot) in &V1_BASE {
        match v1_special(name) {
            Some((x, y)) => k.at(name, x, y, 1.0, 1.0, 0, slot as u16),
            None => k.key(name, slot as u16),
        }
    }
    // ISO keys (unlit on ANSI boards, but ISO boards need them).
    k.extra("ISO /", 0x10);
    k.extra("ISO \\", 114);
    match layout {
        KbLayout::K70Mk2 => {
            k.at("Profile", 3.0, -1.25, 1.0, 1.0, 0, 125);
            k.at("Logo Left", 8.0, -1.25, 1.0, 1.0, 0, 47);
            k.at("Logo Right", 9.0, -1.25, 1.0, 1.0, 0, 59);
        }
        KbLayout::K95Plat => {
            for (i, slot) in [0x0Au16, 0x16, 0x22, 0x2E, 0x3A, 0x46].into_iter().enumerate() {
                let y = if i == 0 { 0.0 } else { 0.25 + i as f32 };
                k.at(&format!("G{}", i + 1), -1.5, y, 1.0, 1.0, 0, slot);
            }
            k.at("Preset", -1.5, -1.25, 1.0, 1.0, 0, 125);
            for (i, &slot) in K95_PLAT_LIGHTBAR.iter().enumerate() {
                let x = i as f32 * 22.5 / 18.0;
                k.at(&format!("Light bar {}", i + 1), x, -2.25, 0.8, 0.5, 1, slot as u16);
            }
        }
        KbLayout::K95 => {
            let g: [u16; 18] = [0x0A, 0x16, 0x22, 0x2E, 0x3A, 0x46, 0x52, 0x5E, 0x6A, 0x76, 0x3B, 0x47, 0x53, 0x5F, 0x6B, 0x77, 0x83, 0x8F];
            for (i, &slot) in g.iter().enumerate() {
                let (col, row) = (i / 6, i % 6);
                let y = if row == 0 { 0.0 } else { 0.25 + row as f32 };
                k.at(&format!("G{}", i + 1), -4.5 + col as f32, y, 1.0, 1.0, 0, slot);
            }
            for (i, (name, slot)) in [("MR", 0x0Bu16), ("M1", 0x17), ("M2", 0x23), ("M3", 0x2F)].into_iter().enumerate() {
                k.at(name, 3.0 + i as f32, -1.25, 1.0, 1.0, 0, slot);
            }
        }
        _ => {}
    }
    Some(build(k.entries))
}

/// V2 key values (buffer slots). Most are HID keyboard usages; modifiers,
/// Fn and the ISO keys use Corsair's own values.
const V2_FULL: &[u16] = &[
    41, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72,
    53, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 45, 46, 42, 73, 74, 75, 83, 84, 85, 86,
    43, 20, 26, 8, 21, 23, 28, 24, 12, 18, 19, 47, 48, 49, 76, 77, 78, 95, 96, 97, 87,
    57, 4, 22, 7, 9, 10, 11, 13, 14, 15, 51, 52, 50, 40, 92, 93, 94,
    106, 100, 29, 27, 6, 25, 5, 17, 16, 54, 55, 56, 110, 82, 89, 90, 91, 88,
    105, 108, 107, 44, 111, 122, 101, 109, 80, 81, 79, 98, 99,
];
const V2_TKL: &[u16] = &[
    41, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72,
    53, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 45, 46, 42, 73, 74, 75,
    43, 20, 26, 8, 21, 23, 28, 24, 12, 18, 19, 47, 48, 49, 76, 77, 78,
    57, 4, 22, 7, 9, 10, 11, 13, 14, 15, 51, 52, 50, 40,
    106, 100, 29, 27, 6, 25, 5, 17, 16, 54, 55, 56, 110, 82,
    105, 108, 107, 44, 111, 122, 101, 109, 80, 81, 79,
];
const V2_SIXTY: &[u16] = &[
    41, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 45, 46, 42,
    43, 20, 26, 8, 21, 23, 28, 24, 12, 18, 19, 47, 48, 49,
    57, 4, 22, 7, 9, 10, 11, 13, 14, 15, 51, 52, 50, 40,
    106, 100, 29, 27, 6, 25, 5, 17, 16, 54, 55, 56, 110,
    105, 108, 107, 44, 111, 122, 101, 109,
];

/// Name for a V2 key value.
fn v2_key_name(value: u16) -> Option<String> {
    let usage = match value {
        105 => 0xE0, // Left Ctrl
        106 => 0xE1, // Left Shift
        107 => 0xE2, // Left Alt
        108 => 0xE3, // Left Win
        109 => 0xE4, // Right Ctrl
        110 => 0xE5, // Right Shift
        111 => 0xE6, // Right Alt
        112 => 0xE7, // Right Win
        122 => return Some("Fn".into()),
        100 => return Some("ISO \\".into()),
        50 => return Some("ISO #".into()),
        v if v <= 0xFF => v as u8,
        _ => return None,
    };
    super::key_layout::by_usage(usage).map(|k| k.0.to_string())
}

#[derive(Clone, Copy)]
enum V2Base {
    Full,
    Tkl,
    Sixty,
}

fn v2_keyboard_layout(pid: u16, slots: u16) -> Option<(LedLayout, Vec<u16>)> {
    // K55 RGB PRO: six lighting zones in a row, slots 0..5.
    if pid == 0x1BA4 {
        let entries = (0..6u16).map(|i| (format!("Zone {}", i + 1), i as f32 * 3.0, 0.0, 3.0, 1.0, 0, i)).collect();
        return Some(build(entries));
    }
    let base = match pid {
        0x1BAF | 0x1BB6 | 0x1BD3 => V2Base::Sixty,
        0x1BC7 | 0x1BED | 0x2B01 | 0x1B73 | 0x1BB9 => V2Base::Tkl,
        _ => V2Base::Full,
    };
    let values = match base {
        V2Base::Full => V2_FULL,
        V2Base::Tkl => V2_TKL,
        V2Base::Sixty => V2_SIXTY,
    };
    let mut k = Keys::new();
    let swap_right_win = pid == 0x1B89; // K95 Platinum XT: Right Win instead of Fn
    let core_tkl = pid == 0x2B01; // K70 Core TKL: PrtSc -> Mute, no ScrLk, Pause -> Volume Up
    for &v in values {
        if core_tkl && v == 71 {
            continue;
        }
        if core_tkl && v == 70 {
            k.at("Mute", 15.25, 0.0, 1.0, 1.0, 0, 70);
            continue;
        }
        if core_tkl && v == 72 {
            k.at("Volume Up", 17.25, 0.0, 1.0, 1.0, 0, 72);
            continue;
        }
        let v = if swap_right_win && v == 122 { 112 } else { v };
        let Some(name) = v2_key_name(v) else { continue };
        match (name.as_str(), base) {
            // 60%: Esc sits where ` is.
            ("Esc", V2Base::Sixty) => k.at("Esc", 0.0, 1.25, 1.0, 1.0, 0, v),
            ("Fn", _) => k.at("Fn", 11.25, 5.25, 1.25, 1.0, 0, v),
            ("ISO \\" | "ISO #", _) => k.extra(&name, v),
            _ => k.key(&name, v),
        }
    }
    let media = |k: &mut Keys| {
        for (i, (name, slot)) in [("Stop", 123u16), ("Previous", 126), ("Play/Pause", 124), ("Next", 125)].into_iter().enumerate() {
            k.at(name, 18.5 + i as f32, 0.0, 1.0, 1.0, 0, slot);
        }
    };
    let top = |k: &mut Keys, items: &[(&str, f32, u16)]| {
        for &(name, x, slot) in items {
            k.at(name, x, -1.25, 1.0, 1.0, 0, slot);
        }
    };
    let g_keys = |k: &mut Keys| {
        for i in 0..6u16 {
            let y = if i == 0 { 0.0 } else { 0.25 + i as f32 };
            k.at(&format!("G{}", i + 1), -1.5, y, 1.0, 1.0, 0, 131 + i);
        }
    };
    match pid {
        // K70 RGB PRO / PRO V2
        0x1BC4 | 0x1BB3 => {
            media(&mut k);
            top(&mut k, &[("Profile", 0.0, 128), ("Light", 1.0, 113), ("Lock", 2.0, 114), ("Logo", 10.0, 138), ("Mute", 21.5, 102)]);
            k.at("Space left", 3.75, 6.25, 3.0, 0.4, 0, 140);
            k.at("Space right", 7.0, 6.25, 3.0, 0.4, 0, 141);
        }
        // K70 RGB TKL (Champion Series)
        0x1B73 | 0x1BB9 => {
            for (i, (name, slot)) in [("Stop", 123u16), ("Previous", 126), ("Play/Pause", 124), ("Next", 125)].into_iter().enumerate() {
                k.at(name, 1.0 + i as f32, -1.25, 1.0, 1.0, 0, slot);
            }
            top(&mut k, &[("Logo left", 7.0, 1), ("Logo right", 8.0, 3), ("Profile", 11.0, 128), ("Light", 12.0, 113), ("Lock", 13.0, 114), ("Mute", 14.0, 102)]);
        }
        // K95 RGB Platinum XT
        0x1B89 => {
            media(&mut k);
            top(&mut k, &[("Profile", 4.0, 128), ("Light", 5.0, 113), ("Lock", 6.0, 114), ("Mute", 21.5, 102)]);
            g_keys(&mut k);
            for i in 0..19u16 {
                k.at(&format!("Top bar {}", i + 1), i as f32 * 22.5 / 18.0, -2.25, 0.8, 0.5, 0, 137 + i);
            }
        }
        // K100
        0x1B7C | 0x1BC5 | 0x1B7D => {
            media(&mut k);
            top(&mut k, &[("Profile", 1.0, 128), ("iCUE", 2.0, 137), ("Lock", 3.0, 114), ("Logo left", 10.0, 190), ("Logo middle", 11.0, 191), ("Logo right", 12.0, 192), ("Mute", 21.5, 102)]);
            g_keys(&mut k);
            // 44 underglow LEDs around the edge, drawn as a strip below.
            for i in 0..44u16 {
                k.at(&format!("Underglow {}", i + 1), i as f32 * 22.5 / 43.0, 7.75, 0.45, 0.4, 0, 138 + i);
            }
        }
        // K65 Mini / K70 PRO MINI: spacebar underglow
        0x1BAF | 0x1BB6 | 0x1BD3 => {
            k.at("Space underglow left", 3.75, 6.25, 3.0, 0.4, 0, 0);
            k.at("Space underglow right", 7.0, 6.25, 3.0, 0.4, 0, 1);
        }
        _ => {}
    }
    // Never address past the device's colour buffer.
    k.entries.retain(|e| e.6 < slots);
    Some(build(k.entries))
}

/// Mice: one LED per entry, laid out in a row (zone i = entry i), so
/// spatial effects still sweep across them.
fn mouse_layout(items: &[(String, usize, u16)]) -> (LedLayout, Vec<u16>) {
    let entries = items
        .iter()
        .enumerate()
        .map(|(i, (name, zone, slot))| (name.clone(), i as f32 * 2.0, 0.0, 2.0, 1.0, *zone, *slot))
        .collect();
    build(entries)
}

// ------------------------------------------------------------- device ---

enum Proto {
    V1(V1),
    V2(V2),
}

pub struct CorsairDevice {
    proto: Proto,
    id: String,
    name: String,
    zones: Vec<Zone>,
    /// Last colour per zone (whole-device packets need all of them).
    colors: Vec<Rgb>,
    min_interval: Duration,
    /// Per-LED layout and each LED's slot (V1 keyboards: colour-plane
    /// index; V1 mice: LED id; V2: colour-buffer index).
    layout: Option<LedLayout>,
    slots: Vec<u16>,
}

impl CorsairDevice {
    fn send(&mut self) -> Result<()> {
        match &mut self.proto {
            Proto::V1(d) => d.send(&self.colors),
            Proto::V2(d) => d.send(&self.colors),
        }
    }
}

impl RgbDevice for CorsairDevice {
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
        let Some(c) = self.colors.get_mut(zone) else { bail!("no zone {zone}") };
        *c = color;
        self.send()
    }
    fn set_zones(&mut self, colors: &[Rgb]) -> Result<()> {
        for (slot, &c) in self.colors.iter_mut().zip(colors) {
            *slot = c;
        }
        self.send()
    }
    fn min_interval(&self) -> Duration {
        self.min_interval
    }
    fn led_layout(&self) -> Option<&LedLayout> {
        self.layout.as_ref()
    }
    fn set_leds(&mut self, colors: &[Rgb]) -> Result<()> {
        if self.layout.is_none() {
            bail!("this device has no per-LED control");
        }
        let pairs = self.slots.iter().zip(colors).map(|(&s, &c)| (s, c));
        // Slots the layout doesn't list (e.g. the K100 wheel) follow the
        // scene's base colour instead of going dark.
        let base = super::base_color(colors);
        match &mut self.proto {
            Proto::V1(d) => {
                if d.layout.is_some() {
                    let mut planes = [[base.r; 168], [base.g; 168], [base.b; 168]];
                    for (slot, c) in pairs {
                        let i = slot as usize;
                        if i < 168 {
                            planes[0][i] = c.r;
                            planes[1][i] = c.g;
                            planes[2][i] = c.b;
                        }
                    }
                    d.send_planes(&planes)
                } else {
                    let leds: Vec<(u8, Rgb)> = pairs.map(|(s, c)| (s as u8, c)).collect();
                    d.send_mouse(&leds)
                }
            }
            Proto::V2(d) => {
                let mut buf = vec![base; d.slots()];
                for (slot, c) in pairs {
                    if let Some(b) = buf.get_mut(slot as usize) {
                        *b = c;
                    }
                }
                d.send_buffer(&buf)
            }
        }
    }
    /// V2 devices drop back to their own effect if not refreshed.
    fn refresh_interval(&self) -> Option<Duration> {
        matches!(self.proto, Proto::V2(_)).then(|| Duration::from_secs(20))
    }
    fn experimental(&self) -> bool {
        true
    }
}

fn make_id(info: &hidapi::DeviceInfo) -> String {
    match info.serial_number().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => format!("corsair:{:04x}:{:04x}:{s}", info.vendor_id(), info.product_id()),
        None => format!("corsair:{:04x}:{:04x}", info.vendor_id(), info.product_id()),
    }
}

fn open_v1(api: &HidApi, info: &hidapi::DeviceInfo, model: &str, kind: V1Kind) -> Result<CorsairDevice> {
    let dev = info.open_device(api).context("open")?;
    let (ty, physical) = v1_firmware(&dev)?;
    let (layout, zones, names, interval) = match (kind, ty) {
        (V1Kind::Keyboard(l), 0xC0) => {
            let (z, n): (V1Zones, Vec<&str>) = match l {
                KbLayout::K55 => (V1Zones::K55, vec!["Left", "Middle", "Right"]),
                KbLayout::K95Plat => (V1Zones::Keyboard { lightbar: true }, vec!["Keyboard", "Light bar"]),
                _ => (V1Zones::Keyboard { lightbar: false }, vec!["Keyboard"]),
            };
            (Some(l), z, n.into_iter().map(String::from).collect::<Vec<_>>(), 50)
        }
        (V1Kind::Mouse(named), 0xC1) => {
            let (ids, names): (Vec<Vec<u8>>, Vec<String>) = match named {
                Some(list) => list.iter().map(|(n, id)| (vec![*id], n.to_string())).unzip(),
                None => (vec![(0..15).collect()], vec!["Mouse".to_string()]),
            };
            (None, V1Zones::Mouse(ids), names, 33)
        }
        _ => bail!("unexpected device type 0x{ty:02X}"),
    };
    let leds = match (&zones, layout) {
        (_, Some(l)) => v1_keyboard_layout(l),
        (V1Zones::Mouse(ids), None) => {
            // Each named LED is its own zone; the generic 15-id mouse is one zone.
            let items: Vec<(String, usize, u16)> = if ids.len() == 1 && ids[0].len() > 1 {
                ids[0].iter().map(|&id| (format!("Mouse LED {}", id + 1), 0, id as u16)).collect()
            } else {
                ids.iter()
                    .enumerate()
                    .flat_map(|(z, list)| list.iter().map(move |&id| (z, id)))
                    .map(|(z, id)| (names[z].clone(), z, id as u16))
                    .collect()
            };
            Some(mouse_layout(&items))
        }
        _ => None,
    };
    let (layout_leds, slots) = match leds {
        Some((l, s)) => (Some(l), s),
        None => (None, Vec::new()),
    };
    let count = names.len();
    Ok(CorsairDevice {
        proto: Proto::V1(V1 { dev, layout, physical_iso: physical == LAYOUT_ISO, zones, software: false }),
        id: make_id(info),
        name: format!("Corsair {model}"),
        zones: names.into_iter().map(|name| Zone { name }).collect(),
        colors: vec![Rgb::default(); count],
        min_interval: Duration::from_millis(interval),
        layout: layout_leds,
        slots,
    })
}

fn open_v2(api: &HidApi, info: &hidapi::DeviceInfo, d: &'static V2Info) -> Result<CorsairDevice> {
    let dev = info.open_device(api).context("open")?;
    // Read-only check that the device speaks V2 (its product id value).
    V2::get(&dev, d.pkt_size, 0x12).context("no answer to a status read")?;
    let names: Vec<String> = match d.kind {
        V2Kind::Keyboard(_) => vec!["Keyboard".into()],
        V2Kind::Mouse(z) => z.iter().map(|(n, _)| n.to_string()).collect(),
    };
    let leds = match d.kind {
        V2Kind::Keyboard(n) => v2_keyboard_layout(d.pid, n),
        V2Kind::Mouse(zones) => {
            let mut items: Vec<(String, usize, u16)> = Vec::new();
            for (z, (name, count)) in zones.iter().enumerate() {
                for j in 0..*count {
                    let led = if *count > 1 { format!("{name} {}", j + 1) } else { name.to_string() };
                    let slot = items.len() as u16;
                    items.push((led, z, slot));
                }
            }
            Some(mouse_layout(&items))
        }
    };
    let (layout, slots) = match leds {
        Some((l, s)) => (Some(l), s),
        None => (None, Vec::new()),
    };
    let count = names.len();
    Ok(CorsairDevice {
        proto: Proto::V2(V2 { dev, info: d, endpoint: 2, software: false }),
        id: make_id(info),
        name: format!("Corsair {}", d.name),
        zones: names.into_iter().map(|name| Zone { name }).collect(),
        colors: vec![Rgb::default(); count],
        min_interval: Duration::from_millis(if matches!(d.kind, V2Kind::Keyboard(_)) { 50 } else { 33 }),
        layout,
        slots,
    })
}

pub fn discover(api: &HidApi) -> Result<Vec<Box<dyn RgbDevice>>> {
    let mut out: Vec<Box<dyn RgbDevice>> = Vec::new();
    let mut errors = Vec::new();
    let mut seen: Vec<std::ffi::CString> = Vec::new();
    for info in api.device_list().filter(|d| d.vendor_id() == VID && d.interface_number() == 1) {
        if seen.iter().any(|p| p.as_c_str() == info.path()) {
            continue;
        }
        let pid = info.product_id();
        let result = if info.usage_page() == V1_PAGE {
            match V1_DEVICES.iter().find(|(p, _, _)| *p == pid) {
                Some(&(_, model, kind)) => Some(open_v1(api, info, model, kind)),
                None => None,
            }
        } else if info.usage_page() == V2_PAGE {
            V2_DEVICES.iter().find(|d| d.pid == pid).map(|d| open_v2(api, info, d))
        } else {
            None
        };
        match result {
            Some(Ok(d)) => {
                seen.push(info.path().to_owned());
                out.push(Box::new(d));
            }
            Some(Err(e)) => errors.push(format!(
                "{pid:04x}: {e:#} (if iCUE is running it may be holding the device)"
            )),
            None => {}
        }
    }
    if out.is_empty() && !errors.is_empty() {
        bail!(errors.join("; "));
    }
    Ok(out)
}
