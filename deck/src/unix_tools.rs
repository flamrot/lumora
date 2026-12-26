//! The pure half of the Unix adapter, compiled on every OS so its tests run on
//! Windows: `.desktop` parsing, key-combo builders for xdotool and ydotool,
//! argument builders for the other tools, address picking and icon ordering.
//! `platform/unix.rs` only spawns processes and reads files around these.
//! Port of the pure parts of `agent/platform/linux.js`.

use crate::adapter::{AppEntry, Cap, Capabilities, MediaKey};
use crate::errors::ActionError;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;

pub const PNG_SIG: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

pub fn is_png(b: &[u8]) -> bool {
    b.len() > PNG_SIG.len() && b.starts_with(&PNG_SIG)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn hashed_id(identity: &str) -> String {
    format!("app_{}", &hex(&Sha256::digest(identity.as_bytes()))[..24])
}

/// `"app_"` + 24 hex of sha256 of the stable identity (the desktop file id).
pub fn app_id(desktop_id: &str) -> String {
    hashed_id(&format!("linux:{desktop_id}"))
}

// ---- hotkeys ----

fn x11_named(k: &str) -> Option<&'static str> {
    Some(match k {
        "space" => "space",
        "enter" => "Return",
        "tab" => "Tab",
        "esc" => "Escape",
        "backspace" => "BackSpace",
        "delete" => "Delete",
        "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" => "Prior",
        "pagedown" => "Next",
        "up" => "Up",
        "down" => "Down",
        "left" => "Left",
        "right" => "Right",
        "printscreen" => "Print",
        "pause" => "Pause",
        "capslock" => "Caps_Lock",
        "-" => "minus",
        "=" => "equal",
        "[" => "bracketleft",
        "]" => "bracketright",
        "\\" => "backslash",
        ";" => "semicolon",
        "'" => "apostrophe",
        "," => "comma",
        "." => "period",
        "/" => "slash",
        "`" => "grave",
        _ => return None,
    })
}

/// Linux input-event-codes, for ydotool.
fn key_code(k: &str) -> Option<u16> {
    let named = match k {
        "ctrl" => 29,
        "alt" => 56,
        "shift" => 42,
        "win" => 125,
        "space" => 57,
        "enter" => 28,
        "tab" => 15,
        "esc" => 1,
        "backspace" => 14,
        "delete" => 111,
        "insert" => 110,
        "home" => 102,
        "end" => 107,
        "pageup" => 104,
        "pagedown" => 109,
        "up" => 103,
        "down" => 108,
        "left" => 105,
        "right" => 106,
        "printscreen" => 99,
        "pause" => 119,
        "capslock" => 58,
        "-" => 12,
        "=" => 13,
        "[" => 26,
        "]" => 27,
        "\\" => 43,
        ";" => 39,
        "'" => 40,
        "," => 51,
        "." => 52,
        "/" => 53,
        "`" => 41,
        _ => 0,
    };
    if named != 0 {
        return Some(named);
    }
    if let Some(n) = k.strip_prefix('f').filter(|r| !r.is_empty()).and_then(|r| r.parse::<u16>().ok()).filter(|n| (1..=24).contains(n)) {
        return Some(if n <= 10 { 58 + n } else if n <= 12 { 76 + n } else { 170 + n });
    }
    if k.len() != 1 {
        return None;
    }
    for (row, first) in [("qwertyuiop", 16), ("asdfghjkl", 30), ("zxcvbnm", 44), ("1234567890", 2)] {
        if let Some(i) = row.find(k) {
            return Some(first + i as u16);
        }
    }
    None
}

fn bad_key(k: &str) -> ActionError {
    ActionError::failed(format!("Unsupported key \"{k}\"."))
}

/// `["win","f5"]` -> `super+F5`. Modifiers only before the last element.
pub fn xdotool_combo(keys: &[String]) -> Result<String, ActionError> {
    let last = keys.len().saturating_sub(1);
    let mut parts = Vec::with_capacity(keys.len());
    for (i, k) in keys.iter().enumerate() {
        let name = if i < last {
            match k.as_str() {
                "ctrl" | "alt" | "shift" => Some(k.clone()),
                "win" => Some("super".into()),
                _ => None,
            }
        } else if k.len() == 1 && k.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) {
            Some(k.clone())
        } else if k.len() > 1 && k.starts_with('f') && k[1..].bytes().all(|b| b.is_ascii_digit()) {
            Some(k.to_uppercase())
        } else {
            x11_named(k).map(str::to_string)
        };
        parts.push(name.ok_or_else(|| bad_key(k))?);
    }
    Ok(parts.join("+"))
}

/// Down in order, up in reverse; the key is the last element.
pub fn ydotool_sequence(keys: &[String]) -> Result<Vec<String>, ActionError> {
    let codes = keys.iter().map(|k| key_code(k).ok_or_else(|| bad_key(k))).collect::<Result<Vec<_>, _>>()?;
    Ok(codes.iter().map(|c| format!("{c}:1")).chain(codes.iter().rev().map(|c| format!("{c}:0"))).collect())
}

pub fn xdotool_key_args(combo: &str) -> Vec<String> {
    vec!["key".into(), "--clearmodifiers".into(), combo.into()]
}

pub fn xdotool_type_args(text: &str) -> Vec<String> {
    // 2 ms per key (default 12) so MAX_TEXT fits inside the phone's action timeout.
    ["type", "--clearmodifiers", "--delay", "2", "--", text].map(String::from).to_vec()
}

pub fn ydotool_key_args(seq: Vec<String>) -> Vec<String> {
    std::iter::once("key".to_string()).chain(seq).collect()
}

pub fn ydotool_type_args(text: &str) -> Vec<String> {
    // --key-delay is spelled the same in ydotool 0.1.x and 1.x.
    ["type", "--key-delay", "2", "--", text].map(String::from).to_vec()
}

/// ydotool types by keycode, so anything outside plain ASCII depends on the keyboard layout.
pub fn wayland_text_ok(text: &str) -> bool {
    text.chars().all(|c| matches!(c, ' '..='~' | '\n' | '\t'))
}

pub fn wayland_text_error() -> ActionError {
    ActionError::new("invalid", "This text has characters that cannot be typed on a Wayland session.")
        .hint("Use plain English letters, digits and punctuation, or log in to an X11 session.")
}

pub fn is_x11(session_type: Option<&str>, has_display: bool, has_wayland_display: bool) -> bool {
    session_type == Some("x11") || (has_display && !has_wayland_display && session_type != Some("wayland"))
}

pub fn ydotool_socket(env_socket: Option<&str>, runtime_dir: Option<&str>) -> PathBuf {
    match env_socket.filter(|s| !s.is_empty()) {
        Some(s) => PathBuf::from(s),
        None => PathBuf::from(format!("{}/.ydotool_socket", runtime_dir.filter(|s| !s.is_empty()).unwrap_or("/tmp"))),
    }
}

/// The host's own ydotoold socket, in the user-only runtime dir.
pub fn own_ydotool_socket(runtime_dir: &str) -> PathBuf {
    PathBuf::from(format!("{runtime_dir}/lumora/ydotool_socket"))
}

pub fn ydotoold_args(socket: &str) -> Vec<String> {
    // Keyboard only: the deck never moves the mouse. The default socket mode is 0600.
    ["--socket-path", socket, "--mouse-off"].map(String::from).to_vec()
}

// ---- capabilities ----

pub enum Input {
    X11,
    /// The user's own ydotoold answers on its socket.
    Ydotool,
    /// ydotool is installed and /dev/uinput is open to the user: the host runs its own ydotoold.
    OwnYdotoold,
    /// Not usable: the capability to report and the error an action gets.
    Off { cap: Cap, error: ActionError },
}

/// `socket_answers`: the user's ydotoold socket accepts a connection (a stale file left by a
/// crashed daemon does not). `can_start`: the user can open /dev/uinput and has a runtime dir.
pub fn input_backend(has: &dyn Fn(&str) -> bool, x11: bool, socket_answers: bool, can_start: bool) -> Input {
    if x11 {
        if has("xdotool") {
            return Input::X11;
        }
        let hint = "Install xdotool (apt/dnf/pacman install xdotool).";
        return Input::Off {
            cap: Cap::no("xdotool-missing", hint),
            error: ActionError::new("missing-dependency", "xdotool is not installed.").hint(hint),
        };
    }
    // shortcut: no RemoteDesktop portal support yet (needs a D-Bus library); add it when Wayland users without ydotool ask.
    if has("ydotool") && socket_answers {
        return Input::Ydotool;
    }
    if has("ydotool") && has("ydotoold") {
        if can_start {
            return Input::OwnYdotoold;
        }
        let hint = "Your user can't open /dev/uinput. Give it access (for example a udev rule with TAG+=\"uaccess\") or start ydotoold yourself, or log in to an X11 session.";
        return Input::Off {
            cap: Cap::no("uinput-denied", hint),
            error: ActionError::new("permission", "Keyboard input is not allowed for this Wayland session.").hint(hint),
        };
    }
    let hint = "Install ydotool (it includes ydotoold), or log in to an X11 session.";
    Input::Off {
        cap: Cap::no("wayland-input-not-set-up", hint),
        error: ActionError::new("unavailable", "Keyboard input is not set up for this Wayland session.").hint(hint),
    }
}

