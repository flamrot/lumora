//! Self-update from the public GitHub releases of flamrot/lumora.
//!
//! - Check: the latest (non-pre-)release through the GitHub API, compared
//!   with this build's version.
//! - Install: download this platform's binary from that release, check it
//!   against the release's SHA256SUMS, then:
//!   - Windows with Start with Windows on: run the new exe with `--update`,
//!     which copies it over the installed copy and restarts it. An elevated
//!     Lumora stages that exe in the admin-only install folder, never %TEMP%.
//!   - otherwise: swap the running exe for the new one and start it with
//!     `--takeover`, which asks this copy to quit.
//!   - macOS: open the release page (the .app bundle is replaced by hand).
//!
//! Downloads go through `curl` (built into Windows 10+, macOS and Linux
//! distros), so Lumora carries no HTTP or TLS code of its own.

use anyhow::{bail, Context, Result};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

const REPO: &str = "flamrot/lumora";

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub page: String,
    /// (name, download URL)
    assets: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Status {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Installing,
    /// Installed; the new version is starting (or starts on next sign-in).
    Installed(String),
    /// The install failed; the release stays on offer for another try.
    InstallFailed(Release, String),
    Failed(String),
}

static STATUS: Mutex<Status> = Mutex::new(Status::Idle);

pub fn status() -> Status {
    STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set(s: Status) {
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = s;
}

/// This platform's release asset (a bare binary), if it can update itself.
const ASSET: Option<&str> = if cfg!(windows) {
    Some("lumora-windows-x86_64.exe")
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("lumora-linux-x86_64")
} else {
    None
};

pub fn can_install() -> bool {
    ASSET.is_some()
}

fn curl(args: &[&str]) -> Result<Vec<u8>> {
    let mut all = vec!["-fsSL", "--proto", "=https", "--max-time", "300", "-H", "User-Agent: Lumora-updater"];
    all.extend_from_slice(args);
    #[cfg(windows)]
    let out = crate::autostart::hidden("curl.exe", &all).context("couldn't run curl")?;
    #[cfg(not(windows))]
    let out = std::process::Command::new("curl").args(&all).output().context("curl is not installed")?;
    if !out.status.success() {
        bail!("download failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

fn version(v: &str) -> Option<(u32, u32, u32)> {
    let mut parts = v.trim().trim_start_matches('v').split(['.', '-']).map(|p| p.parse().ok());
    Some((parts.next()??, parts.next()??, parts.next().flatten().unwrap_or(0)))
}

fn newer(latest: &str, current: &str) -> bool {
    matches!((version(latest), version(current)), (Some(l), Some(c)) if l > c)
}

fn parse_release(body: &[u8]) -> Result<Release> {
    let v: serde_json::Value = serde_json::from_slice(body).context("unexpected reply from GitHub")?;
    let tag = v["tag_name"].as_str().context("release has no tag")?;
    let prefix = format!("https://github.com/{REPO}/releases/download/");
    let assets = v["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| Some((a["name"].as_str()?.to_string(), a["browser_download_url"].as_str()?.to_string())))
        // Only ever download from this repository's own releases.
        .filter(|(_, url)| url.starts_with(&prefix))
        .collect();
    Ok(Release {
        version: tag.trim_start_matches('v').to_string(),
        page: format!("https://github.com/{REPO}/releases/tag/{tag}"),
        assets,
    })
}

/// The "Check for updates" button: check in the background; a failure shows in Settings.
pub fn check_in_background() {
    std::thread::spawn(|| check(true));
}

/// Check now and keep checking while Lumora runs, since it can sit in the tray for days:
/// every minute while the network isn't up yet (just after login), then twice a day.
/// These checks fail quietly.
pub fn keep_checking() {
    std::thread::spawn(|| {
        let mut failures = 0;
        loop {
            failures = if check(false) { 0 } else { failures + 1 };
            std::thread::sleep(Duration::from_secs(retry_after(failures)));
        }
    });
}

/// Seconds until the next automatic check after `failures` failed checks in a row.
fn retry_after(failures: u32) -> u64 {
    match failures {
        0 => 12 * 60 * 60,
        1..=5 => 60,
        _ => 60 * 60,
    }
}

/// One check of the latest release. Returns whether GitHub answered (a check
/// that's skipped because another is busy counts as answered). A failure
/// shows only when `loud`; otherwise the status stays as it was.
fn check(loud: bool) -> bool {
    let before = {
        let mut s = STATUS.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*s, Status::Checking | Status::Installing | Status::Installed(_)) {
            return true;
        }
        std::mem::replace(&mut *s, Status::Checking)
    };
    let result = curl(&["-H", "Accept: application/vnd.github+json", &format!("https://api.github.com/repos/{REPO}/releases/latest")])
        .and_then(|body| parse_release(&body));
    let answered = result.is_ok();
    set(match result {
        Ok(r) if newer(&r.version, env!("CARGO_PKG_VERSION")) => Status::Available(r),
        Ok(_) => Status::UpToDate,
        Err(e) if loud => Status::Failed(format!("Couldn't check for updates: {e:#}")),
        Err(_) => before,
    });
    answered
}

pub fn install_in_background(r: Release) {
    set(Status::Installing);
    std::thread::spawn(move || {
        set(match install(&r) {
            Ok(msg) => Status::Installed(msg),
            Err(e) => {
                let msg = format!("Update failed: {e:#}");
                Status::InstallFailed(r, msg)
            }
        });
    });
}

/// Write `bin` to `path` and flush it to disk, so a power cut right after an
/// update can't leave a half-written Lumora behind.
fn write_synced(path: &Path, bin: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create(path)?;
    f.write_all(bin)?;
    f.sync_all()
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// The checksum SHA256SUMS lists for `name` ("<hex>  <name>" lines).
fn listed_sum(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hash, file) = l.split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name).then(|| hash.to_lowercase())
    })
}

fn url_of<'a>(r: &'a Release, name: &str) -> Result<&'a str> {
    r.assets.iter().find(|(n, _)| n == name).map(|(_, u)| u.as_str()).with_context(|| format!("release {} has no {name}", r.version))
}

