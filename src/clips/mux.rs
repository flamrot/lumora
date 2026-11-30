//! Writes buffered packets into an MP4 file. Nothing is re-encoded: the
//! packets are copied as they are (Media Foundation's MP4 writer).

use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use windows::core::HSTRING;
use windows::Win32::Media::MediaFoundation::*;

use super::ring::{Entry, Reader};

/// A media type turned into bytes, so it can move between threads.
pub fn type_to_blob(t: &IMFMediaType) -> Result<Vec<u8>> {
    unsafe {
        let n = MFGetAttributesAsBlobSize(t)?;
        let mut v = vec![0u8; n as usize];
        MFGetAttributesAsBlob(t, &mut v)?;
        Ok(v)
    }
}

pub fn blob_to_type(b: &[u8]) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        MFInitAttributesFromBlob(&t, b)?;
        Ok(t)
    }
}

/// Write `entries` (video first keyframe onwards) to `path`.
/// Returns the clip length in seconds.
pub fn write_mp4(path: &Path, entries: &[Entry], reader: &mut Reader, video: &[u8], audio: Option<&[u8]>) -> Result<f64> {
    let first = entries.iter().find(|e| e.video && e.key).ok_or_else(|| anyhow!("no keyframe buffered yet"))?;
    let t0 = first.time;
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 2)?;
        let attrs = attrs.ok_or_else(|| anyhow!("no attributes"))?;
        attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &attrs).context("MP4 writer")?;
        let vt = blob_to_type(video)?;
        let vs = writer.AddStream(&vt).context("video stream")?;
        writer.SetInputMediaType(vs, &vt, None).context("video input")?;
        let mut astream = None;
        if let Some(a) = audio {
            let at = blob_to_type(a)?;
            match writer.AddStream(&at).and_then(|s| writer.SetInputMediaType(s, &at, None).map(|_| s)) {
                Ok(s) => astream = Some(s),
                Err(e) => crate::log::line(&format!("clips: audio stream skipped: {e}")),
            }
        }
        writer.BeginWriting().context("begin writing")?;
        let mut end = t0;
        let mut written = 0;
        for e in entries {
            if e.time < t0 {
                continue;
            }
            let stream = if e.video {
                vs
            } else if let Some(a) = astream {
                a
            } else {
                continue;
            };
            let data = reader.read(e)?;
            let buf = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            buf.Unlock()?;
            buf.SetCurrentLength(data.len() as u32)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(e.time - t0)?;
            s.SetSampleDuration(e.dur)?;
            if e.key {
                s.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
            }
            writer.WriteSample(stream, &s)?;
            if e.video {
                end = end.max(e.time + e.dur);
                written += 1;
            }
        }
        if written == 0 {
            bail!("nothing to save");
        }
        writer.Finalize().context("finish MP4")?;
        Ok((end - t0) as f64 / 10_000_000.0)
    }
}
