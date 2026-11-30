//! Screen capture and hardware video encoding, all on the GPU:
//! Desktop Duplication -> D3D11 video processor (BGRA -> NV12, scaled) ->
//! the GPU vendor's Media Foundation encoder (AMD AMF, NVIDIA NVENC or Intel
//! Quick Sync, whichever drives the captured display). Frames never touch
//! the CPU, so this works the same on Radeon, GeForce and Intel.

use std::collections::HashMap;
use std::mem::ManuallyDrop;

use anyhow::{anyhow, bail, Context, Result};
use windows::core::{Interface, GUID};
use windows::Win32::Foundation::{BOOL, HMODULE, LUID, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::*;

use super::Packet;

const HNS: i64 = 10_000_000;

/// The display to capture, found by monitor handle (0 = primary).
pub struct Display {
    pub adapter: IDXGIAdapter1,
    pub output: IDXGIOutput1,
    pub luid: LUID,
    pub width: u32,
    pub height: u32,
}

pub fn find_display(monitor: isize) -> Result<Display> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut first: Option<Display> = None;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            a += 1;
            let desc = adapter.GetDesc1()?;
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                let od = output.GetDesc()?;
                if !od.AttachedToDesktop.as_bool() {
                    continue;
                }
                let r = od.DesktopCoordinates;
                let d = Display {
                    adapter: adapter.clone(),
                    output: output.cast()?,
                    luid: desc.AdapterLuid,
                    width: (r.right - r.left) as u32,
                    height: (r.bottom - r.top) as u32,
                };
                let primary = r.left == 0 && r.top == 0;
                if monitor != 0 && od.Monitor.0 as isize == monitor {
                    return Ok(d);
                }
                if primary && monitor == 0 {
                    return Ok(d);
                }
                if first.is_none() {
                    first = Some(d);
                }
            }
        }
        first.ok_or_else(|| anyhow!("no display found"))
    }
}

pub struct VideoConfig {
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    pub bitrate_kbps: u32,
    pub hevc: bool,
}

/// Desktop Duplication plus the colour converter. Keeps the newest screen
/// image in `latest` (BGRA) and converts it to NV12 on demand.
pub struct Capture {
    pub device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    output: IDXGIOutput1,
    dupl: Option<IDXGIOutputDuplication>,
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    src_w: u32,
    src_h: u32,
    out_w: u32,
    out_h: u32,
    fps: u32,
    latest: Option<ID3D11Texture2D>,
    in_view: Option<ID3D11VideoProcessorInputView>,
    vp_enum: Option<ID3D11VideoProcessorEnumerator>,
    vp: Option<ID3D11VideoProcessor>,
    out_views: HashMap<usize, ID3D11VideoProcessorOutputView>,
    pub has_frame: bool,
}