fn install(r: &Release) -> Result<String> {
    let Some(asset) = ASSET else {
        open_page(&r.page);
        return Ok(format!("Download {} from the release page that just opened", r.version));
    };
    // shortcut: the checksum comes from the same release, so it catches broken downloads, not a compromised GitHub account; sign releases if that ever matters.
    let sums = String::from_utf8(curl(&[url_of(r, "SHA256SUMS")?])?).context("SHA256SUMS isn't text")?;
    let want = listed_sum(&sums, asset).context("SHA256SUMS doesn't list this platform")?;
    let bin = curl(&[url_of(r, asset)?])?;
    if sha256_hex(&bin) != want {
        bail!("the download doesn't match its checksum; nothing was changed");
    }
    replace_and_restart(&bin, &r.version)
}

#[cfg(windows)]
fn replace_and_restart(bin: &[u8], version: &str) -> Result<String> {
    use std::process::Command;
    let exe = std::env::current_exe()?;
    if crate::autostart::is_enabled() {
        let dir = crate::autostart::install_dir()?;
        // A copy started by hand gets the new version too, or it stays old and
        // keeps offering this update. Best effort: the installed copy matters most.
        if !crate::autostart::same_file(&exe, &dir.join("lumora.exe")) {
            let _ = swap_running_exe(&exe, bin);
        }
        // The new exe installs itself over the Start-with-Windows copy. An
        // elevated Lumora stages it in the admin-only install folder: in %TEMP%,
        // any program running as this user could swap it before it runs as admin.
        let staged = if crate::autostart::is_elevated() { dir } else { std::env::temp_dir() }.join("lumora-update.exe");
        write_synced(&staged, bin).with_context(|| format!("couldn't write {}", staged.display()))?;
        let out = Command::new(&staged).arg("--update").output().context("couldn't start the update")?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        return Ok(format!("Updated to {version}"));
    }
    swap_running_exe(&exe, bin)?;
    Command::new(&exe).arg("--takeover").spawn().context("couldn't start the new Lumora")?;
    Ok(format!("Updated to {version}; restarting"))
}

