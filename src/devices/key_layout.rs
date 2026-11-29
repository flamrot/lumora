//! A standard full-size (ANSI 104-key) keyboard layout: key names, HID
//! keyboard usage codes and positions in key units. Backends whose per-key
//! protocol addresses keys by HID usage (Logitech per-key, LampArray input
//! bindings) or by a known index order build their `LedLayout` from it.

use super::LedLayout;

/// (name, HID usage on page 0x07, x, y, width) in key units; height is 1.
pub const ANSI: &[(&str, u8, f32, f32, f32)] = &[
    // Function row
    ("Esc", 0x29, 0.0, 0.0, 1.0),
    ("F1", 0x3A, 2.0, 0.0, 1.0), ("F2", 0x3B, 3.0, 0.0, 1.0), ("F3", 0x3C, 4.0, 0.0, 1.0), ("F4", 0x3D, 5.0, 0.0, 1.0),
    ("F5", 0x3E, 6.5, 0.0, 1.0), ("F6", 0x3F, 7.5, 0.0, 1.0), ("F7", 0x40, 8.5, 0.0, 1.0), ("F8", 0x41, 9.5, 0.0, 1.0),
    ("F9", 0x42, 11.0, 0.0, 1.0), ("F10", 0x43, 12.0, 0.0, 1.0), ("F11", 0x44, 13.0, 0.0, 1.0), ("F12", 0x45, 14.0, 0.0, 1.0),
    ("PrtSc", 0x46, 15.25, 0.0, 1.0), ("ScrLk", 0x47, 16.25, 0.0, 1.0), ("Pause", 0x48, 17.25, 0.0, 1.0),
    // Number row
    ("`", 0x35, 0.0, 1.25, 1.0),
    ("1", 0x1E, 1.0, 1.25, 1.0), ("2", 0x1F, 2.0, 1.25, 1.0), ("3", 0x20, 3.0, 1.25, 1.0), ("4", 0x21, 4.0, 1.25, 1.0),
    ("5", 0x22, 5.0, 1.25, 1.0), ("6", 0x23, 6.0, 1.25, 1.0), ("7", 0x24, 7.0, 1.25, 1.0), ("8", 0x25, 8.0, 1.25, 1.0),
    ("9", 0x26, 9.0, 1.25, 1.0), ("0", 0x27, 10.0, 1.25, 1.0), ("-", 0x2D, 11.0, 1.25, 1.0), ("=", 0x2E, 12.0, 1.25, 1.0),
    ("Backspace", 0x2A, 13.0, 1.25, 2.0),
    ("Insert", 0x49, 15.25, 1.25, 1.0), ("Home", 0x4A, 16.25, 1.25, 1.0), ("PgUp", 0x4B, 17.25, 1.25, 1.0),
    ("NumLock", 0x53, 18.5, 1.25, 1.0), ("Num /", 0x54, 19.5, 1.25, 1.0), ("Num *", 0x55, 20.5, 1.25, 1.0), ("Num -", 0x56, 21.5, 1.25, 1.0),
    // QWERTY row
    ("Tab", 0x2B, 0.0, 2.25, 1.5),
    ("Q", 0x14, 1.5, 2.25, 1.0), ("W", 0x1A, 2.5, 2.25, 1.0), ("E", 0x08, 3.5, 2.25, 1.0), ("R", 0x15, 4.5, 2.25, 1.0),
    ("T", 0x17, 5.5, 2.25, 1.0), ("Y", 0x1C, 6.5, 2.25, 1.0), ("U", 0x18, 7.5, 2.25, 1.0), ("I", 0x0C, 8.5, 2.25, 1.0),
    ("O", 0x12, 9.5, 2.25, 1.0), ("P", 0x13, 10.5, 2.25, 1.0), ("[", 0x2F, 11.5, 2.25, 1.0), ("]", 0x30, 12.5, 2.25, 1.0),
    ("\\", 0x31, 13.5, 2.25, 1.5),
    ("Delete", 0x4C, 15.25, 2.25, 1.0), ("End", 0x4D, 16.25, 2.25, 1.0), ("PgDn", 0x4E, 17.25, 2.25, 1.0),
    ("Num 7", 0x5F, 18.5, 2.25, 1.0), ("Num 8", 0x60, 19.5, 2.25, 1.0), ("Num 9", 0x61, 20.5, 2.25, 1.0), ("Num +", 0x57, 21.5, 2.25, 1.0),
    // Home row
    ("Caps", 0x39, 0.0, 3.25, 1.75),
    ("A", 0x04, 1.75, 3.25, 1.0), ("S", 0x16, 2.75, 3.25, 1.0), ("D", 0x07, 3.75, 3.25, 1.0), ("F", 0x09, 4.75, 3.25, 1.0),
    ("G", 0x0A, 5.75, 3.25, 1.0), ("H", 0x0B, 6.75, 3.25, 1.0), ("J", 0x0D, 7.75, 3.25, 1.0), ("K", 0x0E, 8.75, 3.25, 1.0),
    ("L", 0x0F, 9.75, 3.25, 1.0), (";", 0x33, 10.75, 3.25, 1.0), ("'", 0x34, 11.75, 3.25, 1.0),
    ("Enter", 0x28, 12.75, 3.25, 2.25),
    ("Num 4", 0x5C, 18.5, 3.25, 1.0), ("Num 5", 0x5D, 19.5, 3.25, 1.0), ("Num 6", 0x5E, 20.5, 3.25, 1.0),
    // Shift row
    ("Left Shift", 0xE1, 0.0, 4.25, 2.25),
    ("Z", 0x1D, 2.25, 4.25, 1.0), ("X", 0x1B, 3.25, 4.25, 1.0), ("C", 0x06, 4.25, 4.25, 1.0), ("V", 0x19, 5.25, 4.25, 1.0),
    ("B", 0x05, 6.25, 4.25, 1.0), ("N", 0x11, 7.25, 4.25, 1.0), ("M", 0x10, 8.25, 4.25, 1.0), (",", 0x36, 9.25, 4.25, 1.0),
    (".", 0x37, 10.25, 4.25, 1.0), ("/", 0x38, 11.25, 4.25, 1.0),
    ("Right Shift", 0xE5, 12.25, 4.25, 2.75),
    ("Up", 0x52, 16.25, 4.25, 1.0),
    ("Num 1", 0x59, 18.5, 4.25, 1.0), ("Num 2", 0x5A, 19.5, 4.25, 1.0), ("Num 3", 0x5B, 20.5, 4.25, 1.0), ("Num Enter", 0x58, 21.5, 4.25, 1.0),
    // Bottom row
    ("Left Ctrl", 0xE0, 0.0, 5.25, 1.25), ("Left Win", 0xE3, 1.25, 5.25, 1.25), ("Left Alt", 0xE2, 2.5, 5.25, 1.25),
    ("Space", 0x2C, 3.75, 5.25, 6.25),
    ("Right Alt", 0xE6, 10.0, 5.25, 1.25), ("Right Win", 0xE7, 11.25, 5.25, 1.25), ("Menu", 0x65, 12.5, 5.25, 1.25),
    ("Right Ctrl", 0xE4, 13.75, 5.25, 1.25),
    ("Left", 0x50, 15.25, 5.25, 1.0), ("Down", 0x51, 16.25, 5.25, 1.0), ("Right", 0x4F, 17.25, 5.25, 1.0),
    ("Num 0", 0x62, 18.5, 5.25, 2.0), ("Num .", 0x63, 20.5, 5.25, 1.0),
];

