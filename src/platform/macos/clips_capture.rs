//! Screen and sound capture for clips (ScreenCaptureKit) and the video
//! encoder (VideoToolbox, on the media engine).
//!
//! ScreenCaptureKit only sends a frame when the screen changes; the session
//! keeps the newest one and encodes it at a steady frame rate. Sound comes as
//! float PCM and is turned into 16-bit stereo at 48 kHz for the buffer.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, sel, AllocAnyThread, DefinedClass};
use objc2_core_foundation::{CFBoolean, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    kCMSampleAttachmentKey_NotSync, kCMTimeInvalid, CMAudioFormatDescriptionGetStreamBasicDescription, CMBlockBuffer, CMClock,
    CMFormatDescription, CMSampleBuffer, CMTime,
};
use objc2_core_video::CVImageBuffer;
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCRunningApplication, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamOutput,
    SCStreamOutputType, SCWindow,
};
use objc2_video_toolbox::{
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate, kVTCompressionPropertyKey_ExpectedFrameRate,
    kVTCompressionPropertyKey_MaxKeyFrameInterval, kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, kVTCompressionPropertyKey_ProfileLevel,
    kVTCompressionPropertyKey_RealTime, kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, kVTProfileLevel_H264_High_AutoLevel,
    kVTProfileLevel_HEVC_Main_AutoLevel, VTCompressionSession, VTEncodeInfoFlags, VTSessionCopyProperty, VTSessionSetProperty,
};

use super::ring::Ring;
use super::{lock, Packet, HNS};
use crate::clips_types::{ClipsConfig, SoundSource};

/// Sound in the buffer: 16-bit stereo at this rate.
pub const RATE: i64 = 48_000;

/// Moves an Objective-C/CoreFoundation object to another thread. Only used
/// for objects Apple documents as thread-safe (immutable CoreMedia objects,
/// pixel buffers handed from capture to encoder).
struct Sendable<T>(T);
unsafe impl<T> Send for Sendable<T> {}

/// The encoded video's format, needed to write the MP4.
#[derive(Clone)]
pub struct Format(pub CFRetained<CMFormatDescription>);
// CoreMedia format descriptions are immutable.
unsafe impl Send for Format {}
unsafe impl Sync for Format {}

/// Has the user allowed screen recording? (Never shows a prompt.)
pub fn screen_access() -> bool {
    objc2_core_graphics::CGPreflightScreenCaptureAccess()
}

/// Shows the system's Screen Recording prompt (once per app).
pub fn request_screen_access() {
    let _ = objc2_core_graphics::CGRequestScreenCaptureAccess();
}

fn ns_text(e: &NSError) -> String {
    e.localizedDescription().to_string()
}

// ---------------------------------------------------------------- capture

struct Shared {
    /// The newest picture from the screen.
    frame: Mutex<Option<Sendable<CFRetained<CVImageBuffer>>>>,
    mixer: Mutex<Mixer>,
    stopped: Mutex<Option<String>>,
    ring: Arc<Mutex<Ring>>,
    /// Host clock (seconds) at the session start: time 0 in the buffer.
    t0: f64,
}

struct OutputIvars {
    shared: Arc<Shared>,
    /// Use this stream's frames (false: a sound-only stream).
    video: bool,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "LumoraClipsOutput"]
    #[ivars = OutputIvars]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            on_sample(self.ivars(), sample, kind);
        }
    }

    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            *lock(&self.ivars().shared.stopped) = Some(ns_text(error));
        }
    }
);

impl Output {
    fn new(shared: Arc<Shared>, video: bool) -> Retained<Self> {
        let this = Self::alloc().set_ivars(OutputIvars { shared, video });
        unsafe { msg_send![super(this), init] }
    }
}