pub fn capabilities(has: &dyn Fn(&str) -> bool, x11: bool, socket_answers: bool, can_start: bool) -> Capabilities {
    let any = |names: &[&str]| names.iter().any(|n| has(n));
    let need = |name: &str, hint: &str| if has(name) { Cap::yes() } else { Cap::no(format!("{name}-missing"), hint) };
    let input = match input_backend(has, x11, socket_answers, can_start) {
        Input::Off { cap, .. } => cap,
        _ => Cap::yes(),
    };
    Capabilities {
        app: need("gio", "Install GLib tools (libglib2.0-bin on Debian/Ubuntu, glib2 on Fedora/Arch)."),
        url: need("xdg-open", "Install xdg-utils."),
        hotkey: input.clone(),
        text: input,
        media: if any(&["playerctl", "busctl", "wpctl", "pactl"]) {
            Cap::yes()
        } else {
            Cap::no("no-media-tools", "Install playerctl and wireplumber (wpctl) or pulseaudio-utils (pactl).")
        },
        system: if any(&["loginctl", "busctl"]) || (x11 && has("xdg-screensaver")) {
            Cap::yes()
        } else {
            Cap::no("loginctl-missing", "Install systemd (loginctl) or xdg-utils.")
        },
    }
}

// ---- other tools' arguments ----

pub const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
pub const MPRIS_IFACE: &str = "org.mpris.MediaPlayer2.Player";

pub fn playerctl_arg(key: MediaKey) -> Option<&'static str> {
    Some(match key {
        MediaKey::PlayPause => "play-pause",
        MediaKey::Next => "next",
        MediaKey::Prev => "previous",
        _ => return None,
    })
}

pub fn mpris_method(key: MediaKey) -> Option<&'static str> {
    Some(match key {
        MediaKey::PlayPause => "PlayPause",
        MediaKey::Next => "Next",
        MediaKey::Prev => "Previous",
        _ => return None,
    })
}

pub fn busctl_list_args() -> Vec<String> {
    ["--user", "--no-legend", "--no-pager", "list"].map(String::from).to_vec()
}

pub fn busctl_status_args(name: &str) -> Vec<String> {
    ["--user", "get-property", name, MPRIS_PATH, MPRIS_IFACE, "PlaybackStatus"].map(String::from).to_vec()
}

pub fn busctl_call_args(name: &str, method: &str) -> Vec<String> {
    ["--user", "call", name, MPRIS_PATH, MPRIS_IFACE, method].map(String::from).to_vec()
}

/// MPRIS player names out of `busctl list`, sorted.
pub fn mpris_names(list: &str) -> Vec<String> {
    let mut v: Vec<String> =
        list.lines().filter_map(|l| l.split_whitespace().next()).filter(|n| n.starts_with("org.mpris.MediaPlayer2.")).map(String::from).collect();
    v.sort();
    v
}

pub fn is_playing(status: &str) -> bool {
    status.contains("\"Playing\"")
}

pub fn no_player(stderr: &str) -> bool {
    stderr.to_lowercase().contains("no players")
}

pub fn volume_args(tool: &str, key: MediaKey) -> Option<Vec<&'static str>> {
    Some(match (tool, key) {
        ("wpctl", MediaKey::VolUp) => vec!["set-volume", "@DEFAULT_AUDIO_SINK@", "5%+", "-l", "1.0"],
        ("wpctl", MediaKey::VolDown) => vec!["set-volume", "@DEFAULT_AUDIO_SINK@", "5%-"],
        ("wpctl", MediaKey::Mute) => vec!["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"],
        // pactl has no cap flag, so volup is capped only by the sound server's own maximum.
        ("pactl", MediaKey::VolUp) => vec!["set-sink-volume", "@DEFAULT_SINK@", "+5%"],
        ("pactl", MediaKey::VolDown) => vec!["set-sink-volume", "@DEFAULT_SINK@", "-5%"],
        ("pactl", MediaKey::Mute) => vec!["set-sink-mute", "@DEFAULT_SINK@", "toggle"],
        _ => return None,
    })
}

/// Lock commands in the order to try them.
pub fn lock_tries(session_id: Option<&str>, x11: bool) -> Vec<(&'static str, Vec<String>)> {
    let id = session_id.filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()));
    let mut v = vec![
        ("loginctl", std::iter::once("lock-session".to_string()).chain(id.map(String::from)).collect()),
        ("busctl", ["--user", "call", "org.freedesktop.ScreenSaver", "/ScreenSaver", "org.freedesktop.ScreenSaver", "Lock"].map(String::from).to_vec()),
    ];
    if x11 {
        v.push(("xdg-screensaver", vec!["lock".to_string()]));
    }
    v
}

/// Only plain http(s) links; also keeps the value from ever looking like an option.
pub fn url_ok(url: &str) -> bool {
    let l = url.to_ascii_lowercase();
    (l.starts_with("http://") || l.starts_with("https://")) && !url.chars().any(|c| c.is_control() || c == ' ')
}

pub fn launch_path_ok(p: &str) -> bool {
    p.starts_with('/') && p.ends_with(".desktop") && !p.contains('\0')
}

/// Splits `$PATH`; the first dir holding an executable `name` wins.
pub fn find_in_path(name: &str, path_var: &str, is_exec: &dyn Fn(&std::path::Path) -> bool) -> Option<PathBuf> {
    path_var.split(':').filter(|d| !d.is_empty()).map(|d| PathBuf::from(format!("{d}/{name}"))).find(|p| is_exec(p))
}

pub fn try_exec_ok(try_exec: &str, path_var: &str, is_exec: &dyn Fn(&std::path::Path) -> bool) -> bool {
    if try_exec.starts_with('/') {
        is_exec(std::path::Path::new(try_exec))
    } else {
        find_in_path(try_exec, path_var, is_exec).is_some()
    }
}

// ---- .desktop files ----

pub type Ini = HashMap<String, HashMap<String, String>>;

fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\' {
            let r = match it.peek() {
                Some('s') => Some(' '),
                Some('n') => Some('\n'),
                Some('t') => Some('\t'),
                Some('r') => Some('\r'),
                Some('\\') => Some('\\'),
                _ => None,
            };
            if let Some(r) = r {
                it.next();
                out.push(r);
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// The first value of a key wins; keys outside any group are ignored.
pub fn parse_ini(text: &str) -> Ini {
    let mut groups = Ini::new();
    let mut cur: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.len() > 2 && line.starts_with('[') && line.ends_with(']') {
            let g = line[1..line.len() - 1].to_string();
            groups.entry(g.clone()).or_default();
            cur = Some(g);
            continue;
        }
        let Some(eq) = line.find('=').filter(|&i| i > 0) else { continue };
        let Some(group) = cur.as_ref().and_then(|g| groups.get_mut(g)) else { continue };
        group.entry(line[..eq].trim().to_string()).or_insert_with(|| unescape(line[eq + 1..].trim()));
    }
    groups
}

pub fn parse_desktop_entry(text: &str) -> HashMap<String, String> {
    parse_ini(text).remove("Desktop Entry").unwrap_or_default()
}