impl Capture {
    pub fn new(display: &Display, out_w: u32, out_h: u32, fps: u32) -> Result<Self> {
        unsafe {
            let mut device = None;
            let mut ctx = None;
            D3D11CreateDevice(
                &display.adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .context("D3D11CreateDevice")?;
            let device: ID3D11Device = device.ok_or_else(|| anyhow!("no device"))?;
            let ctx = ctx.ok_or_else(|| anyhow!("no context"))?;
            // Media Foundation uses the device from its own threads.
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            // A game at 90-100% GPU starves other processes' GPU work, so the
            // capture would get only a fraction of the frames. Raise our GPU
            // scheduling priority like OBS/Sunshine: realtime on AMD/Intel,
            // high on NVIDIA (realtime can freeze NVENC). Undone on drop.
            let nvidia = display.adapter.GetDesc1().is_ok_and(|d| d.VendorId == 0x10DE);
            set_gpu_priority(if nvidia { 4 } else { 5 });
            if let Ok(dx) = device.cast::<IDXGIDevice>() {
                let _ = dx.SetGPUThreadPriority(7);
            }
            let vdev: ID3D11VideoDevice = device.cast()?;
            let vctx: ID3D11VideoContext = ctx.cast()?;
            let mut c = Capture {
                device,
                ctx,
                output: display.output.clone(),
                dupl: None,
                vdev,
                vctx,
                src_w: 0,
                src_h: 0,
                out_w,
                out_h,
                fps,
                latest: None,
                in_view: None,
                vp_enum: None,
                vp: None,
                out_views: HashMap::new(),
                has_frame: false,
            };
            c.reopen()?;
            Ok(c)
        }
    }

    /// (Re)start Desktop Duplication, e.g. after a game changed the display
    /// mode or the secure desktop (UAC) took over.
    pub fn reopen(&mut self) -> Result<()> {
        self.dupl = None;
        unsafe {
            let dupl = self.output.DuplicateOutput(&self.device).context("DuplicateOutput")?;
            let d = dupl.GetDesc();
            let (w, h) = (d.ModeDesc.Width, d.ModeDesc.Height);
            if w != self.src_w || h != self.src_h || self.vp.is_none() {
                self.setup_converter(w, h)?;
            }
            self.dupl = Some(dupl);
        }
        Ok(())
    }

    pub fn is_open(&self) -> bool {
        self.dupl.is_some()
    }

    fn setup_converter(&mut self, w: u32, h: u32) -> Result<()> {
        unsafe {
            self.in_view = None;
            self.vp = None;
            self.vp_enum = None;
            self.out_views.clear();
            self.latest = None;
            self.has_frame = false;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let tex = tex.ok_or_else(|| anyhow!("no texture"))?;
            // Start black (the first duplicated frame may take a moment).
            let mut rtv = None;
            self.device.CreateRenderTargetView(&tex, None, Some(&mut rtv))?;
            if let Some(rtv) = rtv {
                self.ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
            }
            let rate = DXGI_RATIONAL { Numerator: self.fps, Denominator: 1 };
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: w,
                InputHeight: h,
                OutputFrameRate: rate,
                OutputWidth: self.out_w,
                OutputHeight: self.out_h,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let en = self.vdev.CreateVideoProcessorEnumerator(&content).context("video processor enumerator")?;
            let vp = self.vdev.CreateVideoProcessor(&en, 0).context("video processor")?;
            let ivd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
                },
            };
            let mut iv = None;
            self.vdev.CreateVideoProcessorInputView(&tex, &en, &ivd, Some(&mut iv))?;

            // Full-range RGB in, BT.709 limited-range YUV out.
            let in_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            let out_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
            self.vctx.VideoProcessorSetStreamColorSpace(&vp, 0, &in_cs);
            self.vctx.VideoProcessorSetOutputColorSpace(&vp, &out_cs);
            self.vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            self.vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, BOOL(0));
            // Keep the aspect ratio (black bars if the game changed the
            // display mode to a different shape).
            let src = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
            let (ow, oh) = (self.out_w as f64, self.out_h as f64);
            let s = (ow / w as f64).min(oh / h as f64);
            let (dw, dh) = (((w as f64 * s) as i32) & !1, ((h as f64 * s) as i32) & !1);
            let dx = ((self.out_w as i32 - dw) / 2) & !1;
            let dy = ((self.out_h as i32 - dh) / 2) & !1;
            let dst = RECT { left: dx, top: dy, right: dx + dw, bottom: dy + dh };
            self.vctx.VideoProcessorSetStreamSourceRect(&vp, 0, BOOL(1), Some(&src));
            self.vctx.VideoProcessorSetStreamDestRect(&vp, 0, BOOL(1), Some(&dst));
            let full = RECT { left: 0, top: 0, right: self.out_w as i32, bottom: self.out_h as i32 };
            self.vctx.VideoProcessorSetOutputTargetRect(&vp, BOOL(1), Some(&full));
            let black = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } },
            };
            self.vctx.VideoProcessorSetOutputBackgroundColor(&vp, BOOL(0), &black);

            self.src_w = w;
            self.src_h = h;
            self.latest = Some(tex);
            self.in_view = iv;
            self.vp_enum = Some(en);
            self.vp = Some(vp);
        }
        Ok(())
    }

    /// Wait up to `timeout_ms` for the screen to change and keep the new
    /// image. Ok(false) on timeout. Err means duplication was lost (call
    /// `reopen`).
    pub fn grab(&mut self, timeout_ms: u32) -> Result<bool> {
        let Some(dupl) = self.dupl.clone() else { bail!("duplication closed") };
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res = None;
            match dupl.AcquireNextFrame(timeout_ms, &mut info, &mut res) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
                Err(e) => {
                    self.dupl = None;
                    return Err(e.into());
                }
            }
            let mut fresh = false;
            if info.LastPresentTime != 0 {
                if let (Some(res), Some(latest)) = (res, self.latest.as_ref()) {
                    if let Ok(tex) = res.cast::<ID3D11Texture2D>() {
                        let mut d = D3D11_TEXTURE2D_DESC::default();
                        tex.GetDesc(&mut d);
                        if d.Width == self.src_w && d.Height == self.src_h {
                            self.ctx.CopyResource(latest, &tex);
                            self.has_frame = true;
                            fresh = true;
                        }
                    }
                }
            }
            let _ = dupl.ReleaseFrame();
            Ok(fresh)
        }
    }

    /// Convert the newest image into `target` (an NV12 texture).
    pub fn convert_into(&mut self, target: &ID3D11Texture2D) -> Result<()> {
        unsafe {
            let (Some(en), Some(vp), Some(iv)) = (self.vp_enum.clone(), self.vp.clone(), self.in_view.clone()) else {
                bail!("converter not ready");
            };
            let key = target.as_raw() as usize;
            if !self.out_views.contains_key(&key) {
                let ovd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
                };
                let mut ov = None;
                self.vdev.CreateVideoProcessorOutputView(target, &en, &ovd, Some(&mut ov))?;
                self.out_views.insert(key, ov.ok_or_else(|| anyhow!("no output view"))?);
            }
            let ov = &self.out_views[&key];
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: BOOL(1),
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: std::ptr::null_mut(),
                pInputSurface: ManuallyDrop::new(Some(iv)),
                ppFutureSurfaces: std::ptr::null_mut(),
                ppPastSurfacesRight: std::ptr::null_mut(),
                pInputSurfaceRight: ManuallyDrop::new(None),
                ppFutureSurfacesRight: std::ptr::null_mut(),
            };
            let streams = [stream];
            let r = self.vctx.VideoProcessorBlt(&vp, ov, 0, &streams);
            let [mut s] = streams;
            ManuallyDrop::drop(&mut s.pInputSurface);
            r?;
        }
        Ok(())
    }
}