fn on_sample(iv: &OutputIvars, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
    let sh = &iv.shared;
    if kind == SCStreamOutputType::Screen {
        // Frames without a picture: the screen didn't change.
        if let Some(img) = iv.video.then(|| unsafe { sample.image_buffer() }).flatten() {
            *lock(&sh.frame) = Some(Sendable(img));
        }
        return;
    }
    let Some(pcm) = pcm_of(sample) else { return };
    let pts = unsafe { sample.presentation_time_stamp().seconds() };
    let time = ((pts - sh.t0) * HNS as f64) as i64;
    let packets = lock(&sh.mixer).add(kind == SCStreamOutputType::Microphone, pcm, time);
    if packets.is_empty() {
        return;
    }
    let mut ring = lock(&sh.ring);
    for p in &packets {
        if let Err(e) = ring.push(p) {
            crate::log::line(&format!("clips: buffer write failed: {e}"));
        }
    }
}

/// ScreenCaptureKit streams: the display (with system sound and the mic),
/// plus a sound-only stream when only one app's sound is wanted.
pub struct Capture {
    streams: Vec<Retained<SCStream>>,
    _outputs: Vec<Retained<Output>>,
    _queue: DispatchRetained<DispatchQueue>,
    shared: Arc<Shared>,
    stopped: AtomicBool,
    pub width: u32,
    pub height: u32,
    /// Time 0 of the buffer.
    pub start: Instant,
}

