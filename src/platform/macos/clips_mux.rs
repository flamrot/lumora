//! Writes buffered packets into an MP4 (AVAssetWriter). The video is copied
//! as it is; the PCM sound is compressed to AAC on the way.

use std::path::Path;
use std::ptr::{self, NonNull};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_av_foundation::{AVAssetWriter, AVAssetWriterInput, AVAssetWriterStatus, AVFileTypeMPEG4, AVMediaTypeAudio, AVMediaTypeVideo};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{
    kCMTimeInvalid, CMAudioFormatDescriptionCreate, CMAudioSampleBufferCreateReadyWithPacketDescriptions, CMBlockBuffer, CMFormatDescription,
    CMSampleBuffer, CMSampleTimingInfo, CMTime,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};

use super::capture::{set_not_sync, Asbd, Format, RATE};
use super::ring::{Entry, Reader};
use super::HNS;

/// Write `entries` (from the first video keyframe on) to `path`.
/// Returns the clip length in seconds.
pub fn write_mp4(path: &Path, entries: &[Entry], reader: &mut Reader, video: &Format) -> Result<f64> {
    let t0 = entries.iter().find(|e| e.video && e.key).ok_or_else(|| anyhow!("no keyframe buffered yet"))?.time;
    // In time order, so the writer can interleave video and sound.
    let mut list: Vec<&Entry> = entries.iter().filter(|e| e.time >= t0).collect();
    list.sort_by_key(|e| e.time);
    let last_video = list.iter().rposition(|e| e.video);
    let last_audio = list.iter().rposition(|e| !e.video);

    // The writer won't replace a file (a leftover from a failed save).
    let _ = std::fs::remove_file(path);
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let file_type = unsafe { AVFileTypeMPEG4 }.ok_or_else(|| anyhow!("no MP4 support"))?;
    let writer = unsafe { AVAssetWriter::assetWriterWithURL_fileType_error(&url, file_type) }.map_err(|e| anyhow!(e.localizedDescription().to_string()))?;
    unsafe { writer.setShouldOptimizeForNetworkUse(true) };

    let vtype = unsafe { AVMediaTypeVideo }.ok_or_else(|| anyhow!("no video support"))?;
    let vin = unsafe { AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings_sourceFormatHint(vtype, None, Some(&video.0)) };
    unsafe {
        vin.setExpectsMediaDataInRealTime(true);
        writer.addInput(&vin);
    }
    let audio = match last_audio {
        Some(_) => Some((audio_input(&writer)?, pcm_format()?)),
        None => None,
    };

    if !unsafe { writer.startWriting() } {
        bail!("couldn't start the MP4: {}", writer_error(&writer));
    }
    unsafe { writer.startSessionAtSourceTime(CMTime::new(0, HNS as i32)) };
    let mut end = t0;
    for (i, e) in list.iter().enumerate() {
        let (input, sample) = if e.video {
            (&vin, video_sample(&reader.read(e)?, e.time - t0, e.dur, e.key, &video.0)?)
        } else if let Some((ain, fmt)) = &audio {
            (ain, audio_sample(&reader.read(e)?, e.time - t0, fmt)?)
        } else {
            continue;
        };
        let until = Instant::now() + Duration::from_secs(10);
        while !unsafe { input.isReadyForMoreMediaData() } {
            if Instant::now() > until || unsafe { writer.status() } == AVAssetWriterStatus::Failed {
                unsafe { writer.cancelWriting() };
                bail!("the MP4 writer stalled: {}", writer_error(&writer));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        if !unsafe { input.appendSampleBuffer(&sample) } {
            unsafe { writer.cancelWriting() };
            bail!("couldn't write the MP4: {}", writer_error(&writer));
        }
        if e.video {
            end = end.max(e.time + e.dur);
        }
        // Done with a track: the writer stops waiting for it.
        if Some(i) == last_video {
            unsafe { vin.markAsFinished() };
        }
        if Some(i) == last_audio {
            if let Some((ain, _)) = &audio {
                unsafe { ain.markAsFinished() };
            }
        }
    }
    if last_video.is_none() {
        unsafe { writer.cancelWriting() };
        bail!("nothing to save");
    }
    unsafe { writer.endSessionAtSourceTime(CMTime::new(end - t0, HNS as i32)) };
    let (tx, rx) = channel();
    let block = RcBlock::new(move || {
        let _ = tx.send(());
    });
    unsafe { writer.finishWritingWithCompletionHandler(&block) };
    rx.recv_timeout(Duration::from_secs(120)).context("the MP4 writer didn't finish")?;
    if unsafe { writer.status() } != AVAssetWriterStatus::Completed {
        bail!("couldn't finish the MP4: {}", writer_error(&writer));
    }
    Ok((end - t0) as f64 / HNS as f64)
}

fn writer_error(w: &AVAssetWriter) -> String {
    unsafe { w.error() }.map_or_else(|| "unknown error".into(), |e| e.localizedDescription().to_string())
}

/// AAC, 160 kbit/s stereo.
fn audio_input(writer: &AVAssetWriter) -> Result<Retained<AVAssetWriterInput>> {
    let keys = ["AVFormatIDKey", "AVSampleRateKey", "AVNumberOfChannelsKey", "AVEncoderBitRateKey"].map(NSString::from_str);
    let values = [
        NSNumber::new_u32(u32::from_be_bytes(*b"aac ")),
        NSNumber::new_f64(RATE as f64),
        NSNumber::new_i32(2),
        NSNumber::new_i32(160_000),
    ];
    let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let value_refs: Vec<&AnyObject> = values.iter().map(|v| v.as_ref()).collect();
    let settings = NSDictionary::from_slices(&key_refs, &value_refs);
    let atype = unsafe { AVMediaTypeAudio }.ok_or_else(|| anyhow!("no audio support"))?;
    let input = unsafe { AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(atype, Some(&settings)) };
    unsafe {
        input.setExpectsMediaDataInRealTime(true);
        if !writer.canAddInput(&input) {
            bail!("the MP4 writer won't take AAC sound");
        }
        writer.addInput(&input);
    }
    Ok(input)
}

/// 16-bit stereo PCM at 48 kHz (what the buffer holds).
fn pcm_format() -> Result<CFRetained<CMFormatDescription>> {
    let asbd = Asbd {
        rate: RATE as f64,
        format: u32::from_be_bytes(*b"lpcm"),
        // Signed integer, packed.
        flags: 4 | 8,
        bytes_per_packet: 4,
        frames_per_packet: 1,
        bytes_per_frame: 4,
        channels: 2,
        bits: 16,
        reserved: 0,
    };
    let mut out: *const CMFormatDescription = ptr::null();
    let st = unsafe { CMAudioFormatDescriptionCreate(None, NonNull::from(&asbd).cast(), 0, ptr::null(), 0, ptr::null(), None, NonNull::from(&mut out)) };
    match NonNull::new(out as *mut CMFormatDescription) {
        Some(f) if st == 0 => Ok(unsafe { CFRetained::from_raw(f) }),
        _ => bail!("sound format ({st})"),
    }
}

/// A block buffer holding a copy of `data`.
fn block_of(data: &[u8]) -> Result<CFRetained<CMBlockBuffer>> {
    let mut out: *mut CMBlockBuffer = ptr::null_mut();
    // Flag 1: allocate the memory now.
    let st = unsafe { CMBlockBuffer::create_with_memory_block(None, ptr::null_mut(), data.len(), None, ptr::null(), 0, data.len(), 1, NonNull::from(&mut out)) };
    let block = match NonNull::new(out) {
        Some(b) if st == 0 => unsafe { CFRetained::from_raw(b) },
        _ => bail!("out of memory ({st})"),
    };
    let src = NonNull::new(data.as_ptr() as *mut std::ffi::c_void).ok_or_else(|| anyhow!("empty packet"))?;
    let st = unsafe { CMBlockBuffer::replace_data_bytes(src, &block, 0, data.len()) };
    if st != 0 {
        bail!("copying a packet failed ({st})");
    }
    Ok(block)
}

fn video_sample(data: &[u8], time: i64, dur: i64, key: bool, fmt: &CMFormatDescription) -> Result<CFRetained<CMSampleBuffer>> {
    let block = block_of(data)?;
    let timing = CMSampleTimingInfo {
        duration: unsafe { CMTime::new(dur, HNS as i32) },
        presentationTimeStamp: unsafe { CMTime::new(time, HNS as i32) },
        decodeTimeStamp: unsafe { kCMTimeInvalid },
    };
    let size = data.len();
    let mut out: *mut CMSampleBuffer = ptr::null_mut();
    let st = unsafe { CMSampleBuffer::create_ready(None, Some(&block), Some(fmt), 1, 1, &timing, 1, &size, NonNull::from(&mut out)) };
    let sample = match NonNull::new(out) {
        Some(s) if st == 0 => unsafe { CFRetained::from_raw(s) },
        _ => bail!("video sample ({st})"),
    };
    if !key {
        set_not_sync(&sample);
    }
    Ok(sample)
}

fn audio_sample(data: &[u8], time: i64, fmt: &CMFormatDescription) -> Result<CFRetained<CMSampleBuffer>> {
    let block = block_of(data)?;
    let frames = (data.len() / 4) as isize;
    let mut out: *mut CMSampleBuffer = ptr::null_mut();
    let pts = unsafe { CMTime::new(time * RATE / HNS, RATE as i32) };
    let st = unsafe { CMAudioSampleBufferCreateReadyWithPacketDescriptions(None, &block, fmt, frames, pts, ptr::null(), NonNull::from(&mut out)) };
    match NonNull::new(out) {
        Some(s) if st == 0 => Ok(unsafe { CFRetained::from_raw(s) }),
        _ => bail!("sound sample ({st})"),
    }
}
