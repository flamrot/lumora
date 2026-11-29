//! Console helper for scripts and terminals: runs lumora.exe (a windowed
//! app, which shells don't wait for) with the same arguments, waits for it
//! to finish, and returns its exit code.
//!
//!   lumora-cli --list
//!   lumora-cli --set ff0000
//!   lumora-cli --sensors 1234

use std::process::{exit, Command};

#[cfg(windows)]
/// Ignore Ctrl+C here: the child gets it too (same console) and needs time
/// to clean up; we just keep waiting for it.
unsafe extern "system" fn ignore_ctrl(_: u32) -> i32 {
    1
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
}

fn main() {
    // Only `--sensors` handles Ctrl+C itself (to stop its trace); for other
    // commands, and the GUI, let Ctrl+C end the wait normally.
    #[cfg(windows)]
    if std::env::args().nth(1).as_deref() == Some("--sensors") {
        unsafe { SetConsoleCtrlHandler(Some(ignore_ctrl), 1) };
    }
    let exe = match std::env::current_exe() {
        Ok(p) => p.with_file_name(if cfg!(windows) { "lumora.exe" } else { "lumora" }),
        Err(e) => {
            eprintln!("lumora-cli: {e}");
            exit(1);
        }
    };
    match Command::new(&exe).args(std::env::args_os().skip(1)).status() {
        Ok(s) => exit(s.code().unwrap_or(1)),
        Err(e) => {
            eprintln!("lumora-cli: could not run {}: {e}", exe.display());
            exit(1);
        }
    }
}
