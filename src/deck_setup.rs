//! "Set up Deck": the Deck tab's one-click fix for the two things that keep phones out on
//! Windows, the missing firewall rule and a network set to Public. Design: docs/DECK.md
//! ("One-click setup").
//!
//! Only `start` runs anything, and only the Deck tab calls it, from a click on its own
//! button: nothing the host or a phone sends reaches this module. What runs elevated is
//! fixed-shape: Windows PowerShell by absolute path with a script built only from the
//! System32 netsh path, the rule `deck_sup::firewall_add_args` makes (this exe and the
//! deck port), and a network interface index (a number). Linux: one pkexec prompt for a
//! firewalld or ufw script built from the tool's absolute path and the port ("Linux setup").

use crate::deck_sup::{command_line, ps_quote, DeckStatus, Firewall};
use crate::shared::Handle;
use std::sync::Mutex;

/// The host's reason when Windows calls the network Public (deck/src/platform/windows.rs).
// shortcut: matched by text because the host reports no code; if the host's sentence changes the
// button stops offering the network part. Upgrade by adding a reason code to HostStatus.
const PUBLIC_REASON: &str = "This network is set to Public in Windows.";
const ERROR_CANCELLED: u32 = 1223;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Needs {
    /// The firewall rule is missing (Lumora could not add it itself).
    pub rule: bool,
    /// The host refuses to serve because Windows calls the network Public.
    pub network: bool,
}

impl Needs {
    pub fn any(self) -> bool {
        self.rule || self.network
    }
}

pub fn needs(status: &DeckStatus) -> Needs {
    Needs {
        rule: matches!(status.firewall, Firewall::NeedsRule { .. }),
        network: cfg!(windows)
            && status.host.as_ref().is_some_and(|h| {
                h.state == "blocked" && h.reason.as_deref() == Some(PUBLIC_REASON)
            }),
    }
}

/// The muted line under "Deck needs one-time setup.", naming only what the button will do.
pub fn explain(n: Needs) -> Option<&'static str> {
    explain_for(n, cfg!(windows))
}

fn explain_for(n: Needs, windows: bool) -> Option<&'static str> {
    match (n.rule, n.network) {
        (true, true) => Some("Allows Deck through Windows Firewall and marks this network as Private (do this on your home network only)."),
        (true, false) if windows => Some("Allows Deck through Windows Firewall."),
        (true, false) => Some("Opens the Deck port in this PC's firewall."),
        (false, true) => Some("Marks this network as Private (do this on your home network only)."),
        (false, false) => None,
    }
}

/// The PowerShell script for what is needed; None when nothing is.
/// `network`: the interface index to make Private (only its Public profiles are changed,
/// never Domain). `rule`: the netsh `add` arguments; this exe's old rule is deleted first.
fn script(netsh: &str, exe: &str, rule: Option<&[String]>, network: Option<u32>) -> Option<String> {
    if rule.is_none() && network.is_none() {
        return None;
    }
    // Elevated: load modules only from $PSHOME, never the user-writable per-user module folder.
    let mut s = vec![
        "$ErrorActionPreference = 'Stop'".to_string(),
        "$env:PSModulePath = $PSHOME + '\\Modules'".to_string(),
    ];
    if let Some(add) = rule {
        // Seen on a real PC: a rule added in the same second as the Public -> Private switch was
        // stored but never enforced, netsh could not see or delete it, and every later add of
        // the same rule failed (0x6). So: the rule goes in before the network changes, old
        // rules are removed with the cmdlet (it sees the stuck ones), and a failed add is
        // retried once. Only this exe's rules: another Lumora copy keeps its own (-eq ignores
        // case, as Windows paths do).
        let remove = format!(
            "NetSecurity\\Get-NetFirewallRule -DisplayName 'Lumora Deck' -ErrorAction SilentlyContinue | Where-Object {{ ($_ | NetSecurity\\Get-NetFirewallApplicationFilter).Program -eq {} }} | NetSecurity\\Remove-NetFirewallRule",
            ps_quote(exe)
        );
        let add = format!("{} | Out-Null", command_line(netsh, add));
        s.push(format!("{remove}; {add}"));
        s.push(format!("if ($LASTEXITCODE -ne 0) {{ Start-Sleep -Seconds 2; {remove}; {add}; if ($LASTEXITCODE -ne 0) {{ exit 2 }} }}"));
    }
    if let Some(i) = network {
        s.push(format!("NetConnection\\Get-NetConnectionProfile -InterfaceIndex {i} | Where-Object NetworkCategory -eq 'Public' | NetConnection\\Set-NetConnectionProfile -NetworkCategory Private"));
    }
    s.push("exit 0".into());
    Some(s.join("; "))
}

