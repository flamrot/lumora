//! `UnixAdapter`: the Linux adapter (macOS reports everything unavailable).
//! A thin layer that spawns desktop tools with `Command` (never a shell) and
//! reads the XDG folders; every decision it can make without a process lives
//! in `unix_tools`, where it is tested. Port of `agent/platform/linux.js`.

use crate::adapter::{Adapter, AppEntry, Cap, Capabilities, MediaKey, NetworkStatus};
use crate::errors::{ActionError, ActionResult};
use crate::unix_tools as t;
use std::collections::HashSet;
use std::io::{ErrorKind, Read};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAC: bool = cfg!(target_os = "macos");
const OUT_LIMIT: u64 = 4 * 1024 * 1024;
const MAX_DESKTOP_FILE: u64 = 256 * 1024;

pub fn new_adapter() -> Arc<dyn Adapter> {
    Arc::new(UnixAdapter { caps: Mutex::new(None) })
}

pub struct UnixAdapter {
    /// Capabilities, probed at most once a minute.
    caps: Mutex<Option<(Instant, Capabilities)>>,
}

// ---- environment and PATH ----

fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

fn home() -> PathBuf {
    env("HOME").map(PathBuf::from).or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("/"))
}

fn is_exec(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

fn has(name: &str) -> bool {
    t::find_in_path(name, &env("PATH").unwrap_or_default(), &is_exec).is_some()
}

fn x11() -> bool {
    t::is_x11(env("XDG_SESSION_TYPE").as_deref(), env("DISPLAY").is_some(), env("WAYLAND_DISPLAY").is_some())
}

fn ydotool_socket() -> PathBuf {
    t::ydotool_socket(env("YDOTOOL_SOCKET").as_deref(), env("XDG_RUNTIME_DIR").as_deref())
}

fn unavailable() -> ActionError {
    ActionError::new("unavailable", "Not supported on macOS yet.").hint("Use a Windows or Linux PC for now.")
}

// ---- spawning ----

struct Out {
    ok: bool,
    stdout: Vec<u8>,
    stderr: String,
}

fn drain<R: Read + Send + 'static>(r: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(r) = r {
            let _ = r.take(OUT_LIMIT).read_to_end(&mut b);
        }
        b
    })
}

fn wait_for(child: &mut Child, secs: u64) -> Option<ExitStatus> {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return Some(s),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(15)),
            _ => return None,
        }
    }
}

/// Runs a tool and captures its output; a tool that outlives `secs` is killed.
fn run(cmd: &str, args: &[String], envs: &[(&str, String)], secs: u64) -> std::io::Result<Out> {
    let mut c = Command::new(cmd);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in envs {
        c.env(k, v);
    }
    let mut child = c.spawn()?;
    let (out, err) = (drain(child.stdout.take()), drain(child.stderr.take()));
    let Some(status) = wait_for(&mut child, secs) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(std::io::Error::new(ErrorKind::TimedOut, "timed out"));
    };
    Ok(Out {
        ok: status.success(),
        stdout: out.join().unwrap_or_default(),
        stderr: String::from_utf8_lossy(&err.join().unwrap_or_default()).into_owned(),
    })
}

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

/// Starts an app-launching tool and waits up to 5 s. `Ok(false)` is a failed
/// launch. A tool still running after 5 s is left alone (it is most likely
/// holding on for the app it started) and counts as started.
fn launch(cmd: &str, a: &[String]) -> std::io::Result<bool> {
    let mut child = Command::new(cmd).args(a).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    Ok(match wait_for(&mut child, 5) {
        Some(s) => s.success(),
        None => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            true
        }
    })
}

fn tool_err(e: &std::io::Error, tool: &str, hint: &str) -> ActionError {
    match e.kind() {
        ErrorKind::NotFound => ActionError::new("missing-dependency", format!("{tool} is not installed.")).hint(hint),
        ErrorKind::TimedOut => ActionError::new("timeout", format!("{tool} did not answer in time.")),
        _ => ActionError::failed(format!("{tool} failed.")),
    }
}

fn exit_err(tool: &str, stderr: &str) -> ActionError {
    let msg: String = stderr.trim().chars().take(200).collect();
    ActionError::failed(if msg.is_empty() { format!("{tool} failed.") } else { format!("{tool} failed: {msg}") })
}

