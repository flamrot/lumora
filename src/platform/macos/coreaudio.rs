//! The small part of Core Audio that audio.rs uses: object properties,
//! process taps (macOS 14.2+) and private aggregate devices. Raw FFI: the
//! C API is a handful of functions.

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::msg_send;
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSUUID};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

pub type ObjectId = u32;
pub const SYSTEM: ObjectId = 1;

const fn code(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

pub const GLOBAL: u32 = code(b"glob");
pub const INPUT: u32 = code(b"inpt");
pub const OUTPUT: u32 = code(b"outp");

pub const DEVICES: u32 = code(b"dev#");
pub const DEFAULT_OUTPUT: u32 = code(b"dOut");
pub const DEFAULT_INPUT: u32 = code(b"dIn ");
pub const PROCESSES: u32 = code(b"prs#");
pub const NAME: u32 = code(b"lnam");
pub const UID: u32 = code(b"uid ");
pub const HIDDEN: u32 = code(b"hidn");
pub const STREAMS: u32 = code(b"stm#");
pub const STREAM_LAYOUT: u32 = code(b"slay");
pub const VOLUME: u32 = code(b"volm");
pub const MUTE: u32 = code(b"mute");
pub const PROCESS_PID: u32 = code(b"ppid");
pub const PROCESS_BUNDLE: u32 = code(b"pbid");
pub const PROCESS_OUTPUT: u32 = code(b"piro");
pub const PROCESS_INPUT: u32 = code(b"piri");

/// Our private aggregate devices; they are hidden from the device lists.
pub const AGGREGATE_PREFIX: &str = "app.lumora.tap.";

#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Buffer {
    channels: u32,
    bytes: u32,
    data: *mut c_void,
}

#[repr(C)]
struct BufferList {
    count: u32,
    buffers: [Buffer; 1],
}

type IoProc = unsafe extern "C" fn(
    ObjectId,
    *const c_void,
    *const BufferList,
    *const c_void,
    *mut BufferList,
    *const c_void,
    *mut c_void,
) -> i32;
type IoProcId = *mut c_void;

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectHasProperty(id: ObjectId, addr: *const Address) -> u8;
    fn AudioObjectIsPropertySettable(id: ObjectId, addr: *const Address, out: *mut u8) -> i32;
    fn AudioObjectGetPropertyDataSize(id: ObjectId, addr: *const Address, qsize: u32, q: *const c_void, out: *mut u32) -> i32;
    fn AudioObjectGetPropertyData(id: ObjectId, addr: *const Address, qsize: u32, q: *const c_void, size: *mut u32, out: *mut c_void) -> i32;
    fn AudioObjectSetPropertyData(id: ObjectId, addr: *const Address, qsize: u32, q: *const c_void, size: u32, data: *const c_void) -> i32;
    fn AudioHardwareCreateAggregateDevice(desc: *const c_void, out: *mut ObjectId) -> i32;
    fn AudioHardwareDestroyAggregateDevice(id: ObjectId) -> i32;
    fn AudioDeviceCreateIOProcID(dev: ObjectId, f: IoProc, client: *mut c_void, out: *mut IoProcId) -> i32;
    fn AudioDeviceDestroyIOProcID(dev: ObjectId, id: IoProcId) -> i32;
    fn AudioDeviceStart(dev: ObjectId, id: IoProcId) -> i32;
    fn AudioDeviceStop(dev: ObjectId, id: IoProcId) -> i32;
}

type CreateTap = unsafe extern "C" fn(*const AnyObject, *mut ObjectId) -> i32;
type DestroyTap = unsafe extern "C" fn(ObjectId) -> i32;

/// The process-tap functions exist from macOS 14.2. Looked up at run time
/// (CoreAudio is already loaded), so Lumora still starts on older systems.
fn tap_fns() -> Option<(CreateTap, DestroyTap)> {
    static FNS: std::sync::OnceLock<Option<(CreateTap, DestroyTap)>> = std::sync::OnceLock::new();
    *FNS.get_or_init(|| unsafe {
        let create = libc::dlsym(libc::RTLD_DEFAULT, c"AudioHardwareCreateProcessTap".as_ptr());
        let destroy = libc::dlsym(libc::RTLD_DEFAULT, c"AudioHardwareDestroyProcessTap".as_ptr());
        (!create.is_null() && !destroy.is_null()).then(|| {
            (std::mem::transmute::<*mut c_void, CreateTap>(create), std::mem::transmute::<*mut c_void, DestroyTap>(destroy))
        })
    })
}

fn addr(selector: u32, scope: u32, element: u32) -> Address {
    Address { selector, scope, element }
}

