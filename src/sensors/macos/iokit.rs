//! IOKit helpers for the macOS sensors: the AppleSMC user client
//! (temperatures and fan speeds, readable without root) and registry
//! properties (GPU statistics).
//!
//! The SMC key list is read once (about 10 ms); after that each reading is
//! one IOKit call per key.

use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use std::ffi::{c_char, c_void};
use std::ptr::NonNull;
use std::sync::OnceLock;

pub type IoObject = u32;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingService(main_port: u32, matching: *mut c_void) -> IoObject;
    fn IOServiceGetMatchingServices(main_port: u32, matching: *mut c_void, iter: *mut IoObject) -> i32;
    fn IOIteratorNext(iter: IoObject) -> IoObject;
    pub fn IOObjectRelease(obj: IoObject) -> i32;
    fn IOServiceOpen(service: IoObject, task: u32, kind: u32, connect: *mut IoObject) -> i32;
    fn IOConnectCallStructMethod(
        connect: IoObject,
        selector: u32,
        input: *const c_void,
        input_size: usize,
        output: *mut c_void,
        output_size: *mut usize,
    ) -> i32;
    fn IORegistryEntryCreateCFProperty(entry: IoObject, key: &CFString, allocator: *const c_void, options: u32) -> Option<NonNull<CFType>>;
}

/// The host port. Fetched once: every mach_host_self() call adds a port
/// reference, which would overflow after hours of sampling.
pub fn host() -> libc::mach_port_t {
    static HOST: OnceLock<libc::mach_port_t> = OnceLock::new();
    #[allow(deprecated)]
    *HOST.get_or_init(|| unsafe { libc::mach_host_self() })
}

/// Every registry entry of an IOKit class (caller releases each).
pub fn services(class: &std::ffi::CStr) -> Vec<IoObject> {
    let mut out = Vec::new();
    unsafe {
        let mut iter = 0;
        // IOServiceGetMatchingServices consumes the matching dictionary.
        if IOServiceGetMatchingServices(0, IOServiceMatching(class.as_ptr()), &mut iter) != 0 {
            return out;
        }
        loop {
            let s = IOIteratorNext(iter);
            if s == 0 {
                break;
            }
            out.push(s);
        }
        IOObjectRelease(iter);
    }
    out
}

/// A dictionary property of a registry entry.
pub fn dict_property(entry: IoObject, key: &str) -> Option<CFRetained<CFDictionary<CFString, CFType>>> {
    let raw = unsafe { IORegistryEntryCreateCFProperty(entry, &CFString::from_str(key), std::ptr::null(), 0) }?;
    let dict = unsafe { CFRetained::from_raw(raw) }.downcast::<CFDictionary>().ok()?;
    Some(unsafe { CFRetained::cast_unchecked(dict) })
}

/// A number in a CF dictionary.
pub fn number(dict: &CFDictionary<CFString, CFType>, key: &str) -> Option<f64> {
    dict.get(&CFString::from_str(key))?.downcast::<CFNumber>().ok()?.as_f64()
}

