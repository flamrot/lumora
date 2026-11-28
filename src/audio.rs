//! Audio: output and input devices (volume, mute), per-app sound (volume,
//! mute, level) and per-app output/mic choice. One COM (MTA) thread owns all
//! audio objects; the UI reads snapshots and sends commands.
//!
//! Windows itself remembers per-app volumes and per-app devices, so nothing
//! here is stored in Lumora's settings.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use windows::core::{Interface, HSTRING};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::S_OK;
use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioMeterInformation};
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eMultimedia, eRender, AudioSessionStateActive,
    AudioSessionStateExpired, EDataFlow, IAudioSessionControl2,
    IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
    DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};

/// Lumora's event context, so volume change notifications can tell our own
/// changes apart (not used yet, but cheap to pass along).
const CONTEXT: windows::core::GUID = windows::core::GUID::from_u128(0x6c1f_3a52_9d0e_4b7a_8f21_4c55_a0d3_e917);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    Output,
    Input,
}

impl Flow {
    fn data_flow(self) -> EDataFlow {
        match self {
            Flow::Output => eRender,
            Flow::Input => eCapture,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Device {
    /// Windows endpoint id (stable across restarts).
    pub id: String,
    pub name: String,
    /// The Windows default device for this direction.
    pub is_default: bool,
    /// 0.0 ..= 1.0
    pub volume: f32,
    pub muted: bool,
}

#[derive(Clone, Debug, Default)]
pub struct App {
    /// Grouping key: lower-case full exe path, or "system".
    pub key: String,
    /// Friendly name (the exe's description, e.g. "Google Chrome").
    pub name: String,
    pub pids: Vec<u32>,
    /// 0.0 ..= 1.0 (of the device volume)
    pub volume: f32,
    pub muted: bool,
    /// Current output level 0.0 ..= 1.0, for a meter.
    pub peak: f32,
    /// Playing sound right now (others played earlier and are idle).
    pub active: bool,
    /// Has an open microphone stream.
    pub uses_mic: bool,
    /// Has a playback session (volume and mute work); false for mic-only apps.
    pub has_output: bool,
    /// Output / mic chosen for this app; None = Windows default.
    pub output: Option<String>,
    pub input: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub outputs: Vec<Device>,
    pub inputs: Vec<Device>,
    pub apps: Vec<App>,
    /// Per-app device choice works on this Windows version.
    pub routing_available: bool,
    pub error: Option<String>,
}

impl Snapshot {
    pub fn default_input(&self) -> Option<&Device> {
        self.inputs.iter().find(|d| d.is_default)
    }
    pub fn default_output(&self) -> Option<&Device> {
        self.outputs.iter().find(|d| d.is_default)
    }
}

pub enum Command {
    DeviceVolume { id: String, volume: f32 },
    DeviceMute { id: String, muted: bool },
    AppVolume { key: String, volume: f32 },
    AppMute { key: String, muted: bool },
    /// Choose the output or mic for an app (None = back to the default).
    AppDevice { key: String, flow: Flow, device: Option<String> },
    /// Mute/unmute the default microphone (the mic hotkey).
    ToggleMicMute,
}

static TX: OnceLock<Mutex<Sender<Command>>> = OnceLock::new();
static LATEST: Mutex<Option<Arc<Snapshot>>> = Mutex::new(None);
/// The UI is showing audio: keep snapshots fresh.
static WATCHING: AtomicBool = AtomicBool::new(false);
/// Called (on the audio thread) after the mic hotkey toggled the mic.
static ON_MIC_TOGGLED: OnceLock<fn(bool, bool)> = OnceLock::new();

/// Start the audio thread (once).
pub fn spawn() {
    if TX.get().is_some() {
        return;
    }
    let (tx, rx) = mpsc::channel::<Command>();
    if TX.set(Mutex::new(tx)).is_err() {
        return;
    }
    let _ = std::thread::Builder::new().name("lumora-audio".into()).spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let mut audio = match Audio::new() {
                Ok(a) => a,
                Err(e) => {
                    crate::log::line(&format!("audio: unavailable: {e:#}"));
                    *LATEST.lock().unwrap() =
                        Some(Arc::new(Snapshot { error: Some(format!("{e:#}")), ..Default::default() }));
                    return;
                }
            };
            loop {
                let watching = WATCHING.load(Ordering::Relaxed);
                let wait = if watching { Duration::from_millis(150) } else { Duration::from_secs(1) };
                let first = match rx.recv_timeout(wait) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                for cmd in first.into_iter().chain(rx.try_iter()) {
                    if let Err(e) = audio.run(cmd) {
                        crate::log::line(&format!("audio: command failed: {e:#}"));
                    }
                }
                if WATCHING.load(Ordering::Relaxed) {
                    let snap = audio.snapshot();
                    *LATEST.lock().unwrap() = Some(Arc::new(snap));
                }
            }
        }));
        if result.is_err() {
            crate::log::line("audio: thread panicked; audio controls unavailable");
        }
    });
}