/// `Name` keys to try, most specific first, for a locale like `de_DE.UTF-8@euro`.
pub fn locale_keys(loc: &str) -> Vec<String> {
    let plain = || vec!["Name".to_string()];
    let (rest, modifier) = match loc.split_once('@') {
        Some((r, m)) if !m.is_empty() => (r, Some(m)),
        Some(_) => return plain(),
        None => (loc, None),
    };
    let rest = rest.split_once('.').map_or(rest, |(r, _)| r);
    let (lang, country) = match rest.split_once('_') {
        Some((l, c)) => (l, Some(c)),
        None => (rest, None),
    };
    let alpha = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphabetic());
    if !alpha(lang) || country.is_some_and(|c| !alpha(c)) || lang == "C" || lang == "POSIX" {
        return plain();
    }
    [
        country.zip(modifier).map(|(c, m)| format!("Name[{lang}_{c}@{m}]")),
        country.map(|c| format!("Name[{lang}_{c}]")),
        modifier.map(|m| format!("Name[{lang}@{m}]")),
        Some(format!("Name[{lang}]")),
        Some("Name".into()),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// An app entry for one `.desktop` file, or None when it should not be listed.
/// `try_ok` answers whether a `TryExec` program exists.
pub fn app_from_entry(
    e: &HashMap<String, String>,
    id: &str,
    file: &str,
    desktops: &[String],
    name_keys: &[String],
    try_ok: &dyn Fn(&str) -> bool,
) -> Option<AppEntry> {
    let flag = |k: &str| e.get(k).is_some_and(|v| v == "true");
    if flag("Hidden") || flag("NoDisplay") || e.get("Type").map(String::as_str) != Some("Application") {
        return None;
    }
    if e.get("Exec").map_or(true, |x| x.is_empty()) && !flag("DBusActivatable") {
        return None;
    }
    let list = |k: &str| e.get(k).map(|v| v.split(';').filter(|s| !s.is_empty()).map(String::from).collect::<Vec<_>>()).unwrap_or_default();
    let (only, not) = (list("OnlyShowIn"), list("NotShowIn"));
    if (!only.is_empty() && !only.iter().any(|d| desktops.contains(d))) || not.iter().any(|d| desktops.contains(d)) {
        return None;
    }
    if e.get("TryExec").is_some_and(|t| !t.is_empty() && !try_ok(t)) {
        return None;
    }
    let name = name_keys.iter().filter_map(|k| e.get(k)).find(|n| !n.is_empty())?;
    Some(AppEntry { app_id: app_id(id), name: name.clone(), launch: file.to_string(), icon: e.get("Icon").cloned().unwrap_or_default() })
}

// ---- icons ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconCand {
    pub path: PathBuf,
    /// Pixels (size x scale); 0 for scalable.
    pub size: u32,
}

/// The smallest icon that is at least `size`, else the biggest one.
pub fn pick_best(c: &[IconCand], size: u32) -> Option<&IconCand> {
    c.iter().filter(|x| x.size >= size).min_by_key(|x| x.size).or_else(|| c.iter().reduce(|a, b| if b.size > a.size { b } else { a }))
}

/// A theme's icon folders with their pixel sizes. Without an index.theme, the usual sizes.
pub fn theme_dirs(index: Option<&str>) -> Vec<(String, u32)> {
    let Some(text) = index else {
        return [16, 22, 24, 32, 48, 64, 96, 128, 256, 512].iter().map(|s| (format!("{s}x{s}/apps"), *s)).chain([("scalable/apps".to_string(), 0)]).collect();
    };
    let ini = parse_ini(text);
    let theme = ini.get("Icon Theme");
    let names = ["Directories", "ScaledDirectories"].iter().filter_map(|k| theme?.get(*k)).flat_map(|v| v.split(','));
    names
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(|d| {
            let num = |k: &str| ini.get(d).and_then(|g| g.get(k)).and_then(|v| v.trim().parse::<u32>().ok());
            (d.to_string(), num("Size").unwrap_or(0).saturating_mul(num("Scale").filter(|s| *s > 0).unwrap_or(1)))
        })
        .collect()
}

pub fn theme_inherits(index: &str) -> Vec<String> {
    let ini = parse_ini(index);
    ini.get("Icon Theme").and_then(|t| t.get("Inherits")).map(|v| v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default()
}

/// `'Adwaita'` from `gsettings get` -> `Adwaita`.
pub fn parse_gsettings_string(out: &str) -> Option<String> {
    let t = out.trim().trim_matches('\'');
    (!t.is_empty() && !t.contains(['/', '\\', '\0'])).then(|| t.to_string())
}

/// A bare icon name is looked up in theme folders, so it must not be able to climb out of them.
pub fn icon_name_ok(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\', '\0']) && !name.contains("..")
}

pub fn rsvg_args(file: &str, size: u32) -> Vec<String> {
    vec!["-w".into(), size.to_string(), "-h".into(), size.to_string(), file.into()]
}

// ---- network ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfAddr {
    pub iface: String,
    pub addr: Ipv4Addr,
    pub mask: Ipv4Addr,
    pub internal: bool,
}

/// The default-route interface's private address. Never another interface's: no default route, no address.
// shortcut: Linux has no network-profile check, so any private-range address on the default-route interface is trusted; upgrade to a NetworkManager/firewalld zone check.
pub fn pick_address<'a>(ifs: &'a [IfAddr], default_iface: Option<&str>) -> Option<&'a IfAddr> {
    let d = default_iface?;
    ifs.iter().find(|a| a.iface == d && !a.internal && a.addr.is_private())
}

/// 0 when the mask is not a plain prefix: callers treat 0 as unknown and must not guess.
pub fn prefix_len(mask: Ipv4Addr) -> u8 {
    let m = u32::from(mask);
    if m.leading_ones() + m.trailing_zeros() == 32 { m.leading_ones() as u8 } else { 0 }
}

/// `default via 192.168.1.1 dev wlan0 ...` -> `wlan0`.
pub fn parse_default_iface(route_out: &str) -> Option<String> {
    let mut t = route_out.split_whitespace();
    t.by_ref().find(|w| *w == "dev")?;
    t.next().map(String::from)
}

/// What `xdg-user-dir PICTURES` printed; it answers $HOME when the folder is not set up.
pub fn parse_pictures_dir(out: &str, home: &str) -> Option<PathBuf> {
    let t = out.trim();
    (t.starts_with('/') && t.trim_end_matches('/') != home.trim_end_matches('/') && !t.chars().any(char::is_control)).then(|| PathBuf::from(t))
}

// ---- macOS ----
// Every tool by absolute path, so $PATH cannot swap one in.

pub const MAC_OPEN: &str = "/usr/bin/open";
pub const MAC_OSASCRIPT: &str = "/usr/bin/osascript";
pub const MAC_PLUTIL: &str = "/usr/bin/plutil";
pub const MAC_SIPS: &str = "/usr/bin/sips";
pub const MAC_ROUTE: &str = "/sbin/route";
pub const MAC_TEXT_MAX: usize = 500;
pub const MAC_INPUT_HINT: &str = "macOS asks once for Accessibility permission: System Settings > Privacy & Security > Accessibility, turn on Lumora.";
pub const MAC_AUTOMATION_HINT: &str = "System Settings > Privacy & Security > Automation: allow Lumora to control System Events.";
/// Seconds a macOS tool may run: inside the 5 s action deadline of the websocket layer.
pub const MAC_TOOL_SECS: u64 = 4;
/// Entries taken from one Applications folder, counted after the `.app` filter.
pub const MAC_DIR_CAP: usize = 5000;

/// macOS virtual key codes (kVK_*, US layout positions). No code exists for Print Screen, Pause, Insert or F21-F24
/// (114, where Insert sits on a PC keyboard, is Help, so Insert is refused rather than pressing Help).
pub fn mac_key_code(k: &str) -> Option<u16> {
    Some(match k {
        "a" => 0, "s" => 1, "d" => 2, "f" => 3, "h" => 4, "g" => 5, "z" => 6, "x" => 7, "c" => 8, "v" => 9,
        "b" => 11, "q" => 12, "w" => 13, "e" => 14, "r" => 15, "y" => 16, "t" => 17,
        "1" => 18, "2" => 19, "3" => 20, "4" => 21, "6" => 22, "5" => 23, "=" => 24, "9" => 25, "7" => 26,
        "-" => 27, "8" => 28, "0" => 29, "]" => 30, "o" => 31, "u" => 32, "[" => 33, "i" => 34, "p" => 35,
        "enter" => 36, "l" => 37, "j" => 38, "'" => 39, "k" => 40, ";" => 41, "\\" => 42, "," => 43,
        "/" => 44, "n" => 45, "m" => 46, "." => 47, "tab" => 48, "space" => 49, "`" => 50,
        "backspace" => 51, "esc" => 53, "capslock" => 57,
        "f1" => 122, "f2" => 120, "f3" => 99, "f4" => 118, "f5" => 96, "f6" => 97, "f7" => 98, "f8" => 100,
        "f9" => 101, "f10" => 109, "f11" => 103, "f12" => 111, "f13" => 105, "f14" => 107, "f15" => 113,
        "f16" => 106, "f17" => 64, "f18" => 79, "f19" => 80, "f20" => 90,
        "home" => 115, "pageup" => 116, "delete" => 117, "end" => 119, "pagedown" => 121,
        "left" => 123, "right" => 124, "down" => 125, "up" => 126,
        _ => return None,
    })
}

