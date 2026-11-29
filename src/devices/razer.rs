//! Razer mice, keyboards, mouse mats and docks over Razer's HID protocol
//! (VID 0x1532). Not tested on hardware here: marked experimental.
//!
//! Protocol facts from OpenRGB / OpenRazer documentation; this is an
//! independent implementation. Every command is a 91-byte feature report
//! (report id 0 + Razer's 90-byte report):
//!
//!   0 report id (0)   1 status   2 transaction id   3-4 remaining packets
//!   5 protocol type   6 data size   7 command class   8 command id
//!   9..89 arguments (80)   89 CRC (XOR of bytes 3..89)   90 reserved
//!
//! Lighting: the device's LEDs form a rows x cols matrix. Each row is sent
//! as a custom frame (extended matrix: class 0x0F cmd 0x03; standard: class
//! 0x03 cmd 0x0B; linear: class 0x03 cmd 0x0C), then custom-frame mode is
//! selected (class 0x0F cmd 0x02 / class 0x03 cmd 0x0A), always with
//! storage 0 (not saved). One colour per zone: a zone's LEDs are
//! consecutive positions in the matrix, as in OpenRGB's device table.
//!
//! Discovery only reads the serial number (class 0x00 cmd 0x82); nothing is
//! changed until the first colour write.

use super::{Rgb, RgbDevice, Zone};
use anyhow::{bail, Context, Result};
use hidapi::{HidApi, HidDevice};
use std::time::Duration;

const RAZER_VID: u16 = 0x1532;
const REPORT_LEN: usize = 91;
const STATUS_NEW: u8 = 0x00;
const STATUS_BUSY: u8 = 0x01;
const STATUS_OK: u8 = 0x02;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Matrix {
    /// Older devices (e.g. the original Chroma keyboards); none of the
    /// devices listed below uses it yet.
    #[allow(dead_code)]
    Standard,
    Extended,
    Linear,
}

struct Dev {
    name: &'static str,
    pid: u16,
    matrix: Matrix,
    /// Transaction id the device answers to.
    tid: u8,
    rows: usize,
    cols: usize,
    /// (name, rows, cols): consecutive LED positions in the matrix.
    zones: &'static [(&'static str, usize, usize)],
}

