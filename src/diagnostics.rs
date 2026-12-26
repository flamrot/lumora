//! The device report for Settings: this PC's hardware and what Lumora found,
//! so support can be added for it. Shown in full before it's sent; it has no
//! serial numbers, user or computer names, and the home folder shows as `~`.

use crate::worker::DeviceMeta;
use std::fmt::Write;

/// The "Device report" issue form (.github/ISSUE_TEMPLATE/device-report.yml).
pub const ISSUE_URL: &str = "https://github.com/flamrot/lumora/issues/new?template=device-report.yml";

pub fn report(devices: &[DeviceMeta], problems: &[String]) -> String {
    let mut r = String::new();
    let _ = writeln!(r, "Lumora {} on {}", env!("CARGO_PKG_VERSION"), os());
    let board = crate::devices::smbus_boards::board_string;
    let field = |v: Option<String>| v.filter(|s| !s.is_empty()).unwrap_or_else(|| "?".into());
    let _ = writeln!(r, "Board: {} {}", field(board("board_vendor", "BaseBoardManufacturer")), field(board("board_name", "BaseBoardProduct")));
    let _ = writeln!(r, "BIOS: {}", field(board("bios_version", "BIOSVersion")));
    let _ = writeln!(r, "CPU: {}", field(cpu()));
    for gpu in gpus() {
        let _ = writeln!(r, "GPU: {gpu}");
    }
    let _ = writeln!(r, "Features: {:?}", crate::platform::caps());

    let _ = writeln!(r, "\nLumora found:");
    for d in devices {
        let _ = writeln!(r, "- {}{} ({} zones)", d.name, if d.experimental { " [experimental]" } else { "" }, d.zones.len());
    }
    if devices.is_empty() {
        let _ = writeln!(r, "- nothing");
    }
    for p in problems {
        let _ = writeln!(r, "! {p}");
    }

    // The IDs that matter for adding support: one line per HID interface.
    let _ = writeln!(r, "\nHID devices (vendor:product, usage page:usage, interface, name):");
    match hidapi::HidApi::new() {
        Ok(api) => {
            let mut lines: Vec<String> = api
                .device_list()
                .map(|d| {
                    let name = format!("{} {}", d.manufacturer_string().unwrap_or(""), d.product_string().unwrap_or(""));
                    format!("{:04x}:{:04x}  {:04x}:{:04x}  if {}  {}", d.vendor_id(), d.product_id(), d.usage_page(), d.usage(), d.interface_number(), name.trim())
                })
                .collect();
            lines.sort();
            lines.dedup();
            for l in lines {
                let _ = writeln!(r, "{l}");
            }
        }
        Err(e) => {
            let _ = writeln!(r, "(couldn't list them: {e})");
        }
    }
    #[cfg(target_os = "linux")]
    {
        let names = |dir: &str| {
            let mut v: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| std::fs::read_to_string(e.path().join("name")).ok()).map(|s| s.trim().to_string()).collect();
            v.sort();
            v.join(", ")
        };
        let _ = writeln!(r, "\nSMBus/I2C adapters: {}", names("/sys/class/i2c-dev"));
        let _ = writeln!(r, "Sensor chips: {}", names("/sys/class/hwmon"));
    }
    redact(&r)
}

/// The home folder (it holds the user name) shows as `~`.
fn redact(text: &str) -> String {
    match dirs::home_dir().and_then(|h| h.to_str().map(str::to_string)).filter(|h| h.len() > 1) {
        Some(home) => text.replace(&home, "~"),
        None => text.to_string(),
    }
}

/// The issue form's address with the report filled in, when it fits in a URL.
pub fn issue_url(report: &str) -> String {
    let encoded: String = report
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    // GitHub refuses very long addresses; then the report is pasted from the clipboard.
    if encoded.len() < 6000 {
        format!("{ISSUE_URL}&report={encoded}")
    } else {
        ISSUE_URL.to_string()
    }
}

#[cfg(target_os = "linux")]
fn os() -> String {
    let pretty = std::fs::read_to_string("/etc/os-release").ok().and_then(|s| s.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_string())));
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    format!("{} (kernel {}, {} {})", pretty.unwrap_or_else(|| "Linux".into()), kernel.trim(), var("XDG_CURRENT_DESKTOP"), var("XDG_SESSION_TYPE"))
}

#[cfg(windows)]
fn os() -> String {
    let nt = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let get = |v: &str| crate::platform::reg_sz(nt, v).unwrap_or_default();
    // ProductName still says "Windows 10" on 11; the build number tells them apart (22000+ is 11).
    format!("{} {} (build {})", get("ProductName"), get("DisplayVersion"), get("CurrentBuild"))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn os() -> String {
    let v = crate::platform::output_timeout("sw_vers", &["-productVersion"], std::time::Duration::from_secs(2)).unwrap_or_default();
    format!("macOS {v}")
}

#[cfg(target_os = "linux")]
fn cpu() -> Option<String> {
    std::fs::read_to_string("/proc/cpuinfo").ok()?.lines().find_map(|l| l.strip_prefix("model name")?.split_once(':').map(|(_, v)| v.trim().to_string()))
}

#[cfg(windows)]
fn cpu() -> Option<String> {
    crate::platform::reg_sz(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString")
}

#[cfg(not(any(windows, target_os = "linux")))]
fn cpu() -> Option<String> {
    crate::platform::output_timeout("sysctl", &["-n", "machdep.cpu.brand_string"], std::time::Duration::from_secs(2))
}

/// Graphics cards with their PCI IDs (vendor:device, card maker subsystem).
#[cfg(target_os = "linux")]
fn gpus() -> Vec<String> {
    let mut out = Vec::new();
    for e in std::fs::read_dir("/sys/class/drm").into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let dev = e.path().join("device");
        let id = |f: &str| std::fs::read_to_string(dev.join(f)).map(|s| s.trim().trim_start_matches("0x").to_string()).unwrap_or_default();
        let driver = std::fs::read_link(dev.join("driver")).ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
        out.push(format!("{}:{} subsystem {}:{} ({driver})", id("vendor"), id("device"), id("subsystem_vendor"), id("subsystem_device")));
    }
    out.sort();
    out.dedup();
    out
}

#[cfg(windows)]
fn gpus() -> Vec<String> {
    let class = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    (0..4)
        .filter_map(|i| {
            let key = format!(r"{class}\{i:04}");
            let name = crate::platform::reg_sz(&key, "DriverDesc")?;
            Some(format!("{name} ({})", crate::platform::reg_sz(&key, "MatchingDeviceId").unwrap_or_default()))
        })
        .collect()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn gpus() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_hides_the_home_folder_and_fits_the_issue_form() {
        if let Some(home) = dirs::home_dir() {
            let text = format!("can't open {}/x", home.display());
            assert!(!redact(&text).contains(&home.display().to_string()));
        }
        let short = issue_url("Lumora 1.0 & a/b");
        assert!(short.starts_with(ISSUE_URL) && short.ends_with("&report=Lumora%201.0%20%26%20a%2Fb"), "{short}");
        assert_eq!(issue_url(&"x".repeat(7000)), ISSUE_URL);
        let r = report(&[], &["Logitech: boom".into()]);
        assert!(r.starts_with("Lumora ") && r.contains("! Logitech: boom") && r.contains("HID devices"), "{r}");
    }
}
