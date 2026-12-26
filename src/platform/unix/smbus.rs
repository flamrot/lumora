//! SMBus on Linux through the kernel's i2c-dev (`/dev/i2c-N` of the
//! `i2c-piix4` adapter on AMD or `i2c-i801` on Intel, the same buses PawnIO
//! reaches on Windows). Desktops that
//! ship OpenRGB rules give the logged-in user access; otherwise it needs root
//! or a udev rule. SPD EEPROMs are read through the kernel's `ee1004` driver
//! (sysfs), which owns those addresses and handles DDR4 page switching, so
//! Lumora never writes the page-select addresses itself.
//! Same API as the Windows smbus.rs.

use anyhow::{bail, Context, Result};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::Mutex;

/// Never READ from this address (see the Windows smbus.rs): write-only RAM
/// lighting controllers there hang the bus on reads.
pub const NO_READ_ADDR: u8 = 0x77;

/// Addresses that must never be touched: SPD EEPROMs and page select.
pub fn is_forbidden(addr: u8) -> bool {
    (0x30..=0x37).contains(&addr) || (0x50..=0x57).contains(&addr)
}

const I2C_SLAVE: libc::c_ulong = 0x0703;
const I2C_SMBUS: libc::c_ulong = 0x0720;
const READ: u8 = 1;
const WRITE: u8 = 0;
const QUICK: u32 = 0;
const BYTE_DATA: u32 = 2;
const WORD_DATA: u32 = 3;
const BLOCK_DATA: u32 = 5;

#[repr(C)]
struct IoctlData {
    read_write: u8,
    command: u8,
    size: u32,
    data: *mut [u8; 34],
}

struct Port {
    file: File,
    bus: u32,
}

pub struct Smbus {
    /// [port 0, port 1 if present]; i801 has only port 0.
    ports: Vec<Port>,
    kind: &'static str,
    current: Mutex<usize>,
    /// Held across multi-transfer updates so our own threads don't interleave.
    // shortcut: in-process only (Linux has no shared SMBus mutex like Windows'); fine unless OpenRGB drives the same RAM at once.
    lock: Mutex<()>,
}

/// The i2c bus number of the first adapter whose name passes `want`.
fn find_bus(want: impl Fn(&str) -> bool) -> Option<u32> {
    std::fs::read_dir("/sys/bus/i2c/devices").ok()?.flatten().find_map(|e| {
        let n = e.file_name().to_str()?.strip_prefix("i2c-")?.parse().ok()?;
        let name = std::fs::read_to_string(e.path().join("name")).ok()?;
        want(&name).then_some(n)
    })
}

/// The AMD chipset adapter's `port N` ("SMBus PIIX4 adapter port 0 at 0b00").
fn is_piix4(name: &str, port: u8) -> bool {
    name.starts_with("SMBus PIIX4 adapter") && name.contains(&format!("port {port} "))
}

/// The Intel chipset adapter ("SMBus I801 adapter at efa0"), which has no ports.
fn is_i801(name: &str) -> bool {
    name.starts_with("SMBus I801 adapter")
}

fn open_bus(bus: u32) -> std::io::Result<Port> {
    let file = std::fs::OpenOptions::new().read(true).write(true).open(format!("/dev/i2c-{bus}"))?;
    Ok(Port { file, bus })
}

fn no_access(bus: u32, e: std::io::Error) -> anyhow::Error {
    anyhow::anyhow!("can't open /dev/i2c-{bus} ({e}); RAM lighting needs access to it (select Set up device access in Lighting, or run as root)")
}

impl Smbus {
    pub fn open() -> Result<Self> {
        if !cfg!(target_os = "linux") {
            bail!("RAM lighting isn't available on this system yet");
        }
        let mut ports = Vec::new();
        for port in 0..=1u8 {
            let Some(bus) = find_bus(|n| is_piix4(n, port)) else { continue };
            match open_bus(bus) {
                Ok(p) => ports.push(p),
                Err(e) if port == 0 => return Err(no_access(bus, e)),
                Err(_) => {}
            }
        }
        let mut kind = "PIIX4";
        if ports.is_empty() {
            let Some(bus) = find_bus(is_i801) else {
                bail!("no chipset SMBus found (the i2c-piix4 or i2c-i801, and i2c-dev kernel modules must be loaded)");
            };
            ports.push(open_bus(bus).map_err(|e| no_access(bus, e))?);
            kind = "I801";
        }
        Ok(Self { ports, kind, current: Mutex::new(0), lock: Mutex::new(()) })
    }

    fn port(&self) -> &Port {
        &self.ports[*self.current.lock().unwrap_or_else(|p| p.into_inner())]
    }

    /// One transfer; `data` is the i2c_smbus_data union (byte, word, or len + block).
    fn xfer(&self, addr: u8, rw: u8, cmd: u8, size: u32, data: Option<&mut [u8; 34]>) -> Result<()> {
        if is_forbidden(addr) {
            bail!("refusing to access protected SMBus address 0x{addr:02X}");
        }
        let fd = self.port().file.as_raw_fd();
        let mut args = IoctlData { read_write: rw, command: cmd, size, data: data.map_or(std::ptr::null_mut(), |d| d as *mut _) };
        // SAFETY: fd is our open i2c-dev file; args and its buffer live across both calls.
        let ok = unsafe { libc::ioctl(fd, I2C_SLAVE as _, addr as libc::c_ulong) == 0 && libc::ioctl(fd, I2C_SMBUS as _, &mut args) == 0 };
        if !ok {
            return Err(std::io::Error::last_os_error()).with_context(|| format!("SMBus 0x{addr:02X} cmd 0x{cmd:02X}"));
        }
        Ok(())
    }