/// powershell.exe's arguments, the script last.
fn ps_args(script: &str) -> Vec<String> {
    ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script]
        .map(String::from)
        .to_vec()
}

/// The ShellExecute parameter string. None if the script holds a `"` (it can't: paths can't,
/// and every value is single-quoted), so the double-quoted script stays one argument.
fn runas_params(script: &str) -> Option<String> {
    (!script.contains('"')).then(|| {
        let mut a = ps_args(script);
        let last = a.pop().unwrap_or_default();
        format!("{} \"{last}\"", a.join(" "))
    })
}

/// What the Deck tab shows after a run: Ok(exit code) or Err(Win32 error) from starting it.
fn message(result: Result<u32, u32>) -> Option<&'static str> {
    match result {
        Ok(0) => None,
        Err(ERROR_CANCELLED) => Some("Setup was cancelled."),
        _ => Some("Setup did not finish. Use \"Show the command\" to do it by hand."),
    }
}

/// pkexec's exit code (None: missing, never started or timed out) as `run`'s result.
/// 126: the polkit dialog was dismissed; 127 (not authorised, no agent) is a failure. Both mean
/// the helper never ran, so they are Err (no recheck).
#[cfg(any(target_os = "linux", test))]
fn pkexec_result(code: Option<i32>) -> Result<u32, u32> {
    match code {
        Some(126) => Err(ERROR_CANCELLED),
        Some(127) => Err(127),
        Some(c) => Ok(c as u32),
        None => Err(0),
    }
}

#[derive(Clone, Copy, Default)]
pub struct State {
    pub running: bool,
    pub message: Option<&'static str>,
}

static STATE: Mutex<State> = Mutex::new(State {
    running: false,
    message: None,
});

pub fn state() -> State {
    *STATE.lock().unwrap_or_else(|p| p.into_inner())
}

/// The Deck tab's own minimum (its `parse_port`), checked again here at the privilege boundary.
fn port_ok(port: u16) -> bool {
    port >= 1024
}

/// Run the setup on a short-lived thread; the UI shows `state()` meanwhile. Call only from
/// the Deck tab's button.
pub fn start(n: Needs, port: u16, shared: Handle) {
    {
        let mut s = STATE.lock().unwrap_or_else(|p| p.into_inner());
        if s.running || !n.any() {
            return;
        }
        if !port_ok(port) {
            s.message = message(Err(0));
            return;
        }
        *s = State {
            running: true,
            message: None,
        };
    }
    let spawned = std::thread::Builder::new()
        .name("deck-setup".into())
        .spawn(move || {
            let result = run(n, port, &shared);
            *STATE.lock().unwrap_or_else(|p| p.into_inner()) = State {
                running: false,
                message: message(result),
            };
            // Cancelled or never started: nothing changed, so nothing to look at again.
            if result.is_ok() {
                crate::deck_sup::recheck();
            }
        });
    if spawned.is_err() {
        *STATE.lock().unwrap_or_else(|p| p.into_inner()) = State {
            running: false,
            message: message(Err(0)),
        };
    }
}

#[cfg(windows)]
fn run(n: Needs, port: u16, _shared: &Handle) -> Result<u32, u32> {
    use crate::autostart::system_tool;
    use crate::deck_sup::firewall_add_args;
    let exe = std::env::current_exe()
        .map_err(|_| 0u32)?
        .to_string_lossy()
        .into_owned();
    let add = firewall_add_args(&exe, port);
    // The interface the host serves on: it picks the one carrying the default route the same way.
    let index = if n.network {
        Some(default_route_index().ok_or(0u32)?)
    } else {
        None
    };
    let netsh = system_tool("netsh.exe").to_string_lossy().into_owned();
    let script = script(&netsh, &exe, n.rule.then_some(&add[..]), index).ok_or(0u32)?;
    let ps = r"WindowsPowerShell\v1.0\powershell.exe";
    if crate::deck_unelevated::elevated() {
        // Installed, elevated Lumora: no prompt needed.
        // shortcut: no time limit here, a hung PowerShell keeps the button on "running"; upgrade
        // by spawning and waiting with a deadline like run_elevated if that is ever seen.
        let args = ps_args(&script);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        return crate::autostart::hidden(ps, &args)
            .map(|o| o.status.code().unwrap_or(1) as u32)
            .map_err(|_| 0);
    }
    // ShellExecuteEx returns once the UAC prompt is answered; the script then gets two minutes.
    crate::autostart::run_elevated(&system_tool(ps), &runas_params(&script).ok_or(0u32)?, 120_000)
}

