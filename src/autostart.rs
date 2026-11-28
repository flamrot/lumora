//! "Start with Windows" via the per-user Run key (no admin needed).
//! Starts LightSync hidden in the tray with `--tray`.

use anyhow::{bail, Result};
use std::os::windows::process::CommandExt;
use std::process::Command;

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE: &str = "LightSync";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn reg(args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new("reg.exe").args(args).creation_flags(CREATE_NO_WINDOW).output()
}

pub fn is_enabled() -> bool {
    reg(&["query", RUN_KEY, "/v", VALUE]).map(|o| o.status.success()).unwrap_or(false)
}

pub fn set(enable: bool) -> Result<()> {
    let out = if enable {
        let exe = std::env::current_exe()?;
        let cmd = format!("\"{}\" --tray", exe.display());
        reg(&["add", RUN_KEY, "/v", VALUE, "/t", "REG_SZ", "/d", &cmd, "/f"])?
    } else {
        reg(&["delete", RUN_KEY, "/v", VALUE, "/f"])?
    };
    if !out.status.success() {
        bail!("reg.exe failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}