/// Key entry for a HID keyboard usage.
pub fn by_usage(usage: u8) -> Option<&'static (&'static str, u8, f32, f32, f32)> {
    ANSI.iter().find(|k| k.1 == usage)
}

/// Layout for a device whose keys are given as HID usages (in the device's
/// own LED order). Unknown usages are placed in an extra row below.
pub fn from_usages(usages: &[u8], zone: usize) -> LedLayout {
    let mut extra = 0.0f32;
    let rects = usages
        .iter()
        .map(|&u| match by_usage(u) {
            Some(&(name, _, x, y, w)) => (name.to_string(), x, y, w, 1.0, zone),
            None => {
                let r = (format!("Key 0x{u:02X}"), extra, 6.5, 1.0, 1.0, zone);
                extra += 1.0;
                r
            }
        })
        .collect();
    LedLayout::from_rects(rects)
}

/// A plain grid (rows x cols), e.g. a Razer key matrix without a key map.
pub fn grid(rows: usize, cols: usize, zone_of: impl Fn(usize, usize) -> usize) -> LedLayout {
    let mut rects = Vec::with_capacity(rows * cols);
    for r in 0..rows {
        for c in 0..cols {
            rects.push((format!("R{}C{}", r + 1, c + 1), c as f32, r as f32, 1.0, 1.0, zone_of(r, c)));
        }
    }
    LedLayout::from_rects(rects)
}
