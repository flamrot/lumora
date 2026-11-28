//! Motherboard fans on the Nuvoton NCT6797D Super I/O (MSI X570 boards),
//! through PawnIO's signed LpcIO module (needs admin). Reading uses only
//! config-mode entry/exit and the bank-select register. Fan *control*
//! (crate::fans) additionally writes each fan's mode and PWM command
//! registers, always saving the BIOS values first so they can be restored.
//!
//! Register facts as documented by LibreHardwareMonitor (independent code):
//! - config mode: write 0x87 twice to port 0x2E, exit with 0xAA
//! - chip id 0x20 = 0xD4, revision 0x21 = 0x51 (NCT6797D)
//! - hardware monitor = logical device 0x0B, base address at 0x60/0x61
//! - banked registers: index -> base+5, data at base+6, bank select 0x4E
//! - vendor id 0x804F/0x004F = 0x5CA3 (Nuvoton)
//! - 13-bit fan counters at 0x4B0.. (pairs); RPM = 1 350 000 / count
//! - current fan duty (0..255) at 0x001, 0x003, 0x011, 0x013, 0x015, 0xA09, 0xB09

use crate::pawnio::{GlobalMutex, PawnIo};
use anyhow::{bail, Result};

static LPCIO_MODULE: &[u8] = include_bytes!("../../assets/pawnio/LpcIO.bin");

const CHIP_ID: u8 = 0xD4;
const CHIP_REVISION: u8 = 0x51;
const HWM_LDN: u8 = 0x0B;
const FAN_COUNT: [u16; 7] = [0x4B0, 0x4B2, 0x4B4, 0x4B6, 0x4B8, 0x4BA, 0x4CC];
const FAN_DUTY: [u16; 7] = [0x001, 0x003, 0x011, 0x013, 0x015, 0xA09, 0xB09];
/// Per-fan control mode (0 = manual) and manual PWM command (0..255), as
/// documented by LibreHardwareMonitor for NCT6797D.
const FAN_MODE: [u16; 7] = [0x102, 0x202, 0x302, 0x802, 0x902, 0xA02, 0xB02];
const FAN_COMMAND: [u16; 7] = [0x109, 0x209, 0x309, 0x809, 0x909, 0xA09, 0xB09];
pub const FAN_HEADERS: usize = 7;

#[derive(Clone, Debug)]
pub struct Fan {
    pub index: usize,
    pub rpm: u32,
    /// Current PWM duty in percent, as set by the BIOS curve.
    pub duty: Option<u8>,
}

pub struct SuperIo {
    io: PawnIo,
    lock: GlobalMutex,
    base: u16,
}

impl SuperIo {
    pub fn open() -> Result<Self> {
        let io = PawnIo::open(LPCIO_MODULE, "fan sensors")?;
        let lock = GlobalMutex::new(r"Global\Access_ISABUS.HTP.Method")?;
        let mut me = Self { io, lock, base: 0 };
        me.base = me.find_hwm()?;
        let vendor = (me.read(0x804F)? as u16) << 8 | me.read(0x004F)? as u16;
        if vendor != 0x5CA3 {
            bail!("unexpected hardware-monitor vendor 0x{vendor:04X} (not Nuvoton)");
        }
        Ok(me)
    }

    fn outb(&self, port: u64, v: u8) -> Result<()> {
        self.io.exec("ioctl_pio_outb", &[port, v as u64], &mut [])?;
        Ok(())
    }

    fn inb(&self, port: u64) -> Result<u8> {
        let mut out = [0u64; 1];
        self.io.exec("ioctl_pio_inb", &[port], &mut out)?;
        Ok(out[0] as u8)
    }

    /// Find the chip on either Super I/O address (0x2E or 0x4E).
    fn find_hwm(&self) -> Result<u16> {
        let mut errors = Vec::new();
        for (slot, port) in [(0u64, 0x2Eu64), (1, 0x4E)] {
            match self.find_hwm_at(slot, port) {
                Ok(base) => return Ok(base),
                Err(e) => errors.push(format!("0x{port:02X}: {e:#}")),
            }
        }
        bail!("{}", errors.join("; "))
    }

