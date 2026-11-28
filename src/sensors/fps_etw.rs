//! Game FPS from Windows event tracing (the PresentMon approach). Counts the
//! frames a game presents through DXGI (D3D10/11/12) and D3D9, so it
//! matches Steam/PresentMon: frames the game renders, not driver-generated
//! ones (e.g. AMD Fluid Motion Frames). No injection. Needs admin rights.
//!
//! A frame is counted when a Present_Start/Present_Stop pair on the same
//! thread succeeds and wasn't a DXGI_PRESENT_TEST probe. Frames are kept
//! per swap chain (a game may have several); the busiest one is reported.
//! Windows delivers events in ~1 s batches, so FPS is measured with the
//! events' own timestamps, not their arrival time.

use anyhow::{anyhow, Result};
use ferrisetw::parser::{Parser, Pointer};
use ferrisetw::provider::{EventFilter, Provider};
use ferrisetw::trace::UserTrace;
use ferrisetw::{EventRecord, SchemaLocator};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Microsoft-Windows-DXGI provider.
const DXGI: &str = "CA11C036-0102-4A2D-A6AD-F03CFED5D3C9";
/// Microsoft-Windows-D3D9 provider.
const D3D9: &str = "783ACA0A-790E-4D7F-8451-AA850511C6B9";
const DXGI_PRESENT_TEST: u32 = 0x1;

fn ids(pairs: &[(u16, u16)]) -> Vec<u16> {
    pairs.iter().flat_map(|&(a, b)| [a, b]).collect()
}

/// FILETIME units (100 ns).
const SECOND: i64 = 10_000_000;
const KEEP: i64 = 3 * SECOND;
/// If no event at all arrived for this long, the counts are stale.
const STALE: Duration = Duration::from_secs(4);
/// ETW flushes buffers about once a second; events can arrive this late.
const DELIVERY_DELAY: i64 = 3 * SECOND / 2;

#[derive(Default)]
struct State {
    /// thread id -> (pid, swap chain, was a test present)
    pending: HashMap<u32, (u32, usize, bool)>,
    /// (pid, swap chain) -> frame timestamps (ETW event time)
    frames: HashMap<(u32, usize), VecDeque<i64>>,
    /// newest event timestamp seen: everything up to here has arrived
    latest: i64,
    /// when (monotonic) that newest event arrived. Event timestamps are only
    /// compared with each other, never with the wall clock, so a system clock
    /// change can't make fresh frames look stale.
    latest_arrival: Option<Instant>,
    /// process id -> its creation time, for processes ETW has measured. The
    /// creation time ties the marker to that process's lifetime, so a reused
    /// PID (a different program) isn't mistaken for it.
    seen: HashMap<u32, Option<u64>>,
}

/// Creation time of a process (FILETIME as u64), if it can be queried.
fn process_creation_time(pid: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let z = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut c, mut e, mut k, mut u) = (z(), z(), z(), z());
        let ok = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) != 0;
        CloseHandle(h);
        ok.then(|| ((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64)
    }
}

type Shared = Arc<Mutex<State>>;

/// (start, stop) event id pairs: DXGI Present, DXGI PresentMultiplaneOverlay,
/// and D3D9 Present.
const DXGI_PAIRS: &[(u16, u16)] = &[(42, 43), (55, 56)];
const D3D9_PAIRS: &[(u16, u16)] = &[(1, 2)];

fn on_event(state: &Shared, r: &EventRecord, loc: &SchemaLocator, pairs: &[(u16, u16)], chain_field: &str, is_dxgi: bool) {
    let id = r.event_id();
    let is_start = pairs.iter().any(|p| p.0 == id);
    let is_stop = pairs.iter().any(|p| p.1 == id);
    if !is_start && !is_stop {
        return;
    }
    let ts = r.raw_timestamp();
    let schema = loc.event_schema(r).ok();
    let parser = schema.as_ref().map(|s| Parser::create(r, s));
    let Ok(mut st) = state.lock() else { return };
    if ts >= st.latest {
        st.latest = ts;
        st.latest_arrival = Some(Instant::now());
    }

    if is_start {
        let chain = parser
            .as_ref()
            .and_then(|p| p.try_parse::<Pointer>(chain_field).ok())
            .map(|p| *p)
            .unwrap_or(0);
        let flags = parser.as_ref().and_then(|p| p.try_parse::<u32>("Flags").ok()).unwrap_or(0);
        let test = is_dxgi && flags & DXGI_PRESENT_TEST != 0;
        st.pending.insert(r.thread_id(), (r.process_id(), chain, test));
    } else if let Some((pid, chain, test)) = st.pending.remove(&r.thread_id()) {
        // Only S_OK is a shown frame. Every other success code from DXGI or
        // D3D9 (occluded, mode change, no desktop access, ...) means nothing
        // was presented.
        let ok = parser.as_ref().and_then(|p| p.try_parse::<u32>("Result").ok()).is_none_or(|hr| hr == 0);
        if ok && !test {
            if !st.seen.contains_key(&pid) {
                let created = process_creation_time(pid);
                st.seen.insert(pid, created);
            }
            let q = st.frames.entry((pid, chain)).or_default();
            q.push_back(ts);
            while q.front().is_some_and(|t| ts - *t > KEEP) {
                q.pop_front();
            }
        }
    }
}

pub struct EtwFps {
    _trace: UserTrace,
    state: Shared,
}