fn checked(tool: &str, r: std::io::Result<Out>, hint: &str) -> Result<Out, ActionError> {
    match r {
        Ok(o) if o.ok => Ok(o),
        Ok(o) => Err(exit_err(tool, &o.stderr)),
        Err(e) => Err(tool_err(&e, tool, hint)),
    }
}

fn no_player() -> ActionError {
    ActionError::new("unavailable", "No media player is running.").hint("Start a player such as Spotify or VLC first.")
}

// ---- discovery ----

fn data_roots() -> Vec<PathBuf> {
    let h = home();
    let dirs = env("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let mut roots = vec![env("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| h.join(".local/share"))];
    roots.extend(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
    roots.extend([h.join(".local/share/flatpak/exports/share"), PathBuf::from("/var/lib/flatpak/exports/share"), PathBuf::from("/var/lib/snapd/desktop")]);
    let mut seen = HashSet::new();
    roots.retain(|r| seen.insert(r.clone()));
    roots
}

/// `.desktop` files under `base/rel`, as paths relative to `base` with `/`, depth-limited.
fn desktop_files(base: &Path, rel: &str, depth: u32, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(base.join(rel)) else { return };
    let mut ents: Vec<_> = rd.flatten().collect();
    ents.sort_by_key(|e| e.file_name());
    for e in ents {
        if out.len() >= 5000 {
            return;
        }
        let Some(name) = e.file_name().to_str().map(String::from) else { continue };
        let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        match e.file_type() {
            Ok(ft) if ft.is_dir() => {
                if depth < 6 {
                    desktop_files(base, &r, depth + 1, out);
                }
            }
            Ok(_) if name.ends_with(".desktop") => out.push(r),
            _ => {}
        }
    }
}

fn read_limited(file: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut b = Vec::new();
    std::fs::File::open(file).ok()?.take(limit).read_to_end(&mut b).ok()?;
    Some(b)
}

// ---- icons ----

fn read_png(file: &Path) -> Option<Vec<u8>> {
    (std::fs::metadata(file).ok()?.len() <= 1_000_000).then_some(())?;
    std::fs::read(file).ok().filter(|b| t::is_png(b))
}

/// SVG only when `rsvg-convert` is installed, and only small files.
fn rasterize(file: &Path, size: u32) -> Option<Vec<u8>> {
    (std::fs::metadata(file).ok()?.len() <= 512 * 1024 && has("rsvg-convert")).then_some(())?;
    let out = run("rsvg-convert", &t::rsvg_args(file.to_str()?, size), &[], 5).ok().filter(|o| o.ok)?;
    Some(out.stdout).filter(|b| t::is_png(b))
}

fn icon_roots() -> Vec<PathBuf> {
    let h = home();
    let dirs = env("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let mut v = vec![h.join(".icons"), env("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| h.join(".local/share")).join("icons")];
    v.extend(dirs.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join("icons")));
    v.extend([h.join(".local/share/flatpak/exports/share/icons"), PathBuf::from("/var/lib/flatpak/exports/share/icons")]);
    v
}

fn add_theme(chain: &mut Vec<String>, theme: &str, roots: &[PathBuf]) {
    if !t::icon_name_ok(theme) || chain.iter().any(|c| c == theme) || chain.len() > 8 {
        return;
    }
    chain.push(theme.to_string());
    let index = roots.iter().find_map(|r| std::fs::read_to_string(r.join(theme).join("index.theme")).ok());
    for parent in index.map(|i| t::theme_inherits(&i)).unwrap_or_default() {
        add_theme(chain, &parent, roots);
    }
}

fn theme_chain(roots: &[PathBuf]) -> Vec<String> {
    let mut chain = Vec::new();
    let current = run("gsettings", &args(&["get", "org.gnome.desktop.interface", "icon-theme"]), &[], 2).ok().filter(|o| o.ok);
    if let Some(name) = current.and_then(|o| t::parse_gsettings_string(&String::from_utf8_lossy(&o.stdout))) {
        add_theme(&mut chain, &name, roots);
    }
    add_theme(&mut chain, "hicolor", roots);
    chain
}

