//! A small HID report descriptor parser: which reports a device declares
//! (by report ID and type) and where each usage's field sits inside them.
//! Used for devices whose report layout differs per model (HID LampArray)
//! and for read-only checks of what a device accepts.

use anyhow::{bail, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Input,
    Output,
    Feature,
}

/// One field: `count` values of `bits` each, starting at `bit_offset` within
/// the report (after the report ID byte, when the device uses IDs).
#[derive(Clone, Debug)]
pub struct Field {
    pub usage_page: u16,
    /// The usage of each value (the last one repeats when the descriptor
    /// gives fewer usages than values).
    pub usages: Vec<u16>,
    pub bit_offset: u32,
    pub bits: u32,
    pub count: u32,
    pub constant: bool,
}

impl Field {
    pub fn usage(&self, i: u32) -> u16 {
        self.usages.get(i as usize).or(self.usages.last()).copied().unwrap_or(0)
    }
}

#[derive(Clone, Debug)]
pub struct Report {
    pub id: u8,
    pub kind: Kind,
    /// Usage of the innermost logical collection the report starts in.
    pub collection_usage: (u16, u16),
    pub fields: Vec<Field>,
    /// Total size in bits (excluding the report ID byte).
    pub bits: u32,
}

impl Report {
    /// Size in bytes including the report ID byte (what hidapi expects).
    pub fn len(&self) -> usize {
        1 + self.bits.div_ceil(8) as usize
    }

    /// The field holding `usage` on `page`, and the index inside it.
    pub fn find(&self, page: u16, usage: u16) -> Option<(&Field, u32)> {
        self.fields.iter().filter(|f| f.usage_page == page).find_map(|f| {
            (0..f.count).find(|&i| f.usage(i) == usage).map(|i| (f, i))
        })
    }

}

/// Parse a report descriptor into reports.
pub fn parse(desc: &[u8]) -> Result<Vec<Report>> {
    #[derive(Clone, Default)]
    struct Globals {
        page: u16,
        size: u32,
        count: u32,
        id: u8,
    }
    let mut g = Globals::default();
    let mut stack: Vec<Globals> = Vec::new();
    let mut usages: Vec<(u16, u16)> = Vec::new(); // (page, usage)
    let mut usage_min: Option<(u16, u16)> = None;
    let mut collections: Vec<(u16, u16)> = Vec::new();
    let mut reports: Vec<Report> = Vec::new();

    let mut i = 0usize;
    while i < desc.len() {
        let prefix = desc[i];
        if prefix == 0xFE {
            // Long item: skip.
            let len = *desc.get(i + 1).unwrap_or(&0) as usize;
            i += 3 + len;
            continue;
        }
        let size = match prefix & 0x03 {
            3 => 4,
            n => n as usize,
        };
        if i + 1 + size > desc.len() {
            bail!("truncated report descriptor");
        }
        let mut data = 0u32;
        for (k, b) in desc[i + 1..i + 1 + size].iter().enumerate() {
            data |= (*b as u32) << (8 * k);
        }
        let typ = (prefix >> 2) & 0x03;
        let tag = prefix >> 4;
        i += 1 + size;

        match (typ, tag) {
            // Main items
            (0, 0x8) | (0, 0x9) | (0, 0xB) => {
                let kind = match tag {
                    0x8 => Kind::Input,
                    0x9 => Kind::Output,
                    _ => Kind::Feature,
                };
                let constant = data & 1 != 0;
                let coll = collections.last().copied().unwrap_or((0, 0));
                let idx = match reports.iter().position(|r| r.id == g.id && r.kind == kind) {
                    Some(p) => p,
                    None => {
                        reports.push(Report { id: g.id, kind, collection_usage: coll, fields: Vec::new(), bits: 0 });
                        reports.len() - 1
                    }
                };
                let r = &mut reports[idx];
                // Usages: explicit list, or a min..max range.
                let mut list: Vec<(u16, u16)> = usages.clone();
                if list.is_empty() {
                    if let Some((p, min)) = usage_min {
                        list.push((p, min));
                    }
                }
                let page = list.first().map(|u| u.0).unwrap_or(g.page);
                r.fields.push(Field {
                    usage_page: page,
                    usages: list.iter().map(|u| u.1).collect(),
                    bit_offset: r.bits,
                    bits: g.size,
                    count: g.count,
                    constant,
                });
                r.bits += g.size * g.count;
                usages.clear();
                usage_min = None;
            }
            (0, 0xA) => {
                // Collection: its usage is the first pending usage.
                collections.push(usages.first().copied().unwrap_or((g.page, 0)));
                usages.clear();
                usage_min = None;
            }
            (0, 0xC) => {
                collections.pop();
                usages.clear();
                usage_min = None;
            }
            // Global items
            (1, 0x0) => g.page = data as u16,
            (1, 0x7) => g.size = data,
            (1, 0x8) => g.id = data as u8,
            (1, 0x9) => g.count = data,
            (1, 0xA) => stack.push(g.clone()),
            (1, 0xB) => {
                if let Some(s) = stack.pop() {
                    g = s;
                }
            }
            // Local items
            (2, 0x0) => {
                let (p, u) = if size == 4 { ((data >> 16) as u16, data as u16) } else { (g.page, data as u16) };
                usages.push((p, u));
            }
            (2, 0x1) => {
                let (p, u) = if size == 4 { ((data >> 16) as u16, data as u16) } else { (g.page, data as u16) };
                usage_min = Some((p, u));
            }
            (2, 0x2) => {
                // Usage maximum: expand the range into explicit usages.
                if let Some((p, min)) = usage_min.take() {
                    let max = data as u16;
                    if max >= min && max - min < 1024 {
                        usages.extend((min..=max).map(|u| (p, u)));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(reports)
}

/// Write `value` into `buf` (report ID at byte 0) at a field position.
pub fn put(buf: &mut [u8], field: &Field, index: u32, value: u32) {
    let start = field.bit_offset + index * field.bits;
    for b in 0..field.bits.min(32) {
        let bit = start + b;
        let byte = 1 + (bit / 8) as usize;
        if byte >= buf.len() {
            return;
        }
        let mask = 1u8 << (bit % 8);
        if (value >> b) & 1 != 0 {
            buf[byte] |= mask;
        } else {
            buf[byte] &= !mask;
        }
    }
}

/// Read a value from `buf` (report ID at byte 0) at a field position.
pub fn get(buf: &[u8], field: &Field, index: u32) -> u32 {
    let start = field.bit_offset + index * field.bits;
    let mut v = 0u32;
    for b in 0..field.bits.min(32) {
        let bit = start + b;
        let byte = 1 + (bit / 8) as usize;
        if byte < buf.len() && buf[byte] & (1 << (bit % 8)) != 0 {
            v |= 1 << b;
        }
    }
    v
}
