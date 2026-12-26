//! SMBus access through the PawnIO driver and its signed modules: `SmbusPIIX4`
//! on AMD chipsets, `SmbusI801` on Intel (LGPL-2.1, see assets/pawnio/COPYING).
//! Both modules take the same `ioctl_smbus_xfer` arguments; only PIIX4 has
//! port selection.
//!
//! PawnIOLib.dll is loaded at runtime from the PawnIO install folder, so the
//! app still starts (without RAM support) when PawnIO isn't installed.
//! Every transfer holds the system-wide `Access_SMBUS.HTP.Method` mutex,
//! the same lock used by OpenRGB, HWiNFO, LibreHardwareMonitor, etc., so we
//! never collide with other SMBus users.

use crate::pawnio::{GlobalMutex, MutexGuard, PawnIo};
use anyhow::{bail, Context, Result};

static PIIX4_MODULE: &[u8] = include_bytes!("../assets/pawnio/SmbusPIIX4.bin");
static I801_MODULE: &[u8] = include_bytes!("../assets/pawnio/SmbusI801.bin");

const SMBUS_READ: u64 = 1;
const SMBUS_WRITE: u64 = 0;
const PROTO_QUICK: u64 = 0;
const PROTO_BYTE: u64 = 1;
const PROTO_BYTE_DATA: u64 = 2;
const PROTO_WORD_DATA: u64 = 3;
const PROTO_BLOCK_DATA: u64 = 5;

/// Never READ from this address: write-only RAM lighting controllers (e.g.
/// Patriot Viper Steel RGB) live here, and a read makes them hold the bus
/// clock low, hanging the whole SMBus until the PC restarts. (Seen on this
/// project's own hardware.) Writes and quick-writes are fine.
pub const NO_READ_ADDR: u8 = 0x77;

/// Addresses that must never be touched: SPD EEPROMs (timings!) and the
/// SPD write-protect / page-select range.
pub fn is_forbidden(addr: u8) -> bool {
    (0x30..=0x37).contains(&addr) || (0x50..=0x57).contains(&addr)
}

pub struct Smbus {
    io: PawnIo,
    mutex: GlobalMutex,
    /// Intel i801: a single bus, no port selection.
    i801: bool,
}

impl Smbus {
    pub fn open() -> Result<Self> {
        // Each module's load refuses chipsets that aren't its own (PCI vendor check).
        let (io, i801) = match PawnIo::open(PIIX4_MODULE, "RAM lighting") {
            Ok(io) => (io, false),
            Err(e) => (PawnIo::open(I801_MODULE, "RAM lighting").map_err(|_| e)?, true),
        };
        let mutex = GlobalMutex::new(r"Global\Access_SMBUS.HTP.Method")?;
        Ok(Self { io, mutex, i801 })
    }