fn mac_modifier(k: &str) -> Option<&'static str> {
    Some(match k {
        "ctrl" => "control down",
        "alt" => "option down",
        "shift" => "shift down",
        "win" => "command down",
        _ => return None,
    })
}

/// `["win","shift","4"]` -> a System Events `key code 21 using {command down, shift down}` line,
/// built only from numbers and fixed words. Modifiers only before the last element.
pub fn mac_hotkey_script(keys: &[String]) -> Result<String, ActionError> {
    let Some((key, mods)) = keys.split_last() else { return Err(ActionError::new("invalid", "No keys to press.")) };
    let code = mac_key_code(key).ok_or_else(|| bad_key(key))?;
    let mods = mods.iter().map(|m| mac_modifier(m).ok_or_else(|| bad_key(m))).collect::<Result<Vec<_>, _>>()?;
    let using = if mods.is_empty() { String::new() } else { format!(" using {{{}}}", mods.join(", ")) };
    Ok(format!("tell application \"System Events\" to key code {code}{using}"))
}

/// Control-Command-Q, the system's own lock shortcut.
pub const MAC_LOCK_SCRIPT: &str = "tell application \"System Events\" to key code 12 using {control down, command down}";

/// One `-e` per line of a fixed script.
pub fn osascript_args(lines: &[&str]) -> Vec<String> {
    lines.iter().flat_map(|l| ["-e".to_string(), l.to_string()]).collect()
}

/// The text travels as an argument, never inside the script; `--` keeps a leading dash from reading as an option.
pub fn mac_type_args(text: &str) -> Vec<String> {
    let mut a = osascript_args(&["on run argv", "tell application \"System Events\" to keystroke (item 1 of argv)", "end run"]);
    a.extend(["--".to_string(), text.to_string()]);
    a
}

/// The same rules as the Windows adapter: tab and newline are typed, other control characters are refused.
pub fn mac_text_check(text: &str) -> Result<(), ActionError> {
    if text.encode_utf16().count() > MAC_TEXT_MAX {
        return Err(ActionError::new("invalid", format!("Text is longer than {MAC_TEXT_MAX} characters.")));
    }
    if text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err(ActionError::new("invalid", "The text contains a control character that cannot be typed."));
    }
    // System Events `keystroke` is unreliable outside ASCII.
    if !text.is_ascii() {
        return Err(ActionError::new("invalid", "Only plain ASCII text can be typed on macOS for now."));
    }
    Ok(())
}

/// Fixed AppleScript for the volume keys, clamped to 0..=100 in 5% steps like Linux.
pub fn mac_volume_script(key: MediaKey) -> Option<&'static [&'static str]> {
    Some(match key {
        MediaKey::VolUp => &["set v to (output volume of (get volume settings)) + 5", "if v > 100 then set v to 100", "set volume output volume v"],
        MediaKey::VolDown => &["set v to (output volume of (get volume settings)) - 5", "if v < 0 then set v to 0", "set volume output volume v"],
        MediaKey::Mute => &["set volume output muted (not (output muted of (get volume settings)))"],
        _ => return None,
    })
}

/// A failed System Events call. "not allowed" (1002) is Accessibility, -1743 is Automation consent.
/// The codes are looked for in the whole stderr, before it is cut short for the message.
/// Play/pause, next and previous as the keyboard's media keys: an NX system-defined event (subtype 8)
/// posted through osascript's JavaScript bridge (ObjC + CoreGraphics), key down then key up.
/// Without Accessibility permission CGEventPost drops the event silently, so check first and fail
/// with text that `mac_input_error` maps to the Accessibility hint.
pub fn mac_media_args(key: MediaKey) -> Option<Vec<String>> {
    // NX_KEYTYPE_PLAY, NX_KEYTYPE_NEXT, NX_KEYTYPE_PREVIOUS
    let code = match key {
        MediaKey::PlayPause => 16,
        MediaKey::Next => 17,
        MediaKey::Prev => 18,
        _ => return None,
    };
    let script = format!(
        "ObjC.import('Cocoa'); ObjC.import('ApplicationServices');\n\
         if (!$.AXIsProcessTrusted()) throw new Error('Lumora is not allowed to send keystrokes.');\n\
         [0xa, 0xb].forEach(function (state) {{\n\
           var e = $.NSEvent.otherEventWithTypeLocationModifierFlagsTimestampWindowNumberContextSubtypeData1Data2(\n\
             14, $.NSMakePoint(0, 0), state << 8, 0, 0, $(), 8, ({code} << 16) | (state << 8), -1);\n\
           $.CGEventPost(0, e.CGEvent);\n\
         }});"
    );
    Some(vec!["-l".into(), "JavaScript".into(), "-e".into(), script])
}

pub fn mac_input_error(stderr: &str) -> ActionError {
    let denied = ActionError::new("permission", "macOS did not allow Lumora to control the keyboard.");
    if stderr.contains("-1743") {
        return denied.hint(MAC_AUTOMATION_HINT);
    }
    if stderr.contains("not allowed") || stderr.contains("1002") {
        return denied.hint(MAC_INPUT_HINT);
    }
    let msg: String = stderr.trim().chars().take(200).collect();
    ActionError::failed(if msg.is_empty() { "osascript failed.".to_string() } else { format!("osascript failed: {msg}") }).hint(MAC_INPUT_HINT)
}

pub fn mac_capabilities(exists: &dyn Fn(&str) -> bool) -> Capabilities {
    let need = |tool: &str| {
        if exists(tool) { Cap::yes() } else { Cap::no(format!("{}-missing", tool.rsplit('/').next().unwrap_or(tool)), format!("{tool} is part of macOS but was not found.")) }
    };
    // Available, but macOS asks for permission the first time; the hint travels with the capability.
    let input = || if exists(MAC_OSASCRIPT) { Cap { ok: true, reason: None, hint: Some(MAC_INPUT_HINT.into()) } } else { need(MAC_OSASCRIPT) };
    Capabilities { app: need(MAC_OPEN), url: need(MAC_OPEN), hotkey: input(), text: input(), media: need(MAC_OSASCRIPT), system: input() }
}

/// Folders searched for `.app` bundles, one level deep, highest priority first.
pub fn mac_app_dirs(home: &std::path::Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = ["/Applications", "/Applications/Utilities", "/System/Applications", "/System/Applications/Utilities"].iter().map(PathBuf::from).collect();
    v.push(home.join("Applications"));
    v
}

/// A bundle path this adapter could have produced.
pub fn mac_bundle_ok(p: &str) -> bool {
    p.starts_with('/') && p.ends_with(".app") && p.len() > 5 && !p.contains(['\0', '\n', '\r']) && !p.split('/').any(|c| c == "..")
}

/// Approved app roots before canonicalizing. Safari lives in a cryptex on macOS 13+:
/// `/Applications/Safari.app` resolves to `/System/Volumes/Preboot/Cryptexes/App/System/Applications/Safari.app`.
pub fn mac_app_roots(home: &std::path::Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = ["/Applications", "/System/Applications", "/System/Volumes/Preboot/Cryptexes/App/System/Applications"].iter().map(PathBuf::from).collect();
    v.push(home.join("Applications"));
    v
}

/// `path` lies strictly below `root`, compared by whole components; both must already be canonical.
pub fn mac_inside(path: &std::path::Path, root: &std::path::Path) -> bool {
    path != root && path.starts_with(root)
}

/// A canonical bundle path: named `*.app` and strictly below one of the canonical roots.
pub fn mac_bundle_within(canon: &std::path::Path, roots: &[PathBuf]) -> bool {
    let named = canon.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.len() > 4 && n.ends_with(".app"));
    named && roots.iter().any(|r| mac_inside(canon, r))
}

/// Visible `*.app` names out of a folder listing, capped; runs before any metadata call so plain files cannot use up the cap.
pub fn mac_app_names(names: impl Iterator<Item = String>) -> impl Iterator<Item = String> {
    names.filter(|n| n.len() > 4 && n.ends_with(".app") && !n.starts_with('.')).take(MAC_DIR_CAP)
}

