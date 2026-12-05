//! Start the deck host without admin rights.
//!
//! Lumora usually runs elevated (its sign-in task asks for the highest
//! privileges), but the deck host types and launches things for phones, so it
//! must get the user's normal token. When Lumora is elevated we ask the
//! desktop shell to start it (Explorer runs un-elevated), using the documented
//! `IShellWindows` -> `IShellDispatch2::ShellExecute` pattern. Anything that
//! goes wrong is an error: there is no fallback that could start it elevated.

use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Is this process elevated? Fails closed: if Windows can't say, assume yes.
pub fn elevated() -> bool {
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe { process_elevated(GetCurrentProcess()) }
}

/// Elevation of a process; true when the question can't be answered.
unsafe fn process_elevated(process: windows_sys::Win32::Foundation::HANDLE) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::OpenProcessToken;
    let mut token: HANDLE = std::ptr::null_mut();
    if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
        return true;
    }
    let mut elev = TOKEN_ELEVATION { TokenIsElevated: 1 };
    let mut len = 0u32;
    let ok = GetTokenInformation(
        token,
        TokenElevation,
        (&mut elev as *mut TOKEN_ELEVATION).cast(),
        std::mem::size_of::<TOKEN_ELEVATION>() as u32,
        &mut len,
    ) != 0;
    CloseHandle(token);
    !ok || elev.TokenIsElevated != 0
}

/// Start `<this exe> --deck-host --control <addr>` un-elevated, the key in `LUMORA_DECK_KEY`
/// (command lines end up in process lists and audit logs). Through Explorer the environment can't be
/// passed, so that launch uses `--key <key>`.
/// `addr` and `key` are made by the supervisor (an IP:port and hex), never by the host.
/// Returns the plain child for the supervisor to reap or kill; the Explorer launch has none.
pub fn launch(addr: &str, key: &str) -> Result<Option<Child>, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Could not find Lumora's program file ({e})."))?;
    if !elevated() {
        let child = Command::new(&exe)
            .args(["--deck-host", "--control", addr])
            .env("LUMORA_DECK_KEY", key)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Could not start Deck ({e})."))?;
        return Ok(Some(child));
    }
    let args = format!("--deck-host --control {addr} --key {key}");
    unsafe { shell_execute(&exe, &args) }.map(|()| None).map_err(|e| {
        crate::log::line(&format!("deck: shell launch failed: {e}"));
        "Could not start Deck without admin rights. Sign out and back in, then try again."
            .to_string()
    })
}

/// Ask the desktop's Explorer to run `exe args`, so the child gets Explorer's token.
unsafe fn shell_execute(exe: &Path, args: &str) -> Result<(), String> {
    use windows::core::{Interface, BSTR, VARIANT};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, IDispatch, IServiceProvider,
        CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellView, IShellWindows,
        SID_STopLevelBrowser, ShellWindows, CSIDL_DESKTOP, SVGIO_BACKGROUND, SWC_DESKTOP,
        SWFO_NEEDDISPATCH,
    };
    let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    let result = (|| -> windows::core::Result<Result<(), String>> {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let mut hwnd = 0i32;
        let desktop = VARIANT::from(CSIDL_DESKTOP as i32);
        let empty = VARIANT::default();
        let disp =
            windows.FindWindowSW(&desktop, &empty, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)?;
        // An elevated Explorer (UAC off, or started as admin) would hand its
        // token on: refuse rather than start an elevated host.
        if shell_elevated(hwnd) {
            return Ok(Err("the desktop shell is elevated or unknown".into()));
        }
        let browser: IShellBrowser = disp
            .cast::<IServiceProvider>()?
            .QueryService(&SID_STopLevelBrowser)?;
        let view: IShellView = browser.QueryActiveShellView()?;
        let folder: IShellFolderViewDual = view.GetItemObject(SVGIO_BACKGROUND)?;
        let app: IDispatch = folder.Application()?;
        let shell: IShellDispatch2 = app.cast()?;
        let dir = exe
            .parent()
            .map(|d| d.to_string_lossy().into_owned())
            .unwrap_or_default();
        shell.ShellExecute(
            &BSTR::from(exe.to_string_lossy().as_ref()),
            &VARIANT::from(args),
            &VARIANT::from(dir.as_str()),
            &VARIANT::from("open"),
            &VARIANT::from(0i32), // SW_HIDE
        )?;
        Ok(Ok(()))
    })();
    if com.is_ok() {
        CoUninitialize();
    }
    result.map_err(|e| e.message())?
}

/// Is the process that owns this window elevated (or unknown)?
unsafe fn shell_elevated(hwnd: i32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd as isize as _, &mut pid);
    if pid == 0 {
        return true;
    }
    let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if process.is_null() {
        return true;
    }
    let elevated = process_elevated(process);
    CloseHandle(process);
    elevated
}
