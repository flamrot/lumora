//! "Start with Windows" as an elevated scheduled task.
//!
//! RAM lighting, CPU temperature/clocks, fans and game FPS need admin
//! rights. A task with "run with highest privileges" starts Lumora elevated
//! at logon without a UAC prompt. Security rules this follows:
//! - The task never runs a user-writable exe: the elevated helper installs a
//!   copy to %ProgramFiles%\Lumora (admin-only) and the task points there.
//! - System tools are run by absolute System32 path, and the task XML is
//!   written inside the protected install folder, never a writable temp dir.
//! - One task per Windows account (named by SID), configured for the account
//!   that asked, even if a different admin approved the UAC prompt; per-user
//!   registry changes are made by the caller, not the elevated helper.

use anyhow::{bail, Context, Result};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Absolute path of a tool in System32.
pub(crate) fn system_tool(name: &str) -> PathBuf {
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let dir = if n > 0 && n < buf.len() { String::from_utf16_lossy(&buf[..n]) } else { r"C:\Windows\System32".into() };
    PathBuf::from(dir).join(name)
}

pub fn hidden(tool: &str, args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new(system_tool(tool)).args(args).creation_flags(CREATE_NO_WINDOW).output()
}

/// Is this process running elevated (as administrator)?
pub fn is_elevated() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elev as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        ) != 0;
        CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}

/// The current user's SID as a string (e.g. "S-1-5-21-...").
pub fn current_user_sid() -> Result<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            bail!("could not open the process token");
        }
        let mut buf = vec![0u8; 256];
        let mut len = 0u32;
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), buf.len() as u32, &mut len) != 0;
        CloseHandle(token);
        if !ok {
            bail!("could not read the user SID");
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut s) == 0 {
            bail!("could not convert the user SID");
        }
        let n = (0..).take_while(|&i| *s.add(i) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
        LocalFree(s.cast());
        Ok(sid)
    }
}

fn task_name(sid: &str) -> String {
    format!("Lumora-{sid}")
}

/// %ProgramFiles%\Lumora: writable only by administrators.
pub fn install_dir() -> Result<PathBuf> {
    let pf = crate::pawnio::program_files().context("could not locate Program Files")?;
    Ok(PathBuf::from(pf).join("Lumora"))
}

fn task_exists(sid: &str) -> bool {
    hidden("schtasks.exe", &["/Query", "/TN", &task_name(sid)]).map(|o| o.status.success()).unwrap_or(false)
}

/// Is the elevated startup task set up for this account?
pub fn is_enabled() -> bool {
    current_user_sid().map(|sid| task_exists(&sid)).unwrap_or(false)
}

fn run_entry(value: &str) -> bool {
    hidden("reg.exe", &["query", RUN_KEY, "/v", value]).map(|o| o.status.success()).unwrap_or(false)
}

/// Is "Start with Windows" on in any form (task, or the older Run entry)?
pub fn any_enabled() -> bool {
    is_enabled() || run_entry("Lumora")
}

/// Startup entries from older versions. The app's old name ("LightSync")
/// points at an exe that no longer exists; carry the user's choice over to a
/// per-user "Lumora" entry (no elevation needed) before removing it.
pub fn migrate_legacy() {
    if !run_entry("LightSync") {
        return;
    }
    if !any_enabled() {
        if let Ok(exe) = std::env::current_exe() {
            let cmd = format!("\"{}\" --tray", exe.display());
            if hidden("reg.exe", &["add", RUN_KEY, "/v", "Lumora", "/t", "REG_SZ", "/d", &cmd, "/f"])
                .map(|o| !o.status.success())
                .unwrap_or(true)
            {
                return; // keep the old entry so we can retry next time
            }
        }
    }
    let _ = hidden("reg.exe", &["delete", RUN_KEY, "/v", "LightSync", "/f"]);
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn task_xml(exe: &str, sid: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Starts Lumora (RGB lighting and performance overlay) at logon.</Description></RegistrationInfo>
  <Triggers>
    <LogonTrigger><Enabled>true</Enabled><UserId>{sid}</UserId></LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <Enabled>true</Enabled>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec><Command>{exe}</Command><Arguments>--tray --takeover</Arguments></Exec>
  </Actions>
</Task>
"#,
        exe = xml_escape(exe),
        sid = xml_escape(sid),
    )
}

/// Copy this exe (and lumora-cli.exe, if present) into the protected
/// install folder. Must run elevated.
fn install_copy() -> Result<PathBuf> {
    let dir = install_dir()?;
    std::fs::create_dir_all(&dir)?;
    let target = dir.join("lumora.exe");
    let me = std::env::current_exe()?;
    if !same_file(&me, &target) {
        replace_file(&me, &target)
            .with_context(|| format!("could not install to {}", target.display()))?;
        let (cli, cli_target) = (me.with_file_name("lumora-cli.exe"), dir.join("lumora-cli.exe"));
        // An update staged in the install folder sits next to the installed
        // lumora-cli.exe: copying that onto itself would only risk it.
        if cli.exists() && !same_file(&cli, &cli_target) {
            // Best effort, never quits Lumora (only the main exe does that).
            let _ = std::fs::copy(&cli, cli_target);
        }
        crate::log::line(&format!("installed {} -> {}", me.display(), target.display()));
    }
    Ok(target)
}