impl Capture {
    pub fn start(cfg: &ClipsConfig, ring: Arc<Mutex<Ring>>) -> Result<Self> {
        let content = shareable()?;
        let display = pick_display(&content).ok_or_else(|| anyhow!("no display found"))?;
        let no_windows = NSArray::<SCWindow>::new();
        let filter = unsafe { SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), &display, &no_windows) };
        // Display sizes are in points; capture the real pixels (Retina). The
        // display mode's pixel width gives the scale on macOS 13 too
        // (SCShareableContent.infoForFilter needs 14).
        let points = unsafe { display.width() }.max(1) as f64;
        let mode = objc2_core_graphics::CGDisplayCopyDisplayMode(unsafe { display.displayID() });
        let scale = (objc2_core_graphics::CGDisplayMode::pixel_width(mode.as_deref()) as f64 / points).clamp(1.0, 4.0);
        let (pw, ph) = unsafe { ((display.width() as f64 * scale).round() as u32, (display.height() as f64 * scale).round() as u32) };
        let (w, h) = cfg.output_size(pw, ph);
        if w < 16 || h < 16 {
            bail!("the display reports no size");
        }

        let app_sound = if cfg.game_audio { sound_apps(&content, &cfg.sound) } else { None };
        let system_on_main = cfg.game_audio && app_sound.is_none();
        let conf = unsafe { SCStreamConfiguration::new() };
        let mic = cfg.mic && conf.respondsToSelector(sel!(setCaptureMicrophone:));
        if cfg.mic && !mic {
            crate::log::line("clips: recording the mic needs macOS 15");
        }
        let app_stream = app_sound.as_ref().is_some_and(|a| !a.is_empty());
        if app_sound.as_ref().is_some_and(|a| a.is_empty()) {
            crate::log::line(&format!("clips: {:?} isn't running, no sound recorded", cfg.sound));
        }
        let shared = Arc::new(Shared {
            frame: Mutex::new(None),
            mixer: Mutex::new(Mixer::new(mic && (system_on_main || app_stream))),
            stopped: Mutex::new(None),
            ring,
            t0: unsafe { CMClock::host_time_clock().time().seconds() },
        });
        let start = Instant::now();
        let queue = DispatchQueue::new("lumora.clips", None);

        unsafe {
            conf.setWidth(w as usize);
            conf.setHeight(h as usize);
            conf.setMinimumFrameInterval(CMTime::new(1, cfg.fps as i32));
            conf.setPixelFormat(u32::from_be_bytes(*b"420v"));
            conf.setShowsCursor(true);
            conf.setQueueDepth(6);
            conf.setCapturesAudio(system_on_main);
            conf.setSampleRate(RATE as isize);
            conf.setChannelCount(2);
            conf.setExcludesCurrentProcessAudio(true);
            if mic {
                conf.setCaptureMicrophone(true);
                if let Some(id) = cfg.mic_device.as_deref().filter(|d| !d.is_empty()) {
                    conf.setMicrophoneCaptureDeviceID(Some(&NSString::from_str(id)));
                }
            }
        }
        let mut cap = Capture {
            streams: Vec::new(),
            _outputs: Vec::new(),
            _queue: queue,
            shared: shared.clone(),
            stopped: AtomicBool::new(false),
            width: w,
            height: h,
            start,
        };
        let mut kinds = vec![SCStreamOutputType::Screen];
        if system_on_main {
            kinds.push(SCStreamOutputType::Audio);
        }
        if mic {
            kinds.push(SCStreamOutputType::Microphone);
        }
        cap.add_stream(&filter, &conf, Output::new(shared.clone(), true), &kinds)?;

        if let Some(apps) = app_sound.filter(|a| !a.is_empty()) {
            // Sound of these apps only: a second stream with a tiny picture.
            let filter = unsafe {
                SCContentFilter::initWithDisplay_includingApplications_exceptingWindows(
                    SCContentFilter::alloc(),
                    &display,
                    &NSArray::from_retained_slice(&apps),
                    &no_windows,
                )
            };
            let conf = unsafe { SCStreamConfiguration::new() };
            unsafe {
                conf.setWidth(2);
                conf.setHeight(2);
                conf.setMinimumFrameInterval(CMTime::new(1, 1));
                conf.setCapturesAudio(true);
                conf.setSampleRate(RATE as isize);
                conf.setChannelCount(2);
                conf.setExcludesCurrentProcessAudio(true);
            }
            let kinds = [SCStreamOutputType::Screen, SCStreamOutputType::Audio];
            cap.add_stream(&filter, &conf, Output::new(shared, false), &kinds)?;
        }
        for s in &cap.streams {
            start_stream(s)?;
        }
        Ok(cap)
    }

    fn add_stream(&mut self, filter: &SCContentFilter, conf: &SCStreamConfiguration, out: Retained<Output>, kinds: &[SCStreamOutputType]) -> Result<()> {
        let delegate = ProtocolObject::from_ref(&*out);
        let stream = unsafe { SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), filter, conf, Some(delegate)) };
        for k in kinds {
            unsafe { stream.addStreamOutput_type_sampleHandlerQueue_error(ProtocolObject::from_ref(&*out), *k, Some(&self._queue)) }.map_err(|e| anyhow!(ns_text(&e)))?;
        }
        self.streams.push(stream);
        self._outputs.push(out);
        Ok(())
    }

    /// The newest screen picture (None until the first frame arrives).
    pub fn latest(&self) -> Option<CFRetained<CVImageBuffer>> {
        lock(&self.shared.frame).as_ref().map(|f| f.0.clone())
    }

    /// Why the capture stopped on its own (display gone, permission taken away).
    pub fn stopped(&self) -> Option<String> {
        lock(&self.shared.stopped).clone()
    }

    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        for s in &self.streams {
            let (tx, rx) = channel::<()>();
            let block = RcBlock::new(move |_e: *mut NSError| {
                let _ = tx.send(());
            });
            unsafe { s.stopCaptureWithCompletionHandler(Some(&block)) };
            let _ = rx.recv_timeout(Duration::from_secs(3));
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn shareable() -> Result<Retained<SCShareableContent>> {
    let (tx, rx) = channel();
    let block = RcBlock::new(move |c: *mut SCShareableContent, e: *mut NSError| {
        let r = match unsafe { Retained::retain(c) } {
            Some(c) => Ok(Sendable(c)),
            None => Err(unsafe { e.as_ref() }.map_or_else(|| "no screen content".to_string(), ns_text)),
        };
        let _ = tx.send(r);
    });
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&block) };
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(c)) => Ok(c.0),
        Ok(Err(e)) => bail!(e),
        Err(_) => bail!("the screen list didn't arrive"),
    }
}

fn start_stream(s: &SCStream) -> Result<()> {
    let (tx, rx) = channel();
    let block = RcBlock::new(move |e: *mut NSError| {
        let _ = tx.send(unsafe { e.as_ref() }.map(ns_text));
    });
    unsafe { s.startCaptureWithCompletionHandler(Some(&block)) };
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(None) => Ok(()),
        Ok(Some(e)) => bail!(e),
        Err(_) => bail!("the screen capture didn't start"),
    }
}