    fn lock(&self) -> Result<MutexGuard<'_>> {
        self.mutex.lock(2000)
    }

    fn exec(&self, name: &str, input: &[u64], out: &mut [u64]) -> Result<usize> {
        self.io.exec(name, input, out)
    }

    fn xfer(&self, addr: u8, rw: u64, cmd: u8, proto: u64, data: &[u64], out: &mut [u64]) -> Result<()> {
        let _g = self.lock()?;
        self.xfer_locked(addr, rw, cmd, proto, data, out)
    }

    /// One transfer; the caller must hold the SMBus lock.
    fn xfer_locked(&self, addr: u8, rw: u64, cmd: u8, proto: u64, data: &[u64], out: &mut [u64]) -> Result<()> {
        if is_forbidden(addr) {
            bail!("refusing to access protected SMBus address 0x{addr:02X}");
        }
        let mut input = vec![addr as u64, rw, cmd as u64, proto];
        input.extend_from_slice(data);
        self.exec("ioctl_smbus_xfer", &input, out)
            .with_context(|| format!("SMBus 0x{addr:02X} cmd 0x{cmd:02X}"))?;
        Ok(())
    }

    /// Two byte-data writes back to back under one lock, so no other SMBus
    /// user can slip in between (some controllers take one update as a pair).
    /// The second write is only sent if the first succeeded.
    pub fn write_byte_data_pair(&self, addr: u8, first: (u8, u8), second: (u8, u8)) -> Result<()> {
        let _g = self.lock()?;
        self.xfer_locked(addr, SMBUS_WRITE, first.0, PROTO_BYTE_DATA, &[first.1 as u64], &mut [])?;
        self.xfer_locked(addr, SMBUS_WRITE, second.0, PROTO_BYTE_DATA, &[second.1 as u64], &mut [])
    }

    /// A word write then a byte-data write, under one lock (register-select
    /// protocols such as ENE: select, then write, with nobody in between).
    pub fn write_word_then_byte(&self, addr: u8, word: (u8, u16), byte: (u8, u8)) -> Result<()> {
        let _g = self.lock()?;
        self.xfer_locked(addr, SMBUS_WRITE, word.0, PROTO_WORD_DATA, &[word.1 as u64], &mut [])?;
        self.xfer_locked(addr, SMBUS_WRITE, byte.0, PROTO_BYTE_DATA, &[byte.1 as u64], &mut [])
    }

    /// A word write then a block write, under one lock (see above).
    pub fn write_word_then_block(&self, addr: u8, word: (u8, u16), block_cmd: u8, data: &[u8]) -> Result<()> {
        let words = block_words(data)?;
        let _g = self.lock()?;
        self.xfer_locked(addr, SMBUS_WRITE, word.0, PROTO_WORD_DATA, &[word.1 as u64], &mut [])?;
        self.xfer_locked(addr, SMBUS_WRITE, block_cmd, PROTO_BLOCK_DATA, &words, &mut [])
    }

    /// One block write (1..=32 bytes).
    pub fn write_block_data(&self, addr: u8, cmd: u8, data: &[u8]) -> Result<()> {
        let words = block_words(data)?;
        self.xfer(addr, SMBUS_WRITE, cmd, PROTO_BLOCK_DATA, &words, &mut [])
    }

    /// The SMBus controller's PCI subsystem vendor (the board maker, e.g. 0x1458 Gigabyte).
    pub fn pci_subsystem_vendor(&self) -> Option<u16> {
        let mut out = [0u64; 3];
        self.exec("ioctl_identity", &[], &mut out).ok()?;
        Some((out[2] >> 32) as u16)
    }

    /// Returns (controller name, I/O base).
    pub fn identity(&self) -> Result<(String, u64)> {
        let mut out = [0u64; 3];
        self.exec("ioctl_identity", &[], &mut out)?;
        let name: String = out[0].to_le_bytes().iter().take_while(|&&b| b != 0).map(|&b| b as char).collect();
        Ok((name, out[1]))
    }

    /// Select chipset SMBus port (0 = primary, 1 = aux). Returns the old port.
    /// Ports 2..4 are deliberately not allowed: other software expects port 0.
    /// Intel i801 has only port 0.
    pub fn select_port(&self, port: u8) -> Result<u8> {
        if self.i801 {
            if port != 0 {
                bail!("SMBus port {port} isn't available (Intel SMBus has one port)");
            }
            return Ok(0);
        }
        if port > 1 {
            bail!("only SMBus ports 0 and 1 are allowed");
        }
        let _g = self.lock()?;
        let mut out = [0u64; 1];
        self.exec("ioctl_piix4_port_sel", &[port as u64], &mut out)?;
        Ok(out[0] as u8)
    }

    /// SMBus quick command (write direction): does a device ACK this address?
    pub fn probe(&self, addr: u8) -> bool {
        self.xfer(addr, SMBUS_WRITE, 0, PROTO_QUICK, &[], &mut []).is_ok()
    }

    /// Read one byte of a RAM stick's SPD EEPROM (0x50..=0x57). Read-only:
    /// SPD reads are harmless (CPU-Z does them); only writes there, or to the
    /// page-select addresses 0x36/0x37, are dangerous, and those stay blocked.
    pub fn read_spd_byte(&self, addr: u8, offset: u8) -> Result<u8> {
        if !(0x50..=0x57).contains(&addr) {
            bail!("0x{addr:02X} is not an SPD address");
        }
        let input = [addr as u64, SMBUS_READ, offset as u64, PROTO_BYTE_DATA];
        let mut out = [0u64; 1];
        let _g = self.lock()?;
        self.exec("ioctl_smbus_xfer", &input, &mut out)
            .with_context(|| format!("SPD 0x{addr:02X} byte {offset}"))?;
        Ok(out[0] as u8)
    }

    /// Read bytes from page 1 of a DDR4 SPD (bytes 256..511: module maker
    /// and maker-specific data, which identifies RGB kits). Selects page 1
    /// with the standard set-page command (a one-byte write to 0x37, as CPU-Z
    /// and the vendor apps do), reads, and always selects page 0 again, all
    /// under one lock so no other SMBus user sees page 1. Read-only on the
    /// EEPROM itself.
    pub fn read_spd_page1(&self, addr: u8, offsets: &[u8]) -> Result<Vec<u8>> {
        if !(0x50..=0x57).contains(&addr) {
            bail!("0x{addr:02X} is not an SPD address");
        }
        let _g = self.lock()?;
        // The module wants a data word and an output slot for every transfer
        // except quick commands.
        let set_page = |page_addr: u8| {
            let mut out = [0u64; 1];
            self.exec("ioctl_smbus_xfer", &[page_addr as u64, SMBUS_WRITE, 0, PROTO_BYTE, 0], &mut out)
                .with_context(|| format!("SPD set page via 0x{page_addr:02X}"))
        };
        // Some EEPROMs switch pages without acknowledging, so whatever the
        // page command returned, page 0 is selected again before unlocking.
        let read = set_page(0x37).and_then(|_| {
            offsets
                .iter()
            .map(|&o| {
                let mut out = [0u64; 1];
                self.exec("ioctl_smbus_xfer", &[addr as u64, SMBUS_READ, o as u64, PROTO_BYTE_DATA], &mut out)
                    .map(|_| out[0] as u8)
                    .with_context(|| format!("SPD 0x{addr:02X} page 1 byte {o}"))
            })
            .collect::<Result<Vec<u8>>>()
        });
        let back = set_page(0x36).or_else(|_| set_page(0x36));
        let bytes = read?;
        back?;
        Ok(bytes)
    }

    pub fn read_byte_data(&self, addr: u8, cmd: u8) -> Result<u8> {
        if addr == NO_READ_ADDR {
            bail!("refusing to read SMBus 0x{addr:02X}: write-only RAM lighting controllers there hang the bus on reads");
        }
        let mut out = [0u64; 1];
        self.xfer(addr, SMBUS_READ, cmd, PROTO_BYTE_DATA, &[], &mut out)?;
        Ok(out[0] as u8)
    }


    pub fn write_word_data(&self, addr: u8, cmd: u8, val: u16) -> Result<()> {
        self.xfer(addr, SMBUS_WRITE, cmd, PROTO_WORD_DATA, &[val as u64], &mut [])
    }

}

/// The module's block data: length then bytes, packed into u64s.
fn block_words(data: &[u8]) -> Result<Vec<u64>> {
    if data.is_empty() || data.len() > 32 {
        bail!("SMBus block must be 1..=32 bytes");
    }
    let mut bytes = [0u8; 40];
    bytes[0] = data.len() as u8;
    bytes[1..=data.len()].copy_from_slice(data);
    Ok(bytes.chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect())
}

// PawnIo and GlobalMutex close their handles in their own Drop impls.