    fn write_byte(&self, addr: u8, cmd: u8, v: u8) -> Result<()> {
        let mut d = [0u8; 34];
        d[0] = v;
        self.xfer(addr, WRITE, cmd, BYTE_DATA, Some(&mut d))
    }

    pub fn write_word_data(&self, addr: u8, cmd: u8, val: u16) -> Result<()> {
        let mut d = [0u8; 34];
        d[..2].copy_from_slice(&val.to_ne_bytes());
        self.xfer(addr, WRITE, cmd, WORD_DATA, Some(&mut d))
    }

    /// Two byte-data writes back to back; the second only if the first worked.
    pub fn write_byte_data_pair(&self, addr: u8, first: (u8, u8), second: (u8, u8)) -> Result<()> {
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.write_byte(addr, first.0, first.1)?;
        self.write_byte(addr, second.0, second.1)
    }

    /// A word write then a byte-data write (ENE register select, then write).
    pub fn write_word_then_byte(&self, addr: u8, word: (u8, u16), byte: (u8, u8)) -> Result<()> {
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.write_word_data(addr, word.0, word.1)?;
        self.write_byte(addr, byte.0, byte.1)
    }

    /// A word write then a block write.
    pub fn write_word_then_block(&self, addr: u8, word: (u8, u16), block_cmd: u8, data: &[u8]) -> Result<()> {
        let mut d = block(data)?;
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.write_word_data(addr, word.0, word.1)?;
        self.xfer(addr, WRITE, block_cmd, BLOCK_DATA, Some(&mut d))
    }

    /// One block write (1..=32 bytes).
    pub fn write_block_data(&self, addr: u8, cmd: u8, data: &[u8]) -> Result<()> {
        let mut d = block(data)?;
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.xfer(addr, WRITE, cmd, BLOCK_DATA, Some(&mut d))
    }

    /// The SMBus controller's PCI subsystem vendor (the board maker, e.g. 0x1458
    /// Gigabyte), from the PCI device the adapter sits on. A sysfs read only.
    pub fn pci_subsystem_vendor(&self) -> Option<u16> {
        let dir = std::fs::canonicalize(format!("/sys/bus/i2c/devices/i2c-{}", self.port().bus)).ok()?;
        let s = std::fs::read_to_string(dir.parent()?.join("subsystem_vendor")).ok()?;
        u16::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok()
    }

    /// Returns (controller name, I/O base).
    pub fn identity(&self) -> Result<(String, u64)> {
        Ok((format!("{} /dev/i2c-{}", self.kind, self.port().bus), 0))
    }

    /// Select chipset SMBus port (0 = primary, 1 = aux). Returns the old port.
    /// i801 has only port 0, so selecting it is a no-op there.
    pub fn select_port(&self, port: u8) -> Result<u8> {
        if port as usize >= self.ports.len() {
            bail!("SMBus port {port} isn't available");
        }
        let mut cur = self.current.lock().unwrap_or_else(|p| p.into_inner());
        Ok(std::mem::replace(&mut *cur, port as usize) as u8)
    }

    /// SMBus quick command (write direction): does a device ACK this address?
    pub fn probe(&self, addr: u8) -> bool {
        self.xfer(addr, WRITE, 0, QUICK, None).is_ok()
    }

    pub fn read_byte_data(&self, addr: u8, cmd: u8) -> Result<u8> {
        if addr == NO_READ_ADDR {
            bail!("refusing to read SMBus 0x{addr:02X}: write-only RAM lighting controllers there hang the bus on reads");
        }
        let mut d = [0u8; 34];
        self.xfer(addr, READ, cmd, BYTE_DATA, Some(&mut d))?;
        Ok(d[0])
    }

    /// The SPD EEPROM as the kernel's ee1004 driver exposes it (512 bytes).
    fn spd(&self, addr: u8) -> Result<Vec<u8>> {
        if !(0x50..=0x57).contains(&addr) {
            bail!("0x{addr:02X} is not an SPD address");
        }
        let path: PathBuf = format!("/sys/bus/i2c/devices/{}-{:04x}/eeprom", self.port().bus, addr).into();
        std::fs::read(&path).with_context(|| format!("SPD {} (needs the ee1004 kernel driver)", path.display()))
    }

    pub fn read_spd_byte(&self, addr: u8, offset: u8) -> Result<u8> {
        self.spd(addr)?.get(offset as usize).copied().context("SPD too short")
    }

    /// Bytes from page 1 (256..511) of a DDR4 SPD; the kernel does the paging.
    pub fn read_spd_page1(&self, addr: u8, offsets: &[u8]) -> Result<Vec<u8>> {
        let spd = self.spd(addr)?;
        offsets.iter().map(|&o| spd.get(256 + o as usize).copied().context("SPD has no page 1")).collect()
    }
}

/// i2c_smbus_data for a block: length then bytes.
fn block(data: &[u8]) -> Result<[u8; 34]> {
    if data.is_empty() || data.len() > 32 {
        bail!("SMBus block must be 1..=32 bytes");
    }
    let mut d = [0u8; 34];
    d[0] = data.len() as u8;
    d[1..=data.len()].copy_from_slice(data);
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapter_names() {
        assert!(is_piix4("SMBus PIIX4 adapter port 0 at 0b00\n", 0));
        assert!(is_piix4("SMBus PIIX4 adapter port 1 at 0b20\n", 1));
        assert!(!is_piix4("SMBus PIIX4 adapter port 1 at 0b20\n", 0));
        assert!(!is_piix4("SMBus PIIX4 adapter port 2 at 0b00\n", 0));
        assert!(is_i801("SMBus I801 adapter at efa0\n"));
        assert!(!is_i801("SMBus PIIX4 adapter port 0 at 0b00\n"));
        assert!(!is_piix4("SMBus I801 adapter at efa0\n", 0));
    }
}