/// Popular devices from OpenRGB's Razer table (matrix devices only).
#[rustfmt::skip]
const DEVICES: &[Dev] = &[
    Dev { name: "Blackwidow V3", pid: 0x024E, matrix: Matrix::Extended, tid: 0x3F, rows: 6, cols: 22, zones: &[("Keyboard", 6, 22)] },
    Dev { name: "BlackWidow V3 Pro (Wired)", pid: 0x025A, matrix: Matrix::Extended, tid: 0x3F, rows: 6, cols: 22, zones: &[("Keyboard", 6, 22)] },
    Dev { name: "BlackWidow V3 TKL", pid: 0x0A24, matrix: Matrix::Extended, tid: 0x3F, rows: 6, cols: 18, zones: &[("Keyboard", 6, 18)] },
    Dev { name: "BlackWidow V3 Mini (Wired)", pid: 0x0258, matrix: Matrix::Extended, tid: 0x1F, rows: 5, cols: 16, zones: &[("Keyboard", 5, 16)] },
    Dev { name: "Blackwidow V4", pid: 0x0287, matrix: Matrix::Extended, tid: 0x1F, rows: 8, cols: 23, zones: &[("Keyboard", 6, 23), ("Underglow Left", 1, 9), ("Underglow Right", 1, 9)] },
    Dev { name: "Blackwidow V4 Pro", pid: 0x028D, matrix: Matrix::Extended, tid: 0x1F, rows: 8, cols: 23, zones: &[("Keyboard", 6, 23), ("Underglow Left", 1, 9), ("Underglow Right", 1, 9), ("Void", 1, 5), ("Underglow Wrist Rest", 1, 20)] },
    Dev { name: "Blackwidow V4 75% (Wired)", pid: 0x02A5, matrix: Matrix::Extended, tid: 0x1F, rows: 6, cols: 18, zones: &[("Keyboard", 6, 18)] },
    Dev { name: "Blackwidow V4 X", pid: 0x0293, matrix: Matrix::Extended, tid: 0x1F, rows: 6, cols: 22, zones: &[("Keyboard", 6, 22)] },
    Dev { name: "Blackwidow V4 TKL (Wired)", pid: 0x02D7, matrix: Matrix::Extended, tid: 0x1F, rows: 6, cols: 18, zones: &[("Keyboard", 6, 18)] },
    Dev { name: "Cynosa Chroma", pid: 0x022A, matrix: Matrix::Extended, tid: 0x3F, rows: 6, cols: 22, zones: &[("Keyboard", 6, 22)] },
    Dev { name: "Cynosa v2", pid: 0x025E, matrix: Matrix::Extended, tid: 0x1F, rows: 6, cols: 22, zones: &[("Keyboard", 6, 22)] },
    Dev { name: "Cynosa Lite", pid: 0x023F, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 1, zones: &[("Keyboard", 1, 1)] },
    Dev { name: "Ornata V3", pid: 0x028F, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 10, zones: &[("Keyboard", 1, 10)] },
    Dev { name: "Ornata V3 rev2", pid: 0x02A1, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 10, zones: &[("Keyboard", 1, 10)] },
    Dev { name: "Ornata V3 TKL", pid: 0x02A3, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 8, zones: &[("Keyboard", 1, 8)] },
    Dev { name: "Ornata V3 X", pid: 0x0294, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 1, zones: &[("Keyboard", 1, 1)] },
    Dev { name: "Ornata V3 X Rev2", pid: 0x02A2, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 1, zones: &[("Keyboard", 1, 1)] },
    Dev { name: "Huntsman", pid: 0x0227, matrix: Matrix::Extended, tid: 0x3F, rows: 6, cols: 22, zones: &[("Keyboard", 6, 22)] },
    Dev { name: "Huntsman Elite", pid: 0x0226, matrix: Matrix::Extended, tid: 0x3F, rows: 9, cols: 22, zones: &[("Keyboard", 6, 22), ("Underglow", 3, 22)] },
    Dev { name: "Huntsman V2 Analog", pid: 0x0266, matrix: Matrix::Extended, tid: 0x3F, rows: 9, cols: 22, zones: &[("Keyboard", 6, 22), ("Underglow", 3, 22)] },
    Dev { name: "Huntsman Mini", pid: 0x0257, matrix: Matrix::Extended, tid: 0x3F, rows: 5, cols: 15, zones: &[("Keyboard", 5, 15)] },
    Dev { name: "Huntsman Mini Analog", pid: 0x0282, matrix: Matrix::Extended, tid: 0x1F, rows: 5, cols: 15, zones: &[("Keyboard", 5, 15)] },
    Dev { name: "Huntsman Tournament Edition", pid: 0x0243, matrix: Matrix::Extended, tid: 0x3F, rows: 6, cols: 18, zones: &[("Keyboard", 6, 18)] },
    Dev { name: "Huntsman V2 TKL", pid: 0x026B, matrix: Matrix::Extended, tid: 0x3F, rows: 6, cols: 17, zones: &[("Keyboard", 6, 17)] },
    Dev { name: "Huntsman V2", pid: 0x026C, matrix: Matrix::Extended, tid: 0x3F, rows: 6, cols: 22, zones: &[("Keyboard", 6, 22)] },
    Dev { name: "Huntsman V3 Pro", pid: 0x02A6, matrix: Matrix::Extended, tid: 0x3F, rows: 6, cols: 22, zones: &[("Keyboard", 6, 22)] },
    Dev { name: "Basilisk", pid: 0x0064, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 2, zones: &[("Logo", 1, 1), ("Scroll Wheel", 1, 1)] },
    Dev { name: "Basilisk Essential", pid: 0x0065, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 1, zones: &[("Logo", 1, 1)] },
    Dev { name: "Basilisk Ultimate", pid: 0x0086, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 14, zones: &[("Scroll Wheel", 1, 1), ("Logo", 1, 1), ("Left LED Strip", 1, 8), ("Right LED Strip", 1, 4)] },
    Dev { name: "Basilisk Ultimate (Wireless)", pid: 0x0088, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 14, zones: &[("Scroll Wheel", 1, 1), ("Logo", 1, 1), ("Left LED Strip", 1, 8), ("Right LED Strip", 1, 4)] },
    Dev { name: "Basilisk V2", pid: 0x0085, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 2, zones: &[("Scroll Wheel", 1, 1), ("Logo", 1, 1)] },
    Dev { name: "Basilisk V3", pid: 0x0099, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 11, zones: &[("Logo", 1, 1), ("Scroll Wheel", 1, 1), ("LED Strip", 1, 9)] },
    Dev { name: "Basilisk V3 35K", pid: 0x00CB, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 11, zones: &[("Logo", 1, 1), ("Scroll Wheel", 1, 1), ("LED Strip", 1, 9)] },
    Dev { name: "Basilisk V3 Pro (Wired)", pid: 0x00AA, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 13, zones: &[("Scroll Wheel", 1, 1), ("Logo", 1, 1), ("LED Strip", 1, 11)] },
    Dev { name: "Basilisk V3 Pro (Wireless)", pid: 0x00AB, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 13, zones: &[("Scroll Wheel", 1, 1), ("Logo", 1, 1), ("LED Strip", 1, 11)] },
    Dev { name: "Basilisk V3 X HyperSpeed", pid: 0x00B9, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 1, zones: &[("Scroll Wheel", 1, 1)] },
    Dev { name: "Basilisk V4 Pro (Wired)", pid: 0x00E2, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 13, zones: &[("Logo", 1, 1), ("Scroll Wheel", 1, 1), ("LED Strip", 1, 5)] },
    Dev { name: "Basilisk V4 Pro (Wireless)", pid: 0x00E3, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 13, zones: &[("Logo", 1, 1), ("Scroll Wheel", 1, 1), ("LED Strip", 1, 5)] },
    Dev { name: "Cobra", pid: 0x00A3, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 1, zones: &[("Logo", 1, 1)] },
    Dev { name: "Cobra Pro (Wired)", pid: 0x00AF, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 11, zones: &[("Logo", 1, 1), ("Scroll Wheel", 1, 1), ("Underglow", 1, 9)] },
    Dev { name: "Cobra Pro (Wireless)", pid: 0x00B0, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 11, zones: &[("Logo", 1, 1), ("Scroll Wheel", 1, 1), ("Underglow", 1, 9)] },
    Dev { name: "DeathAdder Elite", pid: 0x005C, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 2, zones: &[("Logo", 1, 1), ("Scroll Wheel", 1, 1)] },
    Dev { name: "DeathAdder Essential", pid: 0x006E, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 2, zones: &[("Logo", 1, 1), ("Scroll Wheel", 1, 1)] },
    Dev { name: "DeathAdder Essential V2", pid: 0x0098, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 2, zones: &[("Logo", 1, 1), ("Scroll Wheel", 1, 1)] },
    Dev { name: "DeathAdder Essential (White Edition)", pid: 0x0071, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 2, zones: &[("Logo", 1, 1), ("Scroll Wheel", 1, 1)] },
    Dev { name: "DeathAdder V2", pid: 0x0084, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 2, zones: &[("Scroll Wheel", 1, 1), ("Logo", 1, 1)] },
    Dev { name: "DeathAdder V2 Mini", pid: 0x008C, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 1, zones: &[("Logo", 1, 1)] },
    Dev { name: "DeathAdder V2 (Wired)", pid: 0x007C, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 1, zones: &[("Logo", 1, 1)] },
    Dev { name: "DeathAdder V2 (Wireless)", pid: 0x007D, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 1, zones: &[("Logo", 1, 1)] },
    Dev { name: "Naga Classic", pid: 0x0093, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 3, zones: &[("Logo", 1, 1), ("Scroll Wheel", 1, 1), ("Numpad", 1, 1)] },
    Dev { name: "Naga Left Handed", pid: 0x008D, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 3, zones: &[("Logo", 1, 1), ("Scroll Wheel", 1, 1), ("Numpad", 1, 1)] },
    Dev { name: "Naga Trinity", pid: 0x0067, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 3, zones: &[("Scroll Wheel", 1, 1), ("Logo", 1, 1), ("Numpad", 1, 1)] },
    Dev { name: "Naga Pro (Wired)", pid: 0x008F, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 3, zones: &[("Scroll Wheel", 1, 1), ("Logo", 1, 1), ("Numpad", 1, 1)] },
    Dev { name: "Naga Pro (Wireless)", pid: 0x0090, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 3, zones: &[("Scroll Wheel", 1, 1), ("Logo", 1, 1), ("Numpad", 1, 1)] },
    Dev { name: "Naga Pro V2 (Wired)", pid: 0x00A7, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 2, zones: &[("Logo", 1, 1), ("Numpad", 1, 1)] },
    Dev { name: "Naga Pro V2 (Wireless)", pid: 0x00A8, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 2, zones: &[("Logo", 1, 1), ("Numpad", 1, 1)] },
    Dev { name: "Viper 8kHz", pid: 0x0091, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 1, zones: &[("Logo", 1, 1)] },
    Dev { name: "Viper Mini", pid: 0x008A, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 1, zones: &[("Logo", 1, 1)] },
    Dev { name: "Viper Ultimate (Wired)", pid: 0x007A, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 1, zones: &[("Logo", 1, 1)] },
    Dev { name: "Viper Ultimate (Wireless)", pid: 0x007B, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 1, zones: &[("Logo", 1, 1)] },
    Dev { name: "Viper", pid: 0x0078, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 1, zones: &[("Logo", 1, 1)] },
    Dev { name: "Firefly", pid: 0x0C00, matrix: Matrix::Linear, tid: 0x3F, rows: 1, cols: 15, zones: &[("LED Strip", 1, 15)] },
    Dev { name: "Firefly V2", pid: 0x0C04, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 19, zones: &[("LED Strip", 1, 19)] },
    Dev { name: "Firefly V2 Pro", pid: 0x0C08, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 17, zones: &[("LED Strip", 1, 17)] },
    Dev { name: "Goliathus", pid: 0x0C01, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 1, zones: &[("LED Strip", 1, 1)] },
    Dev { name: "Goliathus Chroma 3XL", pid: 0x0C06, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 1, zones: &[("LED Strip", 1, 1)] },
    Dev { name: "Goliathus Extended", pid: 0x0C02, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 1, zones: &[("LED Strip", 1, 1)] },
    Dev { name: "Base Station Chroma", pid: 0x0F08, matrix: Matrix::Extended, tid: 0x3F, rows: 1, cols: 15, zones: &[("LED Strip", 1, 15)] },
    Dev { name: "Base Station V2 Chroma", pid: 0x0F20, matrix: Matrix::Extended, tid: 0x1F, rows: 1, cols: 8, zones: &[("LED Strip", 1, 8)] },
];

