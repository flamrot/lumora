//! Game sound (what you hear, via WASAPI loopback) and optionally the
//! microphone, mixed and encoded to AAC. Windows converts both to 48 kHz
//! stereo for us. The output follows the wall clock: when nothing plays,
//! silence is written, so sound stays in step with the video.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use windows::core::Interface;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

use super::Packet;

const RATE: u32 = 48_000;
const HNS: i64 = 10_000_000;
/// Mixing runs this far behind real time so each device has delivered its
/// sound before it is mixed (no gaps from late packets).
const DELAY: Duration = Duration::from_millis(60);
/// AAC frame size.
const FRAME: usize = 1024;

struct Source {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    queue: VecDeque<i16>,
    loopback: bool,
    device: String,
}

fn default_device(loopback: bool) -> Result<IMMDevice> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        Ok(en.GetDefaultAudioEndpoint(if loopback { eRender } else { eCapture }, eConsole)?)
    }
}

fn device_id(d: &IMMDevice) -> String {
    unsafe {
        d.GetId()
            .ok()
            .map(|p| {
                let s = p.to_string().unwrap_or_default();
                windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
                s
            })
            .unwrap_or_default()
    }
}

impl Source {
    fn open(loopback: bool) -> Result<Self> {
        unsafe {
            let dev = default_device(loopback)?;
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let fmt = WAVEFORMATEX {
                wFormatTag: 1, // PCM
                nChannels: 2,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * 4,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if loopback {
                flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
            }
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt, None).context("audio client")?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Source { client, capture, queue: VecDeque::new(), loopback, device: device_id(&dev) })
        }
    }

    /// Move everything the device has delivered into the queue.
    fn read(&mut self) -> Result<()> {
        unsafe {
            loop {
                let n = self.capture.GetNextPacketSize()?;
                if n == 0 {
                    return Ok(());
                }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let count = frames as usize * 2;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    self.queue.extend(std::iter::repeat(0).take(count));
                } else {
                    let s = std::slice::from_raw_parts(data as *const i16, count);
                    self.queue.extend(s.iter().copied());
                }
                self.capture.ReleaseBuffer(frames)?;
                // Never hold more than half a second (clock drift).
                let max = RATE as usize;
                if self.queue.len() > max {
                    let extra = self.queue.len() - max;
                    self.queue.drain(..extra);
                }
            }
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

struct Aac {
    mft: IMFTransform,
    out_size: u32,
}

impl Aac {
    fn new() -> Result<(Self, Vec<u8>)> {
        unsafe {
            let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_PCM };
            let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_AAC };
            let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            MFTEnumEx(MFT_CATEGORY_AUDIO_ENCODER, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, Some(&input), Some(&output), &mut list, &mut count)?;
            let mut acts = Vec::new();
            for i in 0..count as usize {
                if let Some(a) = std::ptr::read(list.add(i)) {
                    acts.push(a);
                }
            }
            if !list.is_null() {
                windows::Win32::System::Com::CoTaskMemFree(Some(list as *const _));
            }
            let act = acts.into_iter().next().ok_or_else(|| anyhow!("no AAC encoder"))?;
            let mft: IMFTransform = act.ActivateObject()?;

            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
            out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 20_000)?; // 160 kbit/s
            out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            mft.SetOutputType(0, &out, 0).context("AAC output type")?;

            let inp = MFCreateMediaType()?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            inp.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            inp.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
            inp.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            inp.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            inp.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE * 4)?;
            mft.SetInputType(0, &inp, 0).context("AAC input type")?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            let info = mft.GetOutputStreamInfo(0)?;
            let blob = super::mux::type_to_blob(&mft.GetOutputCurrentType(0)?)?;
            Ok((Aac { mft, out_size: info.cbSize.max(8192) }, blob))
        }
    }

    fn encode(&mut self, pcm: &[i16], start_frame: u64, out: &mut Vec<Packet>) -> Result<()> {
        unsafe {
            let bytes = pcm.len() * 2;
            let buf = MFCreateMemoryBuffer(bytes as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr() as *const u8, p, bytes);
            buf.Unlock()?;
            buf.SetCurrentLength(bytes as u32)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(start_frame as i64 * HNS / RATE as i64)?;
            s.SetSampleDuration((pcm.len() / 2) as i64 * HNS / RATE as i64)?;
            self.mft.ProcessInput(0, &s, 0)?;
            loop {
                let os = MFCreateSample()?;
                os.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
                let mut db = MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(Some(os)),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                };
                let mut status = 0;
                let r = self.mft.ProcessOutput(0, std::slice::from_mut(&mut db), &mut status);
                let sample = std::mem::ManuallyDrop::take(&mut db.pSample);
                let _ = std::mem::ManuallyDrop::take(&mut db.pEvents);
                match r {
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(e) => return Err(e.into()),
                }
                let Some(sample) = sample else { return Ok(()) };
                let data = super::video::sample_bytes(&sample)?;
                if data.is_empty() {
                    continue;
                }
                out.push(Packet {
                    video: false,
                    time: sample.GetSampleTime().unwrap_or(0),
                    dur: sample.GetSampleDuration().unwrap_or(FRAME as i64 * HNS / RATE as i64),
                    key: true,
                    data,
                });
            }
        }
    }
}