/// One polkit prompt: `pkexec <sh> -c '<script>'`, the script built only from the absolute
/// firewall tool path and the port. ufw's rules can't be read back without root, so a ufw
/// success is remembered in the config for `deck_sup` to find.
#[cfg(target_os = "linux")]
fn run(n: Needs, port: u16, shared: &Handle) -> Result<u32, u32> {
    use crate::deck_sup::{linux_detect, linux_tool, run_limited, LinuxFw};
    // Deck refuses root anyway; never run anything from a root Lumora.
    if !n.rule || crate::deck_unelevated::elevated() {
        return Err(0);
    }
    let fw = linux_detect().ok_or(0u32)?;
    let (pkexec, sh) = (linux_tool("pkexec").ok_or(0u32)?, linux_tool("sh").ok_or(0u32)?);
    let mut cmd = std::process::Command::new(pkexec);
    cmd.args([sh.as_str(), "-c", &fw.commands(port, false)]);
    let result = pkexec_result(run_limited(&mut cmd, std::time::Duration::from_secs(120)).map(|r| r.0));
    if result == Ok(0) && matches!(fw, LinuxFw::Ufw(_)) {
        let mut s = shared.lock();
        s.update(|c| c.deck_firewall_port = Some(port));
        s.save_now();
    }
    result
}

#[cfg(not(any(windows, target_os = "linux")))]
fn run(_n: Needs, _port: u16, _shared: &Handle) -> Result<u32, u32> {
    Err(0)
}

