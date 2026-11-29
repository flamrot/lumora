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

use super::{Rgb, RgbDevice, Zone};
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
                let last = if matches!(self.layout, Some(KbLayout::K95 | KbLayout::K95Plat)) { 48 } else { 24 };
                for (ch, plane) in planes.iter().enumerate() {
                    self.stream(1, &plane[0..60])?;
                    self.stream(2, &plane[60..120])?;
                    self.stream(3, &plane[120..120 + last])?;
                    let finish = if ch == 2 { 2 } else { 1 };
                    self.write(&[0x07, 0x28, ch as u8 + 1, 0x03, finish])?;
                }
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
                let mut p = vec![0x07, 0x22, leds.len() as u8, 0x00];
                for (id, c) in leds {
                    p.extend_from_slice(&[id, c.r, c.g, c.b]);
                }
                self.write(&p)?;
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
        self.enter_software()?;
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
        let data: Vec<u8> = if self.info.hardware && self.endpoint == 2 {
            let mut d = vec![0x12, 0x00];
            for c in &leds {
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
    let count = names.len();
    Ok(CorsairDevice {
        proto: Proto::V1(V1 { dev, layout, physical_iso: physical == LAYOUT_ISO, zones, software: false }),
        id: make_id(info),
        name: format!("Corsair {model}"),
        zones: names.into_iter().map(|name| Zone { name }).collect(),
        colors: vec![Rgb::default(); count],
        min_interval: Duration::from_millis(interval),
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
    let count = names.len();
    Ok(CorsairDevice {
        proto: Proto::V2(V2 { dev, info: d, endpoint: 2, software: false }),
        id: make_id(info),
        name: format!("Corsair {}", d.name),
        zones: names.into_iter().map(|name| Zone { name }).collect(),
        colors: vec![Rgb::default(); count],
        min_interval: Duration::from_millis(if matches!(d.kind, V2Kind::Keyboard(_)) { 50 } else { 33 }),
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