/// Live switches: turning a source off takes effect at once, even during a
/// recording (the microphone must never keep recording once unchecked).
pub static GAME_ON: AtomicBool = AtomicBool::new(true);
pub static MIC_ON: AtomicBool = AtomicBool::new(false);

pub struct AudioOptions {
    pub game: bool,
    pub mic: bool,
}

/// Runs until `stop` is set. `start` is the shared clock zero (same as the
/// video's). Encoded packets go to `sink`; the AAC media type (as a blob)
/// goes to `type_out` once known.
pub fn run(opts: AudioOptions, start: Instant, stop: Arc<AtomicBool>, type_out: Arc<Mutex<Option<Vec<u8>>>>, mut sink: impl FnMut(Vec<Packet>)) {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let (mut aac, blob) = match Aac::new() {
        Ok(a) => a,
        Err(e) => {
            crate::log::line(&format!("clips: no audio ({e:#})"));
            return;
        }
    };
    *type_out.lock().unwrap_or_else(|p| p.into_inner()) = Some(blob);

    let open = |loopback: bool| match Source::open(loopback) {
        Ok(s) => Some(s),
        Err(e) => {
            crate::log::line(&format!("clips: {} capture failed: {e:#}", if loopback { "game sound" } else { "microphone" }));
            None
        }
    };
    let mut game = if opts.game { open(true) } else { None };
    let mut mic = if opts.mic { open(false) } else { None };
    let mut emitted: u64 = 0;
    let mut pcm: Vec<i16> = Vec::with_capacity(FRAME * 2);
    let mut packets = Vec::new();
    let mut last_check = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(20));
        if !MIC_ON.load(Ordering::Relaxed) {
            mic = None;
        }
        if !GAME_ON.load(Ordering::Relaxed) {
            game = None;
        }
        for src in [&mut game, &mut mic] {
            if let Some(s) = src.as_mut() {
                if s.read().is_err() {
                    // The device went away (headset unplugged): reopen below.
                    let lb = s.loopback;
                    *src = None;
                    *src = open(lb);
                }
            }
        }
        // Follow the default device when it changes.
        if last_check.elapsed() > Duration::from_secs(2) {
            last_check = Instant::now();
            let (g, m) = (opts.game && GAME_ON.load(Ordering::Relaxed), opts.mic && MIC_ON.load(Ordering::Relaxed));
            for (src, want, lb) in [(&mut game, g, true), (&mut mic, m, false)] {
                if !want {
                    continue;
                }
                let now = default_device(lb).ok().map(|d| device_id(&d));
                let cur = src.as_ref().map(|s| s.device.clone());
                if now.is_some() && now != cur {
                    *src = None;
                    *src = open(lb);
                }
            }
        }
        let elapsed = start.elapsed().saturating_sub(DELAY);
        let due = (elapsed.as_secs_f64() * RATE as f64) as u64;
        while emitted + FRAME as u64 <= due {
            pcm.clear();
            pcm.resize(FRAME * 2, 0);
            for src in [&mut game, &mut mic].into_iter().flatten() {
                let n = src.queue.len().min(FRAME * 2);
                for (i, v) in src.queue.drain(..n).enumerate() {
                    pcm[i] = pcm[i].saturating_add(v);
                }
            }
            if let Err(e) = aac.encode(&pcm, emitted, &mut packets) {
                crate::log::line(&format!("clips: audio encode failed: {e:#}"));
                return;
            }
            emitted += FRAME as u64;
        }
        if !packets.is_empty() {
            sink(std::mem::take(&mut packets));
        }
    }
    let _ = (game.take(), mic.take());
    let _ = aac.mft.cast::<IMFShutdown>().map(|s| unsafe { s.Shutdown() });
}
