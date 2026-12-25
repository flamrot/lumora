//! Self-update from the public GitHub releases of flamrot/lumora.
//!
//! - Check: the latest (non-pre-)release through the GitHub API, compared
//!   with this build's version.
//! - Install: download this platform's binary from that release, check it
//!   against the release's SHA256SUMS, then:
//!   - Windows with Start with Windows on: run the new exe with `--update`,
//!     which copies it over the installed copy (one UAC prompt) and restarts.
//!   - otherwise: swap the running exe for the new one and start it with
//!     `--takeover`, which asks this copy to quit.
//!   - macOS: open the release page (the .app bundle is replaced by hand).
//!
//! Downloads go through `curl` (built into Windows 10+, macOS and Linux
//! distros), so Lumora carries no HTTP or TLS code of its own.

use anyhow::{bail, Context, Result};
use std::sync::Mutex;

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

/// Ask GitHub for the latest release (in the background) and record it.
pub fn check_in_background() {
    if matches!(status(), Status::Checking | Status::Installing | Status::Installed(_)) {
        return;
    }
    set(Status::Checking);
    std::thread::spawn(|| {
        let result = curl(&["-H", "Accept: application/vnd.github+json", &format!("https://api.github.com/repos/{REPO}/releases/latest")])
            .and_then(|body| parse_release(&body));
        set(match result {
            Ok(r) if newer(&r.version, env!("CARGO_PKG_VERSION")) => Status::Available(r),
            Ok(_) => Status::UpToDate,
            Err(e) => Status::Failed(format!("Couldn't check for updates: {e:#}")),
        });
    });
}

pub fn install_in_background(r: Release) {
    set(Status::Installing);
    std::thread::spawn(move || {
        set(match install(&r) {
            Ok(msg) => Status::Installed(msg),
            Err(e) => Status::Failed(format!("Update failed: {e:#}")),
        });
    });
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
    if crate::autostart::is_enabled() {
        // The installed Start-with-Windows copy is updated by the new exe itself.
        let tmp = std::env::temp_dir().join("lumora-update.exe");
        std::fs::write(&tmp, bin)?;
        let out = Command::new(&tmp).arg("--update").output().context("couldn't start the update")?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        return Ok(format!("Updated to {version}"));
    }
    let exe = std::env::current_exe()?;
    let old = exe.with_extension("exe.old");
    let _ = std::fs::remove_file(&old);
    // A running exe can be renamed, not overwritten.
    std::fs::rename(&exe, &old).context("couldn't move the running Lumora aside")?;
    if let Err(e) = std::fs::write(&exe, bin) {
        let _ = std::fs::rename(&old, &exe);
        return Err(e).context("couldn't write the new Lumora");
    }
    Command::new(&exe).arg("--takeover").spawn().context("couldn't start the new Lumora")?;
    Ok(format!("Updated to {version}; restarting"))
}

#[cfg(not(windows))]
fn replace_and_restart(bin: &[u8], version: &str) -> Result<String> {
    use std::os::unix::fs::PermissionsExt;
    let exe = std::env::current_exe()?;
    let tmp = exe.with_file_name(".lumora-update");
    std::fs::write(&tmp, bin).with_context(|| format!("can't write next to {} (no permission?)", exe.display()))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    // Same directory, so the swap is atomic; the running copy keeps its old file.
    std::fs::rename(&tmp, &exe)?;
    std::process::Command::new(&exe).arg("--takeover").spawn().context("couldn't start the new Lumora")?;
    Ok(format!("Updated to {version}; restarting"))
}

pub fn open_page(url: &str) {
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer.exe").arg(url).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

/// Remove the copy a Windows self-update moved aside (it was still running then).
pub fn cleanup() {
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(exe.with_extension("exe.old"));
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
}
