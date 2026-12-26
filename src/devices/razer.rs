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

use super::{key_layout, LedLayout, Rgb, RgbDevice, Zone};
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

#[cfg(test)]
pub(super) fn usb_ids() -> Vec<(u16, u16)> {
    DEVICES.iter().map(|d| (RAZER_VID, d.pid)).chain(INTERFACES.iter().map(|i| (RAZER_VID, i.0))).collect()
}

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

// ---------------------------------------------------------------------------
// Per-key layouts. Razer keyboards address keys by matrix (row, column). The
// key at each cell follows OpenRGB's keyboard layout scheme: a standard
// keymap (rows 0-5, columns as on a full-size board) edited per model by
// insert-and-shift / swap / remove operations. Rebuilt here independently.

#[derive(Clone, Copy)]
enum Size {
    Full,
    Tkl,
    SeventyFive,
    Sixty,
}

#[derive(Clone, Copy)]
enum Op {
    /// Insert at (row, col) and shift the rest of the row right; an empty
    /// name only shifts.
    Ins(usize, usize, &'static str),
    /// Replace the key at (row, col); an empty name removes it.
    Swap(usize, usize, &'static str),
    /// Remove the key at (row, col) and shift the rest of the row left.
    Rem(usize, usize),
}
use Op::{Ins, Rem, Swap};

#[rustfmt::skip]
const MAIN_KEYS: &[(usize, usize, &str)] = &[
    (1,0,"`"),(1,1,"1"),(1,2,"2"),(1,3,"3"),(1,4,"4"),(1,5,"5"),(1,6,"6"),(1,7,"7"),(1,8,"8"),(1,9,"9"),(1,10,"0"),(1,11,"-"),(1,12,"="),(1,13,"Backspace"),
    (2,0,"Tab"),(2,1,"Q"),(2,2,"W"),(2,3,"E"),(2,4,"R"),(2,5,"T"),(2,6,"Y"),(2,7,"U"),(2,8,"I"),(2,9,"O"),(2,10,"P"),(2,11,"["),(2,12,"]"),(2,13,"\\"),
    (3,0,"Caps"),(3,1,"A"),(3,2,"S"),(3,3,"D"),(3,4,"F"),(3,5,"G"),(3,6,"H"),(3,7,"J"),(3,8,"K"),(3,9,"L"),(3,10,";"),(3,11,"'"),(3,12,"#"),(3,13,"Enter"),
    (4,0,"Left Shift"),(4,1,"ISO \\"),(4,2,"Z"),(4,3,"X"),(4,4,"C"),(4,5,"V"),(4,6,"B"),(4,7,"N"),(4,8,"M"),(4,9,","),(4,10,"."),(4,11,"/"),(4,13,"Right Shift"),
    (5,0,"Left Ctrl"),(5,1,"Left Win"),(5,2,"Left Alt"),(5,6,"Space"),(5,10,"Right Alt"),(5,11,"Fn"),(5,12,"Menu"),(5,13,"Right Ctrl"),
];
#[rustfmt::skip]
const FN_KEYS: &[(usize, usize, &str)] = &[
    (0,0,"Esc"),(0,2,"F1"),(0,3,"F2"),(0,4,"F3"),(0,5,"F4"),(0,6,"F5"),(0,7,"F6"),(0,8,"F7"),(0,9,"F8"),(0,10,"F9"),(0,11,"F10"),(0,12,"F11"),(0,13,"F12"),
];
#[rustfmt::skip]
const EXTRA_KEYS: &[(usize, usize, &str)] = &[
    (0,14,"PrtSc"),(0,15,"ScrLk"),(0,16,"Pause"),(1,14,"Insert"),(1,15,"Home"),(1,16,"PgUp"),
    (2,14,"Delete"),(2,15,"End"),(2,16,"PgDn"),(4,15,"Up"),(5,14,"Left"),(5,15,"Down"),(5,16,"Right"),
];
#[rustfmt::skip]
const NUMPAD_KEYS: &[(usize, usize, &str)] = &[
    (1,17,"NumLock"),(1,18,"Num /"),(1,19,"Num *"),(1,20,"Num -"),(2,17,"Num 7"),(2,18,"Num 8"),(2,19,"Num 9"),(2,20,"Num +"),
    (3,17,"Num 4"),(3,18,"Num 5"),(3,19,"Num 6"),(4,17,"Num 1"),(4,18,"Num 2"),(4,19,"Num 3"),(4,20,"Num Enter"),(5,18,"Num 0"),(5,19,"Num ."),
];

const SHIFT_ALL_ROWS: &[Op] = &[Ins(0, 0, ""), Ins(1, 0, ""), Ins(2, 0, ""), Ins(3, 0, ""), Ins(4, 0, ""), Ins(5, 0, "")];

/// Per-key layout of each keyboard PID (from OpenRGB's Razer table).
#[rustfmt::skip]
fn keyboard_layout(pid: u16) -> Option<(Size, &'static [Op])> {
    Some(match pid {
        0x024E => (Size::Full, &[Ins(0,0,""),Ins(1,0,""),Ins(2,0,""),Ins(3,0,""),Ins(4,0,""),Ins(5,0,""),
                                  Swap(5,6,"Space"),Swap(5,7,""),Swap(5,10,"Right Alt"),Swap(5,11,"Logo")]),
        0x025A => (Size::Full, &[Ins(0,18,"Previous"),Ins(0,19,"Play/Pause"),Ins(0,20,"Next"),Ins(0,21,"Mute"),Swap(3,14,"Logo")]),
        0x0A24 | 0x0243 | 0x0227 => (if pid == 0x0227 { Size::Full } else { Size::Tkl }, SHIFT_ALL_ROWS),
        0x0258 => (Size::Sixty, &[Swap(0,0,"Esc"),Ins(0,13,""),Swap(0,15,"Delete"),Swap(1,15,"PgUp"),Swap(2,15,"PgDn"),
                                   Swap(3,14,"Insert"),Swap(3,15,"Up"),Swap(4,7,"Logo"),Swap(4,12,"Right Ctrl"),
                                   Swap(4,13,"Left"),Swap(4,14,"Down"),Swap(4,15,"Right")]),
        0x0287 => (Size::Full, &[Ins(0,0,""),Ins(0,1,"M6"),Ins(0,19,"Previous"),Ins(0,20,"Play/Pause"),Ins(0,21,"Next"),Ins(0,22,"Mute"),
                                  Ins(1,0,""),Ins(1,1,"M5"),Ins(2,0,""),Ins(2,1,"M4"),Ins(3,0,""),Ins(3,1,"M3"),
                                  Ins(4,0,""),Ins(4,1,"M2"),Ins(5,0,""),Ins(5,1,"M1")]),
        0x028D => (Size::Full, &[Ins(0,0,""),Ins(0,1,"Dial"),Ins(0,19,"Previous"),Ins(0,20,"Play/Pause"),Ins(0,21,"Next"),Ins(0,22,"Mute"),
                                  Ins(1,0,""),Ins(1,1,"M5"),Ins(2,0,""),Ins(2,1,"M4"),Ins(3,0,""),Ins(3,1,"M3"),
                                  Ins(4,0,""),Ins(4,1,"M2"),Ins(5,0,""),Ins(5,1,"M1")]),
        0x02A5 => (Size::SeventyFive, &[Ins(0,0,"Left Underglow 0"),Rem(0,2),Swap(0,14,"Left Underglow 1"),Swap(0,15,"Left Underglow 5"),
                                         Swap(0,16,"Left Underglow 8"),Ins(0,17,"Right Underglow 0"),Ins(1,0,"Left Underglow 2"),Ins(1,14,""),
                                         Ins(1,16,"Delete"),Ins(1,17,"Right Underglow 2"),Ins(2,0,"Left Underglow 3"),Ins(2,16,"PgUp"),
                                         Ins(2,17,"Right Underglow 3"),Ins(3,0,"Left Underglow 4"),Ins(3,16,"PgDn"),Ins(3,17,"Right Underglow 4"),
                                         Ins(4,0,"Left Underglow 6"),Ins(4,15,"Up"),Ins(4,16,"Insert"),Ins(4,17,"Right Underglow 6"),
                                         Ins(5,0,"Left Underglow 7"),Swap(5,5,"Right Underglow 1"),Swap(5,6,"Right Underglow 5"),
                                         Swap(5,8,"Right Underglow 8"),Rem(5,13),Ins(5,14,"Left"),Ins(5,15,"Down"),Ins(5,16,"Right"),
                                         Ins(5,17,"Right Underglow 7")]),
        0x0293 => (Size::Full, &[Ins(0,0,"M6"),Ins(1,0,"M5"),Ins(2,0,"M4"),Ins(3,0,"M3"),Ins(4,0,"M2"),Ins(5,0,"M1")]),
        0x02D7 => (Size::Tkl, &[Ins(0,10,""),Ins(1,14,""),Ins(2,14,""),Ins(4,14,""),Ins(5,5,"")]),
        0x022A => (Size::Full, &[Ins(0,0,""),Ins(1,0,""),Ins(2,0,""),Ins(3,0,""),Ins(4,0,""),Ins(5,0,""),Swap(0,20,"Logo")]),
        0x025E => (Size::Full, &[Ins(0,0,""),Ins(1,0,""),Ins(2,0,""),Ins(3,0,""),Ins(4,0,""),Ins(5,0,""),
                                  Swap(0,18,"Previous"),Swap(0,19,"Play/Pause"),Swap(0,20,"Next"),Swap(0,21,"Mute"),
                                  Swap(4,15,"Volume Up"),Swap(4,17,"Volume Down")]),
        0x0226 | 0x0266 => (Size::Full, &[Ins(0,0,""),Ins(0,18,"Previous"),Ins(0,19,"Play/Pause"),Ins(0,20,"Next"),Ins(0,21,"Mute"),
                                          Ins(1,0,""),Ins(2,0,""),Ins(3,0,""),Ins(4,0,""),Ins(5,0,"")]),
        0x0257 | 0x0282 => (Size::Sixty, &[Ins(0,0,""),Ins(1,0,""),Ins(2,0,""),Ins(3,0,""),Ins(4,0,"")]),
        0x026B => (Size::Tkl, &[]),
        0x026C => (Size::Full, &[Ins(0,17,"Previous"),Ins(0,18,"Play/Pause"),Ins(0,19,"Next"),Ins(0,20,"Mute")]),
        0x02A6 => (Size::Full, &[Ins(0,0,""),Ins(0,18,"Media group"),Ins(0,20,"Volume Dial"),Ins(1,0,""),Ins(2,0,""),
                                  Ins(3,0,""),Ins(4,0,""),Ins(5,0,""),Rem(5,17)]),
        _ => return None,
    })
}

/// Keymap as (row, col, name), kept sorted by row then column.
struct Keymap(Vec<(usize, usize, String)>);

impl Keymap {
    fn new(size: Size) -> Self {
        let mut k = Keymap(Vec::new());
        let (fn_row, extras, numpad) = match size {
            Size::Full => (true, true, true),
            Size::Tkl => (true, true, false),
            Size::SeventyFive => (true, false, false),
            Size::Sixty => (false, false, false),
        };
        let mut base: Vec<&(usize, usize, &str)> = MAIN_KEYS.iter().collect();
        if fn_row {
            base.extend(FN_KEYS);
        }
        if extras {
            base.extend(EXTRA_KEYS);
        }
        if numpad {
            base.extend(NUMPAD_KEYS);
        }
        for &&(r, c, n) in &base {
            k.insert(r, c, n);
        }
        // ISO '#' and ISO backslash: kept (named), so ISO boards keep
        // them lit; on ANSI boards these cells are simply unused.
        k.swap(3, 12, "ISO #");
        k.swap(4, 1, "ISO \\");
        if let Size::Sixty = size {
            // No function row: rows move up and Esc takes the backtick's place.
            k.0.retain(|e| e.0 != 0);
            for e in &mut k.0 {
                e.0 -= 1;
            }
            k.swap(0, 0, "Esc");
        }
        k
    }

    fn insert(&mut self, r: usize, c: usize, name: &str) {
        let mut i = self.0.iter().position(|e| r < e.0 || (r == e.0 && c <= e.1)).unwrap_or(self.0.len());
        if i == self.0.len() {
            if !name.is_empty() {
                self.0.push((r, c, name.to_string()));
            }
            return;
        }
        if !name.is_empty() {
            self.0.insert(i, (r, c, name.to_string()));
            i += 1;
        }
        for e in &mut self.0[i..] {
            if e.0 > r {
                break;
            }
            if e.0 == r && e.1 >= c {
                e.1 += 1;
            }
        }
    }

    fn swap(&mut self, r: usize, c: usize, name: &str) {
        if let Some(i) = self.0.iter().position(|e| e.0 == r && e.1 == c) {
            if name.is_empty() {
                self.0.remove(i);
            } else {
                self.0[i].2 = name.to_string();
            }
        } else if !name.is_empty() {
            match self.0.iter().position(|e| e.0 > r || (e.0 == r && e.1 > c)) {
                Some(i) => self.0.insert(i, (r, c, name.to_string())),
                // Nothing sorts after it (e.g. the last keys of the bottom row).
                None => self.0.push((r, c, name.to_string())),
            }
        }
    }

    fn remove(&mut self, r: usize, c: usize) {
        let mut i = match self.0.iter().position(|e| e.0 == r && e.1 >= c) {
            Some(i) => i,
            None => return,
        };
        if self.0[i].1 == c {
            self.0.remove(i);
        }
        while i < self.0.len() && self.0[i].0 == r {
            self.0[i].1 -= 1;
            i += 1;
        }
    }

    fn apply(&mut self, ops: &[Op]) {
        for &op in ops {
            match op {
                Ins(r, c, n) => self.insert(r, c, n),
                Swap(r, c, n) => self.swap(r, c, n),
                Rem(r, c) => self.remove(r, c),
            }
        }
    }
}

/// LED layout plus each LED's flat matrix index (row * cols + col).
fn build_layout(spec: &Dev) -> (LedLayout, Vec<usize>) {
    // Each zone's matrix cells: consecutive flat positions, in table order.
    let mut zone_cells: Vec<std::ops::Range<usize>> = Vec::new();
    let mut at = 0usize;
    for &(_, r, c) in spec.zones {
        zone_cells.push(at..at + r * c);
        at += r * c;
    }
    let total = spec.rows * spec.cols;
    // (name, x, y, w, h, zone, flat index)
    let mut rects: Vec<(String, f32, f32, f32, f32, usize, usize)> = Vec::new();
    let mut keyboard_zone = None;

    if let Some((size, ops)) = keyboard_layout(spec.pid) {
        let mut km = Keymap::new(size);
        km.apply(ops);
        keyboard_zone = Some(0);
        let kb_cells = zone_cells.first().cloned().unwrap_or(0..0);
        // Rows of the standard layout, in key units (function row gap 0.25).
        let row_y = |r: usize| if r == 0 { 0.0 } else { r as f32 + 0.25 };
        let known: Vec<(usize, usize, f32)> = km
            .0
            .iter()
            .filter_map(|(r, c, n)| key_layout::ANSI.iter().find(|k| k.0 == n).map(|k| (*r, *c, k.2)))
            .collect();
        for (r, c, name) in &km.0 {
            let flat = r * spec.cols + c;
            if *c >= spec.cols || !kb_cells.contains(&flat) {
                continue;
            }
            let (x, y, w) = match key_layout::ANSI.iter().find(|k| k.0 == name) {
                Some(k) => (k.2, k.3, k.4),
                // Logos and other lights on the keyboard body get their own
                // row above the keys, so they never sit on top of a key.
                None if name.contains("Logo") => (*c as f32, -1.25, 1.0),
                // ISO-only keys: their own row below, so they never overlap
                // the wider ANSI Enter / Left Shift caps.
                None if name.starts_with("ISO") => (*c as f32, 6.5, 1.0),
                None => {
                    // Not a standard key: place it next to the nearest known
                    // key of its row, by matrix column distance.
                    let near = known.iter().filter(|k| k.0 == *r).min_by_key(|k| k.1.abs_diff(*c));
                    let x = near.map_or(*c as f32, |k| k.2 + (*c as f32 - k.1 as f32));
                    (x, row_y(*r), 1.0)
                }
            };
            rects.push((name.clone(), x, y, w, 1.0, 0, flat));
        }
    }

    // Everything else (mice, mats, docks, underglow and extra zones): one LED
    // per matrix cell, laid out by matrix position below the keys.
    let y0 = if keyboard_zone.is_some() { 7.0 } else { 0.0 };
    for (z, cells) in zone_cells.iter().enumerate() {
        if Some(z) == keyboard_zone {
            continue;
        }
        let name = spec.zones[z].0;
        let n = cells.len();
        for (k, flat) in cells.clone().enumerate() {
            if flat >= total {
                break;
            }
            let led_name = if n == 1 { name.to_string() } else { format!("{name} {}", k + 1) };
            let (r, c) = (flat / spec.cols, flat % spec.cols);
            rects.push((led_name, c as f32, y0 + r as f32, 1.0, 1.0, z, flat));
        }
    }

    // Unique names (key colours are stored by name).
    let mut seen: Vec<String> = Vec::new();
    for rect in &mut rects {
        let base = rect.0.clone();
        let mut i = 2;
        while seen.contains(&rect.0) {
            rect.0 = format!("{base} {i}");
            i += 1;
        }
        seen.push(rect.0.clone());
    }
    // Shift so the layout starts at 0,0 (from_rects scales by the far edge).
    let min_x = rects.iter().map(|r| r.1).fold(f32::INFINITY, f32::min);
    let min_y = rects.iter().map(|r| r.2).fold(f32::INFINITY, f32::min);
    let cells: Vec<usize> = rects.iter().map(|r| r.6).collect();
    let layout = LedLayout::from_rects(
        rects.into_iter().map(|(n, x, y, w, h, z, _)| (n, x - min_x, y - min_y, w, h, z)).collect(),
    );
    (layout, cells)
}

pub struct Razer {
    dev: HidDevice,
    spec: &'static Dev,
    id: String,
    zones: Vec<Zone>,
    /// Last colour per zone (a frame always carries every zone).
    last: Vec<Rgb>,
    layout: LedLayout,
    /// Flat matrix index of each layout LED.
    led_cells: Vec<usize>,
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
        let (layout, led_cells) = build_layout(spec);
        Ok(Self { dev, spec, id, zones, last, layout, led_cells })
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
        self.write_matrix(&leds)?;
        self.last = colors.to_vec();
        self.last.resize(self.zones.len(), Rgb::default());
        Ok(())
    }

    /// Send a full matrix (one colour per cell, row-major), then select
    /// custom-frame mode.
    fn write_matrix(&mut self, leds: &[Rgb]) -> Result<()> {
        let s = self.spec;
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
    fn led_layout(&self) -> Option<&LedLayout> {
        Some(&self.layout)
    }
    /// One colour per layout LED; matrix cells without an LED stay black.
    fn set_leds(&mut self, colors: &[Rgb]) -> Result<()> {
        let s = self.spec;
        // Matrix cells the layout doesn't list follow the scene's base colour.
        let mut leds = vec![super::base_color(colors); s.rows * s.cols];
        for (&cell, &c) in self.led_cells.iter().zip(colors) {
            if let Some(slot) = leds.get_mut(cell) {
                *slot = c;
            }
        }
        self.write_matrix(&leds)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn cell_of(pid: u16, name: &str) -> Option<(usize, usize)> {
        let (size, ops) = keyboard_layout(pid)?;
        let mut km = Keymap::new(size);
        km.apply(ops);
        km.0.iter().find(|e| e.2 == name).map(|e| (e.0, e.1))
    }

    #[test]
    fn blackwidow_v3_keys_sit_one_column_right() {
        // Razer full-size boards leave matrix column 0 empty.
        assert_eq!(cell_of(0x024E, "Esc"), Some((0, 1)));
        assert_eq!(cell_of(0x024E, "W"), Some((2, 3)));
        assert_eq!(cell_of(0x024E, "Space"), Some((5, 6)));
        assert_eq!(cell_of(0x024E, "Logo"), Some((5, 11)));
        assert_eq!(cell_of(0x024E, "Num 0"), Some((5, 19)));
    }

    #[test]
    fn sixty_percent_has_esc_on_top_row() {
        assert_eq!(cell_of(0x0258, "Esc"), Some((0, 0)));
        assert_eq!(cell_of(0x0258, "Up"), Some((3, 15)));
        assert_eq!(cell_of(0x0257, "Esc"), Some((0, 1)));
    }

    #[test]
    fn every_device_builds_a_layout_inside_its_matrix() {
        for d in DEVICES {
            let (layout, cells) = build_layout(d);
            assert_eq!(layout.leds.len(), cells.len(), "{}", d.name);
            assert!(!layout.leds.is_empty(), "{}", d.name);
            assert!(cells.iter().all(|&c| c < d.rows * d.cols), "{}", d.name);
            let mut names: Vec<&str> = layout.leds.iter().map(|l| l.name.as_str()).collect();
            names.sort();
            names.dedup();
            assert_eq!(names.len(), layout.leds.len(), "{} has duplicate LED names", d.name);
            assert!(layout.leds.iter().all(|l| l.x >= 0.0 && l.y >= 0.0 && l.x <= 1.0 && l.y <= 1.0), "{}", d.name);
        }
    }
}