    /// Enter config mode, check the chip, find the hardware-monitor base.
    fn find_hwm_at(&self, slot: u64, config_port: u64) -> Result<u16> {
        let _g = self.lock.lock(500)?;
        self.io.exec("ioctl_select_slot", &[slot], &mut [])?;
        self.outb(config_port, 0x87)?;
        self.outb(config_port, 0x87)?;
        let result = (|| -> Result<u16> {
            let mut o = [0u64; 1];
            self.io.exec("ioctl_superio_inb", &[0x20], &mut o)?;
            let id = o[0] as u8;
            self.io.exec("ioctl_superio_inb", &[0x21], &mut o)?;
            let rev = o[0] as u8;
            if id != CHIP_ID || rev != CHIP_REVISION {
                bail!("Super I/O 0x{id:02X}/0x{rev:02X} is not a supported Nuvoton NCT6797D");
            }
            self.io.exec("ioctl_superio_outb", &[0x07, HWM_LDN as u64], &mut [])?;
            self.io.exec("ioctl_superio_inw", &[0x60], &mut o)?;
            let base = (o[0] as u16) & 0xFFF8;
            if base == 0 {
                bail!("hardware monitor has no I/O base");
            }
            // Lets the module allow access to the hardware monitor's ports.
            self.io.exec("ioctl_find_bars", &[], &mut [])?;
            Ok(base)
        })();
        let _ = self.outb(config_port, 0xAA); // always leave config mode
        result
    }

    /// Read a banked hardware-monitor register (bank << 8 | index).
    fn read(&self, reg: u16) -> Result<u8> {
        // Short timeout: if another monitor holds the bus, skip this reading.
        let _g = self.lock.lock(100)?;
        let (addr, data) = (self.base as u64 + 5, self.base as u64 + 6);
        self.outb(addr, 0x4E)?;
        self.outb(data, (reg >> 8) as u8)?;
        self.outb(addr, (reg & 0xFF) as u8)?;
        self.inb(data)
    }

    /// Write a banked register; the caller holds the ISA-bus lock.
    fn write_locked(&self, reg: u16, val: u8) -> Result<()> {
        let (addr, data) = (self.base as u64 + 5, self.base as u64 + 6);
        self.outb(addr, 0x4E)?;
        self.outb(data, (reg >> 8) as u8)?;
        self.outb(addr, (reg & 0xFF) as u8)?;
        self.outb(data, val)
    }

    /// The fan's current BIOS settings: (mode, PWM command). Save these
    /// before taking control so they can be written back.
    pub fn read_control(&self, fan: usize) -> Result<(u8, u8)> {
        if fan >= FAN_HEADERS {
            bail!("no fan header {fan}");
        }
        Ok((self.read(FAN_MODE[fan])?, self.read(FAN_COMMAND[fan])?))
    }

    /// Put the fan in manual mode at `duty_pct` (callers enforce the floor).
    /// Both writes happen under one bus lock; if the duty write fails after
    /// the mode switch, the BIOS settings in `saved` are written back so the
    /// fan is never left in manual mode at an unknown duty.
    pub fn set_manual(&self, fan: usize, duty_pct: u8, saved: (u8, u8)) -> Result<()> {
        if fan >= FAN_HEADERS {
            bail!("no fan header {fan}");
        }
        let pwm = ((duty_pct.min(100) as u32 * 255 + 50) / 100) as u8;
        let _g = self.lock.lock(500)?;
        // Same order as LibreHardwareMonitor (mode, then duty), but under one
        // lock and rolled back if the duty write fails.
        self.write_locked(FAN_MODE[fan], 0)?;
        if let Err(e) = self.write_locked(FAN_COMMAND[fan], pwm) {
            let _ = self.write_locked(FAN_MODE[fan], saved.0);
            let _ = self.write_locked(FAN_COMMAND[fan], saved.1);
            return Err(e);
        }
        Ok(())
    }

    /// Hand the fan back to the BIOS by restoring its saved settings. Waits
    /// longer for the bus than readings do: a restore must not be skipped.
    pub fn restore(&self, fan: usize, saved: (u8, u8)) -> Result<()> {
        if fan >= FAN_HEADERS {
            bail!("no fan header {fan}");
        }
        let _g = self.lock.lock(2000)?;
        self.write_locked(FAN_MODE[fan], saved.0)?;
        self.write_locked(FAN_COMMAND[fan], saved.1)
    }

    pub fn fans(&self) -> Vec<Fan> {
        (0..FAN_COUNT.len())
            .filter_map(|i| {
                let hi = self.read(FAN_COUNT[i]).ok()?;
                let lo = self.read(FAN_COUNT[i] + 1).ok()?;
                let count = ((hi as u32) << 5) | (lo as u32 & 0x1F);
                // 0x1FFF (or 0) means stopped / not connected.
                let rpm = if count == 0 || count >= 0x1FFF { 0 } else { 1_350_000 / count };
                let duty = self.read(FAN_DUTY[i]).ok().map(|d| ((d as u32 * 100 + 127) / 255) as u8);
                Some(Fan { index: i, rpm, duty })
            })
            .collect()
    }
}