pub fn send(cmd: Command) {
    if let Some(tx) = TX.get() {
        let _ = tx.lock().unwrap().send(cmd);
    }
}

/// Keep snapshots fresh while the UI shows audio (cheap otherwise).
pub fn watch(on: bool) {
    WATCHING.store(on, Ordering::Relaxed);
}

pub fn latest() -> Option<Arc<Snapshot>> {
    LATEST.lock().unwrap().clone()
}

/// Feedback for the mic hotkey (e.g. an on-screen "Mic muted").
pub fn on_mic_toggled(f: fn(bool, bool)) {
    let _ = ON_MIC_TOGGLED.set(f);
}

struct Audio {
    en: IMMDeviceEnumerator,
    policy: Option<Policy>,
    /// pid -> (key, friendly name), so exe descriptions are read once.
    names: HashMap<u32, (String, String)>,
}

/// One audio session with what we need from it.
struct Session {
    key: String,
    pid: u32,
    flow: Flow,
    active: bool,
    volume: Option<ISimpleAudioVolume>,
    meter: Option<IAudioMeterInformation>,
}

impl Audio {
    unsafe fn new() -> anyhow::Result<Self> {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let policy = Policy::open();
        if policy.is_none() {
            crate::log::line("audio: per-app device choice isn't available on this Windows version");
        }
        Ok(Self { en, policy, names: HashMap::new() })
    }

    unsafe fn devices(&self, flow: Flow) -> Vec<(String, IMMDevice)> {
        let Ok(col) = self.en.EnumAudioEndpoints(flow.data_flow(), DEVICE_STATE_ACTIVE) else {
            return Vec::new();
        };
        let n = col.GetCount().unwrap_or(0);
        (0..n)
            .filter_map(|i| col.Item(i).ok())
            .filter_map(|d| device_id(&d).map(|id| (id, d)))
            .collect()
    }

    unsafe fn default_id(&self, flow: Flow, role: windows::Win32::Media::Audio::ERole) -> Option<String> {
        self.en.GetDefaultAudioEndpoint(flow.data_flow(), role).ok().and_then(|d| device_id(&d))
    }

    unsafe fn device(&self, id: &str) -> anyhow::Result<IMMDevice> {
        Ok(self.en.GetDevice(&HSTRING::from(id))?)
    }

    unsafe fn sessions(&mut self) -> Vec<Session> {
        let mut out = Vec::new();
        for flow in [Flow::Output, Flow::Input] {
            for (_, dev) in self.devices(flow) {
                let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
                let Ok(list) = mgr.GetSessionEnumerator() else { continue };
                for i in 0..list.GetCount().unwrap_or(0) {
                    let Ok(ctl) = list.GetSession(i) else { continue };
                    let state = ctl.GetState().unwrap_or(AudioSessionStateExpired);
                    if state == AudioSessionStateExpired {
                        continue;
                    }
                    let Ok(ctl2) = ctl.cast::<IAudioSessionControl2>() else { continue };
                    let system = ctl2.IsSystemSoundsSession() == S_OK;
                    let pid = ctl2.GetProcessId().unwrap_or(0);
                    let key = if system {
                        "system".to_string()
                    } else if pid == 0 {
                        continue;
                    } else {
                        match self.app_name(pid) {
                            Some((k, _)) => k,
                            None => continue,
                        }
                    };
                    out.push(Session {
                        key,
                        pid,
                        flow,
                        active: state == AudioSessionStateActive,
                        volume: ctl.cast().ok(),
                        meter: ctl.cast().ok(),
                    });
                }
            }
        }
        out
    }