/// (pid, interface number, usage page, usage) of the HID interface that
/// takes lighting reports (some PIDs list two for firmware differences).
#[rustfmt::skip]
const INTERFACES: &[(u16, i32, u16, u16)] = &[
    (0x005C, 0x00, 0x01, 0x02),
    (0x0064, 0x00, 0x01, 0x02),
    (0x0065, 0x00, 0x01, 0x02),
    (0x0067, 0x00, 0x01, 0x02),
    (0x006E, 0x00, 0x01, 0x02),
    (0x0071, 0x00, 0x01, 0x02),
    (0x0078, 0x00, 0x01, 0x02),
    (0x007A, 0x00, 0x01, 0x02),
    (0x007B, 0x00, 0x01, 0x02),
    (0x007C, 0x00, 0x01, 0x02),
    (0x007D, 0x00, 0x01, 0x02),
    (0x0084, 0x00, 0x01, 0x02),
    (0x0085, 0x00, 0x01, 0x02),
    (0x0086, 0x00, 0x01, 0x02),
    (0x0088, 0x00, 0x01, 0x02),
    (0x008A, 0x00, 0x01, 0x02),
    (0x008C, 0x00, 0x01, 0x02),
    (0x008D, 0x00, 0x01, 0x02),
    (0x008F, 0x00, 0x01, 0x02),
    (0x0090, 0x00, 0x01, 0x02),
    (0x0091, 0x00, 0x01, 0x02),
    (0x0093, 0x00, 0x01, 0x02),
    (0x0098, 0x00, 0x01, 0x02),
    (0x0099, 0x03, 0x0C, 0x01),
    (0x00A3, 0x00, 0x01, 0x02),
    (0x00A7, 0x00, 0x01, 0x02),
    (0x00A8, 0x00, 0x01, 0x02),
    (0x00AA, 0x00, 0x01, 0x02),
    (0x00AB, 0x00, 0x01, 0x02),
    (0x00AF, 0x00, 0x01, 0x02),
    (0x00B0, 0x00, 0x01, 0x02),
    (0x00B9, 0x00, 0x01, 0x02),
    (0x00CB, 0x03, 0x0C, 0x01),
    (0x00E2, 0x03, 0x0C, 0x01),
    (0x00E3, 0x03, 0x0C, 0x01),
    (0x0226, 0x02, 0x01, 0x02),
    (0x0227, 0x02, 0x01, 0x02),
    (0x022A, 0x02, 0x01, 0x02),
    (0x023F, 0x02, 0x01, 0x02),
    (0x0243, 0x02, 0x01, 0x02),
    (0x024E, 0x03, 0x0C, 0x01),
    (0x0257, 0x02, 0x01, 0x02),
    (0x0258, 0x03, 0x0C, 0x01),
    (0x025A, 0x02, 0x01, 0x02),
    (0x025E, 0x02, 0x01, 0x02),
    (0x0266, 0x03, 0x0C, 0x01),
    (0x026B, 0x03, 0x0C, 0x01),
    (0x026C, 0x03, 0x0C, 0x01),
    (0x0282, 0x03, 0x0C, 0x01),
    (0x0287, 0x03, 0x01, 0x00),
    (0x0287, 0x03, 0x0C, 0x01),
    (0x028D, 0x03, 0x01, 0x00),
    (0x028D, 0x03, 0x0C, 0x01),
    (0x028F, 0x02, 0x01, 0x02),
    (0x0293, 0x02, 0x01, 0x02),
    (0x0294, 0x02, 0x01, 0x02),
    (0x02A1, 0x02, 0x01, 0x02),
    (0x02A2, 0x02, 0x01, 0x02),
    (0x02A3, 0x02, 0x01, 0x02),
    (0x02A5, 0x03, 0x01, 0x00),
    (0x02A6, 0x03, 0x0C, 0x01),
    (0x02D7, 0x03, 0x0C, 0x01),
    (0x0A24, 0x02, 0x01, 0x02),
    (0x0C00, 0x00, 0x01, 0x02),
    (0x0C01, 0x00, 0x01, 0x02),
    (0x0C02, 0x00, 0x01, 0x02),
    (0x0C04, 0x00, 0x01, 0x02),
    (0x0C06, 0x00, 0x01, 0x02),
    (0x0C08, 0x00, 0x01, 0x02),
    (0x0F08, 0x00, 0x01, 0x02),
    (0x0F20, 0x00, 0x01, 0x02),
];