/// Existing `name.png` / `name.svg` files of one theme across all roots.
fn theme_candidates(roots: &[PathBuf], theme: &str, name: &str) -> (Vec<t::IconCand>, Vec<t::IconCand>) {
    let (mut pngs, mut svgs) = (Vec::new(), Vec::new());
    for root in roots {
        let base = root.join(theme);
        let index = std::fs::read_to_string(base.join("index.theme")).ok();
        for (dir, size) in t::theme_dirs(index.as_deref()) {
            if dir.starts_with('/') || dir.contains("..") {
                continue; // the index file is not trusted to point outside the theme
            }
            for (ext, list) in [("png", &mut pngs), ("svg", &mut svgs)] {
                let path = base.join(&dir).join(format!("{name}.{ext}"));
                if path.is_file() {
                    list.push(t::IconCand { path, size });
                }
            }
        }
    }
    (pngs, svgs)
}

// ---- network ----

fn interfaces() -> Vec<t::IfAddr> {
    let mut list = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills a linked list that stays valid and unmodified until freeifaddrs; we only read it, copy what we need, and free it once.
    unsafe {
        if libc::getifaddrs(&mut head) == 0 {
            let mut p = head;
            while !p.is_null() {
                let a = &*p;
                let up = a.ifa_flags & libc::IFF_UP as u32 != 0;
                if up && !a.ifa_addr.is_null() && !a.ifa_netmask.is_null() && (*a.ifa_addr).sa_family as i32 == libc::AF_INET && !a.ifa_name.is_null() {
                    let sin = &*(a.ifa_addr as *const libc::sockaddr_in);
                    let mask = &*(a.ifa_netmask as *const libc::sockaddr_in);
                    list.push(t::IfAddr {
                        iface: std::ffi::CStr::from_ptr(a.ifa_name).to_string_lossy().into_owned(),
                        addr: Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)),
                        mask: Ipv4Addr::from(u32::from_be(mask.sin_addr.s_addr)),
                        internal: a.ifa_flags & libc::IFF_LOOPBACK as u32 != 0,
                    });
                }
                p = a.ifa_next;
            }
            libc::freeifaddrs(head);
        }
    }
    list
}

// ---- the adapter ----

impl UnixAdapter {
    fn input_run(&self, a: Vec<String>, secs: u64) -> ActionResult {
        match t::input_backend(&has, x11(), ydotool_socket().exists()) {
            t::Input::Off { error, .. } => Err(error),
            t::Input::X11 => checked("xdotool", run("xdotool", &a, &[], secs), "").map(|_| ()),
            t::Input::Ydotool => {
                let sock = ydotool_socket().to_string_lossy().into_owned();
                checked("ydotool", run("ydotool", &a, &[("YDOTOOL_SOCKET", sock)], secs), "").map(|_| ())
            }
        }
    }

    fn mpris(&self, key: MediaKey) -> ActionResult {
        let (Some(arg), Some(method)) = (t::playerctl_arg(key), t::mpris_method(key)) else { return Err(ActionError::failed("Unknown media key.")) };
        if has("playerctl") {
            return match run("playerctl", &args(&[arg]), &[], 3) {
                Ok(o) if o.ok => Ok(()),
                Ok(o) if t::no_player(&o.stderr) || t::no_player(&String::from_utf8_lossy(&o.stdout)) => Err(no_player()),
                Ok(o) => Err(exit_err("playerctl", &o.stderr)),
                Err(e) => Err(tool_err(&e, "playerctl", "Install playerctl.")),
            };
        }
        if !has("busctl") {
            return Err(ActionError::new("missing-dependency", "No way to control media.").hint("Install playerctl."));
        }
        let list = checked("busctl", run("busctl", &t::busctl_list_args(), &[], 3), "")?;
        let names = t::mpris_names(&String::from_utf8_lossy(&list.stdout));
        let Some(first) = names.first() else { return Err(no_player()) };
        let playing = names.iter().find(|n| {
            run("busctl", &t::busctl_status_args(n), &[], 2).ok().filter(|o| o.ok).is_some_and(|o| t::is_playing(&String::from_utf8_lossy(&o.stdout)))
        });
        checked("busctl", run("busctl", &t::busctl_call_args(playing.unwrap_or(first), method), &[], 3), "").map(|_| ())
    }