    /// (key, friendly name) for a process, cached.
    fn app_name(&mut self, pid: u32) -> Option<(String, String)> {
        if let Some(v) = self.names.get(&pid) {
            return Some(v.clone());
        }
        let path = process_path(pid)?;
        let file = std::path::Path::new(&path).file_name()?.to_string_lossy().to_string();
        let name = file_description(&path)
            .filter(|d| !d.trim().is_empty())
            .unwrap_or_else(|| file.trim_end_matches(".exe").trim_end_matches(".EXE").to_string());
        // Key on the full path: two programs can share an exe name.
        let v = (path.to_lowercase(), name);
        self.names.insert(pid, v.clone());
        Some(v)
    }

    unsafe fn snapshot(&mut self) -> Snapshot {
        let mut snap = Snapshot { routing_available: self.policy.is_some(), ..Default::default() };
        for flow in [Flow::Output, Flow::Input] {
            let default = self.default_id(flow, eConsole);
            let list: Vec<Device> = self
                .devices(flow)
                .into_iter()
                .map(|(id, d)| {
                    let (volume, muted) = d
                        .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
                        .ok()
                        .map(|v| {
                            (
                                v.GetMasterVolumeLevelScalar().unwrap_or(0.0),
                                v.GetMute().map(|m| m.as_bool()).unwrap_or(false),
                            )
                        })
                        .unwrap_or((0.0, false));
                    Device { is_default: default.as_deref() == Some(id.as_str()), name: friendly_name(&d), id, volume, muted }
                })
                .collect();
            match flow {
                Flow::Output => snap.outputs = list,
                Flow::Input => snap.inputs = list,
            }
        }

        let sessions = self.sessions();
        let mut apps: Vec<App> = Vec::new();
        for s in &sessions {
            let idx = match apps.iter().position(|a| a.key == s.key) {
                Some(i) => i,
                None => {
                    let name = if s.key == "system" {
                        "System sounds".to_string()
                    } else {
                        self.names.get(&s.pid).map(|(_, n)| n.clone()).unwrap_or_else(|| s.key.clone())
                    };
                    apps.push(App { key: s.key.clone(), name, volume: -1.0, muted: true, ..Default::default() });
                    apps.len() - 1
                }
            };
            let app = &mut apps[idx];
            if !app.pids.contains(&s.pid) {
                app.pids.push(s.pid);
            }
            match s.flow {
                Flow::Input => app.uses_mic |= s.active,
                Flow::Output => {
                    app.active |= s.active;
                    app.has_output = true;
                    if let Some(v) = &s.volume {
                        if app.volume < 0.0 {
                            app.volume = v.GetMasterVolume().unwrap_or(1.0);
                        }
                        app.muted &= v.GetMute().map(|m| m.as_bool()).unwrap_or(false);
                    }
                    if let Some(m) = &s.meter {
                        app.peak = app.peak.max(m.GetPeakValue().unwrap_or(0.0));
                    }
                }
            }
        }
        for app in &mut apps {
            if app.volume < 0.0 {
                // Mic-only app: no output session to read.
                app.volume = 1.0;
                app.muted = false;
            }
            if let (Some(p), Some(&pid)) = (&self.policy, app.pids.iter().find(|&&p| p != 0)) {
                app.output = p.get(pid, Flow::Output);
                app.input = p.get(pid, Flow::Input);
            }
        }
        // Playing apps first, then by name; system sounds last.
        apps.sort_by(|a, b| {
            (a.key == "system")
                .cmp(&(b.key == "system"))
                .then(b.active.cmp(&a.active))
                .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        snap.apps = apps;
        // Forget processes that are gone.
        let live: std::collections::HashSet<u32> = sessions.iter().map(|s| s.pid).collect();
        self.names.retain(|pid, _| live.contains(pid));
        snap
    }

    unsafe fn run(&mut self, cmd: Command) -> anyhow::Result<()> {
        match cmd {
            Command::DeviceVolume { id, volume } => {
                let v = self.device(&id)?.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)?;
                v.SetMasterVolumeLevelScalar(volume.clamp(0.0, 1.0), &CONTEXT)?;
            }
            Command::DeviceMute { id, muted } => {
                let v = self.device(&id)?.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)?;
                v.SetMute(muted, &CONTEXT)?;
            }
            Command::AppVolume { key, volume } => {
                for s in self.sessions().iter().filter(|s| s.key == key && s.flow == Flow::Output) {
                    if let Some(v) = &s.volume {
                        v.SetMasterVolume(volume.clamp(0.0, 1.0), &CONTEXT)?;
                    }
                }
            }
            Command::AppMute { key, muted } => {
                for s in self.sessions().iter().filter(|s| s.key == key && s.flow == Flow::Output) {
                    if let Some(v) = &s.volume {
                        v.SetMute(muted, &CONTEXT)?;
                    }
                }
            }
            Command::AppDevice { key, flow, device } => {
                let mut pids: Vec<u32> =
                    self.sessions().iter().filter(|s| s.key == key && s.pid != 0).map(|s| s.pid).collect();
                let Some(policy) = &self.policy else { anyhow::bail!("per-app devices aren't available") };
                pids.sort_unstable();
                pids.dedup();
                for pid in pids {
                    policy.set(pid, flow, device.as_deref())?;
                }
            }
            Command::ToggleMicMute => {
                // "Mic muted" must mean no mic is live, also one an app was
                // pointed at in Lumora: the default mic decides the new state
                // and every active mic follows it.
                let default = self.default_id(Flow::Input, eConsole);
                let mut ids: Vec<String> = self.devices(Flow::Input).into_iter().map(|(id, _)| id).collect();
                if let Some(d) = &default {
                    ids.retain(|i| i != d);
                    ids.insert(0, d.clone());
                }
                let mut muted = None;
                let mut failed = 0;
                for id in ids {
                    let r = self.device(&id).and_then(|d| Ok(d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)?)).and_then(|v| {
                        let target = *muted.get_or_insert_with(|| !v.GetMute().map(|m| m.as_bool()).unwrap_or(false));
                        Ok(v.SetMute(target, &CONTEXT)?)
                    });
                    if let Err(e) = r {
                        failed += 1;
                        crate::log::line(&format!("audio: couldn't (un)mute a mic: {e:#}"));
                    }
                }
                if let (Some(m), Some(f)) = (muted, ON_MIC_TOGGLED.get()) {
                    // (new state, whether every mic took it)
                    f(m, failed == 0);
                }
            }
        }
        if WATCHING.load(Ordering::Relaxed) {
            *LATEST.lock().unwrap() = Some(Arc::new(self.snapshot()));
        }
        Ok(())
    }
}