/// The display the game is on, else the main display.
fn pick_display(content: &SCShareableContent) -> Option<Retained<SCDisplay>> {
    let displays = unsafe { content.displays() };
    let main = objc2_core_graphics::CGMainDisplayID();
    let mut pick = displays.iter().find(|d| unsafe { d.displayID() } == main).or_else(|| displays.firstObject())?;
    let game = if crate::gaming::fullscreen_app_in_front() { crate::gaming::foreground_game_pid() } else { None };
    if let Some(pid) = game {
        let area = |w: &SCWindow| {
            let f = unsafe { w.frame() };
            f.size.width * f.size.height
        };
        let window = unsafe { content.windows() }
            .iter()
            .filter(|w| unsafe { w.isOnScreen() && w.owningApplication().is_some_and(|a| a.processID() as u32 == pid) })
            .max_by(|a, b| area(a).total_cmp(&area(b)));
        if let Some(w) = window {
            let f = unsafe { w.frame() };
            let (x, y) = (f.origin.x + f.size.width / 2.0, f.origin.y + f.size.height / 2.0);
            let on = displays.iter().find(|d| {
                let r = unsafe { d.frame() };
                x >= r.origin.x && x < r.origin.x + r.size.width && y >= r.origin.y && y < r.origin.y + r.size.height
            });
            if let Some(d) = on {
                pick = d;
            }
        }
    }
    Some(pick)
}

/// The apps whose sound is recorded; None = the whole system.
fn sound_apps(content: &SCShareableContent, sound: &SoundSource) -> Option<Vec<Retained<SCRunningApplication>>> {
    let apps = unsafe { content.applications() };
    match sound {
        SoundSource::All => None,
        SoundSource::Game => {
            // No game in front: the whole system's sound.
            let pid = crate::gaming::foreground_game_pid()?;
            Some(apps.iter().filter(|a| unsafe { a.processID() } as u32 == pid).collect())
        }
        SoundSource::App(name) => {
            let name = name.to_lowercase();
            let want = name.strip_suffix(".app").unwrap_or(&name);
            Some(apps.iter().filter(|a| app_names(a).iter().any(|n| n == want)).collect())
        }
    }
}

/// Names an app is known by: bundle id, app name, executable name (lower case).
fn app_names(a: &SCRunningApplication) -> Vec<String> {
    let (id, name, pid) = unsafe { (a.bundleIdentifier().to_string(), a.applicationName().to_string(), a.processID()) };
    let mut v = vec![id, name];
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n > 0 {
        let path = String::from_utf8_lossy(&buf[..n as usize]).into_owned();
        v.extend(path.rsplit('/').next().map(str::to_string));
    }
    v.into_iter().map(|s| s.to_lowercase()).collect()
}

// ------------------------------------------------------------------ sound

/// Mixes the mic into the system sound and lays all sound on one gapless
/// timeline that never goes backwards.
struct Mixer {
    /// System sound and mic both on: the mic waits here for system sound.
    both: bool,
    mic: VecDeque<(i16, i16)>,
    last_system: Option<Instant>,
    next: Option<i64>,
}

impl Mixer {
    fn new(both: bool) -> Self {
        Mixer { both, mic: VecDeque::new(), last_system: None, next: None }
    }

    fn add(&mut self, mic: bool, mut pcm: Vec<i16>, time: i64) -> Vec<Packet> {
        if !self.both {
            return self.emit(pcm, time).into_iter().collect();
        }
        if !mic {
            self.last_system = Some(Instant::now());
            for f in pcm.as_chunks_mut::<2>().0 {
                let Some((l, r)) = self.mic.pop_front() else { break };
                f[0] = f[0].saturating_add(l);
                f[1] = f[1].saturating_add(r);
            }
            return self.emit(pcm, time).into_iter().collect();
        }
        let new = (pcm.len() / 2) as i64;
        self.mic.extend(pcm.as_chunks::<2>().0.iter().map(|f| (f[0], f[1])));
        // ponytail: at most half a second of mic waits; a mic clock that
        // drifts from the system clock just drops or waits a little.
        while self.mic.len() > RATE as usize / 2 {
            self.mic.pop_front();
        }
        // Nothing playing (no system sound arriving): the mic goes in alone.
        if self.last_system.is_none_or(|t| t.elapsed() > Duration::from_millis(300)) {
            let start = time - (self.mic.len() as i64 - new) * HNS / RATE;
            let pcm: Vec<i16> = self.mic.drain(..).flat_map(|(l, r)| [l, r]).collect();
            return self.emit(pcm, start).into_iter().collect();
        }
        Vec::new()
    }

