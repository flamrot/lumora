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
    "plugplay.exe", "svchost.exe", "rpcss.exe", "explorer.exe", "conhost.exe", "tabtip.exe", "gamescope",
    "gamescopereaper", "wineboot.exe", "start.exe", "pv-adverb", "steam.exe", "python3", "sh", "bash", "wine64-preloader",
    "wine-preloader",
];

/// Helpers by name pattern: crash reporters games leave running (Unity's
/// UnityCrashHandler64.exe, Unreal's CrashReportClient.exe, crashpad).
fn is_helper(exe: &str) -> bool {
    HELPERS.contains(&exe) || ["crashhandler", "crashreport", "crashpad"].iter().any(|h| exe.contains(h))
}

/// Launchers that start Wine/Proton games outside Steam (Lutris, Heroic, ...).
const LAUNCHERS: &[&str] = &["lutris-wrapper", "legendary", "gogdl", "nile", "umu-run", "heroic"];

/// (pid, exe) of the running game, if any: a descendant of a Steam `reaper`,
/// or a Windows program that a launcher (Lutris, Heroic) runs through Wine.
/// Wine's own tools and Windows programs started by hand don't count, and
/// neither does a native game started outside Steam. gamescope isn't a sign:
/// in SteamOS/Bazzite game mode it runs the whole session.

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
    // Anything below these is the game (minus helpers).
    let mut roots: Vec<u32> = Vec::new();
    // Below these only a Windows program counts: launchers run their own
    // helpers too.
    let mut launchers: Vec<u32> = Vec::new();
    // Wine shows a Windows program's own path as its first argument.
    let mut wine: Vec<u32> = Vec::new();
    for p in &pids {
        let a = read_cmdline(*p);
        let Some(f) = a.first() else { continue };
        let base = |x: &String| x.rsplit('/').next().unwrap_or_default().to_string();
        let steam = base(f) == "reaper" && a.iter().any(|x| x.contains("SteamLaunch") || x.starts_with("AppId="));
        let lower = f.to_lowercase();
        if steam {
            roots.push(*p);
        // Launchers written in Python or shell run as "python3 /usr/bin/lutris-wrapper ...".
        } else if a.iter().take(2).any(|x| LAUNCHERS.contains(&base(x).as_str())) {
            launchers.push(*p);
        } else if lower.ends_with(".exe") && !lower.contains("\\windows\\") {
            wine.push(*p);
        }
    }
    if roots.is_empty() && launchers.is_empty() {
        return None;
    }
    let mut best: Option<(u32, String)> = None;
    for p in pids {
        let mut cur = p;
        let mut under = false;
        for _ in 0..24 {
            match ppid(cur) {
                Some(pp) if pp > 1 => {
                    if roots.contains(&pp) || (launchers.contains(&pp) && wine.contains(&p)) {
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
            if !is_helper(&exe) && !exe.ends_with(".so") {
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

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::time::Duration;

    fn scan_with(script: &str) -> Option<String> {
        let mut p = Command::new("bash").args(["-c", script]).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(400));
        let found = super::scan_game();
        let _ = p.kill();
        let _ = p.wait();
        found.map(|g| g.1)
    }

    #[test]
    fn crash_reporters_are_not_games() {
        for exe in ["unitycrashhandler64.exe", "unitycrashhandler32.exe", "crashreportclient.exe", "crashpad_handler"] {
            assert!(super::is_helper(exe), "{exe}");
        }
        assert!(!super::is_helper("crashbandicoot.exe"));
        assert!(!super::is_helper("risk of rain 2.exe"));
    }

    #[test]
    fn wine_games_count_only_when_a_launcher_started_them() {
        // The scan sees the whole system: a real game would win or be found.
        if let Some(game) = super::scan_game() {
            eprintln!("skipped: {} is running", game.1);
            return;
        }
        // Wine shows the Windows program's path as the first argument.
        let by_lutris = r#"exec -a lutris-wrapper bash -c '(exec -a "C:\Games\lumoratest.exe" sleep 30); true'"#;
        assert_eq!(scan_with(by_lutris).as_deref(), Some("lumoratest.exe"));
        // Started by hand, or one of Wine's own tools: not a game.
        assert_eq!(scan_with(r"exec -a 'C:\Games\lumoratest.exe' sleep 30"), None);
        let tool = r#"exec -a lutris-wrapper bash -c '(exec -a "C:\windows\system32\winecfg.exe" sleep 30); true'"#;
        assert_eq!(scan_with(tool), None);
    }
}