pub fn has(id: ObjectId, selector: u32, scope: u32, element: u32) -> bool {
    unsafe { AudioObjectHasProperty(id, &addr(selector, scope, element)) != 0 }
}

pub fn settable(id: ObjectId, selector: u32, scope: u32, element: u32) -> bool {
    let mut out = 0u8;
    has(id, selector, scope, element)
        && unsafe { AudioObjectIsPropertySettable(id, &addr(selector, scope, element), &mut out) } == 0
        && out != 0
}

pub fn get<T: Copy + Default>(id: ObjectId, selector: u32, scope: u32, element: u32) -> Option<T> {
    let mut v = T::default();
    let mut size = size_of::<T>() as u32;
    let st = unsafe {
        AudioObjectGetPropertyData(id, &addr(selector, scope, element), 0, std::ptr::null(), &mut size, (&raw mut v).cast())
    };
    (st == 0 && size as usize == size_of::<T>()).then_some(v)
}

pub fn set<T: Copy>(id: ObjectId, selector: u32, scope: u32, element: u32, v: T) -> bool {
    let st = unsafe {
        AudioObjectSetPropertyData(id, &addr(selector, scope, element), 0, std::ptr::null(), size_of::<T>() as u32, (&raw const v).cast())
    };
    st == 0
}

/// A variable-size property as raw bytes (u32-aligned).
fn get_raw(id: ObjectId, selector: u32, scope: u32) -> Vec<u32> {
    let a = addr(selector, scope, 0);
    let mut size = 0u32;
    if unsafe { AudioObjectGetPropertyDataSize(id, &a, 0, std::ptr::null(), &mut size) } != 0 || size == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u32; (size as usize).div_ceil(4)];
    if unsafe { AudioObjectGetPropertyData(id, &a, 0, std::ptr::null(), &mut size, buf.as_mut_ptr().cast()) } != 0 {
        return Vec::new();
    }
    buf.truncate(size as usize / 4);
    buf
}

/// A list of object ids (devices, processes, streams).
pub fn ids(id: ObjectId, selector: u32, scope: u32) -> Vec<ObjectId> {
    get_raw(id, selector, scope)
}

pub fn string(id: ObjectId, selector: u32) -> Option<String> {
    let p: usize = get(id, selector, GLOBAL, 0)?;
    // A CFString we own (toll-free bridged to NSString).
    let s = unsafe { Retained::from_raw(p as *mut NSString)? };
    Some(s.to_string())
}

/// Channels of a device in a scope (from its stream layout).
pub fn channels(dev: ObjectId, scope: u32) -> u32 {
    let raw = get_raw(dev, STREAM_LAYOUT, scope);
    // AudioBufferList: count, pad, then {channels, bytes, data(2 words)} each.
    let n = raw.first().copied().unwrap_or(0) as usize;
    (0..n).filter_map(|i| raw.get(2 + i * 4)).sum()
}

/// Main element if it has the property, else the channels that do.
fn elements(dev: ObjectId, selector: u32, scope: u32) -> Vec<u32> {
    if has(dev, selector, scope, 0) {
        return vec![0];
    }
    (1..=channels(dev, scope)).filter(|&c| has(dev, selector, scope, c)).collect()
}

/// Volume 0..1 (main element or channel average).
pub fn volume(dev: ObjectId, scope: u32) -> Option<f32> {
    let v: Vec<f32> = elements(dev, VOLUME, scope).into_iter().filter_map(|e| get(dev, VOLUME, scope, e)).collect();
    (!v.is_empty()).then(|| v.iter().sum::<f32>() / v.len() as f32)
}

pub fn set_volume(dev: ObjectId, scope: u32, v: f32) -> bool {
    let els: Vec<u32> = elements(dev, VOLUME, scope).into_iter().filter(|&e| settable(dev, VOLUME, scope, e)).collect();
    !els.is_empty() && els.into_iter().all(|e| set(dev, VOLUME, scope, e, v.clamp(0.0, 1.0)))
}

pub fn mute(dev: ObjectId, scope: u32) -> Option<bool> {
    let els = elements(dev, MUTE, scope);
    (!els.is_empty()).then(|| els.into_iter().all(|e| get::<u32>(dev, MUTE, scope, e) == Some(1)))
}

/// False if the device has no settable mute.
pub fn set_mute(dev: ObjectId, scope: u32, muted: bool) -> bool {
    let els: Vec<u32> = elements(dev, MUTE, scope).into_iter().filter(|&e| settable(dev, MUTE, scope, e)).collect();
    !els.is_empty() && els.into_iter().all(|e| set(dev, MUTE, scope, e, muted as u32))
}