#[link(name = "gdi32")]
extern "system" {
    fn D3DKMTSetProcessSchedulingPriorityClass(process: *mut core::ffi::c_void, class: i32) -> i32;
}

/// GPU scheduling class for this process (2 normal, 4 high, 5 realtime).
fn set_gpu_priority(class: i32) {
    unsafe {
        let r = D3DKMTSetProcessSchedulingPriorityClass(windows_sys::Win32::System::Threading::GetCurrentProcess(), class);
        crate::log::line(&format!("clips: GPU priority {class} -> {r:#x}"));
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        set_gpu_priority(2);
    }
}

/// One hardware encoder (an asynchronous Media Foundation transform).
pub struct Encoder {
    mft: IMFTransform,
    events: IMFMediaEventGenerator,
    allocator: IMFVideoSampleAllocatorEx,
    _manager: IMFDXGIDeviceManager,
    need_input: u32,
    provides_samples: bool,
    out_buf_size: u32,
    pub name: String,
    pub hevc: bool,
    /// The encoder's output type once known (for the MP4 writer).
    pub out_type: Option<IMFMediaType>,
    frame_dur: i64,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
}

fn type_info(major: GUID, sub: GUID) -> MFT_REGISTER_TYPE_INFO {
    MFT_REGISTER_TYPE_INFO { guidMajorType: major, guidSubtype: sub }
}

fn pack(a: u32, b: u32) -> u64 {
    ((a as u64) << 32) | b as u64
}