    fn volume(&self, key: MediaKey) -> ActionResult {
        let mut last = None;
        for tool in ["wpctl", "pactl"] {
            let (true, Some(a)) = (has(tool), t::volume_args(tool, key)) else { continue };
            match checked(tool, run(tool, &args(&a), &[], 3), "") {
                Ok(_) => return Ok(()),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| ActionError::new("missing-dependency", "No volume tool found.").hint("Install wireplumber (wpctl) or pulseaudio-utils (pactl).")))
    }
}

impl Adapter for UnixAdapter {
    fn platform(&self) -> &'static str {
        if MAC { "macos" } else { "linux" }
    }

    fn pc_name(&self) -> String {
        let mut buf = [0u8; 256];
        // SAFETY: gethostname writes at most buf.len() bytes into our buffer.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let name = String::from_utf8_lossy(&buf[..end]).into_owned();
        if rc != 0 || name.is_empty() { "PC".into() } else { name }
    }

    fn capabilities(&self) -> Capabilities {
        if MAC {
            let no = || Cap::no("Not supported on macOS yet.", "Use a Windows or Linux PC for now.");
            return Capabilities { app: no(), url: no(), hotkey: no(), text: no(), media: no(), system: no() };
        }
        let mut cache = self.caps.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, c)) = cache.as_ref().filter(|(at, _)| at.elapsed() < Duration::from_secs(60)) {
            return c.clone();
        }
        let c = t::capabilities(&has, x11(), ydotool_socket().exists());
        *cache = Some((Instant::now(), c.clone()));
        c
    }

    fn discover_apps(&self) -> Result<Vec<AppEntry>, ActionError> {
        if MAC {
            return Ok(Vec::new());
        }
        let desktops: Vec<String> = env("XDG_CURRENT_DESKTOP").map(|d| d.split(':').filter(|s| !s.is_empty()).map(String::from).collect()).unwrap_or_default();
        let name_keys = t::locale_keys(&env("LC_ALL").or_else(|| env("LC_MESSAGES")).or_else(|| env("LANG")).unwrap_or_default());
        let path_var = env("PATH").unwrap_or_default();
        let try_ok = |tool: &str| t::try_exec_ok(tool, &path_var, &is_exec);
        let (mut seen, mut apps) = (HashSet::new(), Vec::new());
        for root in data_roots() {
            let base = root.join("applications");
            let mut files = Vec::new();
            desktop_files(&base, "", 0, &mut files);
            for rel in files {
                let id = rel.replace('/', "-");
                if !seen.insert(id.clone()) {
                    continue; // even a hidden entry masks the same id in a lower-priority folder
                }
                let file = base.join(&rel);
                let (Some(bytes), Some(path)) = (read_limited(&file, MAX_DESKTOP_FILE), file.to_str()) else { continue };
                let entry = t::parse_desktop_entry(&String::from_utf8_lossy(&bytes));
                apps.extend(t::app_from_entry(&entry, &id, path, &desktops, &name_keys, &try_ok));
            }
        }
        Ok(apps)
    }

    // shortcut: PNGs are returned at their native size, not resampled; the client scales them.
    fn app_icon(&self, app: &AppEntry, size: u32) -> Option<Vec<u8>> {
        if MAC || app.icon.is_empty() {
            return None;
        }
        let name = app.icon.as_str();
        if name.starts_with('/') {
            return if name.ends_with(".png") {
                read_png(Path::new(name))
            } else if name.ends_with(".svg") {
                rasterize(Path::new(name), size)
            } else {
                None
            };
        }
        if !t::icon_name_ok(name) {
            return None;
        }
        let roots = icon_roots();
        let mut svgs = Vec::new();
        for theme in theme_chain(&roots) {
            let (pngs, more_svgs) = theme_candidates(&roots, &theme, name);
            if let Some(png) = t::pick_best(&pngs, size).and_then(|c| read_png(&c.path)) {
                return Some(png);
            }
            svgs.extend(more_svgs);
        }
        let h = home();
        let mut pix = vec![env("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| h.join(".local/share")), PathBuf::from("/usr/share")];
        pix.extend(env("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into()).split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
        if let Some(png) = pix.iter().find_map(|d| read_png(&d.join("pixmaps").join(format!("{name}.png")))) {
            return Some(png);
        }
        svgs.iter().find_map(|c| rasterize(&c.path, size))
    }

    fn launch_app(&self, app: &AppEntry) -> ActionResult {
        if MAC {
            return Err(unavailable());
        }
        let p = app.launch.as_str();
        if !t::launch_path_ok(p) || !Path::new(p).is_file() {
            return Err(ActionError::new("not-found", "That app is no longer installed."));
        }
        // An absolute path cannot start with a dash, so it cannot pass for an option.
        match launch("gio", &args(&["launch", p])) {
            Ok(true) => Ok(()),
            Ok(false) => Err(ActionError::failed("The app did not start.")),
            Err(e) => Err(tool_err(&e, "gio", "Install GLib tools (libglib2.0-bin / glib2).")),
        }
    }

    fn open_url(&self, url: &str) -> ActionResult {
        if MAC {
            return Err(unavailable());
        }
        if !t::url_ok(url) {
            return Err(ActionError::failed("Only http(s) links can be opened."));
        }
        // xdg-open rejects `--`; url_ok guarantees the value starts with http:// or https://, so it cannot be an option.
        match launch("xdg-open", &args(&[url])) {
            Ok(true) => Ok(()),
            Ok(false) => Err(ActionError::failed("The link did not open.")),
            Err(e) => Err(tool_err(&e, "xdg-open", "Install xdg-utils.")),
        }
    }

    fn send_hotkey(&self, keys: &[String]) -> ActionResult {
        if MAC {
            return Err(unavailable());
        }
        // Build the arguments first so a bad key never reaches the desktop.
        let a = if x11() { t::xdotool_key_args(&t::xdotool_combo(keys)?) } else { t::ydotool_key_args(t::ydotool_sequence(keys)?) };
        self.input_run(a, 3)
    }

    fn type_text(&self, text: &str) -> ActionResult {
        if MAC {
            return Err(unavailable());
        }
        let x = x11();
        if !x && !t::wayland_text_ok(text) {
            return Err(t::wayland_text_error());
        }
        if text.is_empty() {
            return Ok(());
        }
        self.input_run(if x { t::xdotool_type_args(text) } else { t::ydotool_type_args(text) }, 10)
    }

    fn media(&self, key: MediaKey) -> ActionResult {
        if MAC {
            return Err(unavailable());
        }
        match key {
            MediaKey::PlayPause | MediaKey::Next | MediaKey::Prev => self.mpris(key),
            _ => self.volume(key),
        }
    }

    fn lock(&self) -> ActionResult {
        if MAC {
            return Err(unavailable());
        }
        for (cmd, a) in t::lock_tries(env("XDG_SESSION_ID").as_deref(), x11()) {
            if has(cmd) && run(cmd, &a, &[], 3).is_ok_and(|o| o.ok) {
                return Ok(());
            }
        }
        Err(ActionError::new("unavailable", "This PC could not be locked from here.")
            .hint("Needs loginctl, the KDE screensaver service, or xdg-screensaver on X11."))
    }

    // shortcut: any private IPv4 address counts as the home network (no NetworkManager metered/zone check); add an approved-network list before wider use.
    fn network_status(&self) -> NetworkStatus {
        let route = run("ip", &args(&["-4", "route", "show", "default"]), &[], 2).ok().filter(|o| o.ok);
        let default = route.and_then(|o| t::parse_default_iface(&String::from_utf8_lossy(&o.stdout)));
        let ifs = interfaces();
        match t::pick_address(&ifs, default.as_deref()) {
            Some(p) => NetworkStatus { ok: true, address: Some(p.addr), prefix_len: t::prefix_len(p.mask), iface: p.iface.clone(), reason: None, hint: None },
            None => NetworkStatus {
                ok: false,
                address: None,
                prefix_len: 0,
                iface: String::new(),
                reason: Some("This PC is not on a home network.".into()),
                hint: Some("Connect this PC to your home Wi-Fi or Ethernet.".into()),
            },
        }
    }

    fn pictures_dir(&self) -> Option<PathBuf> {
        let h = home();
        let asked = run("xdg-user-dir", &args(&["PICTURES"]), &[], 2).ok().filter(|o| o.ok);
        asked.and_then(|o| t::parse_pictures_dir(&String::from_utf8_lossy(&o.stdout), &h.to_string_lossy())).or_else(|| Some(h.join("Pictures")))
    }
}
