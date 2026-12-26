//! ASUS Aura motherboard lighting over USB HID (the "AURA LED Controller"
//! built into X570-era and newer ASUS boards, VID 0x0B05).
//!
//! Written from the protocol as documented by the OpenRGB project; this is
//! an independent implementation and has not been confirmed on hardware here
//! (marked Experimental).
//!
//! Every packet is a 65-byte HID output report starting with 0xEC:
//! - `EC 82`: firmware string request; reply `.. 02 <16 chars>`.
//! - `EC B0`: config table request; reply `.. 30 .. ..` with the 60-byte table
//!   at reply offset 4. Table byte 0x02 = addressable (ARGB) header count,
//!   0x1B = fixed mainboard LEDs (onboard + 12V headers), 0x1D = 12V RGB
//!   headers (the last LEDs of the mainboard channel).
//! - `EC 52 53 00 01`: switch the controller to its "gen 1" command set,
//!   sent once after opening (as Armoury Crate and OpenRGB do).
//! - `EC 35 <effect channel> 00 00 <mode>`: set a channel's effect; mode 0xFF
//!   is direct (software) control. Nothing is saved: the commit command
//!   (0x3F) that stores effects across reboots is never sent.
//! - `EC 40 <direct channel | flags> <LED offset> <count> RGB...`: direct
//!   colours, up to 20 LEDs per packet; flag 0x80 applies on the last packet
//!   of a channel, 0x10 marks offsets past 255. The mainboard's direct
//!   channel is 4; ARGB headers are 0, 1, 2...

use super::{Rgb, RgbDevice, Zone};
use anyhow::{bail, Context, Result};
use hidapi::{HidApi, HidDevice};
use std::time::Duration;

const VID: u16 = 0x0B05;
/// Mainboard controllers OpenRGB detects as "ASUS Aura Motherboard".
/// (PID, required (usage page, usage) when the device has several
/// interfaces.)
const SUPPORTED: &[(u16, Option<(u16, u16)>)] = &[
    (0x18F3, None),
    (0x1939, None),
    (0x19AF, Some((0xFF72, 0x00A1))),
    (0x1AA6, None),
    (0x1BED, None),
];

#[cfg(test)]
pub(super) fn usb_ids() -> Vec<(u16, u16)> {
    SUPPORTED.iter().map(|&(pid, _)| (VID, pid)).collect()
}

const REPORT_ID: u8 = 0xEC;
const PACKET: usize = 65;
const REQ_FIRMWARE: u8 = 0x82;
const REQ_CONFIG: u8 = 0xB0;
const REPLY_FIRMWARE: u8 = 0x02;
const REPLY_CONFIG: u8 = 0x30;
const CMD_EFFECT: u8 = 0x35;
const CMD_DIRECT: u8 = 0x40;
const MODE_DIRECT: u8 = 0xFF;
const DIRECT_APPLY: u8 = 0x80;
const DIRECT_OFFSET_OVERFLOW: u8 = 0x10;
const LEDS_PER_PACKET: usize = 20;
const MAINBOARD_DIRECT_CHANNEL: u8 = 0x04;
/// ARGB headers don't report how many LEDs are attached. Colours for this
/// many are sent (extra LEDs past the end of a strip are ignored), which
/// covers typical strips and up to three daisy-chained fans.
const ARGB_LEDS: usize = 120;

/// One controller channel (the mainboard's fixed LEDs, or an ARGB header).
struct Channel {
    effect_channel: u8,
    direct_channel: u8,
    leds: usize,
}

/// What a UI zone drives: a range of LEDs on one channel.
struct ZoneMap {
    channel: usize,
    first: usize,
    count: usize,
}

pub struct AuraBoard {
    dev: HidDevice,
    id: String,
    name: String,
    channels: Vec<Channel>,
    map: Vec<ZoneMap>,
    zones: Vec<Zone>,
    /// Current colour of every LED, per channel.
    colors: Vec<Vec<Rgb>>,
    direct: bool,
}

fn packet(bytes: &[u8]) -> [u8; PACKET] {
    let mut buf = [0u8; PACKET];
    buf[0] = REPORT_ID;
    buf[1..1 + bytes.len()].copy_from_slice(bytes);
    buf
}

/// Send a request and wait for the reply with the given id at byte 1.
fn request(dev: &HidDevice, cmd: u8, reply: u8) -> Result<[u8; PACKET]> {
    dev.write(&packet(&[cmd])).context("ASUS Aura request")?;
    let mut buf = [0u8; PACKET];
    for _ in 0..4 {
        let n = dev.read_timeout(&mut buf, 500)?;
        if n == 0 {
            break;
        }
        if buf[0] == REPORT_ID && buf[1] == reply {
            return Ok(buf);
        }
    }
    bail!("no reply to ASUS Aura request 0x{cmd:02X}")
}