/// Hardware encoders for `sub` (H.264 or HEVC) on the given adapter.
fn hardware_encoders(sub: GUID, luid: LUID) -> Vec<IMFActivate> {
    unsafe {
        let input = type_info(MFMediaType_Video, MFVideoFormat_NV12);
        let output = type_info(MFMediaType_Video, sub);
        let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        let mut attrs = None;
        let mut ok = false;
        if MFCreateAttributes(&mut attrs, 1).is_ok() {
            if let Some(a) = attrs.as_ref() {
                let bytes = std::slice::from_raw_parts(&luid as *const LUID as *const u8, std::mem::size_of::<LUID>());
                let _ = a.SetBlob(&MFT_ENUM_ADAPTER_LUID, bytes);
                ok = MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), a, &mut list, &mut count).is_ok();
            }
        }
        if !ok {
            list = std::ptr::null_mut();
            count = 0;
            if MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &mut list, &mut count).is_err() {
                return Vec::new();
            }
        }
        let mut out = Vec::new();
        if !list.is_null() {
            for i in 0..count as usize {
                if let Some(a) = std::ptr::read(list.add(i)) {
                    out.push(a);
                }
            }
            windows::Win32::System::Com::CoTaskMemFree(Some(list as *const _));
        }
        out
    }
}

fn friendly_name(a: &IMFActivate) -> String {
    unsafe {
        let mut p = windows::core::PWSTR::null();
        let mut len = 0u32;
        if a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut len).is_ok() && !p.is_null() {
            let s = p.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
            return s;
        }
    }
    "Hardware encoder".into()
}

fn set_codec_u32(api: &ICodecAPI, key: &GUID, v: u32) {
    unsafe {
        let var = windows::core::VARIANT::from(v);
        let _ = api.SetValue(key, &var);
    }
}