/// "System Audio Recording" permission: Some(true) granted, Some(false)
/// denied, None not asked yet (or unknown). Uses TCC's preflight check, the
/// only way to ask without triggering the prompt.
pub fn capture_permission() -> Option<bool> {
    type Preflight = unsafe extern "C" fn(*const c_void, *const c_void) -> i32;
    static FN: std::sync::OnceLock<Option<Preflight>> = std::sync::OnceLock::new();
    let f = (*FN.get_or_init(|| unsafe {
        let lib = libc::dlopen(c"/System/Library/PrivateFrameworks/TCC.framework/TCC".as_ptr(), libc::RTLD_LAZY);
        let sym = if lib.is_null() { std::ptr::null_mut() } else { libc::dlsym(lib, c"TCCAccessPreflight".as_ptr()) };
        (!sym.is_null()).then(|| std::mem::transmute::<*mut c_void, Preflight>(sym))
    }))?;
    let service = NSString::from_str("kTCCServiceAudioCapture");
    match unsafe { f(Retained::as_ptr(&service).cast(), std::ptr::null()) } {
        0 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

/// Shared with the real-time IOProc: only atomics.
pub struct TapState {
    /// f32 bits: what the tapped sound is scaled by (0 = silence).
    pub gain: AtomicU32,
    /// f32 bits: highest sample since the last read.
    pub peak: AtomicU32,
}

impl TapState {
    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.peak.swap(0, Ordering::Relaxed))
    }
}

/// A process tap on some processes, played to an output device through a
/// private aggregate device (both vanish with our process at the latest).
pub struct Tap {
    tap: ObjectId,
    agg: ObjectId,
    io: IoProcId,
    pub state: Box<TapState>,
}

// The ids are plain numbers; the HAL objects may be used from any thread.
unsafe impl Send for Tap {}

impl Tap {
    /// `muting`: the processes go silent except through this tap, so `gain`
    /// sets their volume. Otherwise the tap only measures the level.
    pub fn new(processes: &[ObjectId], muting: bool, gain: f32, output_uid: &str) -> Result<Tap, String> {
        let mut t = Tap {
            tap: 0,
            agg: 0,
            io: std::ptr::null_mut(),
            state: Box::new(TapState { gain: AtomicU32::new(gain.to_bits()), peak: AtomicU32::new(0) }),
        };
        unsafe {
            let cls = AnyClass::get(c"CATapDescription").ok_or("process taps need macOS 14.2 or later")?;
            let nums: Vec<Retained<NSNumber>> = processes.iter().map(|&p| NSNumber::new_u32(p)).collect();
            let list = NSArray::from_retained_slice(&nums);
            let alloc: Allocated<AnyObject> = msg_send![cls, alloc];
            let desc: Option<Retained<AnyObject>> = msg_send![alloc, initStereoMixdownOfProcesses: &*list];
            let desc = desc.ok_or("couldn't describe the tap")?;
            let _: () = msg_send![&*desc, setName: &*NSString::from_str("Lumora app volume")];
            let _: () = msg_send![&*desc, setPrivate: Bool::YES];
            // CATapMutedWhenTapped / CATapUnmuted
            let _: () = msg_send![&*desc, setMuteBehavior: if muting { 2isize } else { 0isize }];
            let (create_tap, _) = tap_fns().ok_or("per-app audio needs macOS 14.2 or later")?;
            check(create_tap(Retained::as_ptr(&desc), &mut t.tap), "create the tap")?;
            let uuid: Retained<NSUUID> = msg_send![&*desc, UUID];
            let tap_uid = uuid.UUIDString();

            let s = NSString::from_str;
            let sub = NSDictionary::<NSString, AnyObject>::from_slices(&[&*s("uid")], &[&*s(output_uid)]);
            let tap = NSDictionary::<NSString, AnyObject>::from_slices(
                &[&*s("uid"), &*s("drift")],
                &[&*tap_uid, &*NSNumber::new_bool(true)],
            );
            let agg_uid = s(&format!("{AGGREGATE_PREFIX}{}", tap_uid));
            let desc = NSDictionary::<NSString, AnyObject>::from_slices(
                &[&*s("uid"), &*s("name"), &*s("private"), &*s("stacked"), &*s("tapautostart"), &*s("master"), &*s("subdevices"), &*s("taps")],
                &[
                    &*agg_uid,
                    &*s("Lumora app volume"),
                    &*NSNumber::new_bool(true),
                    &*NSNumber::new_bool(false),
                    &*NSNumber::new_bool(true),
                    &*s(output_uid),
                    &*NSArray::from_retained_slice(&[sub]),
                    &*NSArray::from_retained_slice(&[tap]),
                ],
            );
            check(AudioHardwareCreateAggregateDevice(Retained::as_ptr(&desc).cast(), &mut t.agg), "create the aggregate device")?;
            let client = (&raw const *t.state) as *mut c_void;
            check(AudioDeviceCreateIOProcID(t.agg, io_proc, client, &mut t.io), "add the audio callback")?;
            check(AudioDeviceStart(t.agg, t.io), "start the audio callback")?;
        }
        Ok(t)
    }
}