/// (folder, entry name, is a directory) from a listing -> the catalog: `.app` folders only,
/// hidden entries skipped, sorted by name, the first folder winning a duplicate name.
pub fn mac_catalog(listing: &[(String, String, bool)]) -> Vec<AppEntry> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (dir, name, is_dir) in listing {
        let Some(stem) = name.strip_suffix(".app").filter(|s| *is_dir && !s.is_empty() && !name.starts_with('.')) else { continue };
        let path = format!("{}/{name}", dir.trim_end_matches('/'));
        if !mac_bundle_ok(&path) || name.contains('/') || !seen.insert(stem.to_lowercase()) {
            continue;
        }
        out.push(AppEntry { app_id: hashed_id(&format!("macos:{path}")), name: stem.to_string(), launch: path.clone(), icon: path });
    }
    out.sort_by_cached_key(|a| a.name.to_lowercase());
    out
}

/// `-o -` sends the value to stdout; without it plutil may rewrite the bundle's own Info.plist.
pub fn plutil_icon_args(plist: &str) -> Vec<String> {
    ["-extract", "CFBundleIconFile", "raw", "-o", "-", plist].map(String::from).to_vec()
}

/// The CFBundleIconFile value -> a file name inside Contents/Resources (`.icns` added when there is no extension).
pub fn mac_icon_file(value: &str) -> Option<String> {
    let v = value.trim();
    if v.is_empty() || v.contains(['/', '\\', '\0']) || v.starts_with('.') {
        return None;
    }
    Some(if std::path::Path::new(v).extension().is_some() { v.to_string() } else { format!("{v}.icns") })
}

pub fn sips_args(icns: &str, size: u32, out: &str) -> Vec<String> {
    let s = size.to_string();
    ["-s", "format", "png", "-z", &s, &s, icns, "--out", out].map(String::from).to_vec()
}

pub fn route_default_args() -> Vec<String> {
    ["-n", "get", "default"].map(String::from).to_vec()
}

