//! Game detection on Linux. There's no portable "fullscreen window in front"
//! query (Wayland hides it), so a game is a program started by Steam
//! (`reaper … SteamLaunch AppId=…`), Heroic/Lutris through Wine/Proton, or
//! gamescope. Exe names are lower-case, `.exe` for Proton titles.

use std::fs;

fn read_cmdline(pid: u32) -> Vec<String> {
    fs::read(format!("/proc/{pid}/cmdline"))
        .map(|b| b.split(|c| *c == 0).filter(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect())
        .unwrap_or_default()
}

fn ppid(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // comm may contain spaces/parens: parse after the last ')'.
    let rest = stat.get(stat.rfind(')')? + 2..)?;
    rest.split(' ').nth(1)?.parse().ok()
}

fn all_pids() -> Vec<u32> {
    fs::read_dir("/proc")
        .map(|d| d.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect())
        .unwrap_or_default()
}

fn exe_of(pid: u32) -> Option<String> {
    let args = read_cmdline(pid);
    // Wine/Proton: the Windows program is the first *.exe argument.
    if let Some(a) = args.iter().find(|a| a.to_lowercase().ends_with(".exe")) {
        let name = a.rsplit(['\\', '/']).next()?.to_lowercase();
        if !name.starts_with("steam") && name != "services.exe" && name != "explorer.exe" {
            return Some(name);
        }
    }
    let base = args.first()?.rsplit('/').next()?.to_lowercase();
    Some(base)
}

const HELPERS: &[&str] = &[
    "reaper", "steam", "steamwebhelper", "pressure-vessel", "bwrap", "srt-bwrap", "wineserver", "winedevice.exe", "services.exe",
    "plugplay.exe", "svchost.exe", "rpcss.exe", "explorer.exe", "conhost.exe", "tabtip.exe", "crashhandler.exe", "gamescope",
    "gamescopereaper", "wineboot.exe", "start.exe", "pv-adverb", "steam.exe", "python3", "sh", "bash", "wine64-preloader",
    "wine-preloader",
];

/// (pid, exe) of the running game, if any: a descendant of a Steam `reaper`.
fn find_game() -> Option<(u32, String)> {
    // Many callers ask often; scanning /proc each time is wasteful.
    static CACHE: std::sync::Mutex<Option<(std::time::Instant, Option<(u32, String)>)>> = std::sync::Mutex::new(None);
    let mut c = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, r)) = c.as_ref() {
        if at.elapsed() < std::time::Duration::from_secs(2) {
            return r.clone();
        }
    }
    let r = scan_game();
    *c = Some((std::time::Instant::now(), r.clone()));
    r
}

fn scan_game() -> Option<(u32, String)> {
    let pids = all_pids();
    let reapers: Vec<u32> = pids
        .iter()
        .copied()
        .filter(|p| {
            let a = read_cmdline(*p);
            a.first().is_some_and(|f| f.ends_with("/reaper") || f == "reaper") && a.iter().any(|x| x.contains("SteamLaunch") || x.starts_with("AppId="))
        })
        .collect();
    if reapers.is_empty() {
        return None;
    }
    let mut best: Option<(u32, String)> = None;
    for p in pids {
        let mut cur = p;
        let mut under = false;
        for _ in 0..24 {
            match ppid(cur) {
                Some(pp) if pp > 1 => {
                    if reapers.contains(&pp) {
                        under = true;
                        break;
                    }
                    cur = pp;
                }
                _ => break,
            }
        }
        if !under {
            continue;
        }
        if let Some(exe) = exe_of(p) {
            if !HELPERS.contains(&exe.as_str()) && !exe.ends_with(".so") {
                // Prefer a Windows exe (Proton), else the highest pid seen.
                if best.as_ref().map_or(true, |(_, b)| exe.ends_with(".exe") || !b.ends_with(".exe")) {
                    best = Some((p, exe));
                }
            }
        }
    }
    best
}

pub fn fullscreen_app_in_front() -> bool {
    find_game().is_some()
}

pub fn foreground_game_exe() -> Option<String> {
    find_game().map(|g| g.1)
}

pub fn process_running(exe: &str) -> bool {
    find_process(exe).is_some()
}

pub fn foreground_game_pid() -> Option<u32> {
    find_game().map(|g| g.0)
}

pub fn pid_running(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

pub fn find_process(exe: &str) -> Option<u32> {
    let want = exe.to_lowercase();
    all_pids().into_iter().find(|p| exe_of(*p).as_deref() == Some(want.as_str()))
}

pub fn pid_exe(pid: u32) -> Option<String> {
    exe_of(pid)
}
