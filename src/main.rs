// Always a windowed app (debug builds too), so launching Lumora never opens
// a console window. Command-line options attach to the terminal instead.
#![windows_subsystem = "windows"]
// Linux/macOS build stubs for features still to come; their unused items
// are expected there.
#![cfg_attr(not(windows), allow(dead_code))]

mod app;
#[cfg_attr(not(windows), path = "platform/unix/audio.rs")]
mod audio;
mod audio_types;
#[cfg_attr(not(windows), path = "platform/unix/autostart.rs")]
mod autostart;
#[cfg_attr(not(windows), path = "platform/unix/clips.rs")]
mod clips;
mod clips_types;
mod config;
mod deck_setup;
mod deck_sup;
#[cfg_attr(not(windows), path = "platform/unix/deck_unelevated.rs")]
mod deck_unelevated;
mod devices;
mod effects;
mod fan_types;
#[cfg_attr(not(windows), path = "platform/unix/fans.rs")]
mod fans;
#[cfg_attr(not(windows), path = "platform/unix/gaming.rs")]
mod gaming;
mod icon_art;
mod log;
#[cfg_attr(not(windows), path = "platform/unix/overlay.rs")]
mod overlay;
mod overlay_types;
#[cfg_attr(not(windows), path = "platform/unix/pawnio.rs")]
mod pawnio;
#[cfg_attr(not(windows), path = "platform/unix/power.rs")]
mod power;
mod platform;
mod power_types;
mod profiles;
mod sensors;
mod shared;
mod smbus;
#[cfg_attr(not(windows), path = "platform/unix/toast.rs")]
mod toast;
#[cfg_attr(not(windows), path = "platform/unix/tray.rs")]
mod tray;
mod ui;
mod worker;

use devices::Rgb;