impl EtwFps {
    /// Start a trace session called `session`. `stop_stale` stops a session
    /// of that name left behind by a crashed run (only the single-instance
    /// app should do this; diagnostics use their own unique name).
    pub fn start(session: &str, stop_stale: bool) -> Result<Self> {
        // Held for the whole start, so a quit can't slip in between "not
        // shutting down" and the session being registered.
        let gate = SHUTTING_DOWN.lock().unwrap_or_else(|p| p.into_inner());
        if *gate {
            return Err(anyhow!("Lumora is quitting"));
        }
        let state: Shared = Arc::default();
        let build = || {
            let s1 = state.clone();
            // Filter at the source so only Present events are emitted at all.
            let dxgi = Provider::by_guid(DXGI)
                .add_filter(EventFilter::ByEventIds(ids(DXGI_PAIRS)))
                .add_callback(move |r: &EventRecord, l: &SchemaLocator| {
                    on_event(&s1, r, l, DXGI_PAIRS, "pIDXGISwapChain", true)
                })
                .build();
            let s2 = state.clone();
            let d3d9 = Provider::by_guid(D3D9)
                .add_filter(EventFilter::ByEventIds(ids(D3D9_PAIRS)))
                .add_callback(move |r: &EventRecord, l: &SchemaLocator| {
                    on_event(&s2, r, l, D3D9_PAIRS, "pSwapchain", false)
                })
                .build();
            UserTrace::new().named(session.to_string()).enable(dxgi).enable(d3d9).start_and_process()
        };
        // ferrisetw registers the session before enabling providers; if a
        // later step fails the session would linger, so stop it on failure
        // (the names are always Lumora's own).
        let trace = match build() {
            Ok(t) => t,
            Err(first) if stop_stale => {
                let _ = ferrisetw::trace::stop_trace_by_name(session);
                build().map_err(|e| {
                    let _ = ferrisetw::trace::stop_trace_by_name(session);
                    anyhow!("could not start frame tracing ({first:?}, then {e:?}); accurate FPS needs administrator rights")
                })?
            }
            Err(e) => {
                let _ = ferrisetw::trace::stop_trace_by_name(session);
                return Err(anyhow!("could not start frame tracing ({e:?}); accurate FPS needs administrator rights"));
            }
        };
        Ok(Self { _trace: trace, state })
    }

    /// Has ETW ever measured this process? If so, a missing FPS reading means
    /// it's idle, not unmeasurable, and the driver count must not stand in.
    pub fn measured(&self, pid: u32) -> bool {
        let Ok(mut st) = self.state.lock() else { return false };
        match st.seen.get(&pid).copied() {
            None => false,
            // Same PID but a different process (PID reuse): forget the old one.
            Some(created) if created.is_some() && created != process_creation_time(pid) => {
                st.seen.remove(&pid);
                false
            }
            Some(_) => true,
        }
    }

    /// FPS of `pid`'s busiest swap chain over the last second of delivered
    /// events, or None if it isn't presenting.
    pub fn fps(&self, pid: u32) -> Option<f32> {
        let mut st = self.state.lock().ok()?;
        let since_arrival = st.latest_arrival?.elapsed();
        if since_arrival > STALE {
            return None;
        }
        // "Now" in ETW event time: the newest event plus how long ago it
        // arrived (monotonic), so the window keeps moving if events stop.
        let now = st.latest + (since_arrival.as_nanos() / 100) as i64;
        // Starts whose stop never came (dropped events, exiting threads) are
        // bounded whatever the target is.
        if st.pending.len() > 4096 {
            st.pending.clear();
        }
        // Drop processes/swap chains that stopped presenting.
        let global = st.latest;
        st.frames.retain(|_, q| q.back().is_some_and(|t| global - *t <= KEEP));
        if st.seen.len() > 4096 {
            st.seen.clear();
        }
        // Measure this game up to its own newest delivered frame (other
        // apps' batches may arrive ahead of the game's), but let the window
        // move on with real time, allowing for ETW's ~1 s batch delay, so a
        // frozen game drops to 0 instead of repeating its last second.
        let own_latest = st
            .frames
            .iter()
            .filter(|((p, _), _)| *p == pid)
            .filter_map(|(_, q)| q.back().copied())
            .max()?;
        let latest = own_latest.max(now - DELIVERY_DELAY);
        st.frames
            .iter()
            .filter(|((p, _), _)| *p == pid)
            .filter_map(|(_, q)| {
                let recent: Vec<i64> = q.iter().copied().filter(|t| latest - *t < SECOND).collect();
                // If this swap chain hasn't been observed for a full second
                // yet (tracing just started, or the game just began), compute
                // the rate over the time actually seen instead of treating a
                // partial batch as a whole second.
                let full = q.front().is_some_and(|first| latest - *first >= SECOND);
                if full {
                    // One frame in a full second is a valid 1 FPS.
                    (!recent.is_empty()).then_some(recent.len() as f32)
                } else if recent.len() < 2 {
                    None
                } else {
                    let span = (recent[recent.len() - 1] - recent[0]) as f32 / SECOND as f32;
                    (span > 0.05).then(|| (recent.len() - 1) as f32 / span)
                }
            })
            .fold(None, |best: Option<f32>, v| Some(best.map_or(v, |b| b.max(v))))
    }
}

// Dropping the UserTrace stops the ETW session (ferrisetw does it in Drop).

/// Once set, no new trace session may start (see `start`).
static SHUTTING_DOWN: Mutex<bool> = Mutex::new(false);

/// Block any further trace starts. After this returns, a start is either
/// finished (and can be stopped by name) or will never happen.
pub fn forbid_new_sessions() {
    *SHUTTING_DOWN.lock().unwrap_or_else(|p| p.into_inner()) = true;
}

/// Stop the app's trace session by name. ETW sessions outlive the process
/// that started them, so call this on quit (process::exit skips Drop).
pub fn stop_session(session: &str) {
    let _ = ferrisetw::trace::stop_trace_by_name(session);
}

/// Process id of the foreground window (the game being played).
pub fn foreground_pid() -> Option<u32> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        (pid != 0).then_some(pid)
    }
}