/// Put `bin` where the running exe is: a running exe can be renamed, not overwritten.
#[cfg(windows)]
fn swap_running_exe(exe: &Path, bin: &[u8]) -> Result<()> {
    let old = exe.with_extension("exe.old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).context("couldn't move the running Lumora aside")?;
    if let Err(e) = write_synced(exe, bin) {
        let _ = std::fs::rename(&old, exe);
        return Err(e).context("couldn't write the new Lumora");
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_and_restart(bin: &[u8], version: &str) -> Result<String> {
    let exe = crate::platform::current_exe()?;
    swap_in(&exe, bin)?;
    std::process::Command::new(&exe).arg("--takeover").spawn().context("couldn't start the new Lumora")?;
    Ok(format!("Updated to {version}; restarting"))
}

/// Replace `exe` with `bin` in one step: a synced temp file next to it, renamed
/// over it (same folder, so the swap is atomic). The running copy keeps its
/// old file, and a failed step leaves nothing behind.
#[cfg(not(windows))]
fn swap_in(exe: &Path, bin: &[u8]) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = exe.with_file_name(".lumora-update");
    let result = write_synced(&tmp, bin)
        .and_then(|()| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)))
        .and_then(|()| std::fs::rename(&tmp, exe));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.with_context(|| format!("can't replace {} (no permission?)", exe.display()))
}

pub fn open_page(url: &str) {
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer.exe").arg(url).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

/// Remove what a Windows self-update leaves: the copy it moved aside and the
/// staged exe (both were still running then; one still running now is removed next time).
pub fn cleanup() {
    #[cfg(windows)]
    {
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::fs::remove_file(exe.with_extension("exe.old"));
        }
        let _ = std::fs::remove_file(std::env::temp_dir().join("lumora-update.exe"));
        if let Ok(dir) = crate::autostart::install_dir() {
            let _ = std::fs::remove_file(dir.join("lumora-update.exe"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_release_parsing() {
        assert!(newer("v0.3.0", "0.2.0"));
        assert!(newer("0.10.0", "0.9.9"));
        assert!(!newer("v0.2.0", "0.2.0"));
        assert!(!newer("garbage", "0.2.0"));
        let body = br#"{"tag_name":"v0.3.0","assets":[
            {"name":"SHA256SUMS","browser_download_url":"https://github.com/flamrot/lumora/releases/download/v0.3.0/SHA256SUMS"},
            {"name":"lumora-linux-x86_64","browser_download_url":"https://evil.example/lumora"}]}"#;
        let r = parse_release(body).unwrap();
        assert_eq!(r.version, "0.3.0");
        assert_eq!(r.assets.len(), 1, "assets from elsewhere are dropped");
        let sums = format!("{}  lumora-linux-x86_64\n", sha256_hex(b"abc"));
        assert_eq!(listed_sum(&sums, "lumora-linux-x86_64").as_deref(), Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        assert_eq!(listed_sum(&sums, "other"), None);
    }

    #[test]
    fn checks_back_off() {
        assert_eq!(retry_after(0), 12 * 60 * 60);
        assert_eq!(retry_after(1), 60);
        assert_eq!(retry_after(5), 60);
        assert_eq!(retry_after(6), 60 * 60);
    }

    /// Renaming a release file would strand every installed copy on its version.
    #[test]
    fn releases_publish_what_the_updater_downloads() {
        let workflow = include_str!("../.github/workflows/build.yml");
        let publishes = |what: &str| workflow.lines().any(|l| l.trim_end().ends_with(what));
        for asset in ["lumora-windows-x86_64.exe", "lumora-linux-x86_64"] {
            assert!(publishes(&format!("out/{asset}")), "{asset}");
        }
        assert!(workflow.contains("sha256sum * > SHA256SUMS"));
        assert!(ASSET.is_none_or(|a| ["lumora-windows-x86_64.exe", "lumora-linux-x86_64"].contains(&a)));
    }

    #[cfg(not(windows))]
    #[test]
    fn swap_in_is_atomic_and_tidy() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("lumora-swap-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("lumora");
        std::fs::write(&exe, b"old").unwrap();
        let mut running = std::fs::File::open(&exe).unwrap();
        swap_in(&exe, b"new").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::metadata(&exe).unwrap().permissions().mode() & 0o777, 0o755);
        // The running copy still reads its own (old) file.
        let mut old = Vec::new();
        std::io::Read::read_to_end(&mut running, &mut old).unwrap();
        assert_eq!(old, b"old");
        // A failed swap (here: a folder where the exe should be) leaves no temp file.
        std::fs::create_dir(dir.join("folder")).unwrap();
        assert!(swap_in(&dir.join("folder"), b"new").is_err());
        let mut left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["folder", "lumora"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
