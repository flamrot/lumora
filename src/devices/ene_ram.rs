//! RAM lighting through ENE SMBus controllers (used by many DDR4 kits that
//! ship with the "ENE DRAM RGB" app).
//!
//! Access pattern (register addresses are 16-bit, sent byte-swapped):
//!   select register: write_word(addr, 0x00, swap(reg))
//!   read byte:       read_byte_data(addr, 0x81)
//!   write byte:      write_byte_data(addr, 0x01, value)
//!   write block:     write_block_data(addr, 0x03, bytes)
//!
//! Colours are stored per LED in R, B, G order.

use crate::smbus::Smbus;
use anyhow::Result;

/// Where ENE DRAM controllers live after being remapped from 0x77.
pub const SCAN_RANGE: std::ops::RangeInclusive<u8> = 0x70..=0x7F;

pub const REG_DEVICE_NAME: u16 = 0x1000;
pub const REG_CONFIG_TABLE: u16 = 0x1C00;
pub const CONFIG_LED_COUNT: usize = 0x02;

pub fn select(bus: &Smbus, addr: u8, reg: u16) -> Result<()> {
    bus.write_word_data(addr, 0x00, reg.swap_bytes())
}

pub fn read_reg(bus: &Smbus, addr: u8, reg: u16) -> Result<u8> {
    select(bus, addr, reg)?;
    bus.read_byte_data(addr, 0x81)
}

/// Select + write under one bus lock, so no other SMBus user can change
/// the selected register in between.
pub fn write_reg(bus: &Smbus, addr: u8, reg: u16, val: u8) -> Result<()> {
    bus.write_word_then_byte(addr, (0x00, reg.swap_bytes()), (0x01, val))
}

/// Select + block write under one bus lock (see `write_reg`).
pub fn write_block(bus: &Smbus, addr: u8, reg: u16, data: &[u8]) -> Result<()> {
    bus.write_word_then_block(addr, (0x00, reg.swap_bytes()), 0x03, data)
}

/// Read-only signature check: ENE controllers answer raw reads of
/// 0xA0..=0xAF with 0x00..=0x0F. Returns None if nothing answers.
pub fn signature(bus: &Smbus, addr: u8) -> Option<(bool, Vec<u8>)> {
    let first = bus.read_byte_data(addr, 0xA0).ok()?;
    let mut raw = vec![first];
    for cmd in 0xA1..=0xAFu8 {
        raw.push(bus.read_byte_data(addr, cmd).unwrap_or(0xFF));
    }
    let ok = raw.iter().enumerate().all(|(i, &v)| v == i as u8);
    Some((ok, raw))
}

pub fn read_bytes(bus: &Smbus, addr: u8, reg: u16, len: usize) -> Result<Vec<u8>> {
    (0..len as u16).map(|i| read_reg(bus, addr, reg + i)).collect()
}

pub fn device_name(bus: &Smbus, addr: u8) -> Result<String> {
    let raw = read_bytes(bus, addr, REG_DEVICE_NAME, 16)?;
    Ok(raw.iter().take_while(|&&b| b != 0).map(|&b| b as char).collect())
}