/// Install `src` as `dst` without ever leaving a truncated `dst` (the
/// elevated logon task runs it): copy to .new, move the old exe aside (allowed
/// even while it runs), move .new into place. A running installed copy is
/// then asked to quit so the new one can start.
fn replace_file(src: &std::path::Path, dst: &std::path::Path) -> Result<()> {
    let new = dst.with_extension("exe.new");
    let old = dst.with_extension("exe.old");
    std::fs::copy(src, &new)?;
    // 32 = ERROR_SHARING_VIOLATION: the installed exe is running.
    let running = std::fs::OpenOptions::new().write(true).open(dst).err().and_then(|e| e.raw_os_error()) == Some(32);
    // Not running: one atomic replace (MoveFileEx REPLACE_EXISTING), no moment without an exe.
    if !running && std::fs::rename(&new, dst).is_ok() {
        return Ok(());
    }
    // Fails if an earlier .old is still running; the rename below then reports it.
    let _ = std::fs::remove_file(&old);
    if dst.exists() {
        if let Err(e) = std::fs::rename(dst, &old) {
            let _ = std::fs::remove_file(&new);
            return Err(anyhow::Error::from(e).context("the installed copy is in use (quit Lumora from the tray and try again)"));
        }
    }
    if let Err(e) = std::fs::rename(&new, dst) {
        let _ = std::fs::rename(&old, dst);
        return Err(e.into());
    }
    if running {
        crate::tray::ask_running_to_quit(10);
    }
    Ok(())
}

pub(crate) fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Create or delete the task for `sid`. Must run elevated (see `set`).
pub fn apply_elevated(enable: bool, sid: &str) -> Result<()> {
    if !sid.starts_with("S-1-") {
        bail!("invalid user SID");
    }
    let name = task_name(sid);
    if enable {
        let exe = install_copy()?;
        // schtasks wants UTF-16 with a BOM. The file lives in the admin-only
        // install folder, so nothing unelevated can swap it before reading.
        let mut bytes = vec![0xFF, 0xFE];
        for u in task_xml(&exe.display().to_string(), sid).encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        let xml = install_dir()?.join("task.xml");
        std::fs::write(&xml, bytes)?;
        let out = hidden("schtasks.exe", &["/Create", "/TN", &name, "/XML", &xml.display().to_string(), "/F"]);
        let _ = std::fs::remove_file(&xml);
        let out = out?;
        if !out.status.success() {
            bail!("schtasks /Create failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
    } else if task_exists(sid) {
        let out = hidden("schtasks.exe", &["/Delete", "/TN", &name, "/F"])?;
        if !out.status.success() {
            bail!("schtasks /Delete failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
    }
    Ok(())
}

/// Turn "Start with Windows" on or off for the current account. The task
/// part runs elevated (one UAC prompt if this process isn't elevated); the
/// per-user Run entry is handled here, as the current user.
pub fn set(enable: bool) -> Result<()> {
    let sid = current_user_sid()?;
    if is_elevated() {
        apply_elevated(enable, &sid)?;
    } else {
        let code = run_self_elevated(&["--autostart", if enable { "on" } else { "off" }, &sid])?;
        if code != 0 {
            bail!("the elevated helper failed (exit code {code})");
        }
    }
    // The task replaces the older per-user entry; when turning off, remove both.
    if run_entry("Lumora") {
        let _ = hidden("reg.exe", &["delete", RUN_KEY, "/v", "Lumora", "/f"]);
    }
    Ok(())
}

/// Start the task now: launches the installed, elevated Lumora (no UAC
/// prompt), which takes over from this instance.
pub fn run_task_now() -> Result<()> {
    let out = hidden("schtasks.exe", &["/Run", "/TN", &task_name(&current_user_sid()?)])?;
    if !out.status.success() {
        bail!("schtasks /Run failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Run this exe with `args` via the "runas" verb and wait for it.
fn run_self_elevated(args: &[&str]) -> Result<u32> {
    let exe = std::env::current_exe()?;
    // Every argument quoted (none of ours contain quotes).
    let params = args.iter().map(|a| format!("\"{a}\"")).collect::<Vec<_>>().join(" ");
    run_elevated(&exe, &params, windows_sys::Win32::System::Threading::INFINITE).map_err(|_| anyhow::anyhow!("administrator permission was not granted"))
}

/// Run `file params` via the "runas" verb (one UAC prompt), hidden, and wait up to `wait_ms`.
/// Ok(exit code), or Err(Win32 error) when it did not start (1223 = the user cancelled) or
/// did not finish in time (258 = WAIT_TIMEOUT; the process is left running).
pub(crate) fn run_elevated(file: &std::path::Path, params: &str, wait_ms: u32) -> std::result::Result<u32, u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    let w = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let file = w(&file.display().to_string());
    let params = w(params);
    let verb = w("runas");
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.nShow = 0; // SW_HIDE
        if ShellExecuteExW(&mut info) == 0 || info.hProcess.is_null() {
            return Err(GetLastError());
        }
        if WaitForSingleObject(info.hProcess, wait_ms) == WAIT_TIMEOUT {
            CloseHandle(info.hProcess);
            return Err(WAIT_TIMEOUT);
        }
        let mut code = 1u32;
        let got = GetExitCodeProcess(info.hProcess, &mut code) != 0;
        let err = GetLastError();
        CloseHandle(info.hProcess);
        if got { Ok(code) } else { Err(err) }
    }
}