fn report(tid: u8, class: u8, cmd: u8, size: u8) -> [u8; REPORT_LEN] {
    let mut r = [0u8; REPORT_LEN];
    r[2] = tid;
    r[6] = size;
    r[7] = class;
    r[8] = cmd;
    r
}

fn send(dev: &HidDevice, r: &mut [u8; REPORT_LEN]) -> Result<()> {
    r[89] = r[3..89].iter().fold(0, |c, b| c ^ b);
    dev.send_feature_report(r).context("Razer write")?;
    Ok(())
}

/// Send a request and wait for the device's final answer to it.
fn query(dev: &HidDevice, r: &mut [u8; REPORT_LEN]) -> Result<[u8; REPORT_LEN]> {
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(2));
        send(dev, r)?;
        for _ in 0..25 {
            std::thread::sleep(Duration::from_millis(2));
            let mut resp = [0u8; REPORT_LEN];
            if dev.get_feature_report(&mut resp).is_err() {
                continue;
            }
            let answered = resp[1] != STATUS_NEW && resp[1] != STATUS_BUSY;
            if answered && resp[2] == r[2] && resp[7] == r[7] && resp[8] == r[8] {
                return Ok(resp);
            }
        }
    }
    bail!("no answer from the Razer device")
}

pub struct Razer {
    dev: HidDevice,
    spec: &'static Dev,
    id: String,
    zones: Vec<Zone>,
    /// Last colour per zone (a frame always carries every zone).
    last: Vec<Rgb>,
}