/// The index of the interface Windows would use to reach a public address (route lookup
/// only, nothing is sent): the host's `default_route` uses the same call.
#[cfg(windows)]
fn default_route_index() -> Option<u32> {
    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetBestInterface(dest: u32, index: *mut u32) -> u32;
    }
    let mut index = 0u32;
    // SAFETY: valid out pointer; 8.8.8.8 in network byte order, as the host passes it.
    let rc = unsafe { GetBestInterface(u32::from_ne_bytes([8, 8, 8, 8]), &mut index) };
    (rc == 0).then_some(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck_sup::firewall_add_args;
    use lumora_deck::control::HostStatus;

    const NETSH: &str = r"C:\Windows\System32\netsh.exe";
    const EXE: &str = r"C:\Program Files\Lumora\lumora.exe";

    #[test]
    fn script_for_each_combination() {
        let add = firewall_add_args(EXE, 7777);
        assert_eq!(script(NETSH, EXE, None, None), None);

        let net = script(NETSH, EXE, None, Some(12)).unwrap();
        assert_eq!(
            net,
            "$ErrorActionPreference = 'Stop'; $env:PSModulePath = $PSHOME + '\\Modules'; NetConnection\\Get-NetConnectionProfile -InterfaceIndex 12 | Where-Object NetworkCategory -eq 'Public' | NetConnection\\Set-NetConnectionProfile -NetworkCategory Private; exit 0"
        );

        let rule = script(NETSH, EXE, Some(&add), None).unwrap();
        assert_eq!(
            rule,
            format!(
                "$ErrorActionPreference = 'Stop'; $env:PSModulePath = $PSHOME + '\\Modules'; {0}; {1} | Out-Null; if ($LASTEXITCODE -ne 0) {{ Start-Sleep -Seconds 2; {0}; {1} | Out-Null; if ($LASTEXITCODE -ne 0) {{ exit 2 }} }}; exit 0",
                "NetSecurity\\Get-NetFirewallRule -DisplayName 'Lumora Deck' -ErrorAction SilentlyContinue | Where-Object { ($_ | NetSecurity\\Get-NetFirewallApplicationFilter).Program -eq 'C:\\Program Files\\Lumora\\lumora.exe' } | NetSecurity\\Remove-NetFirewallRule",
                command_line(NETSH, &add)
            )
        );
        // Another copy's path is quoted as one literal, so it can't widen the filter.
        let odd = script(NETSH, r"C:\Jo's $(x)\lumora.exe", Some(&add), None).unwrap();
        assert!(odd.contains(".Program -eq 'C:\\Jo''s $(x)\\lumora.exe' }"));
        assert!(rule.contains("'program=C:\\Program Files\\Lumora\\lumora.exe' 'protocol=TCP' 'localport=7777' 'profile=private' 'remoteip=localsubnet'"));
        assert!(!rule.contains("NetConnectionProfile"));

        let both = script(NETSH, EXE, Some(&add), Some(3)).unwrap();
        assert!(both.contains("-InterfaceIndex 3 |"));
        assert!(both.contains(&command_line(NETSH, &add)));
        // The rule is in place before the network changes.
        assert!(both.find("'add'").unwrap() < both.find("Set-NetConnectionProfile").unwrap());
        for s in [&net, &both] {
            // Never touches anything but a Public profile.
            assert!(s.contains("| Where-Object NetworkCategory -eq 'Public' | NetConnection\\Set-NetConnectionProfile"));
            // The module path is pinned before any cmdlet could auto-load a module.
            let pin = s.find("$env:PSModulePath = $PSHOME + '\\Modules'").unwrap();
            assert!(pin < s.find("NetConnection").unwrap());
            assert!(pin < s.find("NetSecurity").unwrap_or(usize::MAX));
            assert!(!s.contains('"'));
        }
    }

    #[test]
    fn quoting() {
        assert_eq!(ps_quote(r"C:\Program Files\x.exe"), r"'C:\Program Files\x.exe'");
        assert_eq!(ps_quote(r"C:\Jo's\x.exe"), r"'C:\Jo''s\x.exe'");
        assert_eq!(ps_quote(r"C:\$(calc)\x.exe"), r"'C:\$(calc)\x.exe'");
        assert_eq!(ps_quote(r"C:\a`b\x.exe"), r"'C:\a`b\x.exe'");
        assert_eq!(ps_quote("C:\\a\u{2019}b"), "'C:\\a\u{2019}\u{2019}b'");
    }

    #[test]
    fn runas_parameters() {
        let s = script(NETSH, EXE, None, Some(5)).unwrap();
        assert_eq!(
            runas_params(&s).unwrap(),
            format!("-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command \"{s}\"")
        );
        assert_eq!(runas_params("a \"b\""), None);
    }

    #[test]
    fn result_messages() {
        assert_eq!(message(Ok(0)), None);
        assert_eq!(message(Err(1223)), Some("Setup was cancelled."));
        let failed = Some("Setup did not finish. Use \"Show the command\" to do it by hand.");
        assert_eq!(message(Ok(2)), failed);
        assert_eq!(message(Ok(1)), failed);
        assert_eq!(message(Err(5)), failed);
        assert_eq!(message(Err(258)), failed); // WAIT_TIMEOUT: the helper hung
    }

    #[test]
    fn pkexec_messages() {
        let failed = Some("Setup did not finish. Use \"Show the command\" to do it by hand.");
        let m = |code| message(pkexec_result(code));
        assert_eq!(m(Some(0)), None);
        assert_eq!(m(Some(126)), Some("Setup was cancelled."));
        assert_eq!(m(Some(127)), failed); // not authorised, or no polkit agent
        assert_eq!(m(Some(1)), failed);
        assert_eq!(m(Some(-1)), failed); // killed by a signal
        assert_eq!(m(None), failed); // pkexec missing, never started, or timed out
        // Only a helper that actually ran triggers the recheck (`start` rechecks on Ok).
        for (code, rechecks) in [(Some(0), true), (Some(1), true), (Some(-1), true), (Some(126), false), (Some(127), false), (None, false)] {
            assert_eq!(pkexec_result(code).is_ok(), rechecks, "{code:?}");
        }
    }

    #[test]
    fn low_ports_are_refused() {
        assert!(!port_ok(0) && !port_ok(80) && !port_ok(1023));
        assert!(port_ok(1024) && port_ok(7777) && port_ok(65535));
    }

    #[test]
    fn wording_names_only_what_is_needed() {
        let n = |rule, network, windows| explain_for(Needs { rule, network }, windows);
        let net = Some("Marks this network as Private (do this on your home network only).");
        let both = Some("Allows Deck through Windows Firewall and marks this network as Private (do this on your home network only).");
        for windows in [true, false] {
            assert_eq!(n(false, false, windows), None);
            assert_eq!(n(false, true, windows), net);
            assert_eq!(n(true, true, windows), both);
        }
        assert_eq!(n(true, false, true), Some("Allows Deck through Windows Firewall."));
        assert_eq!(n(true, false, false), Some("Opens the Deck port in this PC's firewall."));
    }

    #[test]
    fn needs_from_status() {
        let host = |state: &str, reason: Option<&str>| HostStatus {
            state: state.into(),
            url: None,
            reason: reason.map(String::from),
            hint: None,
            pairing: None,
            devices: vec![],
            audio: false,
        };
        let mut s = DeckStatus::default();
        assert!(!needs(&s).any());
        s.firewall = Firewall::NeedsRule { command: "x".into() };
        assert_eq!(needs(&s), Needs { rule: true, network: false });
        s.firewall = Firewall::Allowed;
        s.host = Some(host("blocked", Some(PUBLIC_REASON)));
        assert_eq!(needs(&s).network, cfg!(windows));
        // A domain network or another reason never offers the network change.
        s.host = Some(host("blocked", Some("This is a work domain network, not a private home network.")));
        assert!(!needs(&s).any());
        s.host = Some(host("running", None));
        assert!(!needs(&s).any());
    }
}