fn check(status: i32, what: &str) -> Result<(), String> {
    (status == 0).then_some(()).ok_or_else(|| format!("couldn't {what} (OSStatus {status})"))
}

impl Drop for Tap {
    fn drop(&mut self) {
        unsafe {
            if !self.io.is_null() {
                AudioDeviceStop(self.agg, self.io);
                AudioDeviceDestroyIOProcID(self.agg, self.io);
            }
            if self.agg != 0 {
                AudioHardwareDestroyAggregateDevice(self.agg);
            }
            if let (true, Some((_, destroy_tap))) = (self.tap != 0, tap_fns()) {
                destroy_tap(self.tap);
            }
        }
    }
}

fn f32s<'a>(b: &Buffer) -> &'a mut [f32] {
    if b.data.is_null() {
        return &mut [];
    }
    unsafe { std::slice::from_raw_parts_mut(b.data.cast(), b.bytes as usize / 4) }
}

/// Real-time thread: no locks, no allocation. The tap is the aggregate's
/// last input stream (after any inputs of the output device).
unsafe extern "C" fn io_proc(
    _dev: ObjectId,
    _now: *const c_void,
    input: *const BufferList,
    _in_time: *const c_void,
    output: *mut BufferList,
    _out_time: *const c_void,
    client: *mut c_void,
) -> i32 {
    let st = &*(client as *const TapState);
    let gain = f32::from_bits(st.gain.load(Ordering::Relaxed));
    let ins: &[Buffer] = match input.as_ref() {
        Some(l) if l.count > 0 => std::slice::from_raw_parts(l.buffers.as_ptr(), l.count as usize),
        _ => &[],
    };
    let (src, src_ch) = match ins.last() {
        Some(b) if b.channels > 0 => (f32s(b), b.channels as usize),
        _ => (&mut [][..], 1),
    };
    let peak = src.iter().fold(0f32, |m, s| m.max(s.abs()));
    st.peak.fetch_max(peak.to_bits(), Ordering::Relaxed);
    let Some(out) = output.as_mut() else { return 0 };
    let outs = std::slice::from_raw_parts_mut(out.buffers.as_mut_ptr(), out.count as usize);
    for (i, b) in outs.iter().enumerate() {
        let dst = f32s(b);
        dst.fill(0.0);
        let ch = b.channels as usize;
        if i > 0 || ch == 0 || gain == 0.0 {
            continue;
        }
        let frames = (dst.len() / ch).min(src.len() / src_ch);
        for f in 0..frames {
            let s = &src[f * src_ch..(f + 1) * src_ch];
            let d = &mut dst[f * ch..(f + 1) * ch];
            if ch == 1 {
                d[0] = gain * s.iter().sum::<f32>() / src_ch as f32;
            } else {
                for (c, v) in d.iter_mut().enumerate() {
                    *v = gain * s[c % src_ch];
                }
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The callback scales the tap by the gain, records the peak and
    /// mixes stereo down for a mono output.
    #[test]
    fn io_proc_scales_and_meters() {
        let mut src = [0.5f32, -0.25, 0.1, 0.3];
        let mut dst = [9.0f32; 2];
        let input = BufferList { count: 1, buffers: [Buffer { channels: 2, bytes: 16, data: src.as_mut_ptr().cast() }] };
        let mut output = BufferList { count: 1, buffers: [Buffer { channels: 1, bytes: 8, data: dst.as_mut_ptr().cast() }] };
        let st = TapState { gain: AtomicU32::new(0.5f32.to_bits()), peak: AtomicU32::new(0) };
        let r = unsafe {
            io_proc(0, std::ptr::null(), &input, std::ptr::null(), &mut output, std::ptr::null(), (&raw const st) as *mut c_void)
        };
        assert_eq!(r, 0);
        assert_eq!(dst, [0.0625, 0.1]);
        assert_eq!(st.take_peak(), 0.5);
        assert_eq!(st.take_peak(), 0.0);
    }
}