impl Razer {
    fn open(api: &HidApi, info: &hidapi::DeviceInfo, spec: &'static Dev) -> Result<Self> {
        let dev = info.open_device(api).context("open")?;
        // Must answer before it's used (read-only: serial number).
        let mut q = report(spec.tid, 0x00, 0x82, 0x16);
        let resp = query(&dev, &mut q).context("reading the serial number")?;
        if resp[1] != STATUS_OK {
            bail!("device refused the serial request (status {})", resp[1]);
        }
        let serial: String = resp[9..31]
            .iter()
            .take_while(|&&c| c != 0)
            .filter(|c| c.is_ascii_graphic())
            .map(|&c| c as char)
            .collect();
        let id = if serial.is_empty() {
            format!("razer:{RAZER_VID:04x}:{:04x}", spec.pid)
        } else {
            format!("razer:{RAZER_VID:04x}:{:04x}:{serial}", spec.pid)
        };
        let zones: Vec<Zone> = spec.zones.iter().map(|z| Zone { name: z.0.to_string() }).collect();
        let last = vec![Rgb::default(); zones.len()];
        Ok(Self { dev, spec, id, zones, last })
    }

    /// Send one frame (one colour per zone) and select custom-frame mode.
    fn frame(&mut self, colors: &[Rgb]) -> Result<()> {
        let s = self.spec;
        let total = s.rows * s.cols;
        // Flattened LED positions: zones in order, then the last zone's
        // colour for any position the table doesn't name.
        let mut leds = Vec::with_capacity(total);
        for (z, &(_, r, c)) in s.zones.iter().enumerate() {
            let col = colors.get(z).copied().unwrap_or_default();
            leds.extend(std::iter::repeat_n(col, r * c));
        }
        let fill = leds.last().copied().unwrap_or_default();
        leds.resize(total, fill);

        let stop = (s.cols - 1) as u8;
        for row in 0..s.rows {
            let data: Vec<u8> = leds[row * s.cols..(row + 1) * s.cols].iter().flat_map(|c| [c.r, c.g, c.b]).collect();
            let mut r = match s.matrix {
                Matrix::Extended => {
                    let mut r = report(s.tid, 0x0F, 0x03, (data.len() + 5) as u8);
                    r[11] = row as u8;
                    r[12] = 0;
                    r[13] = stop;
                    r[14..14 + data.len()].copy_from_slice(&data);
                    r
                }
                Matrix::Standard => {
                    let mut r = report(s.tid, 0x03, 0x0B, (data.len() + 4) as u8);
                    r[9] = 0xFF;
                    r[10] = row as u8;
                    r[11] = 0;
                    r[12] = stop;
                    r[13..13 + data.len()].copy_from_slice(&data);
                    r
                }
                Matrix::Linear => {
                    let mut r = report(s.tid, 0x03, 0x0C, 0x32);
                    r[9] = 0;
                    r[10] = stop;
                    r[11..11 + data.len()].copy_from_slice(&data);
                    r
                }
            };
            std::thread::sleep(Duration::from_millis(1));
            send(&self.dev, &mut r)?;
        }
        std::thread::sleep(Duration::from_millis(1));
        // Custom-frame mode, storage 0 (not saved).
        let mut m = match s.matrix {
            Matrix::Extended => {
                let mut m = report(s.tid, 0x0F, 0x02, 0x0C);
                m[11] = 0x08;
                m
            }
            Matrix::Standard | Matrix::Linear => {
                let mut m = report(s.tid, 0x03, 0x0A, 0x02);
                m[9] = 0x05;
                m
            }
        };
        send(&self.dev, &mut m)?;
        self.last = colors.to_vec();
        self.last.resize(self.zones.len(), Rgb::default());
        Ok(())
    }
}