impl Encoder {
    /// Open the best hardware encoder that works with `device`.
    pub fn new(device: &ID3D11Device, luid: LUID, cfg: &VideoConfig) -> Result<Self> {
        let mut codecs = vec![cfg.hevc];
        if cfg.hevc {
            codecs.push(false); // fall back to H.264
        }
        let mut last_err = anyhow!("No hardware video encoder found for this graphics card.");
        for hevc in codecs {
            let sub = if hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 };
            for act in hardware_encoders(sub, luid) {
                match Self::open(device, &act, hevc, cfg) {
                    Ok(e) => return Ok(e),
                    Err(e) => {
                        crate::log::line(&format!("clips: encoder {} failed: {e:#}", friendly_name(&act)));
                        unsafe {
                            let _ = act.ShutdownObject();
                        }
                        last_err = e;
                    }
                }
            }
        }
        Err(last_err)
    }

    fn open(device: &ID3D11Device, act: &IMFActivate, hevc: bool, cfg: &VideoConfig) -> Result<Self> {
        unsafe {
            let name = friendly_name(act);
            let mft: IMFTransform = act.ActivateObject()?;
            let attrs = mft.GetAttributes()?;
            if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 0 {
                bail!("not an asynchronous encoder");
            }
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);

            let mut token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or_else(|| anyhow!("no device manager"))?;
            manager.ResetDevice(device, token)?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .context("encoder refused the GPU device")?;

            let bitrate = cfg.bitrate_kbps * 1000;
            if let Ok(api) = mft.cast::<ICodecAPI>() {
                set_codec_u32(&api, &CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32);
                set_codec_u32(&api, &CODECAPI_AVEncCommonMeanBitRate, bitrate);
                set_codec_u32(&api, &CODECAPI_AVEncCommonMaxBitRate, bitrate / 4 * 5);
                // A keyframe every second, so clips can start on any second.
                set_codec_u32(&api, &CODECAPI_AVEncMPVGOPSize, cfg.fps);
                set_codec_u32(&api, &CODECAPI_AVEncMPVDefaultBPictureCount, 0);
                let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &windows::core::VARIANT::from(true));
            }

            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, if hevc { &MFVideoFormat_HEVC } else { &MFVideoFormat_H264 })?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, pack(cfg.width, cfg.height))?;
            out.SetUINT64(&MF_MT_FRAME_RATE, pack(cfg.fps, 1))?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            let profile = if hevc { eAVEncH265VProfile_Main_420_8.0 as u32 } else { eAVEncH264VProfile_High.0 as u32 };
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, profile)?;
            out.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            out.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            out.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
            out.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
            mft.SetOutputType(0, &out, 0).context("encoder output type")?;

            let inp = MFCreateMediaType()?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            inp.SetUINT64(&MF_MT_FRAME_SIZE, pack(cfg.width, cfg.height))?;
            inp.SetUINT64(&MF_MT_FRAME_RATE, pack(cfg.fps, 1))?;
            inp.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            inp.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            inp.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            mft.SetInputType(0, &inp, 0).context("encoder input type")?;

            // GPU textures the converter draws into and the encoder reads.
            let mut alloc_ptr = std::ptr::null_mut();
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut alloc_ptr)?;
            let allocator = IMFVideoSampleAllocatorEx::from_raw(alloc_ptr);
            allocator.SetDirectXManager(&manager)?;
            let mut aattrs = None;
            MFCreateAttributes(&mut aattrs, 2)?;
            let aattrs = aattrs.ok_or_else(|| anyhow!("no attributes"))?;
            aattrs.SetUINT32(&MF_SA_D3D11_BINDFLAGS, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32)?;
            aattrs.SetUINT32(&MF_SA_D3D11_USAGE, D3D11_USAGE_DEFAULT.0 as u32)?;
            if allocator.InitializeSampleAllocatorEx(6, 16, &aattrs, &inp).is_err() {
                // Some drivers reject the encoder bind flag.
                aattrs.SetUINT32(&MF_SA_D3D11_BINDFLAGS, D3D11_BIND_RENDER_TARGET.0 as u32)?;
                allocator.InitializeSampleAllocatorEx(6, 16, &aattrs, &inp).context("sample allocator")?;
            }

            let info = mft.GetOutputStreamInfo(0)?;
            let provides_samples = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;

            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let events: IMFMediaEventGenerator = mft.cast()?;
            crate::log::line(&format!(
                "clips: encoder {name} ({}) {}x{} {} fps {} kbit/s",
                if hevc { "HEVC" } else { "H.264" },
                cfg.width,
                cfg.height,
                cfg.fps,
                cfg.bitrate_kbps
            ));
            Ok(Encoder {
                mft,
                events,
                allocator,
                _manager: manager,
                need_input: 0,
                provides_samples,
                out_buf_size: info.cbSize.max(cfg.width * cfg.height * 3 / 2),
                name,
                hevc,
                out_type: None,
                frame_dur: HNS / cfg.fps as i64,
                width: cfg.width,
                height: cfg.height,
                fps: cfg.fps,
                bitrate,
            })
        }
    }

    /// Handle queued encoder events; finished packets go to `out`.
    pub fn pump(&mut self, out: &mut Vec<Packet>) -> Result<()> {
        unsafe {
            loop {
                let ev = match self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(e) => e,
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                    Err(e) => return Err(e.into()),
                };
                let t = ev.GetType()?;
                if t == METransformNeedInput.0 as u32 {
                    self.need_input += 1;
                } else if t == METransformHaveOutput.0 as u32 {
                    self.take_output(out)?;
                } else if t == METransformDrainComplete.0 as u32 {
                    return Ok(());
                }
            }
        }
    }

    pub fn wants_input(&self) -> bool {
        self.need_input > 0
    }

    /// A free GPU texture to draw the next frame into (None if the encoder
    /// still holds all of them).
    pub fn next_surface(&self) -> Option<(IMFSample, ID3D11Texture2D)> {
        unsafe {
            let sample = self.allocator.AllocateSample().ok()?;
            let buf = sample.GetBufferByIndex(0).ok()?;
            let dxgi: IMFDXGIBuffer = buf.cast().ok()?;
            let mut p = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut p).ok()?;
            Some((sample, ID3D11Texture2D::from_raw(p)))
        }
    }

    pub fn submit(&mut self, sample: &IMFSample, index: i64) -> Result<()> {
        unsafe {
            sample.SetSampleTime(index * self.frame_dur)?;
            sample.SetSampleDuration(self.frame_dur)?;
            self.mft.ProcessInput(0, sample, 0)?;
            self.need_input -= 1;
        }
        Ok(())
    }

    fn take_output(&mut self, out: &mut Vec<Packet>) -> Result<()> {
        unsafe {
            let mut buf = MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(None), dwStatus: 0, pEvents: ManuallyDrop::new(None) };
            if !self.provides_samples {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.out_buf_size)?)?;
                buf.pSample = ManuallyDrop::new(Some(s));
            }
            let mut status = 0u32;
            let r = self.mft.ProcessOutput(0, std::slice::from_mut(&mut buf), &mut status);
            let sample = ManuallyDrop::take(&mut buf.pSample);
            let _events = ManuallyDrop::take(&mut buf.pEvents);
            match r {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // The encoder wants its output type confirmed again.
                    let t = self.mft.GetOutputAvailableType(0, 0)?;
                    self.mft.SetOutputType(0, &t, 0)?;
                    self.out_type = None;
                    return Ok(());
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) => return Err(e.into()),
            }
            let Some(sample) = sample else { return Ok(()) };
            if self.out_type.is_none() {
                self.out_type = self.mft.GetOutputCurrentType(0).ok();
            }
            let time = sample.GetSampleTime().unwrap_or(0);
            let dur = sample.GetSampleDuration().unwrap_or(self.frame_dur);
            let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let data = sample_bytes(&sample)?;
            out.push(Packet { video: true, time, dur, key, data });
        }
        Ok(())
    }

    /// A clean media type for the MP4 writer (the encoder's own type, plus
    /// the stream headers when the encoder only sends them inline).
    pub fn mux_type(&self, first_key: Option<&[u8]>) -> Result<IMFMediaType> {
        unsafe {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, if self.hevc { &MFVideoFormat_HEVC } else { &MFVideoFormat_H264 })?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, pack(self.width, self.height))?;
            t.SetUINT64(&MF_MT_FRAME_RATE, pack(self.fps, 1))?;
            t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            t.SetUINT32(&MF_MT_AVG_BITRATE, self.bitrate)?;
            t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
            t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
            // The parameter sets the stream really uses come first; the
            // encoder's media type can describe different ones.
            let mut header = first_key.map(|k| parameter_sets(k, self.hevc)).filter(|h| !h.is_empty());
            if let Some(ot) = self.out_type.as_ref().filter(|_| header.is_none()) {
                if let Ok(n) = ot.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                    let mut v = vec![0u8; n as usize];
                    if ot.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut v, None).is_ok() && !v.is_empty() {
                        header = Some(v);
                    }
                }
                if let Ok(p) = ot.GetUINT32(&MF_MT_MPEG2_PROFILE) {
                    let _ = t.SetUINT32(&MF_MT_MPEG2_PROFILE, p);
                }
            }
            if let Some(h) = header {
                t.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &h)?;
            }
            Ok(t)
        }
    }

    pub fn shutdown(self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
            let _ = self.allocator.UninitializeSampleAllocator();
            if let Ok(s) = self.mft.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
    }
}

pub fn sample_bytes(sample: &IMFSample) -> Result<Vec<u8>> {
    unsafe {
        let buf = sample.ConvertToContiguousBuffer()?;
        let mut p = std::ptr::null_mut();
        let mut len = 0u32;
        buf.Lock(&mut p, None, Some(&mut len))?;
        let v = std::slice::from_raw_parts(p, len as usize).to_vec();
        let _ = buf.Unlock();
        Ok(v)
    }
}

/// The parameter-set NAL units (SPS/PPS, plus VPS for HEVC) from an
/// Annex-B keyframe, with their start codes.
pub fn parameter_sets(data: &[u8], hevc: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for nal in annexb_units(data) {
        if nal.is_empty() {
            continue;
        }
        let keep = if hevc { matches!((nal[0] >> 1) & 0x3f, 32..=34) } else { matches!(nal[0] & 0x1f, 7 | 8) };
        if keep {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
    }
    out
}

fn annexb_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut units = Vec::new();
    for (k, &s) in starts.iter().enumerate() {
        let mut e = if k + 1 < starts.len() { starts[k + 1] - 3 } else { data.len() };
        while e > s && data[e - 1] == 0 {
            e -= 1;
        }
        units.push(&data[s..e]);
    }
    units
}