/// `route -n get default` -> the `interface:` line's value.
pub fn parse_route_get_iface(out: &str) -> Option<String> {
    out.lines().find_map(|l| l.trim().strip_prefix("interface:")).map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }
    fn entry(lines: &[&str]) -> HashMap<String, String> {
        let mut t = vec!["[Desktop Entry]", "Type=Application", "Exec=true"];
        t.extend_from_slice(lines);
        parse_desktop_entry(&t.join("\n"))
    }
    fn keys_json() -> (Vec<String>, Vec<String>) {
        let v: serde_json::Value = serde_json::from_str(include_str!("../keys.json")).unwrap();
        let list = |k: &str| v[k].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
        (list("modifiers"), list("keys"))
    }

    #[test]
    fn parse_desktop_entry_escapes_comments_localized_names_other_groups() {
        let e = parse_desktop_entry(
            &["# comment", "", "[Desktop Entry]", "Name=Foo", "Name[de]=Fu", "Comment=a\\sb\\nc\\td\\\\e\\q", "Exec = foo %U", "Name=Dup", "[Desktop Action new]", "Name=Other", "Exec=evil"]
                .join("\r\n"),
        );
        assert_eq!(e["Name"], "Foo");
        assert_eq!(e["Name[de]"], "Fu");
        assert_eq!(e["Comment"], "a b\nc\td\\e\\q");
        assert_eq!(e["Exec"], "foo %U");
        assert_eq!(e.len(), 4);
        assert!(parse_desktop_entry("[Other]\nName=x").is_empty());
        assert!(parse_desktop_entry("Name=x\n[Desktop Entry]\n=bad\nnoequals").is_empty());
    }

    #[test]
    fn locale_name_keys() {
        assert_eq!(locale_keys("en_US.UTF-8"), ["Name[en_US]", "Name[en]", "Name"]);
        assert_eq!(locale_keys("de_DE.UTF-8@euro"), ["Name[de_DE@euro]", "Name[de_DE]", "Name[de@euro]", "Name[de]", "Name"]);
        assert_eq!(locale_keys("fr"), ["Name[fr]", "Name"]);
        for plain in ["", "C", "POSIX", "C.UTF-8", "9x", "en_", "en@"] {
            assert_eq!(locale_keys(plain), ["Name"], "{plain}");
        }
    }

    #[test]
    fn which_desktop_files_are_listed() {
        let desktops = s(&["KDE"]);
        let keys = locale_keys("en_US.UTF-8");
        let try_ok = |t: &str| t == "sometool";
        let app = |lines: &[&str], d: &[String]| app_from_entry(&entry(lines), "x.desktop", "/a/x.desktop", d, &keys, &try_ok);
        assert_eq!(app(&["Name=Plain", "Icon=plain-icon"], &desktops).unwrap().icon, "plain-icon");
        assert!(app(&["Name=Mask", "Hidden=true"], &desktops).is_none());
        assert!(app(&["Name=NoDisp", "NoDisplay=true"], &desktops).is_none());
        assert!(app(&["Name=OnlyKde", "OnlyShowIn=KDE;"], &desktops).is_some());
        assert!(app(&["Name=OnlyGnome", "OnlyShowIn=GNOME;"], &desktops).is_none());
        assert!(app(&["Name=NotKde", "NotShowIn=KDE;"], &desktops).is_none());
        assert!(app(&["Name=NotGnome", "NotShowIn=GNOME;"], &desktops).is_some());
        assert!(app(&["Name=NoTry", "TryExec=definitely-not-installed"], &desktops).is_none());
        assert!(app(&["Name=OkTry", "TryExec=sometool"], &desktops).is_some());
        assert!(app(&["Name=OnlyGnome", "OnlyShowIn=GNOME;"], &s(&["GNOME"])).is_some());
        assert!(app(&["Name=NotKde", "NotShowIn=KDE;"], &s(&["GNOME"])).is_some());
        assert!(app_from_entry(&parse_desktop_entry("[Desktop Entry]\nType=Link\nName=Link\nURL=x"), "l", "/l", &desktops, &keys, &try_ok).is_none());
        assert!(app_from_entry(&parse_desktop_entry("[Desktop Entry]\nType=Application\nName=NoExec"), "l", "/l", &desktops, &keys, &try_ok).is_none());
        assert!(app_from_entry(&parse_desktop_entry("[Desktop Entry]\nType=Application\nName=Dbus\nDBusActivatable=true"), "l", "/l", &desktops, &keys, &try_ok).is_some());
        assert!(app(&["Name[de]=Only German"], &desktops).is_none());
        let de = locale_keys("de_DE.UTF-8");
        assert_eq!(app_from_entry(&entry(&["Name=Plain", "Name[de]=Schlicht"]), "x", "/x", &desktops, &de, &try_ok).unwrap().name, "Schlicht");
    }

    #[test]
    fn app_ids_are_stable_and_well_formed() {
        let id = app_id("org-foo-bar.desktop");
        assert_eq!(id.len(), 28);
        assert!(id.starts_with("app_") && id[4..].bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(id, app_id("org-foo-bar.desktop"));
        assert_ne!(id, app_id("org-foo-baz.desktop"));
    }

    #[test]
    fn path_lookup() {
        let is_exec = |p: &std::path::Path| p == std::path::Path::new("/b/tool");
        assert_eq!(find_in_path("tool", "/a::/b:/c", &is_exec), Some(PathBuf::from("/b/tool")));
        assert!(find_in_path("tool", "", &is_exec).is_none());
        assert!(try_exec_ok("/b/tool", "", &is_exec));
        assert!(try_exec_ok("tool", "/b", &is_exec));
        assert!(!try_exec_ok("/c/tool", "/b", &is_exec));
    }

    #[test]
    fn hotkey_argv_xdotool_and_ydotool() {
        assert_eq!(xdotool_combo(&s(&["ctrl", "shift", "m"])).unwrap(), "ctrl+shift+m");
        assert_eq!(xdotool_combo(&s(&["win", "f5"])).unwrap(), "super+F5");
        assert_eq!(xdotool_combo(&s(&["alt", "enter"])).unwrap(), "alt+Return");
        assert_eq!(ydotool_sequence(&s(&["ctrl", "shift", "m"])).unwrap(), ["29:1", "42:1", "50:1", "50:0", "42:0", "29:0"]);
        assert_eq!(xdotool_key_args("ctrl+a"), ["key", "--clearmodifiers", "ctrl+a"]);
        assert_eq!(xdotool_type_args("-rf"), ["type", "--clearmodifiers", "--delay", "2", "--", "-rf"]);
        assert_eq!(ydotool_key_args(s(&["1:1", "1:0"])), ["key", "1:1", "1:0"]);
        assert_eq!(ydotool_type_args("-x"), ["type", "--key-delay", "2", "--", "-x"]);
    }

    #[test]
    fn every_key_and_modifier_maps_on_both_backends() {
        let (mods, keys) = keys_json();
        let mut codes = std::collections::HashSet::new();
        for k in &keys {
            assert!(xdotool_combo(std::slice::from_ref(k)).is_ok(), "{k}");
            codes.insert(ydotool_sequence(std::slice::from_ref(k)).unwrap()[0].clone());
        }
        assert_eq!(codes.len(), keys.len(), "keycodes must be unique");
        for m in &mods {
            assert!(xdotool_combo(&[m.clone(), "a".into()]).is_ok(), "{m}");
            assert_eq!(ydotool_sequence(&[m.clone(), "a".into()]).unwrap().len(), 4);
            assert!(!keys.contains(m));
        }
        assert_eq!(xdotool_combo(&s(&["ctrl", "nope"])).unwrap_err().code, "failed");
        assert_eq!(ydotool_sequence(&s(&["nope"])).unwrap_err().code, "failed");
        assert!(xdotool_combo(&s(&["nope", "a"])).is_err());
        assert!(ydotool_sequence(&s(&["f25"])).is_err());
    }

    #[test]
    fn wayland_text_rules() {
        assert!(wayland_text_ok("Hello, world!\n\t~"));
        assert!(!wayland_text_ok("café"));
        assert!(!wayland_text_ok("bell\x07"));
        assert_eq!(wayland_text_error().code, "invalid");
    }

    #[test]
    fn session_and_socket_detection() {
        assert!(is_x11(Some("x11"), false, false));
        assert!(is_x11(None, true, false));
        assert!(!is_x11(None, true, true));
        assert!(!is_x11(Some("wayland"), true, false));
        assert!(!is_x11(None, false, false));
        assert_eq!(ydotool_socket(Some("/s"), Some("/run")), PathBuf::from("/s"));
        assert_eq!(ydotool_socket(None, Some("/run/user/1")), PathBuf::from("/run/user/1/.ydotool_socket"));
        assert_eq!(ydotool_socket(Some(""), None), PathBuf::from("/tmp/.ydotool_socket"));
        assert_eq!(own_ydotool_socket("/run/user/1"), PathBuf::from("/run/user/1/lumora/ydotool_socket"));
        assert_eq!(ydotoold_args("/s"), ["--socket-path", "/s", "--mouse-off"]);
    }

    #[test]
    fn capabilities_with_reasons_and_hints() {
        let all = |n: &str| ["gio", "xdg-open", "xdotool", "playerctl", "loginctl"].contains(&n);
        let c = capabilities(&all, true, false, false);
        assert_eq!(c, Capabilities::all());
        let none = capabilities(&|_| false, true, false, false);
        for cap in [&none.app, &none.url, &none.hotkey, &none.text, &none.media, &none.system] {
            assert!(!cap.ok && cap.reason.is_some() && cap.hint.is_some());
        }
        assert!(none.app.hint.as_deref().unwrap().contains("glib"));
        assert_eq!(none.hotkey.reason.as_deref(), Some("xdotool-missing"));
        // Wayland without ydotool: nothing to start.
        let off = capabilities(&|_| false, false, true, true);
        assert_eq!(off.hotkey.reason.as_deref(), Some("wayland-input-not-set-up"));
        assert!(off.text.hint.as_deref().unwrap().contains("Install ydotool"));
        // A user ydotoold that answers is used as before, even without ydotoold on PATH.
        let way = |n: &str| n == "ydotool";
        assert!(matches!(input_backend(&way, false, true, false), Input::Ydotool));
        assert!(capabilities(&way, false, true, false).text.ok);
        match input_backend(&way, false, false, true) {
            Input::Off { error, .. } => assert_eq!(error.code, "unavailable"),
            _ => panic!("expected off"),
        }
        // ydotool and ydotoold installed, no answering socket (none or stale): the host starts its own.
        let both = |n: &str| n == "ydotool" || n == "ydotoold";
        assert!(matches!(input_backend(&both, false, false, true), Input::OwnYdotoold));
        assert!(matches!(input_backend(&both, false, true, true), Input::Ydotool));
        assert!(capabilities(&both, false, false, true).hotkey.ok);
        // ...unless the user can't open /dev/uinput.
        let denied = capabilities(&both, false, false, false);
        assert_eq!(denied.hotkey.reason.as_deref(), Some("uinput-denied"));
        assert!(denied.text.hint.as_deref().unwrap().contains("/dev/uinput"));
        match input_backend(&both, false, false, false) {
            Input::Off { error, .. } => assert_eq!(error.code, "permission"),
            _ => panic!("expected off"),
        }
        // X11 ignores ydotool entirely.
        match input_backend(&|_| false, true, true, true) {
            Input::Off { error, .. } => assert_eq!(error.code, "missing-dependency"),
            _ => panic!("expected off"),
        }
        assert!(matches!(input_backend(&|n| n == "xdotool", true, true, true), Input::X11));
        assert!(capabilities(&|n| n == "xdg-screensaver", true, false, false).system.ok);
        assert!(!capabilities(&|n| n == "xdg-screensaver", false, false, false).system.ok);
        assert!(capabilities(&|n| n == "pactl", true, false, false).media.ok);
    }

    #[test]
    fn media_volume_and_lock_arguments() {
        assert_eq!(playerctl_arg(MediaKey::Prev), Some("previous"));
        assert_eq!(playerctl_arg(MediaKey::Mute), None);
        assert_eq!(mpris_method(MediaKey::PlayPause), Some("PlayPause"));
        let list = "NAME PID\norg.mpris.MediaPlayer2.b 1 x\norg.mpris.MediaPlayer2.a 2\n:1.5 3\norg.mpris.MediaPlayer2.c 3\n";
        assert_eq!(mpris_names(list), ["org.mpris.MediaPlayer2.a", "org.mpris.MediaPlayer2.b", "org.mpris.MediaPlayer2.c"]);
        assert!(mpris_names("org.freedesktop.DBus 1 dbus\n:1.5 2 x\n").is_empty());
        assert!(is_playing("s \"Playing\"\n") && !is_playing("s \"Paused\"\n"));
        assert!(no_player("No players found\n") && !no_player("boom"));
        assert_eq!(busctl_call_args("org.mpris.MediaPlayer2.c", "Previous"), ["--user", "call", "org.mpris.MediaPlayer2.c", "/org/mpris/MediaPlayer2", "org.mpris.MediaPlayer2.Player", "Previous"]);
        assert_eq!(busctl_status_args("n")[1], "get-property");
        assert_eq!(busctl_list_args().last().unwrap(), "list");
        assert_eq!(volume_args("wpctl", MediaKey::VolUp).unwrap(), ["set-volume", "@DEFAULT_AUDIO_SINK@", "5%+", "-l", "1.0"]);
        assert_eq!(volume_args("pactl", MediaKey::VolUp).unwrap(), ["set-sink-volume", "@DEFAULT_SINK@", "+5%"]);
        assert_eq!(volume_args("pactl", MediaKey::Mute).unwrap()[0], "set-sink-mute");
        assert!(volume_args("wpctl", MediaKey::Next).is_none() && volume_args("nope", MediaKey::Mute).is_none());
        let t = lock_tries(Some("c2"), true);
        assert_eq!(t[0], ("loginctl", s(&["lock-session", "c2"])));
        assert_eq!(t.last().unwrap().0, "xdg-screensaver");
        assert_eq!(lock_tries(Some("-x"), false)[0].1, ["lock-session"]);
        assert_eq!(lock_tries(None, false).len(), 2);
    }

    #[test]
    fn url_and_launch_path_checks() {
        assert!(url_ok("https://example.com/a?b=c") && url_ok("HTTP://x.y"));
        for bad in ["--help", "-x", "file:///etc/passwd", "javascript:alert(1)", "https://a b", "https://a\nb", ""] {
            assert!(!url_ok(bad), "{bad:?}");
        }
        assert!(launch_path_ok("/usr/share/applications/a.desktop"));
        for bad in ["a.desktop", "-x.desktop", "/bin/sh", "/a.desktop\0"] {
            assert!(!launch_path_ok(bad), "{bad:?}");
        }
    }

    #[test]
    fn icon_ordering_and_theme_parsing() {
        let c = |size| IconCand { path: PathBuf::from(format!("/i/{size}.png")), size };
        let list = [c(48), c(128), c(256)];
        assert_eq!(pick_best(&list, 64).unwrap().size, 128);
        assert_eq!(pick_best(&list, 128).unwrap().size, 128);
        assert_eq!(pick_best(&list, 500).unwrap().size, 256);
        assert!(pick_best(&[], 64).is_none());
        let index = "[Icon Theme]\nInherits=Adwaita, hicolor,\nDirectories=48x48/apps,scalable/apps\nScaledDirectories=24x24@2/apps\n[48x48/apps]\nSize=48\n[scalable/apps]\nSize=64\n[24x24@2/apps]\nSize=24\nScale=2\n";
        assert_eq!(theme_dirs(Some(index)), [("48x48/apps".to_string(), 48), ("scalable/apps".to_string(), 64), ("24x24@2/apps".to_string(), 48)]);
        assert_eq!(theme_inherits(index), ["Adwaita", "hicolor"]);
        assert!(theme_dirs(None).contains(&("128x128/apps".to_string(), 128)));
        assert_eq!(parse_gsettings_string("'Adwaita'\n").as_deref(), Some("Adwaita"));
        assert_eq!(parse_gsettings_string("'../x'"), None);
        assert!(icon_name_ok("firefox") && !icon_name_ok("../x") && !icon_name_ok("a/b") && !icon_name_ok(""));
        assert_eq!(rsvg_args("/a.svg", 64), ["-w", "64", "-h", "64", "/a.svg"]);
        assert!(is_png(&[&PNG_SIG[..], b"x"].concat()) && !is_png(b"not a png at all"));
    }

    #[test]
    fn pick_address_uses_only_the_default_route_and_skips_internal_public_and_unknown() {
        let a = |iface: &str, ip: [u8; 4], mask: [u8; 4], internal| IfAddr { iface: iface.into(), addr: Ipv4Addr::from(ip), mask: Ipv4Addr::from(mask), internal };
        let ifs = [
            a("lo", [127, 0, 0, 1], [255, 0, 0, 0], true),
            a("wlan0", [192, 168, 1, 5], [255, 255, 255, 0], false),
            a("docker0", [172, 17, 0, 1], [255, 255, 0, 0], false),
            a("ppp0", [8, 8, 8, 8], [255, 255, 255, 255], false),
            a("eth1", [169, 254, 1, 1], [255, 255, 0, 0], false),
        ];
        assert_eq!(pick_address(&ifs, Some("wlan0")).unwrap().addr, Ipv4Addr::new(192, 168, 1, 5));
        assert!(pick_address(&ifs, None).is_none(), "no default route: no fallback to docker0");
        assert!(pick_address(&ifs, Some("ppp0")).is_none(), "a public default route: no fallback either");
        assert!(pick_address(&ifs[..1], Some("lo")).is_none());
        assert!(pick_address(&[], None).is_none());
        assert_eq!(prefix_len(Ipv4Addr::new(255, 255, 255, 0)), 24);
        assert_eq!(prefix_len(Ipv4Addr::new(255, 255, 255, 255)), 32);
        assert_eq!(prefix_len(Ipv4Addr::new(255, 0, 255, 0)), 0);
        assert_eq!(prefix_len(Ipv4Addr::UNSPECIFIED), 0);
        assert_eq!(parse_default_iface("default via 192.168.1.1 dev wlan0 proto dhcp metric 600\n").as_deref(), Some("wlan0"));
        assert_eq!(parse_default_iface(""), None);
        assert_eq!(parse_default_iface("default dev"), None);
    }

    #[test]
    fn pictures_dir_parsing() {
        assert_eq!(parse_pictures_dir("/home/me/Bilder\n", "/home/me"), Some(PathBuf::from("/home/me/Bilder")));
        assert_eq!(parse_pictures_dir("/home/me\n", "/home/me"), None);
        assert_eq!(parse_pictures_dir("/home/me/\n", "/home/me"), None);
        assert_eq!(parse_pictures_dir("relative", "/home/me"), None);
        assert_eq!(parse_pictures_dir("", "/home/me"), None);
    }

    #[test]
    fn mac_key_codes_match_the_reference_table() {
        // Written out from Carbon's Events.h (kVK_*), not from mac_key_code; None = no macOS key.
        let table: &[(&str, Option<u16>)] = &[
            ("a", Some(0)), ("b", Some(11)), ("c", Some(8)), ("d", Some(2)), ("e", Some(14)), ("f", Some(3)), ("g", Some(5)),
            ("h", Some(4)), ("i", Some(34)), ("j", Some(38)), ("k", Some(40)), ("l", Some(37)), ("m", Some(46)), ("n", Some(45)),
            ("o", Some(31)), ("p", Some(35)), ("q", Some(12)), ("r", Some(15)), ("s", Some(1)), ("t", Some(17)), ("u", Some(32)),
            ("v", Some(9)), ("w", Some(13)), ("x", Some(7)), ("y", Some(16)), ("z", Some(6)),
            ("0", Some(29)), ("1", Some(18)), ("2", Some(19)), ("3", Some(20)), ("4", Some(21)), ("5", Some(23)), ("6", Some(22)),
            ("7", Some(26)), ("8", Some(28)), ("9", Some(25)),
            ("f1", Some(122)), ("f2", Some(120)), ("f3", Some(99)), ("f4", Some(118)), ("f5", Some(96)), ("f6", Some(97)),
            ("f7", Some(98)), ("f8", Some(100)), ("f9", Some(101)), ("f10", Some(109)), ("f11", Some(103)), ("f12", Some(111)),
            ("f13", Some(105)), ("f14", Some(107)), ("f15", Some(113)), ("f16", Some(106)), ("f17", Some(64)), ("f18", Some(79)),
            ("f19", Some(80)), ("f20", Some(90)), ("f21", None), ("f22", None), ("f23", None), ("f24", None),
            ("space", Some(49)), ("enter", Some(36)), ("tab", Some(48)), ("esc", Some(53)), ("backspace", Some(51)),
            ("delete", Some(117)), ("insert", None), ("home", Some(115)), ("end", Some(119)), ("pageup", Some(116)),
            ("pagedown", Some(121)), ("up", Some(126)), ("down", Some(125)), ("left", Some(123)), ("right", Some(124)),
            ("printscreen", None), ("pause", None), ("capslock", Some(57)),
            ("-", Some(27)), ("=", Some(24)), ("[", Some(33)), ("]", Some(30)), ("\\", Some(42)), (";", Some(41)),
            ("'", Some(39)), (",", Some(43)), (".", Some(47)), ("/", Some(44)), ("`", Some(50)),
        ];
        let (mods, keys) = keys_json();
        assert_eq!(table.iter().map(|(k, _)| k.to_string()).collect::<Vec<_>>(), keys, "the table covers the vocabulary in order");
        for &(k, want) in table {
            assert_eq!(mac_key_code(k), want, "{k}");
        }
        assert_eq!(mac_hotkey_script(&s(&["insert"])).unwrap_err().message, "Unsupported key \"insert\".");
        for m in &mods {
            assert!(mac_hotkey_script(&[m.clone(), "a".into()]).is_ok(), "{m}");
        }
    }

    #[test]
    fn mac_hotkey_scripts_are_exact_and_only_numbers_and_fixed_words() {
        let sc = |k: &[&str]| mac_hotkey_script(&s(k));
        assert_eq!(sc(&["f13"]).unwrap(), "tell application \"System Events\" to key code 105");
        assert_eq!(sc(&["win", "shift", "4"]).unwrap(), "tell application \"System Events\" to key code 21 using {command down, shift down}");
        assert_eq!(sc(&["ctrl", "alt", "f14"]).unwrap(), "tell application \"System Events\" to key code 107 using {control down, option down}");
        assert_eq!(sc(&["ctrl", "win", "q"]).unwrap(), MAC_LOCK_SCRIPT);
        // Same error as the Linux path for an unknown key; a modifier as the key or a key as a modifier is unknown too.
        assert_eq!(sc(&["ctrl", "nope"]).unwrap_err().message, xdotool_combo(&s(&["ctrl", "nope"])).unwrap_err().message);
        assert_eq!(sc(&["f24"]).unwrap_err().code, "failed");
        assert!(sc(&["ctrl"]).is_err() && sc(&["a", "b"]).is_err() && sc(&[]).is_err());
        // Whatever the input, the script holds nothing but fixed words, digits and punctuation from the template.
        let (mods, keys) = keys_json();
        let allowed = ["tell", "application", "\"System", "Events\"", "to", "key", "code", "using", "control", "option", "shift", "command", "down"];
        for k in &keys {
            let Ok(line) = mac_hotkey_script(&[mods.clone(), vec![k.clone()]].concat()) else { continue };
            for w in line.split([' ', '{', '}', ',']).filter(|w| !w.is_empty()) {
                assert!(allowed.contains(&w) || w.bytes().all(|b| b.is_ascii_digit()), "{w:?} in {line}");
            }
        }
    }

    #[test]
    fn mac_text_volume_and_capabilities() {
        assert_eq!(
            mac_type_args("-rf \"x\" & y"),
            ["-e", "on run argv", "-e", "tell application \"System Events\" to keystroke (item 1 of argv)", "-e", "end run", "--", "-rf \"x\" & y"]
        );
        assert!(mac_text_check("Hello\tworld\n~").is_ok());
        let accent = mac_text_check("Hello café").unwrap_err();
        assert_eq!((accent.code, accent.message.as_str()), ("invalid", "Only plain ASCII text can be typed on macOS for now."));
        assert!(mac_text_check("\u{1F600}").is_err());
        assert_eq!(mac_text_check("bell\x07").unwrap_err().code, "invalid");
        assert!(mac_text_check("a\u{85}b").is_err());
        assert!(mac_text_check(&"x".repeat(500)).is_ok() && mac_text_check(&"x".repeat(501)).is_err());
        assert_eq!(osascript_args(mac_volume_script(MediaKey::Mute).unwrap()), ["-e", "set volume output muted (not (output muted of (get volume settings)))"]);
        assert_eq!(mac_volume_script(MediaKey::VolUp).unwrap()[1], "if v > 100 then set v to 100");
        assert!(mac_volume_script(MediaKey::PlayPause).is_none());
        let next = mac_media_args(MediaKey::Next).unwrap();
        assert_eq!(next[..3], ["-l", "JavaScript", "-e"]);
        assert!(next[3].contains("(17 << 16)") && next[3].contains("AXIsProcessTrusted"));
        assert!(mac_media_args(MediaKey::VolUp).is_none());
        let all = mac_capabilities(&|_| true);
        assert!(all.app.ok && all.hotkey.ok && all.system.ok && all.media.ok);
        assert!(all.text.hint.as_deref().unwrap().contains("Accessibility"));
        let none = mac_capabilities(&|_| false);
        assert_eq!(none.url.reason.as_deref(), Some("open-missing"));
        assert_eq!(none.text.reason.as_deref(), Some("osascript-missing"));
        assert!(!none.media.ok && !none.system.ok);
        let denied = mac_input_error("execution error: System Events got an error: osascript is not allowed to send keystrokes. (1002)\n");
        assert_eq!((denied.code, denied.hint.as_deref()), ("permission", Some(MAC_INPUT_HINT)));
        let consent = mac_input_error("Not authorized to send Apple events to System Events. (-1743)");
        assert_eq!((consent.code, consent.hint.as_deref()), ("permission", Some(MAC_AUTOMATION_HINT)));
        // The code is found even past the 200 characters kept for the message.
        let long = mac_input_error(&format!("{} (-1743)", "x".repeat(300)));
        assert_eq!((long.code, long.hint.as_deref()), ("permission", Some(MAC_AUTOMATION_HINT)));
        let long = mac_input_error(&format!("{} (1002)", "x".repeat(300)));
        assert_eq!((long.code, long.hint.as_deref()), ("permission", Some(MAC_INPUT_HINT)));
        assert_eq!(mac_input_error("boom").message, "osascript failed: boom");
    }

    #[test]
    fn mac_bundles_discovery_and_icons() {
        assert!(mac_bundle_ok("/Applications/Safari.app") && mac_bundle_ok("/Users/me/Applications/My App.app"));
        for bad in ["Safari.app", "/Applications/Safari", "/.app", "/Applications/../x.app", "/A/x\n.app", "/A/x\0.app", "-a.app"] {
            assert!(!mac_bundle_ok(bad), "{bad:?}");
        }
        let l = |d: &str, n: &str, dir: bool| (d.to_string(), n.to_string(), dir);
        let listing = [
            l("/Applications", "Zed.app", true),
            l("/Applications", "Safari.app", true),
            l("/Applications", "notes.txt", false),
            l("/Applications", "Fake.app", false),
            l("/Applications", ".Hidden.app", true),
            l("/Applications", ".app", true),
            l("/Applications", "Utilities", true),
            l("/System/Applications", "Safari.app", true),
            l("/Users/me/Applications/", "Mine.app", true),
        ];
        let apps = mac_catalog(&listing);
        assert_eq!(apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Mine", "Safari", "Zed"]);
        assert_eq!(apps[1].launch, "/Applications/Safari.app", "the first folder wins a duplicate");
        assert_eq!(apps[0].launch, "/Users/me/Applications/Mine.app");
        assert_eq!(apps[0].icon, apps[0].launch);
        assert!(apps.iter().all(|a| a.app_id.len() == 28 && a.app_id.starts_with("app_")));
        assert_eq!(mac_catalog(&listing)[2].app_id, apps[2].app_id, "ids are stable");
        assert_ne!(apps[2].app_id, app_id("/Applications/Zed.app"), "not the Linux id space");
        assert_eq!(apps[1].app_id, "app_e6cb208375a4d7c2253e1960", "Safari's id is pinned");
        assert_eq!(mac_app_dirs(std::path::Path::new("/Users/me")).last().unwrap(), &PathBuf::from("/Users/me/Applications"));
        assert_eq!(mac_icon_file("AppIcon\n").as_deref(), Some("AppIcon.icns"));
        assert_eq!(mac_icon_file("Safari.icns").as_deref(), Some("Safari.icns"));
        for bad in ["", "  \n", "../x", "a/b", ".icns"] {
            assert_eq!(mac_icon_file(bad), None, "{bad:?}");
        }
        assert_eq!(plutil_icon_args("/A.app/Contents/Info.plist"), ["-extract", "CFBundleIconFile", "raw", "-o", "-", "/A.app/Contents/Info.plist"]);
        assert_eq!(sips_args("/A.app/Contents/Resources/A.icns", 128, "/tmp/i.png"), ["-s", "format", "png", "-z", "128", "128", "/A.app/Contents/Resources/A.icns", "--out", "/tmp/i.png"]);
    }

    #[test]
    fn mac_bundle_roots_and_app_name_filter() {
        let p = |x: &str| PathBuf::from(x);
        let roots = mac_app_roots(&p("/Users/me"));
        assert!(roots.contains(&p("/System/Volumes/Preboot/Cryptexes/App/System/Applications")) && roots.contains(&p("/Users/me/Applications")));
        for ok in ["/Applications/Zed.app", "/System/Applications/Utilities/Terminal.app", "/System/Volumes/Preboot/Cryptexes/App/System/Applications/Safari.app", "/Users/me/Applications/My App.app"] {
            assert!(mac_bundle_within(&p(ok), &roots), "{ok}");
        }
        for bad in ["/Applications", "/Applications/.app", "/Applications/Zed", "/ApplicationsX/Zed.app", "/tmp/Zed.app", "/Users/me/Zed.app", "/Users/other/Applications/Zed.app"] {
            assert!(!mac_bundle_within(&p(bad), &roots), "{bad}");
        }
        assert!(mac_inside(&p("/Applications/Zed.app/Contents/Info.plist"), &p("/Applications/Zed.app")));
        assert!(!mac_inside(&p("/Applications/Zed.app"), &p("/Applications/Zed.app")));
        assert!(!mac_inside(&p("/Applications/Zed.apps/x"), &p("/Applications/Zed.app")));
        assert!(!mac_inside(&p("/etc/passwd"), &p("/Applications/Zed.app")));
        let names = (0..5000).map(|i| format!("file{i}.txt")).chain(["Zed.app", ".Hidden.app", ".app", "notes"].map(String::from));
        assert_eq!(mac_app_names(names).collect::<Vec<_>>(), ["Zed.app"]);
        assert_eq!(mac_app_names((0..6000).map(|i| format!("A{i}.app"))).count(), MAC_DIR_CAP);
    }

    #[test]
    fn mac_default_route() {
        let out = "   route to: default\ndestination: default\n       mask: default\n    gateway: 192.168.1.1\n  interface: en0\n      flags: <UP,GATEWAY,DONE,STATIC,PRCLONING>\n";
        assert_eq!(parse_route_get_iface(out).as_deref(), Some("en0"));
        assert_eq!(parse_route_get_iface("route: writing to routing socket: not in table\n"), None);
        assert_eq!(parse_route_get_iface("  interface: \n"), None);
        assert_eq!(route_default_args(), ["-n", "get", "default"]);
    }
}