unsafe fn device_id(d: &IMMDevice) -> Option<String> {
    let p = d.GetId().ok()?;
    let s = p.to_string().ok();
    CoTaskMemFree(Some(p.0 as *const c_void));
    s
}

unsafe fn friendly_name(d: &IMMDevice) -> String {
    d.OpenPropertyStore(STGM_READ)
        .and_then(|ps| ps.GetValue(&PKEY_Device_FriendlyName))
        .map(|v| v.to_string())
        .unwrap_or_default()
}

fn process_path(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0;
        CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// The "File description" from an exe's version info (e.g. "Google Chrome").
fn file_description(path: &str) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    let wpath = crate::pawnio::wide(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(wpath.as_ptr(), std::ptr::null_mut());
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoW(wpath.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let query = |q: &str| -> Option<(*const c_void, u32)> {
            let wq = crate::pawnio::wide(q);
            let mut ptr: *mut c_void = std::ptr::null_mut();
            let mut len = 0u32;
            (VerQueryValueW(data.as_ptr().cast(), wq.as_ptr(), &mut ptr, &mut len) != 0 && !ptr.is_null() && len > 0)
                .then_some((ptr as *const c_void, len))
        };
        let mut langs: Vec<(u16, u16)> = Vec::new();
        if let Some((p, len)) = query("\\VarFileInfo\\Translation") {
            let pairs = std::slice::from_raw_parts(p as *const u16, (len / 2) as usize);
            langs.extend(pairs.chunks_exact(2).map(|c| (c[0], c[1])));
        }
        // Common fallbacks: US English with Unicode / Western code pages.
        langs.extend([(0x0409, 0x04B0), (0x0409, 0x04E4)]);
        for (lang, cp) in langs {
            if let Some((p, len)) = query(&format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\FileDescription")) {
                let chars = std::slice::from_raw_parts(p as *const u16, len as usize);
                let end = chars.iter().position(|&c| c == 0).unwrap_or(chars.len());
                let s = String::from_utf16_lossy(&chars[..end]).trim().to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
        None
    }
}

/// Windows' internal per-app default device setting (what Settings >
/// Sound > "App volume and device preferences" uses). Undocumented, so it
/// is opened defensively and simply unavailable if it doesn't match.
struct Policy(*mut c_void);

/// Interface ids: Windows 10 21H2 / Windows 11 and later, then older builds.
const POLICY_IIDS: [u128; 2] =
    [0xab3d4648_e242_459f_b02f_541c70306324, 0x2a59116d_6c4f_45e0_a74f_707e3fef9258];
/// vtable slots after IInspectable (6) and 19 methods we don't use.
const SLOT_SET: usize = 25;
const SLOT_GET: usize = 26;
const MMDEVAPI_TOKEN: &str = r"\\?\SWD#MMDEVAPI#";
const RENDER_SUFFIX: &str = "#{e6327cad-dcec-4949-ae8a-991e976a79d2}";
const CAPTURE_SUFFIX: &str = "#{2eef81be-33fa-4800-9670-1cd474972c3f}";

type SetFn = unsafe extern "system" fn(*mut c_void, u32, i32, i32, *mut c_void) -> i32;
type GetFn = unsafe extern "system" fn(*mut c_void, u32, i32, i32, *mut *mut c_void) -> i32;

impl Policy {
    unsafe fn open() -> Option<Self> {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
        type RoGetActivationFactory =
            unsafe extern "system" fn(*mut c_void, *const windows_sys::core::GUID, *mut *mut c_void) -> i32;
        // combase.dll is always loaded in a COM process; load it from
        // System32 explicitly anyway (never from the app folder).
        let lib = LoadLibraryExW(crate::pawnio::wide("combase.dll").as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if lib.is_null() {
            return None;
        }
        let proc = GetProcAddress(lib, c"RoGetActivationFactory".as_ptr().cast())?;
        let ro_get_activation_factory: RoGetActivationFactory = std::mem::transmute(proc);
        let class = HSTRING::from("Windows.Media.Internal.AudioPolicyConfig");
        for iid in POLICY_IIDS {
            let iid = windows_sys::core::GUID::from_u128(iid);
            let mut p: *mut c_void = std::ptr::null_mut();
            let hr = ro_get_activation_factory(raw_hstring(&class), &iid, &mut p);
            if hr >= 0 && !p.is_null() {
                return Some(Policy(p));
            }
        }
        None
    }

    unsafe fn slot(&self, n: usize) -> *const c_void {
        let vtable = *(self.0 as *const *const *const c_void);
        *vtable.add(n)
    }

    fn suffix(flow: Flow) -> &'static str {
        match flow {
            Flow::Output => RENDER_SUFFIX,
            Flow::Input => CAPTURE_SUFFIX,
        }
    }

    unsafe fn set(&self, pid: u32, flow: Flow, device: Option<&str>) -> anyhow::Result<()> {
        let value = match device {
            Some(id) => HSTRING::from(format!("{MMDEVAPI_TOKEN}{id}{}", Self::suffix(flow))),
            None => HSTRING::new(),
        };
        let set: SetFn = std::mem::transmute(self.slot(SLOT_SET));
        for role in [eConsole, eMultimedia, eCommunications] {
            let hr = set(self.0, pid, flow.data_flow().0, role.0, raw_hstring(&value));
            if hr < 0 {
                anyhow::bail!("couldn't set the app's device (0x{:08X})", hr as u32);
            }
        }
        Ok(())
    }

    unsafe fn get(&self, pid: u32, flow: Flow) -> Option<String> {
        let get: GetFn = std::mem::transmute(self.slot(SLOT_GET));
        let mut out: *mut c_void = std::ptr::null_mut();
        if get(self.0, pid, flow.data_flow().0, eMultimedia.0, &mut out) < 0 || out.is_null() {
            return None;
        }
        // Take ownership so it's freed.
        let s: HSTRING = std::mem::transmute(out);
        let s = s.to_string_lossy();
        let id = s.strip_prefix(MMDEVAPI_TOKEN).unwrap_or(&s);
        let id = id.strip_suffix(Self::suffix(flow)).unwrap_or(id);
        (!id.is_empty()).then(|| id.to_string())
    }
}

impl Drop for Policy {
    fn drop(&mut self) {
        unsafe {
            let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(self.slot(2));
            release(self.0);
        }
    }
}

/// The raw HSTRING handle (borrowed; `h` keeps it alive).
fn raw_hstring(h: &HSTRING) -> *mut c_void {
    unsafe { std::mem::transmute_copy(h) }
}