impl AuraBoard {
    fn open(api: &HidApi, info: &hidapi::DeviceInfo) -> Result<Self> {
        let dev = info.open_device(api).context("open")?;
        let fw = request(&dev, REQ_FIRMWARE, REPLY_FIRMWARE).ok();
        let version: String = fw
            .map(|b| b[2..18].iter().take_while(|&&c| c != 0).map(|&c| c as char).collect())
            .unwrap_or_default();
        let reply = request(&dev, REQ_CONFIG, REPLY_CONFIG).context("reading the config table")?;
        let table = &reply[4..64];

        let mainboard_leds = table[0x1B] as usize;
        let mut rgb_headers = table[0x1D] as usize;
        let argb_headers = table[0x02] as usize;
        if mainboard_leds < rgb_headers {
            rgb_headers = 0;
        }
        if mainboard_leds == 0 && argb_headers == 0 {
            bail!("config table lists no lights");
        }
        if argb_headers > 8 || mainboard_leds > 60 {
            bail!("unexpected config table ({mainboard_leds} LEDs, {argb_headers} ARGB headers)");
        }

        // Effect channels: the AULA3-AR32 firmware numbers ARGB headers from
        // 0 and puts the mainboard after them; others put the mainboard at 0.
        let argb_from_zero = version.starts_with("AULA3-AR32");
        let mut channels = Vec::new();
        let mut map = Vec::new();
        let mut zones = Vec::new();
        let mut next_effect = 0u8;
        if mainboard_leds > 0 {
            let effect = if argb_from_zero { argb_headers as u8 } else { 0 };
            if !argb_from_zero {
                next_effect += 1;
            }
            channels.push(Channel { effect_channel: effect, direct_channel: MAINBOARD_DIRECT_CHANNEL, leds: mainboard_leds });
            let onboard = mainboard_leds - rgb_headers;
            if onboard > 0 {
                zones.push(Zone { name: "Onboard".into() });
                map.push(ZoneMap { channel: 0, first: 0, count: onboard });
            }
            for h in 0..rgb_headers {
                zones.push(Zone { name: format!("RGB header {} (12V)", h + 1) });
                map.push(ZoneMap { channel: 0, first: onboard + h, count: 1 });
            }
        }
        for h in 0..argb_headers {
            channels.push(Channel { effect_channel: next_effect, direct_channel: h as u8, leds: ARGB_LEDS });
            next_effect += 1;
            zones.push(Zone { name: format!("ARGB {} (5V)", h + 1) });
            map.push(ZoneMap { channel: channels.len() - 1, first: 0, count: ARGB_LEDS });
        }

        let product = info.product_string().unwrap_or("").trim();
        let label = if product.is_empty() || product.contains("AURA") { "motherboard" } else { product };
        let id = match info.serial_number().filter(|s| !s.is_empty()) {
            Some(s) => format!("asus:{:04x}:{:04x}:{s}", info.vendor_id(), info.product_id()),
            None => format!("asus:{:04x}:{:04x}", info.vendor_id(), info.product_id()),
        };
        let colors = channels.iter().map(|c| vec![Rgb::default(); c.leds]).collect();
        Ok(Self { dev, id, name: format!("ASUS Aura ({label})"), channels, map, zones, colors, direct: false })
    }

    /// Put every channel in direct (software) mode, once.
    fn enter_direct(&mut self) -> Result<()> {
        if self.direct {
            return Ok(());
        }
        // Gen-1 command set, as the vendor software does. Sent here, on the
        // first colour write, so discovery and `--list` change nothing.
        self.dev.write(&packet(&[0x52, 0x53, 0x00, 0x01])).context("ASUS Aura init")?;
        for c in &self.channels {
            self.dev.write(&packet(&[CMD_EFFECT, c.effect_channel, 0x00, 0x00, MODE_DIRECT]))?;
        }
        self.direct = true;
        Ok(())
    }

    /// Send one channel's colours in 20-LED packets; the last one applies.
    fn send_channel(&self, ch: usize) -> Result<()> {
        let c = &self.channels[ch];
        let leds = &self.colors[ch];
        let mut sent = 0usize;
        while sent < leds.len() {
            let n = (leds.len() - sent).min(LEDS_PER_PACKET);
            let last = sent + n == leds.len();
            let mut flags = c.direct_channel;
            if last {
                flags |= DIRECT_APPLY;
            }
            if sent > 255 {
                flags |= DIRECT_OFFSET_OVERFLOW;
            }
            let mut bytes = vec![CMD_DIRECT, flags, (sent & 0xFF) as u8, n as u8];
            for l in &leds[sent..sent + n] {
                bytes.extend_from_slice(&[l.r, l.g, l.b]);
            }
            self.dev.write(&packet(&bytes)).context("ASUS Aura direct colours")?;
            sent += n;
        }
        Ok(())
    }

    fn paint(&mut self, zone: usize, c: Rgb) {
        let z = &self.map[zone];
        for l in &mut self.colors[z.channel][z.first..z.first + z.count] {
            *l = c;
        }
    }
}

impl RgbDevice for AuraBoard {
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
        if zone >= self.map.len() {
            bail!("no zone {zone}");
        }
        self.enter_direct()?;
        self.paint(zone, color);
        self.send_channel(self.map[zone].channel)
    }
    fn set_zones(&mut self, colors: &[Rgb]) -> Result<()> {
        self.enter_direct()?;
        for (z, &c) in colors.iter().enumerate().take(self.map.len()) {
            self.paint(z, c);
        }
        for ch in 0..self.channels.len() {
            self.send_channel(ch)?;
        }
        Ok(())
    }
    fn min_interval(&self) -> Duration {
        Duration::from_millis(33)
    }
    fn experimental(&self) -> bool {
        true
    }
}

pub fn discover(api: &HidApi) -> Result<Vec<Box<dyn RgbDevice>>> {
    let mut found: Vec<Box<dyn RgbDevice>> = Vec::new();
    let mut errors = Vec::new();
    let mut seen: Vec<u16> = Vec::new();
    for info in api.device_list().filter(|d| d.vendor_id() == VID) {
        let Some(&(pid, page)) = SUPPORTED.iter().find(|(p, _)| *p == info.product_id()) else { continue };
        // The lighting interface is the vendor-defined one.
        let ok_iface = match page {
            Some((p, u)) => info.usage_page() == p && info.usage() == u,
            None => info.usage_page() >= 0xFF00,
        };
        if !ok_iface || seen.contains(&pid) {
            continue;
        }
        match AuraBoard::open(api, info) {
            Ok(d) => {
                seen.push(pid);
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