    fn emit(&mut self, pcm: Vec<i16>, time: i64) -> Option<Packet> {
        if pcm.len() < 2 {
            return None;
        }
        let dur = (pcm.len() / 2) as i64 * HNS / RATE;
        // Close to where the last piece ended: continue it exactly.
        let time = match self.next {
            Some(n) if (time - n).abs() < HNS / 10 => n,
            Some(n) => time.max(n),
            None => time,
        };
        self.next = Some(time + dur);
        Some(Packet { video: false, time, dur, key: true, data: pcm.iter().flat_map(|s| s.to_le_bytes()).collect() })
    }
}

/// CoreAudio's AudioStreamBasicDescription.
#[repr(C)]
pub struct Asbd {
    pub rate: f64,
    pub format: u32,
    pub flags: u32,
    pub bytes_per_packet: u32,
    pub frames_per_packet: u32,
    pub bytes_per_frame: u32,
    pub channels: u32,
    pub bits: u32,
    pub reserved: u32,
}

#[repr(C)]
struct AudioBuf {
    channels: u32,
    size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct AudioBufList {
    count: u32,
    bufs: [AudioBuf; 1],
}

const FLAG_FLOAT: u32 = 1;
const FLAG_NON_INTERLEAVED: u32 = 32;

/// Any PCM sample buffer as 16-bit stereo at 48 kHz.
fn pcm_of(sample: &CMSampleBuffer) -> Option<Vec<i16>> {
    let fmt = unsafe { sample.format_description() }?;
    let asbd = unsafe { CMAudioFormatDescriptionGetStreamBasicDescription(&fmt).cast::<Asbd>().as_ref() }?;
    if asbd.format != u32::from_be_bytes(*b"lpcm") || asbd.rate < 1000.0 {
        return None;
    }
    let mut needed = 0usize;
    unsafe { sample.audio_buffer_list_with_retained_block_buffer(&mut needed, ptr::null_mut(), 0, None, None, 0, ptr::null_mut()) };
    if needed < size_of::<AudioBufList>() {
        return None;
    }
    let mut space = vec![0u64; needed.div_ceil(8)];
    let mut block: *mut CMBlockBuffer = ptr::null_mut();
    // Flag 1: 16-byte aligned buffers.
    let st = unsafe { sample.audio_buffer_list_with_retained_block_buffer(ptr::null_mut(), space.as_mut_ptr().cast(), needed, None, None, 1, &mut block) };
    // Keeps the sound data alive until the end of this function.
    let _block = NonNull::new(block).map(|b| unsafe { CFRetained::from_raw(b) });
    if st != 0 {
        return None;
    }
    let list = unsafe { &*(space.as_ptr() as *const AudioBufList) };
    let bufs = unsafe { std::slice::from_raw_parts(list.bufs.as_ptr(), list.count as usize) };
    let first = bufs.first()?;
    let planar = asbd.flags & FLAG_NON_INTERLEAVED != 0;
    let ch = asbd.channels.max(1) as usize;
    let bytes = (asbd.bits / 8).max(1) as usize;
    let frames = first.size as usize / (bytes * if planar { 1 } else { ch });
    let float = asbd.flags & FLAG_FLOAT != 0;
    let read = |c: usize, i: usize| -> f32 {
        let (b, idx) = if planar { (&bufs[c.min(bufs.len() - 1)], i) } else { (first, i * ch + c.min(ch - 1)) };
        if b.data.is_null() || (idx + 1) * bytes > b.size as usize {
            return 0.0;
        }
        unsafe {
            let p = b.data.cast::<u8>().add(idx * bytes);
            match (float, bytes) {
                (true, 4) => p.cast::<f32>().read_unaligned(),
                (true, 8) => p.cast::<f64>().read_unaligned() as f32,
                (false, 2) => f32::from(p.cast::<i16>().read_unaligned()) / 32768.0,
                (false, 4) => p.cast::<i32>().read_unaligned() as f32 / 2_147_483_648.0,
                _ => 0.0,
            }
        }
    };
    // ponytail: linear resampling per buffer (only for mics not at 48 kHz).
    let step = asbd.rate / RATE as f64;
    let out_frames = if (step - 1.0).abs() < 1e-6 { frames } else { (frames as f64 / step) as usize };
    let mut out = Vec::with_capacity(out_frames * 2);
    for j in 0..out_frames {
        let pos = j as f64 * step;
        let (i, f) = (pos as usize, (pos - pos.floor()) as f32);
        for c in 0..2 {
            let c = if ch == 1 { 0 } else { c };
            let a = read(c, i);
            let b = if f > 0.0 && i + 1 < frames { read(c, i + 1) } else { a };
            out.push(((a + (b - a) * f).clamp(-1.0, 1.0) * 32767.0) as i16);
        }
    }
    Some(out)
}

// ------------------------------------------------------------ the encoder

extern "C" {
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
    fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFDictionarySetValue(dict: *const c_void, key: *const c_void, value: *const c_void);
    static kCFBooleanTrue: *const c_void;
}

/// The first sample's attachment dictionary.
fn attachments(sample: &CMSampleBuffer, create: bool) -> Option<*const c_void> {
    let array = unsafe { sample.sample_attachments_array(create) }?;
    let a = CFRetained::as_ptr(&array).as_ptr() as *const c_void;
    // The array belongs to the sample buffer, which outlives this call.
    unsafe { (CFArrayGetCount(a) > 0).then(|| CFArrayGetValueAtIndex(a, 0)).filter(|d| !d.is_null()) }
}

fn not_sync_key() -> *const c_void {
    ptr::from_ref::<CFString>(unsafe { kCMSampleAttachmentKey_NotSync }).cast()
}

/// Is this sample a keyframe?
fn is_key(sample: &CMSampleBuffer) -> bool {
    match attachments(sample, false) {
        Some(d) => unsafe { CFDictionaryGetValue(d, not_sync_key()) != kCFBooleanTrue },
        None => true,
    }
}

/// Mark a sample as not a keyframe.
pub fn set_not_sync(sample: &CMSampleBuffer) {
    if let Some(d) = attachments(sample, true) {
        unsafe { CFDictionarySetValue(d, not_sync_key(), kCFBooleanTrue) };
    }
}

fn hns(t: CMTime) -> i64 {
    if t.timescale <= 0 {
        return 0;
    }
    (i128::from(t.value) * i128::from(HNS) / i128::from(t.timescale)) as i64
}

struct EncOut {
    ring: Arc<Mutex<Ring>>,
    format: Mutex<Option<Format>>,
}

/// A VideoToolbox compression session writing into the replay buffer.
pub struct Encoder {
    session: CFRetained<VTCompressionSession>,
    out: *const EncOut,
    pub hardware: bool,
}

impl Encoder {
    pub fn new(w: u32, h: u32, fps: u32, kbps: u32, hevc: bool, ring: Arc<Mutex<Ring>>) -> Result<Self> {
        let out = Arc::into_raw(Arc::new(EncOut { ring, format: Mutex::new(None) }));
        let codec = u32::from_be_bytes(if hevc { *b"hvc1" } else { *b"avc1" });
        let mut raw: *mut VTCompressionSession = ptr::null_mut();
        let st = unsafe {
            VTCompressionSession::create(None, w as i32, h as i32, codec, None, None, None, Some(on_encoded), out as *mut c_void, NonNull::from(&mut raw))
        };
        let Some(raw) = NonNull::new(raw).filter(|_| st == 0) else {
            unsafe { drop(Arc::from_raw(out)) };
            bail!("No hardware video encoder for {} ({st})", if hevc { "HEVC" } else { "H.264" });
        };
        let mut enc = Encoder { session: unsafe { CFRetained::from_raw(raw) }, out, hardware: true };
        let fps_n = CFNumber::new_i32(fps as i32);
        enc.set(unsafe { kVTCompressionPropertyKey_RealTime }, CFBoolean::new(true));
        enc.set(unsafe { kVTCompressionPropertyKey_AllowFrameReordering }, CFBoolean::new(false));
        enc.set(unsafe { kVTCompressionPropertyKey_AverageBitRate }, &CFNumber::new_i64(i64::from(kbps) * 1000));
        enc.set(unsafe { kVTCompressionPropertyKey_ExpectedFrameRate }, &fps_n);
        // A keyframe every second, so clips can start on any second.
        enc.set(unsafe { kVTCompressionPropertyKey_MaxKeyFrameInterval }, &fps_n);
        enc.set(unsafe { kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration }, &CFNumber::new_f64(1.0));
        let profile = unsafe { if hevc { kVTProfileLevel_HEVC_Main_AutoLevel } else { kVTProfileLevel_H264_High_AutoLevel } };
        enc.set(unsafe { kVTCompressionPropertyKey_ProfileLevel }, profile);
        unsafe { enc.session.prepare_to_encode_frames() };
        let mut v: *const c_void = ptr::null();
        let st = unsafe {
            VTSessionCopyProperty(&enc.session, kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, None, ptr::from_mut(&mut v).cast())
        };
        if let Some(b) = NonNull::new(v as *mut CFBoolean).filter(|_| st == 0) {
            enc.hardware = unsafe { CFRetained::from_raw(b) }.as_bool();
        }
        Ok(enc)
    }