// --- AppleSMC ---

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Vers {
    major: u8,
    minor: u8,
    build: u8,
    reserved: u8,
    release: u16,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct PLimit {
    version: u16,
    length: u16,
    cpu: u32,
    gpu: u32,
    mem: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct KeyInfo {
    size: u32,
    kind: u32,
    attributes: u8,
}

/// The AppleSMC driver's SMCKeyData_t.
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct KeyData {
    key: u32,
    vers: Vers,
    plimit: PLimit,
    info: KeyInfo,
    result: u8,
    status: u8,
    data8: u8,
    data32: u32,
    bytes: [u8; 32],
}

const _: () = assert!(std::mem::size_of::<KeyData>() == 80);

const CMD_READ_BYTES: u8 = 5;
const CMD_READ_INDEX: u8 = 8;
const CMD_READ_KEYINFO: u8 = 9;

const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

/// An SMC key with its type and size, ready to read.
#[derive(Clone, Copy)]
pub struct Key {
    key: u32,
    info: KeyInfo,
}

struct Smc {
    conn: IoObject,
    /// CPU (Apple silicon Tp*/Te*, Intel TC0*) and GPU (Tg*, TG0*) sensors.
    cpu: Vec<Key>,
    gpu: Vec<Key>,
    /// Per fan: current speed (F<n>Ac) and maximum (F<n>Mx).
    fans: Vec<(Key, Option<Key>)>,
}

fn call(conn: IoObject, input: &KeyData) -> Option<KeyData> {
    let mut out = KeyData::default();
    let mut size = std::mem::size_of::<KeyData>();
    let r = unsafe {
        IOConnectCallStructMethod(
            conn,
            2, // kSMCHandleYPCEvent
            (input as *const KeyData).cast(),
            size,
            (&mut out as *mut KeyData).cast(),
            &mut size,
        )
    };
    (r == 0 && out.result == 0).then_some(out)
}

fn key_info(conn: IoObject, key: u32) -> Option<Key> {
    let out = call(conn, &KeyData { key, data8: CMD_READ_KEYINFO, ..Default::default() })?;
    Some(Key { key, info: out.info })
}

fn read(conn: IoObject, k: Key) -> Option<f32> {
    let out = call(conn, &KeyData { key: k.key, info: KeyInfo { size: k.info.size, ..Default::default() }, data8: CMD_READ_BYTES, ..Default::default() })?;
    let b = out.bytes;
    match &k.info.kind.to_be_bytes() {
        // Apple silicon: native-endian f32.
        b"flt " => Some(f32::from_ne_bytes([b[0], b[1], b[2], b[3]])),
        // Intel: signed 7.8 and unsigned 14.2 fixed point, big-endian.
        b"sp78" => Some(i16::from_be_bytes([b[0], b[1]]) as f32 / 256.0),
        b"fpe2" => Some(u16::from_be_bytes([b[0], b[1]]) as f32 / 4.0),
        b"ui8 " => Some(b[0] as f32),
        _ => None,
    }
}

fn open() -> Option<Smc> {
    let conn = unsafe {
        let service = IOServiceGetMatchingService(0, IOServiceMatching(c"AppleSMC".as_ptr()));
        if service == 0 {
            return None;
        }
        let mut conn = 0;
        #[allow(deprecated)]
        let r = IOServiceOpen(service, libc::mach_task_self(), 0, &mut conn);
        IOObjectRelease(service);
        if r != 0 {
            return None;
        }
        conn
    };
    let count = key_info(conn, fourcc(b"#KEY")).and_then(|k| read_u32(conn, k)).unwrap_or(0);
    let (mut cpu, mut gpu) = (Vec::new(), Vec::new());
    for i in 0..count {
        let Some(out) = call(conn, &KeyData { data8: CMD_READ_INDEX, data32: i, ..Default::default() }) else { continue };
        let name = out.key.to_be_bytes();
        let list = match &name {
            [b'T', b'p' | b'e', ..] | [b'T', b'C', b'0', _] => &mut cpu,
            [b'T', b'g', ..] | [b'T', b'G', b'0', _] => &mut gpu,
            _ => continue,
        };
        let Some(k) = key_info(conn, out.key) else { continue };
        // Only real temperatures; Apple silicon also has Tg*/Tp* keys of other types.
        if matches!(&k.info.kind.to_be_bytes(), b"flt " | b"sp78") {
            list.push(k);
        }
    }
    // Each read costs about 0.1 ms, and the GPU's many sensors read within
    // a fraction of a degree of each other.
    gpu.truncate(4);
    let fan_count = key_info(conn, fourcc(b"FNum")).and_then(|k| read(conn, k)).unwrap_or(0.0) as u8;
    let fans = (0..fan_count.min(10))
        .filter_map(|i| {
            let d = b'0' + i;
            let speed = key_info(conn, fourcc(&[b'F', d, b'A', b'c']))?;
            Some((speed, key_info(conn, fourcc(&[b'F', d, b'M', b'x']))))
        })
        .collect();
    Some(Smc { conn, cpu, gpu, fans })
}

fn read_u32(conn: IoObject, k: Key) -> Option<u32> {
    let out = call(conn, &KeyData { key: k.key, info: KeyInfo { size: k.info.size, ..Default::default() }, data8: CMD_READ_BYTES, ..Default::default() })?;
    Some(u32::from_be_bytes([out.bytes[0], out.bytes[1], out.bytes[2], out.bytes[3]]))
}

fn smc() -> Option<&'static Smc> {
    // The connection stays open for the life of the process.
    static SMC: OnceLock<Option<Smc>> = OnceLock::new();
    SMC.get_or_init(open).as_ref()
}

/// The hottest of these sensors (°C); unused sensors read 0.
fn hottest(keys: &[Key]) -> Option<f32> {
    let s = smc()?;
    keys.iter().filter_map(|k| read(s.conn, *k)).filter(|t| (5.0..130.0).contains(t)).reduce(f32::max)
}

/// CPU temperature: the average of the core sensors, as Mac monitoring apps
/// show it. The hottest single sensor jumps around and reads 5-10 °C higher.
pub fn cpu_temp() -> Option<f32> {
    let s = smc()?;
    let temps: Vec<f32> = s.cpu.iter().filter_map(|k| read(s.conn, *k)).filter(|t| (5.0..130.0).contains(t)).collect();
    (!temps.is_empty()).then(|| temps.iter().sum::<f32>() / temps.len() as f32)
}

/// GPU temperature: the hottest GPU sensor.
pub fn gpu_temp() -> Option<f32> {
    hottest(&smc()?.gpu)
}

/// Fan speeds: (rpm, % of the fan's maximum). Empty on Macs without fans.
pub fn fans() -> Vec<(u32, Option<u8>)> {
    let Some(s) = smc() else { return Vec::new() };
    s.fans
        .iter()
        .map(|(speed, max)| {
            let rpm = read(s.conn, *speed).unwrap_or(0.0).max(0.0);
            let max = max.and_then(|m| read(s.conn, m)).filter(|m| *m > 0.0);
            (rpm as u32, max.map(|m| (rpm / m * 100.0).round().min(100.0) as u8))
        })
        .collect()
}