impl RgbDevice for Razer {
    fn id(&self) -> String {
        self.id.clone()
    }
    fn name(&self) -> String {
        format!("Razer {}", self.spec.name)
    }
    fn zones(&self) -> &[Zone] {
        &self.zones
    }
    fn set_zone_color(&mut self, zone: usize, color: Rgb) -> Result<()> {
        if zone >= self.zones.len() {
            bail!("no zone {zone}");
        }
        let mut colors = self.last.clone();
        colors[zone] = color;
        self.frame(&colors)
    }
    fn set_zones(&mut self, colors: &[Rgb]) -> Result<()> {
        self.frame(colors)
    }
    /// A frame is up to 9 row reports plus a mode report with 1 ms gaps.
    fn min_interval(&self) -> Duration {
        Duration::from_millis(33)
    }
    fn experimental(&self) -> bool {
        true
    }
}

pub fn discover(api: &HidApi) -> Result<Vec<Box<dyn RgbDevice>>> {
    let mut out: Vec<Box<dyn RgbDevice>> = Vec::new();
    let mut seen: Vec<(u16, String)> = Vec::new();
    let mut errors = Vec::new();
    for info in api.device_list().filter(|d| d.vendor_id() == RAZER_VID) {
        let pid = info.product_id();
        let Some(spec) = DEVICES.iter().find(|d| d.pid == pid) else { continue };
        let right_interface = INTERFACES.iter().any(|&(p, i, page, usage)| {
            p == pid && i == info.interface_number() && page == info.usage_page() && usage == info.usage()
        });
        if !right_interface {
            continue;
        }
        // One device can expose the lighting interface more than once.
        let key = (pid, info.serial_number().unwrap_or("").to_string());
        if seen.contains(&key) {
            continue;
        }
        match Razer::open(api, info, spec) {
            Ok(d) => {
                seen.push(key);
                out.push(Box::new(d));
            }
            Err(e) => errors.push(format!("{} ({pid:04x}): {e:#}", spec.name)),
        }
    }
    if out.is_empty() && !errors.is_empty() {
        bail!(errors.join("; "));
    }
    Ok(out)
}