    fn set(&self, key: &CFString, value: &CFType) {
        let st = unsafe { VTSessionSetProperty(&self.session, key, Some(value)) };
        if st != 0 {
            crate::log::line(&format!("clips: encoder setting {key} not taken ({st})"));
        }
    }

    pub fn encode(&self, img: &CVImageBuffer, time: i64, dur: i64) -> Result<()> {
        let st = unsafe {
            self.session.encode_frame(img, CMTime::new(time, HNS as i32), CMTime::new(dur, HNS as i32), None, ptr::null_mut(), ptr::null_mut())
        };
        if st != 0 {
            bail!("the video encoder failed ({st})");
        }
        Ok(())
    }

    /// The video format, once the first keyframe is out.
    pub fn format(&self) -> Option<Format> {
        lock(&unsafe { &*self.out }.format).clone()
    }

    /// Hand over every frame still in the encoder.
    pub fn finish(&self) {
        unsafe { self.session.complete_frames(kCMTimeInvalid) };
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            self.session.complete_frames(kCMTimeInvalid);
            // No callbacks after this returns.
            self.session.invalidate();
            drop(Arc::from_raw(self.out));
        }
    }
}

unsafe extern "C-unwind" fn on_encoded(refcon: *mut c_void, _frame: *mut c_void, status: i32, _flags: VTEncodeInfoFlags, sample: *mut CMSampleBuffer) {
    let (Some(out), Some(sample)) = (unsafe { (refcon as *const EncOut).as_ref() }, unsafe { sample.as_ref() }) else { return };
    if status != 0 {
        return;
    }
    let Some(block) = (unsafe { sample.data_buffer() }) else { return };
    let len = unsafe { block.data_length() };
    let mut data = vec![0u8; len];
    let Some(dst) = NonNull::new(data.as_mut_ptr().cast()) else { return };
    if len == 0 || unsafe { block.copy_data_bytes(0, len, dst) } != 0 {
        return;
    }
    let p = unsafe { Packet { video: true, time: hns(sample.presentation_time_stamp()), dur: hns(sample.duration()), key: is_key(sample), data } };
    if p.key {
        let mut f = lock(&out.format);
        if f.is_none() {
            *f = unsafe { sample.format_description() }.map(Format);
        }
    }
    if let Err(e) = lock(&out.ring).push(&p) {
        crate::log::line(&format!("clips: buffer write failed: {e}"));
    }
}