fn parse_hex(s: &str) -> Option<Rgb> {
    let s = s.trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(s, 16).ok()?;
    Some(Rgb::new((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

/// Minimal HID report-descriptor walk: returns (kind, report id, byte size).
fn parse_reports(d: &[u8]) -> Vec<(&'static str, u8, usize)> {
    let (mut id, mut size, mut count) = (0u8, 0u32, 0u32);
    let mut totals: Vec<(&'static str, u8, u32)> = Vec::new();
    let mut i = 0;
    while i < d.len() {
        let prefix = d[i];
        let len = match prefix & 0x03 { 3 => 4, n => n as usize };
        let mut val = 0u32;
        for k in 0..len {
            val |= (*d.get(i + 1 + k).unwrap_or(&0) as u32) << (8 * k);
        }
        let kind = match prefix & 0xFC {
            0x84 => { id = val as u8; None }
            0x74 => { size = val; None }
            0x94 => { count = val; None }
            0x80 => Some("input"),
            0x90 => Some("output"),
            0xB0 => Some("feature"),
            _ => None,
        };
        if let Some(k) = kind {
            match totals.iter_mut().find(|t| t.0 == k && t.1 == id) {
                Some(t) => t.2 += size * count,
                None => totals.push((k, id, size * count)),
            }
        }
        i += 1 + len;
    }
    totals.into_iter().map(|(k, id, bits)| (k, id, bits.div_ceil(8) as usize)).collect()
}

/// Set by Ctrl+C during `--sensors`; the sampling loop sees it, drops its
/// sampler (stopping the ETW trace on the thread that owns it) and exits.
static CANCELLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set by the sampling loop once its trace has been dropped.
static CLEANED: (std::sync::Mutex<bool>, std::sync::Condvar) =
    (std::sync::Mutex::new(false), std::sync::Condvar::new());

fn mark_cleaned() {
    let (lock, cv) = &CLEANED;
    *lock.lock().unwrap_or_else(|p| p.into_inner()) = true;
    cv.notify_all();
}

#[cfg(windows)]
unsafe extern "system" fn on_console_ctrl(ctrl: u32) -> windows_sys::Win32::Foundation::BOOL {
    use windows_sys::Win32::System::Console::{CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT};
    CANCELLED.store(true, std::sync::atomic::Ordering::SeqCst);
    // For close/logoff/shutdown Windows ends the process as soon as this
    // returns, so wait (bounded; Windows allows ~5 s) for the trace cleanup.
    if matches!(ctrl, CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT) {
        let (lock, cv) = &CLEANED;
        let guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        let _ = cv.wait_timeout_while(guard, std::time::Duration::from_secs(4), |done| !*done);
    }
    1 // handled: don't terminate yet, let main clean up
}

/// Windows doesn't send console logoff/shutdown events to processes that use
/// User32 (we do), so `--sensors` also watches for WM_ENDSESSION on a hidden
/// top-level window and waits for the trace cleanup before allowing exit.
#[cfg(windows)]
fn watch_for_session_end() {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe extern "system" fn wndproc(
        h: windows_sys::Win32::Foundation::HWND,
        msg: u32,
        wp: windows_sys::Win32::Foundation::WPARAM,
        lp: windows_sys::Win32::Foundation::LPARAM,
    ) -> windows_sys::Win32::Foundation::LRESULT {
        match msg {
            WM_QUERYENDSESSION => 1,
            WM_ENDSESSION if wp != 0 => {
                CANCELLED.store(true, std::sync::atomic::Ordering::SeqCst);
                let (lock, cv) = &CLEANED;
                let guard = lock.lock().unwrap_or_else(|p| p.into_inner());
                let _ = cv.wait_timeout_while(guard, std::time::Duration::from_secs(4), |done| !*done);
                0
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
    std::thread::spawn(|| unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = pawnio::wide("LumoraCliSessionWatch");
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = hinst;
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);
        // Never shown: a hidden top-level window still receives WM_ENDSESSION.
        let hwnd = CreateWindowExW(
            0, class.as_ptr(), class.as_ptr(), WS_OVERLAPPED, 0, 0, 0, 0,
            std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The deck host is its own un-elevated process: nothing of the normal
    // startup (config, single instance, logging) may run for it.
    if args.first().map(String::as_str) == Some("--deck-host") {
        std::process::exit(lumora_deck::host_main(&args[1..]));
    }

    // No console of our own; reuse the terminal's so command-line helpers
    // can still print.
    #[cfg(windows)]
    if args.iter().any(|a| a != "--tray") {
        use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }

    // Headless helpers, handy for testing and scripting:
    //   lumora --list
    //   lumora --set ff0000
    match args.first().map(String::as_str) {
        Some("--power") => {
            // `lumora --power [saver|balanced|performance]`: show or set the mode.
            if let Some(m) = args.get(1) {
                let mode = match m.as_str() {
                    "saver" => power::Mode::Saver,
                    "balanced" => power::Mode::Balanced,
                    "performance" => power::Mode::Performance,
                    _ => anyhow::bail!("usage: lumora --power [saver|balanced|performance]"),
                };
                anyhow::ensure!(power::set(mode), "Windows refused the power plan change");
            }
            let s = power::current();
            println!(
                "mode: {}  (plan: {})",
                s.mode.map_or("custom plan", |m| m.label()),
                s.plan_name
            );
            return Ok(());
        }
        Some("--audio") => {
            // `lumora --audio`: list output/input devices and apps with sound.
            audio::spawn();
            audio::watch(true);
            let mut snap = None;
            for _ in 0..25 {
                std::thread::sleep(std::time::Duration::from_millis(200));
                snap = audio::latest();
                if snap.is_some() {
                    break;
                }
            }
            let snap = snap.ok_or_else(|| anyhow::anyhow!("audio didn't respond within 5 s"))?;
            if let Some(e) = &snap.error {
                anyhow::bail!("audio unavailable: {e}");
            }
            for (title, list) in [("Outputs", &snap.outputs), ("Inputs", &snap.inputs)] {
                println!("{title}:");
                for d in list.iter() {
                    println!(
                        "  {} {:<45} {:>3.0}%{}",
                        if d.is_default { "*" } else { " " },
                        d.name,
                        d.volume * 100.0,
                        if d.muted { " (muted)" } else { "" }
                    );
                }
            }
            let name_of = |id: &Option<String>, list: &[audio::Device]| {
                id.as_ref().map(|id| list.iter().find(|d| &d.id == id).map_or(id.clone(), |d| d.name.clone()))
            };
            println!("Apps (per-app devices {}):", if snap.routing_available { "available" } else { "unavailable" });
            for a in &snap.apps {
                println!(
                    "  {:<28} {:<18} vol {:>3.0}%{}{}{} peak {:.2}{}{}",
                    a.name,
                    a.key,
                    a.volume * 100.0,
                    if a.muted { " muted" } else { "" },
                    if a.active { " playing" } else { "" },
                    if a.uses_mic { " mic" } else { "" },
                    a.peak,
                    name_of(&a.output, &snap.outputs).map(|n| format!(" -> {n}")).unwrap_or_default(),
                    name_of(&a.input, &snap.inputs).map(|n| format!(" mic: {n}")).unwrap_or_default(),
                );
            }
            return Ok(());
        }
        #[cfg(windows)]
        Some("--sensors") => {
            // Print a few sensor snapshots (CPU temp/clocks need admin).
            // Own session name, so it never touches the app's overlay session.
            // `--sensors [PID]`: measure FPS for that process; otherwise the
            // foreground window's (which is usually this terminal).
            let target: Option<u32> = match args.get(1) {
                None => None,
                Some(p) => Some(p.parse().map_err(|_| anyhow::anyhow!("invalid process id {p:?}"))?),
            };
            // One CLI session name per Windows session, guarded by a mutex: if
            // we get the mutex, no other --sensors is running, so a session of
            // that name is an orphan from a killed run and can be replaced.
            let session = format!("{}-cli", sensors::overlay_session());
            let cli_lock = pawnio::wide(r"Local\Lumora.SensorsCli");
            let m = unsafe {
                windows_sys::Win32::System::Threading::CreateMutexW(std::ptr::null(), 0, cli_lock.as_ptr())
            };
            anyhow::ensure!(
                !m.is_null() && unsafe { windows_sys::Win32::Foundation::GetLastError() }
                    != windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS,
                "another `lumora --sensors` is already running"
            );
            // Ctrl+C must not exit before the trace is dropped: ETW sessions
            // outlive the process. The handler only signals; we clean up here.
            unsafe {
                windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_console_ctrl), 1);
            }
            watch_for_session_end();
            let cancelled = || CANCELLED.load(std::sync::atomic::Ordering::SeqCst);
            let mut s = sensors::Sampler::new(sensors::FpsMode::Trace { session: &session, stop_stale: true }, true);
            s.set_target_pid(target);
            for i in 0..6 {
                if cancelled() {
                    break;
                }
                std::thread::sleep(sensors::INTERVAL);
                if cancelled() {
                    break;
                }
                let snap = s.sample();
                if i == 0 {
                    for w in &snap.warnings {
                        println!("warning: {w}");
                    }
                    continue; // first sample only primes the usage/clock deltas
                }
                let f = |v: Option<f32>, d: usize| v.map_or("-".to_string(), |v| format!("{v:.d$}"));
                println!(
                    "FPS {} (low {} high {}) | CPU {}% max core {}% {}°C {}/{} GHz | GPU {}% {}°C hotspot {}°C {} MHz {} W VRAM {}/{} GB | RAM {}/{} GB",
                    f(snap.fps, 0), f(snap.fps_low, 0), f(snap.fps_high, 0),
                    f(snap.cpu_usage, 0), f(snap.cpu_usage_max_core, 0), f(snap.cpu_temp, 1),
                    f(snap.cpu_clock_avg_ghz, 2), f(snap.cpu_clock_max_ghz, 2),
                    f(snap.gpu_usage, 0), f(snap.gpu_temp, 0), f(snap.gpu_hotspot, 0),
                    snap.gpu_clock_mhz.map_or("-".into(), |v| v.to_string()), f(snap.gpu_power_w, 0),
                    f(snap.vram_used_gb, 1), f(snap.vram_total_gb, 1),
                    f(snap.ram_used_gb, 1), f(snap.ram_total_gb, 1),
                );
                if !snap.fans.is_empty() {
                    let fans: Vec<String> = snap
                        .fans
                        .iter()
                        .map(|fan| match fan.duty {
                            Some(d) => format!("fan{} {} rpm ({d}%)", fan.index + 1, fan.rpm),
                            None => format!("fan{} {} rpm", fan.index + 1, fan.rpm),
                        })
                        .collect();
                    println!("    {}", fans.join(" | "));
                }
            }
            drop(s); // stops the trace
            mark_cleaned();
            if cancelled() {
                std::process::exit(130);
            }
            return Ok(());
        }
        Some("--viper-probe") => {
            // Diagnostics for the Viper Steel controller at 0x77 (admin).
            // Only with the kit chosen: an ACK at 0x77 doesn't identify it.
            anyhow::ensure!(
                config::Config::load().ram_kit == config::RamKit::PatriotViperSteel,
                "set the RAM kit first: lumora --ram-kit viper-steel"
            );
            let bus = smbus::Smbus::open()?;
            anyhow::ensure!(bus.probe(0x77), "quick write to 0x77: no ack");
            println!("quick write: ack");
            // No read: reading 0x77 hangs the bus on Viper Steel kits.
            devices::patriot_viper_steel::write_led(&bus, 0, Rgb::new(255, 0, 0))?;
            println!("LED 1 set to red");
            return Ok(());
        }
        #[cfg(windows)]
        Some("--clip-test") => {
            // Record a few seconds of the screen and save them as a clip.
            let secs = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(5);
            let hevc = args.iter().any(|a| a == "hevc");
            // `app:<exe>` records only that program's sound.
            let sound = args
                .iter()
                .find_map(|a| a.strip_prefix("app:"))
                .map(|e| clips_types::SoundSource::App(e.to_lowercase()))
                .unwrap_or_default();
            let path = clips::self_test(secs, hevc, sound)?;
            println!("saved {}", path.display());
            return Ok(());
        }
        Some("--ram-id") => {
            // Which RGB kit are the sticks? Reads SPD page 1 (read-only):
            // module maker (bytes 320-321) and maker data (353-360), where
            // Patriot puts "MICSYS_D" (Viper RGB) or "PDA1" (Viper Steel RGB).
            let bus = smbus::Smbus::open()?;
            for a in 0x50..=0x57u8 {
                match bus.read_spd_byte(a, 2) {
                    Ok(0x0C) => {}
                    Ok(t) => {
                        println!("SPD 0x{a:02X}: memory type 0x{t:02X}, not DDR4");
                        continue;
                    }
                    Err(_) => continue,
                }
                let offs: Vec<u8> = [0x40, 0x41].into_iter().chain(0x61..=0x68).collect();
                match bus.read_spd_page1(a, &offs) {
                    Ok(b) => {
                        let text: String = b[2..].iter().map(|&c| if c.is_ascii_graphic() { c as char } else { '.' }).collect();
                        let kind = if &b[2..] == b"MICSYS_D" {
                            "Viper RGB (ViperRGB app protocol)"
                        } else if &b[2..6] == b"PDA1" {
                            "Viper Steel RGB (OpenRGB protocol)"
                        } else {
                            "unknown"
                        };
                        println!("SPD 0x{a:02X}: maker {:02X}{:02X}, data {:02X?} \"{text}\" -> {kind}", b[0], b[1], &b[2..]);
                    }
                    Err(e) => println!("SPD 0x{a:02X}: page 1 read failed: {e:#}"),
                }
            }
            return Ok(());
        }
        Some("--viper-app") => {
            // Replays what Patriot's ViperRGB app (MsIo32_Patriot.dll) sends
            // for a static colour, write-only to 0x77: SetPattern(0) =
            // start frame, static, palette 0x36..0x3A, mode 0; then
            // SetRGB = colour registers 0x3B..0x3F. Each register write is
            // (reg, R) then (G, B). `lumora --viper-app [r g b]`.
                        let rest: Vec<u8> = std::env::args().skip(2).filter_map(|s| s.parse().ok()).collect();
            let (r, g, b) = match rest[..] {
                [r, g, b] => (r, g, b),
                _ => (0, 255, 0),
            };
            let bus = smbus::Smbus::open()?;
            // Both Patriot controllers ACK 0x77: only send this protocol to
            // sticks whose SPD says they are Viper RGB.
            anyhow::ensure!(
                devices::patriot_viper::identify(&bus) == Some(devices::patriot_viper::Kit::Viper),
                "no Patriot Viper RGB sticks found (lumora --ram-id shows what is installed)"
            );
            anyhow::ensure!(bus.probe(0x77), "quick write to 0x77: no ack");
            let w = |reg: u8, v0: u8, v1: u8, v2: u8| bus.write_byte_data_pair(0x77, (reg, v0), (v1, v2));
            w(0xFF, 0xFF, 0xFF, 0xFF)?; // start frame
            w(0x01, 0x04, 0x00, 0x00)?; // static
            for led in 0..5u8 {
                w(0x36 + led, r, g, b)?; // pattern palette
            }
            // Mode 0 is "dark"; 7 is direct (per-LED colours).
            let mode: u8 = std::env::var("VIPER_MODE").ok().and_then(|m| m.parse().ok()).unwrap_or(7);
            w(0x03, mode, 0x00, 0x00)?;
            for led in 0..5u8 {
                w(0x3B + led, r, g, b)?; // SetRGB
            }
            if std::env::var("VIPER_APPLY").is_ok() {
                for led in 0..5u8 {
                    w(0x30 + led, r, g, b)?; // direct colour registers
                }
                w(0x35, 0x01, 0x00, 0x00)?; // apply
            }
            println!("sent colour {r},{g},{b} the ViperRGB app's way");
            return Ok(());
        }
        Some("--viper-experiment") => {
            // Write-only experiment on the Viper controller at 0x77 (admin):
            // A) direct-mode sequence + RED via Viper Steel regs 0x17..0x1B
            // B) direct-mode sequence + BLUE via original Viper regs 0x30..0x34 + apply
            anyhow::ensure!(
                config::Config::load().ram_kit == config::RamKit::PatriotViperSteel,
                "set the RAM kit first: lumora --ram-kit viper-steel"
            );
            let bus = smbus::Smbus::open()?;
            anyhow::ensure!(bus.probe(0x77), "quick write to 0x77: no ack");
            // Viper register write: (reg, v0) then (v2, v1), as one locked pair.
            let w = |reg: u8, v0: u8, v1: u8, v2: u8| bus.write_byte_data_pair(0x77, (reg, v0), (v2, v1));
            let direct_mode = || -> anyhow::Result<()> {
                w(0xFF, 0xFF, 0xFF, 0xFF)?; // start frame
                w(0x01, 0x04, 0x00, 0x00)?; // static
                w(0x03, 0x07, 0x00, 0x00) // mode = direct
            };
            println!("A: direct mode + red via 0x17..0x1B");
            direct_mode()?;
            for led in 0..5u8 {
                w(0x17 + led, 0xFF, 0x00, 0x00)?; // R=ff, B=00, G=00
            }
            println!("A done; waiting 8 s");
            std::thread::sleep(std::time::Duration::from_secs(8));
            println!("B: direct mode + blue via 0x30..0x34 + apply");
            direct_mode()?;
            for led in 0..5u8 {
                w(0x30 + led, 0x00, 0xFF, 0x00)?; // R=00, B=ff, G=00
            }
            w(0x35, 0x01, 0x00, 0x00)?; // apply
            println!("B done");
            return Ok(());
        }
        Some("--smbus-map") => {
            // Read-only map of both chipset SMBus ports (admin). Never reads
            // 0x77; SPD (0x50..0x53) is read with one memory-type byte only.
            let bus = smbus::Smbus::open()?;
            for port in [0u8, 1] {
                match bus.select_port(port) {
                    Ok(_) => {}
                    Err(e) => {
                        println!("port {port}: could not select ({e:#})");
                        continue;
                    }
                }
                let (ctrl, base) = bus.identity()?;
                println!("== port {port} ({ctrl} @ 0x{base:04X})");
                for a in 0x50..=0x53u8 {
                    match bus.read_spd_byte(a, 2) {
                        Ok(t) => println!("   SPD 0x{a:02X}: memory type 0x{t:02X}{}", if t == 0x0C { " (DDR4) <- RAM stick" } else { "" }),
                        Err(_) => println!("   SPD 0x{a:02X}: -"),
                    }
                }
                let hits: Vec<String> = (0x08..0x77u8)
                    .filter(|&a| !smbus::is_forbidden(a))
                    .filter_map(|a| bus.read_byte_data(a, 0x00).ok().map(|v| format!("0x{a:02X}={v:02x}")))
                    .collect();
                println!("   other devices (read): {}", if hits.is_empty() { "none".into() } else { hits.join(" ") });
                println!("   0x77 quick-write ack: {}", bus.probe(0x77));
            }
            let _ = bus.select_port(0);
            return Ok(());
        }
        #[cfg(windows)]
        Some("--fan-test") => {
            // `lumora --fan-test <fan#> <duty%>` (admin): hold one fan at a
            // duty for 10 s, printing RPM, then hand it back to the BIOS.
            anyhow::ensure!(!tray::instance_running(), "Quit Lumora first (it may be controlling fans).");
            let fan: usize = args.get(1).and_then(|s| s.parse::<usize>().ok()).filter(|&n| (1..=7).contains(&n))
                .ok_or_else(|| anyhow::anyhow!("usage: lumora --fan-test <fan 1-7> <duty 30-100>"))? - 1;
            let duty: u8 = args.get(2).and_then(|s| s.parse().ok()).filter(|&d| (fans::MIN_DUTY..=100).contains(&d))
                .ok_or_else(|| anyhow::anyhow!("duty must be {}-100", fans::MIN_DUTY))?;
            // Ctrl+C / closing the console stops the test early; the fan is
            // still handed back (the handler waits for that on close).
            unsafe {
                windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_console_ctrl), 1);
            }
            // Sign-out isn't delivered to console handlers in a User32 process.
            watch_for_session_end();
            println!("fan{}: holding {duty}% for 10 s (BIOS settings saved to disk first)", fan + 1);
            let result = fans::test_fan(fan, duty, |s, rpm| {
                println!("  {s:>2}s: {} rpm", rpm.map_or("-".to_string(), |r| r.to_string()));
                s < 10 && !CANCELLED.load(std::sync::atomic::Ordering::SeqCst)
            });
            mark_cleaned();
            // Only claim the hand-back when it actually succeeded.
            if result.is_ok() {
                println!("  handed back to the BIOS");
            }
            return result;
        }
        Some("--autostart") => {
            // Elevated helper used by the "Start with Windows" toggle.
            let enable = match args.get(1).map(String::as_str) {
                Some("on") => true,
                Some("off") => false,
                _ => anyhow::bail!("usage: lumora --autostart on|off <user SID>"),
            };
            // The SID of the account that asked (UAC may be approved by a
            // different admin account; the task must be for the requester).
            let sid = args.get(2).ok_or_else(|| anyhow::anyhow!("usage: lumora --autostart on|off <user SID>"))?;
            autostart::apply_elevated(enable, sid)?;
            return Ok(());
        }
        Some("--update") => {
            // Install this exe over the Start-with-Windows copy and start it.
            // Re-running the "on" path does the elevated copy (it quits the
            // running copy first) and refreshes the task: one UAC prompt.
            anyhow::ensure!(autostart::is_enabled(), "Start with Windows is off, so there is no installed copy to update. Turn it on in Settings first.");
            autostart::set(true)?;
            if autostart::run_task_now().is_ok() {
                println!("updated and restarted Lumora {}", env!("CARGO_PKG_VERSION"));
            } else {
                println!("updated to {}; it starts at next sign-in", env!("CARGO_PKG_VERSION"));
            }
            return Ok(());
        }
        Some("--ram-kit") => {
            // `lumora --ram-kit auto|viper-steel|none`: which RAM lighting to drive.
            let kit = match args.get(1).map(String::as_str) {
                Some("auto") => config::RamKit::Auto,
                Some("viper-steel") => config::RamKit::PatriotViperSteel,
                Some("none") => config::RamKit::None,
                _ => anyhow::bail!("usage: lumora --ram-kit auto|viper-steel|none"),
            };
            anyhow::ensure!(
                !tray::instance_running(),
                "Quit Lumora from the tray first, then run this again."
            );
            let mut cfg = config::Config::load();
            cfg.ram_kit = kit;
            cfg.try_save()?;
            println!("RAM kit set to {kit:?}");
            return Ok(());
        }
        Some("--list") => {
            let (devs, warnings) = devices::discover_all(config::Config::load().ram_kit);
            for w in warnings {
                eprintln!("warning: {w}");
            }
            if devs.is_empty() {
                println!("No lighting devices found.");
            }
            for d in devs {
                let zones: Vec<_> = d.zones().iter().map(|z| z.name.as_str()).collect();
                println!("{}  [{}]  zones: {}", d.name(), d.id(), zones.join(", "));
            }
            return Ok(());
        }
        Some("--hid-list") => {
            // List every HID interface, optionally filtered by VID (hex).
            let vid = args.get(1).and_then(|s| u16::from_str_radix(s, 16).ok());
            let api = hidapi::HidApi::new()?;
            for d in api.device_list().filter(|d| vid.is_none_or(|v| d.vendor_id() == v)) {
                println!(
                    "{:04x}:{:04x} if={} page=0x{:04x} usage=0x{:04x} mfr={:?} product={:?} serial={:?}\n    {}",
                    d.vendor_id(), d.product_id(), d.interface_number(), d.usage_page(), d.usage(),
                    d.manufacturer_string().unwrap_or(""), d.product_string().unwrap_or(""),
                    d.serial_number().unwrap_or(""), d.path().to_string_lossy()
                );
            }
            return Ok(());
        }
        Some("--lamparray") => {
            // Test Dynamic Lighting devices, including ones another backend
            // drives: `lumora --lamparray [rrggbb]` lists them and, with a
            // colour, sets every lamp for 5 s, then hands control back.
            let color = match args.get(1) {
                Some(s) => Some(parse_hex(s).ok_or_else(|| anyhow::anyhow!("usage: lumora --lamparray [rrggbb]"))?),
                None => None,
            };
            anyhow::ensure!(
                color.is_none() || !tray::instance_running(),
                "Quit Lumora from the tray first: it may be controlling these devices."
            );
            let api = hidapi::HidApi::new()?;
            let (mut found, warns) = devices::lamparray::discover_all(&api);
            for w in warns {
                println!("warning: {w}");
            }
            for d in &mut found {
                let zones: Vec<String> = d.zones().iter().map(|z| z.name.clone()).collect();
                println!("{} [{}]: zones {:?}, min interval {:?}", d.name(), d.id(), zones, d.min_interval());
                if let Some(rgb) = color {
                    match d.set_all(rgb) {
                        Ok(()) => println!("  set to {:02x}{:02x}{:02x}", rgb.r, rgb.g, rgb.b),
                        Err(e) => println!("  set failed: {e:#}"),
                    }
                }
            }
            if color.is_some() && !found.is_empty() {
                std::thread::sleep(std::time::Duration::from_secs(5));
            }
            return Ok(());
        }
        Some("--hid-reports") => {
            // Read-only: the reports a device declares in its descriptor.
            // `lumora --hid-reports <vid> <pid>` (hex).
            let vid = args.get(1).and_then(|s| u16::from_str_radix(s, 16).ok()).ok_or_else(|| anyhow::anyhow!("usage: --hid-reports <vid> <pid>"))?;
            let pid = args.get(2).and_then(|s| u16::from_str_radix(s, 16).ok()).ok_or_else(|| anyhow::anyhow!("usage: --hid-reports <vid> <pid>"))?;
            let api = hidapi::HidApi::new()?;
            for info in api.device_list().filter(|d| d.vendor_id() == vid && d.product_id() == pid) {
                println!("== page 0x{:04x} usage 0x{:04x} if {}", info.usage_page(), info.usage(), info.interface_number());
                let dev = match info.open_device(&api) {
                    Ok(d) => d,
                    Err(e) => {
                        println!("   can't open: {e}");
                        continue;
                    }
                };
                let mut buf = [0u8; 4096];
                match dev.get_report_descriptor(&mut buf) {
                    Ok(n) => match devices::hid_descriptor::parse(&buf[..n]) {
                        Ok(reports) => {
                            for r in reports {
                                println!(
                                    "   {:?} report 0x{:02X}: {} bytes, collection {:04x}:{:04x}, {} fields",
                                    r.kind, r.id, r.len(), r.collection_usage.0, r.collection_usage.1, r.fields.len()
                                );
                                if args.get(3).is_some_and(|a| a == "-v") {
                                    for f in &r.fields {
                                        println!(
                                            "      page {:04x} usages {:02x?} @bit {} {}x{} bits{}",
                                            f.usage_page, f.usages, f.bit_offset, f.count, f.bits, if f.constant { " const" } else { "" }
                                        );
                                    }
                                }
                            }
                        }
                        Err(e) => println!("   descriptor parse failed: {e:#}"),
                    },
                    Err(e) => println!("   no descriptor: {e}"),
                }
            }
            return Ok(());
        }
        Some("--hid-probe") => {
            // Read-only: descriptor + GET feature reports on vendor pages.
            let vid = args.get(1).and_then(|s| u16::from_str_radix(s, 16).ok()).unwrap_or(0x28e9);
            let pid = args.get(2).and_then(|s| u16::from_str_radix(s, 16).ok()).unwrap_or(0x3214);
            let api = hidapi::HidApi::new()?;
            for info in api.device_list().filter(|d| d.vendor_id() == vid && d.product_id() == pid && d.usage_page() >= 0xFF00) {
                println!("== page 0x{:04x} usage 0x{:04x} if {}", info.usage_page(), info.usage(), info.interface_number());
                let dev = match info.open_device(&api) {
                    Ok(d) => d,
                    Err(e) => { println!("   open failed: {e}"); continue; }
                };
                let mut desc = [0u8; 4096];
                let reports = match dev.get_report_descriptor(&mut desc) {
                    Ok(n) => {
                        let hex: Vec<String> = desc[..n].iter().map(|b| format!("{b:02x}")).collect();
                        println!("   descriptor ({n} bytes): {}", hex.join(" "));
                        parse_reports(&desc[..n])
                    }
                    Err(e) => { println!("   descriptor failed: {e}"); vec![] }
                };
                for (kind, id, bytes) in &reports {
                    println!("   {kind:<7} report id 0x{id:02x}: {bytes} bytes");
                }
                for (_, id, bytes) in reports.iter().filter(|r| r.0 == "feature") {
                    let mut buf = vec![0u8; bytes + 1];
                    buf[0] = *id;
                    match dev.get_feature_report(&mut buf) {
                        Ok(n) => {
                            let hex: Vec<String> = buf[..n].iter().map(|b| format!("{b:02x}")).collect();
                            println!("   GET feature 0x{id:02x} -> {}", hex.join(" "));
                        }
                        Err(e) => println!("   GET feature 0x{id:02x} failed: {e}"),
                    }
                }
                // Anything the interface sends on its own?
                let mut rx = [0u8; 128];
                if let Ok(n) = dev.read_timeout(&mut rx, 300) {
                    if n > 0 {
                        let hex: Vec<String> = rx[..n].iter().map(|b| format!("{b:02x}")).collect();
                        println!("   unsolicited input: {}", hex.join(" "));
                    }
                }
            }
            return Ok(());
        }
        Some("--smbus-detect") => {
            // Read-only: one byte read (cmd 0x00) per address on ports 0 and 1.
            let bus = smbus::Smbus::open()?;
            let (ctrl, base) = bus.identity()?;
            println!("{ctrl} @ 0x{base:04X} (current port, no switching)");
            let mut errors: std::collections::BTreeMap<String, Vec<String>> = Default::default();
            let mut hits = Vec::new();
            for a in (0x08..0x77u8).filter(|&a| !smbus::is_forbidden(a)) {
                match bus.read_byte_data(a, 0x00) {
                    Ok(v) => hits.push(format!("0x{a:02X}={v:02x}")),
                    Err(e) => {
                        let msg = format!("{:#}", e);
                        let key = msg.split(": ").last().unwrap_or(&msg).to_string();
                        errors.entry(key).or_default().push(format!("{a:02X}"));
                    }
                }
            }
            println!("responding: {}", if hits.is_empty() { "none".into() } else { hits.join(" ") });
            for (err, addrs) in errors {
                println!("error '{err}' on {} address(es): {}", addrs.len(), addrs.join(" "));
            }
            if args.get(1).map(String::as_str) == Some("--aux") {
                match bus.select_port(1) {
                    Ok(old) => {
                        println!("switched to aux port (was {old})");
                        let hits: Vec<String> = (0x08..0x77u8)
                            .filter(|&a| !smbus::is_forbidden(a))
                            .filter(|&a| bus.read_byte_data(a, 0x00).is_ok())
                            .map(|a| format!("0x{a:02X}"))
                            .collect();
                        println!("aux responding: {}", if hits.is_empty() { "none".into() } else { hits.join(" ") });
                        let _ = bus.select_port(0);
                    }
                    Err(e) => println!("aux port switch failed: {e:#}"),
                }
            }
            return Ok(());
        }
        Some("--ram-scan") => {
            use devices::ene_ram;
            let bus = smbus::Smbus::open()?;
            let (ctrl, base) = bus.identity()?;
            println!("SMBus controller: {ctrl} at I/O 0x{base:04X}");
            let mut found = 0;
            for addr in ene_ram::SCAN_RANGE.filter(|&a| a != smbus::NO_READ_ADDR) {
                let Some((is_ene, raw)) = ene_ram::signature(&bus, addr) else { continue };
                let hex: Vec<String> = raw.iter().map(|b| format!("{b:02x}")).collect();
                println!("0x{addr:02X}: responds, A0..AF = {}  {}", hex.join(" "),
                    if is_ene { "<- ENE signature" } else { "(not ENE)" });
                if !is_ene {
                    continue;
                }
                found += 1;
                match ene_ram::device_name(&bus, addr) {
                    Ok(n) => println!("      name: {n:?}"),
                    Err(e) => println!("      name: error {e:#}"),
                }
                match ene_ram::read_bytes(&bus, addr, ene_ram::REG_CONFIG_TABLE, 64) {
                    Ok(cfg) => {
                        println!("      LED count: {}", cfg[ene_ram::CONFIG_LED_COUNT]);
                        for (i, row) in cfg.chunks(16).enumerate() {
                            let hex: Vec<String> = row.iter().map(|b| format!("{b:02x}")).collect();
                            println!("      cfg {:02x}: {}", i * 16, hex.join(" "));
                        }
                    }
                    Err(e) => println!("      config: error {e:#}"),
                }
            }
            println!("{found} ENE controller(s) found.");
            return Ok(());
        }
        Some("--msi-dump") => {
            let api = hidapi::HidApi::new()?;
            let Some((dev, pid, model, _)) = devices::msi::open_raw(&api)? else {
                println!("No supported MSI Mystic Light controller found.");
                return Ok(());
            };
            let p = devices::msi::read_packet(&dev)?;
            println!("MSI {model} (1462:{pid:04x}), {} bytes:", p.len());
            let labels = [
                (1, "JRGB1"), (11, "JPIPE1"), (21, "JPIPE2"), (31, "JRAINBOW1"), (42, "JRAINBOW2"),
                (53, "JCORSAIR"), (64, "JCORSAIR_LL120"), (74, "ONBOARD0"), (84, "ONBOARD1"),
                (94, "ONBOARD2"), (104, "ONBOARD3"), (114, "ONBOARD4"), (124, "ONBOARD5"),
                (134, "ONBOARD6"), (144, "ONBOARD7"), (154, "ONBOARD8"), (164, "ONBOARD9"),
                (174, "JRGB2"), (184, "SAVE"),
            ];
            println!("  id     {:02x}", p[0]);
            for (i, (off, name)) in labels.iter().enumerate() {
                let end = labels.get(i + 1).map(|l| l.0).unwrap_or(p.len());
                let hex: Vec<String> = p[*off..end].iter().map(|b| format!("{b:02x}")).collect();
                println!("  {off:>3} {name:<15} {}", hex.join(" "));
            }
            return Ok(());
        }
        Some("--msi-restore") => {
            anyhow::ensure!(
                !tray::instance_running(),
                "Lumora is running and would overwrite the restore. Quit it from the tray first."
            );
            let api = hidapi::HidApi::new()?;
            let Some((dev, pid, _, _)) = devices::msi::open_raw(&api)? else {
                anyhow::bail!("No supported MSI Mystic Light controller found.");
            };
            let path = devices::msi::backup_dir()
                .ok_or_else(|| anyhow::anyhow!("no config dir"))?
                .join(format!("msi-{pid:04x}-original.bin"));
            let data = std::fs::read(&path)?;
            anyhow::ensure!(data.len() == devices::msi::PACKET_LEN, "backup has wrong size");
            dev.send_feature_report(&data)?;
            println!("Restored board lighting from {}", path.display());
            return Ok(());
        }
        Some("--set") => {
            let color = args
                .get(1)
                .and_then(|s| parse_hex(s))
                .ok_or_else(|| anyhow::anyhow!("usage: lumora --set RRGGBB"))?;
            anyhow::ensure!(
                !tray::instance_running(),
                "Lumora is running and would overwrite this. Change the colour in the app, or quit it from the tray first."
            );
            let (mut devs, warnings) = devices::discover_all(config::Config::load().ram_kit);
            for w in warnings {
                eprintln!("warning: {w}");
            }
            for d in devs.iter_mut() {
                // Nothing will re-apply this later, so store it on the device.
                d.set_persistent(true);
                match d.set_all(color) {
                    Ok(()) => println!("{}: set to #{}", d.name(), args[1].trim_start_matches('#')),
                    Err(e) => eprintln!("{}: {e:#}", d.name()),
                }
            }
            return Ok(());
        }
        _ => {}
    }

    // Developer screenshot mode: `lumora --shots <dir>` replaces a running
    // instance, saves a PNG of each view to <dir> and exits.
    let mut args = args;
    if let Some(i) = args.iter().position(|a| a == "--shots") {
        let dir = args.get(i + 1).cloned().ok_or_else(|| anyhow::anyhow!("usage: lumora --shots <dir>"))?;
        std::fs::create_dir_all(&dir)?;
        let _ = app::SHOT_DIR.set(std::path::PathBuf::from(dir));
        args.drain(i..=i + 1);
        args.push("--takeover".into());
    }

    // GUI options: --tray (start hidden), --takeover (replace a running
    // instance, used when switching to the elevated scheduled task).
    if let Some(other) = args.iter().find(|a| !matches!(a.as_str(), "--tray" | "--takeover")) {
        anyhow::bail!("unknown option {other}");
    }
    let takeover = args.iter().any(|a| a == "--takeover");

    // Only one Lumora at a time: a second launch just shows the window.
    // DPI awareness must be set before the first window is created (the
    // overlay's), or winit's per-monitor scaling can't take effect.
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    #[cfg(windows)]
    if tray::legacy_running() {
        // A double-clicked release build has no console, so use a dialog.
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};
        let text = pawnio::wide("LightSync (Lumora's old version) is still running.\n\nQuit it from its tray icon, then start Lumora again.");
        let title = pawnio::wide("Lumora");
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONWARNING) };
        return Ok(());
    }
    let start_hidden = args.iter().any(|a| a == "--tray");
    // Opened by hand (a shortcut or the exe) while "Start with Windows" is on
    // but nothing is running: start the installed administrator copy instead,
    // so RAM, fans and CPU temperature work, and show its window.
    // Only when the installed copy is this same build: a newer exe must not
    // quietly start an older installed one.
    let same_build = || {
        let installed = autostart::install_dir().ok().map(|d| d.join("lumora.exe"));
        match (std::env::current_exe(), installed) {
            (Ok(me), Some(inst)) => {
                me == inst || matches!((std::fs::read(&me), std::fs::read(&inst)), (Ok(a), Ok(b)) if a == b)
            }
            _ => false,
        }
    };
    if !takeover && !tray::instance_running() && !autostart::is_elevated() && autostart::is_enabled() && same_build() {
        if autostart::run_task_now().is_ok() {
            for _ in 0..100 {
                if tray::instance_running() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            if tray::instance_running() {
                if !start_hidden {
                    tray::ask_running_to_show(100);
                }
                return Ok(());
            }
        }
        // The task didn't start: run this copy (with fewer features).
    }
    if !tray::claim_single_instance(takeover) {
        return Ok(());
    }
    log::init();
    log::install_crash_handler();
    log::start_cpu_profiler();
    autostart::migrate_legacy();
    // Fans first: if an earlier run was killed while controlling fans, hand
    // them back to the BIOS before anything else; then start the controller.
    // A panic anywhere also hands them back before the process dies.
    fans::recover_leftovers();
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Non-blocking: the panicking thread may hold the fan lock (the fan
        // thread then restores after unwinding; leftovers are recovered from
        // the journal on the next start).
        fans::shutdown_from_panic();
        log::line(&format!("PANIC: {info}"));
        default_hook(info);
    }));
    log::line(&format!("settings folder: {:?}", config::app_dir()));
    let startup = config::Config::load();
    log::line(&format!("loaded: ram_kit {:?}, overlay.enabled {}", startup.ram_kit, startup.overlay.enabled));
    fans::spawn(startup.fan_control.clone());
    log::line("startup: fans ok");
    // Game profiles first: the overlay and power watcher read them.
    profiles::set(&startup.game_profiles);
    // The performance overlay runs on its own thread (Ctrl+Shift+F9 toggles it).
    overlay::spawn(startup.overlay);
    clips::apply(&startup.clips);
    log::line("startup: overlay ok");
    audio::spawn();
    log::line("startup: audio ok");
    power::recover();
    power::set_game_switch(startup.performance_while_gaming);
    // Mic hotkey (Ctrl+Shift+F10) and its on-screen "Mic muted" notice.
    log::line("startup: power ok");
    toast::spawn();
    log::line("startup: toast ok");
    audio::on_mic_toggled(|muted, all_ok| match (muted, all_ok) {
        (true, true) => toast::show("Mic muted", (255, 107, 107)),
        (false, true) => toast::show("Mic on", (6, 214, 160)),
        // A mic didn't take the change: don't claim either state.
        _ => toast::show("Mic: couldn't change", (255, 209, 102)),
    });
    let icon = eframe::egui::IconData { rgba: icon_art::icon_rgba(64), width: 64, height: 64 };
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("Lumora")
        .with_icon(icon)
        .with_visible(!start_hidden)
        .with_inner_size([520.0, 680.0])
        .with_min_inner_size([420.0, 420.0]);
    if start_hidden {
        // eframe always shows the window after its first frame. Open it far
        // off-screen so that brief show isn't seen; the app hides it and
        // moves it back on-screen straight away.
        viewport = viewport.with_position([-32000.0, -32000.0]);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    let result = eframe::run_native(
        "Lumora",
        options,
        Box::new(move |cc| Ok(Box::new(app::LumoraApp::new(cc, start_hidden)))),
    );
    log::line(&format!("window closed; exiting ({:?})", result.as_ref().err()));
    // Every exit path (also closing the window when there's no tray icon)
    // must hand fans back and stop the machine-wide frame trace.
    fans::shutdown();
    power::shutdown();
    clips::shutdown(std::time::Duration::from_secs(5));
    worker::shutdown(std::time::Duration::from_secs(3));
    deck_sup::shutdown();
    devices::lamparray::release_all();
    devices::smbus_boards::release_all();
    overlay::shutdown();
    sensors::stop_overlay_trace();
    result.map_err(|e| anyhow::anyhow!("UI failed: {e}"))
}
