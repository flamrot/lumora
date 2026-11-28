#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod autostart;
mod config;
mod devices;
mod effects;
mod icon_art;
mod overlay;
mod pawnio;
mod sensors;
mod shared;
mod smbus;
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

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // Release builds have no console; reuse the terminal's console so the
    // command-line helpers can still print.
    #[cfg(not(debug_assertions))]
    if args.iter().any(|a| a != "--tray") {
        use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }

    // Headless helpers, handy for testing and scripting:
    //   lumora --list
    //   lumora --set ff0000
    match args.first().map(String::as_str) {
        Some("--sensors") => {
            // Print a few sensor snapshots (CPU temp/clocks need admin).
            let mut s = sensors::Sampler::new();
            for i in 0..6 {
                std::thread::sleep(sensors::INTERVAL);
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
            }
            return Ok(());
        }
        Some("--list") => {
            let (devs, warnings) = devices::discover_all();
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
            for a in (0x08..=0x77u8).filter(|&a| !smbus::is_forbidden(a)) {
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
                        let hits: Vec<String> = (0x08..=0x77u8)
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
            for addr in ene_ram::SCAN_RANGE {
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
            let Some((dev, pid, model)) = devices::msi::open_raw(&api)? else {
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
            let Some((dev, pid, _)) = devices::msi::open_raw(&api)? else {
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
            let (mut devs, warnings) = devices::discover_all();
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

    match args.first().map(String::as_str) {
        None | Some("--tray") => {}
        Some(other) => anyhow::bail!("unknown option {other}"),
    }

    // Only one Lumora at a time: a second launch just shows the window.
    if tray::legacy_running() {
        // A double-clicked release build has no console, so use a dialog.
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};
        let text = pawnio::wide("LightSync (Lumora's old version) is still running.\n\nQuit it from its tray icon, then start Lumora again.");
        let title = pawnio::wide("Lumora");
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONWARNING) };
        return Ok(());
    }
    if !tray::claim_single_instance() {
        return Ok(());
    }
    autostart::migrate_legacy();
    // The performance overlay runs on its own thread (Ctrl+Shift+F9 toggles it).
    overlay::spawn(config::Config::load().overlay);

    let start_hidden = args.first().map(String::as_str) == Some("--tray");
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
    eframe::run_native(
        "Lumora",
        options,
        Box::new(move |cc| Ok(Box::new(app::LumoraApp::new(cc, start_hidden)))),
    )
    .map_err(|e| anyhow::anyhow!("UI failed: {e}"))
}
