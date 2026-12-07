//! Config types and validation. Everything a phone sends in `saveConfig`,
//! and everything read from disk, passes through `validate_config` before it
//! is stored or used. Port of the prototype's validate.js: same limits, same
//! messages, plus the Lumora action.

use crate::control::LumoraCmd;
use crate::keys::{format_hotkey, parse_hotkey};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::HashSet;

pub const MAX_BUTTONS: usize = 200;
const MAX_LABEL: usize = 24;
const MAX_TEXT: usize = 500;
const MAX_URL: usize = 2000;
const MAX_CITY: usize = 80;
const MAX_SCENE: usize = 40;
const MAX_DECKS: usize = 8;
const SIZES: [&str; 4] = ["1x1", "2x1", "1x2", "2x2"];
const MEDIA: [&str; 6] = ["playpause", "next", "prev", "mute", "volup", "voldown"];

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Config {
    pub version: u32,
    pub revision: u64,
    pub clock: Clock,
    pub weather: WeatherCfg,
    pub photos: PhotosCfg,
    pub buttons: Vec<Button>,
    /// Extra button sets beside the Main one (`buttons`); always serialised so the phone can rely on it.
    pub decks: Vec<Deck>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Deck {
    pub id: String,
    pub name: String,
    pub buttons: Vec<Button>,
}

impl Config {
    /// A button anywhere: Main first, then each deck, folders included.
    pub fn find_button(&self, id: &str) -> Option<&Button> {
        find_button(&self.buttons, id).or_else(|| self.decks.iter().find_map(|d| find_button(&d.buttons, id)))
    }

    /// Any deck has a volume widget, folders included: the app then sends sound state.
    pub fn has_volume_widget(&self) -> bool {
        fn any(list: &[Button]) -> bool {
            list.iter().any(|b| match &b.action {
                Action::Widget { widget: Widget::Volume { .. } } => true,
                Action::Folder { children } => any(children),
                _ => false,
            })
        }
        any(&self.buttons) || self.decks.iter().any(|d| any(&d.buttons))
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Clock {
    pub city: String,
    pub h24: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct WeatherCfg {
    pub city: String,
    pub units: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PhotosCfg {
    pub interval_sec: u32,
    pub shuffle: bool,
    pub pan: bool,
    pub show_clock: bool,
    pub show_weather: bool,
    pub night: Night,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Night {
    pub enabled: bool,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Button {
    pub id: String,
    pub label: String,
    pub size: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub action: Action,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Action {
    App {
        #[serde(rename = "appId")]
        app_id: String,
    },
    Url { url: String },
    Hotkey {
        keys: String,
        toggle: bool,
        #[serde(rename = "onAir")]
        on_air: bool,
    },
    Media { key: String },
    Text { text: String },
    Folder { children: Vec<Button> },
    Photo,
    System { cmd: String },
    /// Wire form `{ "type": "lumora", "cmd": "scene", "scene": "Night" }`.
    Lumora {
        #[serde(flatten)]
        cmd: LumoraCmd,
    },
    /// A tile the phone draws and drives itself. Wire form `{ "type": "widget", "widget": "volume", "target": "output" }`.
    Widget {
        #[serde(flatten)]
        widget: Widget,
    },
}

/// The widget kinds. A new kind is a new variant with its own fields.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "widget", rename_all = "lowercase")]
pub enum Widget {
    /// `target`: one of `VOLUME_TARGETS`.
    Volume { target: String },
}

/// What a volume widget controls: the default output, the default mic, or the
/// output plus the apps playing sound (a mixer at 2x2).
pub const VOLUME_TARGETS: [&str; 3] = ["output", "mic", "mixer"];

/// A sentence fit to show the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ConfigError {}

pub struct ValidateOpts<'a> {
    pub has_app: &'a dyn Fn(&str) -> bool,
    /// Loading a stored config: apps that were uninstalled since stay valid.
    pub allow_missing_apps: bool,
    /// App ids and scene names already saved here stay valid, so editing another tile never fails because of them.
    pub previous: Option<&'a Config>,
    /// Lumora's scene names; None = do not check.
    pub lumora_scenes: Option<&'a [String]>,
}

type R<T> = Result<T, ConfigError>;

fn fail<T>(msg: impl Into<String>) -> R<T> {
    Err(ConfigError(msg.into()))
}

/// Length as the browser counts it, so the phone's own limits agree with ours.
fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn has_control(s: &str) -> bool {
    s.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}')
}

fn obj<'v>(v: &'v Value, where_: &str, allowed: &[&str]) -> R<&'v Map<String, Value>> {
    let Some(m) = v.as_object() else { return fail(format!("{where_} must be an object.")) };
    if let Some(k) = m.keys().find(|k| !allowed.contains(&k.as_str())) {
        return fail(format!("{where_} has an unknown field \"{k}\"."));
    }
    Ok(m)
}

/// A nested settings object: missing or null means "all defaults".
fn sub(m: &Map<String, Value>, key: &str, where_: &str, allowed: &[&str]) -> R<Map<String, Value>> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(v) => obj(v, where_, allowed).cloned(),
    }
}

fn text(v: Option<&Value>, where_: &str, max: usize, def: Option<&str>) -> R<String> {
    match (v, def) {
        (None, Some(d)) => Ok(d.to_string()),
        (Some(Value::String(s)), _) => {
            if js_len(s) > max {
                fail(format!("{where_} is longer than {max} characters."))
            } else if has_control(s) {
                fail(format!("{where_} contains control characters."))
            } else {
                Ok(s.clone())
            }
        }
        _ => fail(format!("{where_} must be text.")),
    }
}

fn boolean(v: Option<&Value>, where_: &str, def: bool) -> R<bool> {
    match v {
        None => Ok(def),
        Some(Value::Bool(b)) => Ok(*b),
        _ => fail(format!("{where_} must be true or false.")),
    }
}

fn one_of(v: Option<&Value>, where_: &str, list: &[&str], def: Option<&str>) -> R<String> {
    match (v, def) {
        (None, Some(d)) => Ok(d.to_string()),
        (Some(Value::String(s)), _) if list.contains(&s.as_str()) => Ok(s.clone()),
        _ => fail(format!("{where_} must be one of {}.", list.join(", "))),
    }
}

fn time(v: Option<&Value>, where_: &str, def: &str) -> R<String> {
    let ok = |s: &str| {
        let b = s.as_bytes();
        b.len() == 5
            && b[2] == b':'
            && matches!((b[0], b[1]), (b'0'..=b'1', b'0'..=b'9') | (b'2', b'0'..=b'3'))
            && (b'0'..=b'5').contains(&b[3])
            && b[4].is_ascii_digit()
    };
    match v {
        None => Ok(def.to_string()),
        Some(Value::String(s)) if ok(s) => Ok(s.clone()),
        _ => fail(format!("{where_} must be a time like 23:00.")),
    }
}

fn valid_id(s: &str) -> bool {
    prefixed_id(s, "b_")
}

fn prefixed_id(s: &str, prefix: &str) -> bool {
    s.strip_prefix(prefix).is_some_and(|rest| (8..=40).contains(&rest.len()) && rest.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'))
}

pub(crate) fn valid_app_id(s: &str) -> bool {
    s.strip_prefix("app_").is_some_and(|h| h.len() == 24 && h.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')))
}

fn valid_icon(s: &str) -> bool {
    (1..=40).contains(&s.len()) && s.bytes().all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

struct Ctx<'a> {
    ids: HashSet<String>,
    opts: &'a ValidateOpts<'a>,
    prev_apps: HashSet<String>,
    prev_scenes: HashSet<String>,
}

fn button(b: &Value, where_: &str, ctx: &mut Ctx, depth: u8) -> R<Button> {
    let m = obj(b, where_, &["id", "label", "size", "icon", "action"])?;
    let id = match m.get("id") {
        Some(Value::String(s)) if valid_id(s) => s.clone(),
        _ => return fail(format!("{where_} has an invalid id.")),
    };
    if ctx.ids.contains(&id) {
        return fail(format!("Two buttons share the id \"{id}\"."));
    }
    ctx.ids.insert(id.clone());
    if ctx.ids.len() > MAX_BUTTONS {
        return fail(format!("All decks together can hold at most {MAX_BUTTONS} buttons."));
    }
    let label = text(m.get("label"), &format!("{where_} label"), MAX_LABEL, Some(""))?;
    let name = if label.is_empty() { where_.to_string() } else { format!("Button \"{label}\"") };
    let size = one_of(m.get("size"), &format!("{name} size"), &SIZES, Some("1x1"))?;
    let icon = match m.get("icon") {
        None => None,
        Some(Value::String(s)) if valid_icon(s) => Some(s.clone()),
        _ => return fail(format!("{name} has an invalid icon name.")),
    };
    let action = action(m.get("action").unwrap_or(&Value::Null), &name, ctx, depth)?;
    Ok(Button { id, label, size, icon, action })
}

fn action(a: &Value, where_: &str, ctx: &mut Ctx, depth: u8) -> R<Action> {
    let m = obj(a, where_, &["type", "appId", "url", "keys", "toggle", "onAir", "key", "text", "children", "cmd", "scene", "widget", "target"])?;
    let allow = |fields: &[&str]| obj(a, where_, &[&["type"], fields].concat()).map(|_| ());
    match m.get("type").and_then(Value::as_str).unwrap_or("") {
        "app" => {
            allow(&["appId"])?;
            let id = match m.get("appId") {
                Some(Value::String(s)) if valid_app_id(s) => s.clone(),
                _ => return fail(format!("{where_}: the app id is not valid.")),
            };
            if !ctx.opts.allow_missing_apps && !ctx.prev_apps.contains(&id) && !(ctx.opts.has_app)(&id) {
                return fail(format!("{where_}: that app is not installed on this PC."));
            }
            Ok(Action::App { app_id: id })
        }
        "url" => {
            allow(&["url"])?;
            let raw = text(m.get("url"), &format!("{where_} URL"), MAX_URL, None)?;
            let url = normalize_url(&raw, where_)?;
            // The parsed form can be longer than what was typed (percent-encoding).
            if url.len() > MAX_URL {
                return fail(format!("{where_}: that web address is too long."));
            }
            Ok(Action::Url { url })
        }
        "hotkey" => {
            allow(&["keys", "toggle", "onAir"])?;
            let keys = parse_hotkey(m.get("keys").and_then(Value::as_str).unwrap_or(""))
                .map_err(|e| ConfigError(format!("{where_}: {e}.")))?;
            Ok(Action::Hotkey {
                keys: format_hotkey(&keys),
                toggle: boolean(m.get("toggle"), &format!("{where_} toggle"), false)?,
                on_air: boolean(m.get("onAir"), &format!("{where_} onAir"), false)?,
            })
        }
        "media" => {
            allow(&["key"])?;
            Ok(Action::Media { key: one_of(m.get("key"), &format!("{where_} media key"), &MEDIA, None)? })
        }
        "text" => {
            allow(&["text"])?;
            let t = match m.get("text") {
                Some(Value::String(s)) if !s.is_empty() => s,
                _ => return fail(format!("{where_}: the text to type is empty.")),
            };
            if js_len(t) > MAX_TEXT {
                return fail(format!("{where_}: the text to type is longer than {MAX_TEXT} characters."));
            }
            // Tab and newline are fine to type; other control characters are not.
            if t.chars().any(|c| (c <= '\u{1f}' && c != '\t' && c != '\n') || c == '\u{7f}') {
                return fail(format!("{where_}: the text to type contains control characters."));
            }
            Ok(Action::Text { text: t.clone() })
        }
        "folder" => {
            allow(&["children"])?;
            if depth > 0 {
                return fail(format!("{where_}: a folder cannot contain another folder."));
            }
            let Some(list) = m.get("children").and_then(Value::as_array) else {
                return fail(format!("{where_}: folder children must be a list."));
            };
            let children = list
                .iter()
                .enumerate()
                .map(|(i, b)| button(b, &format!("{where_} item {}", i + 1), ctx, depth + 1))
                .collect::<R<Vec<_>>>()?;
            Ok(Action::Folder { children })
        }
        "photo" => {
            allow(&[])?;
            Ok(Action::Photo)
        }
        "system" => {
            allow(&["cmd"])?;
            Ok(Action::System { cmd: one_of(m.get("cmd"), &format!("{where_} system command"), &["lock"], None)? })
        }
        "lumora" => {
            let cmd = one_of(m.get("cmd"), &format!("{where_} Lumora command"), &LumoraCmd::NAMES, None)?;
            let wire = if cmd == "scene" {
                allow(&["cmd", "scene"])?;
                let scene = text(m.get("scene"), &format!("{where_} scene name"), MAX_SCENE, None)?;
                if scene.is_empty() {
                    return fail(format!("{where_}: pick a lighting scene."));
                }
                if let Some(list) = ctx.opts.lumora_scenes {
                    if !list.contains(&scene) && !ctx.prev_scenes.contains(&scene) {
                        return fail(format!("{where_}: Lumora has no lighting scene with that name."));
                    }
                }
                json!({ "cmd": "scene", "scene": scene })
            } else {
                allow(&["cmd"])?;
                json!({ "cmd": cmd })
            };
            let cmd = serde_json::from_value(wire).map_err(|_| ConfigError(format!("{where_} has an unknown Lumora command.")))?;
            Ok(Action::Lumora { cmd })
        }
        "widget" => {
            // Volume is the only kind so far; the next one becomes a match on this value.
            one_of(m.get("widget"), &format!("{where_} widget"), &["volume"], None)?;
            allow(&["widget", "target"])?;
            let target = one_of(m.get("target"), &format!("{where_} volume target"), &VOLUME_TARGETS, None)?;
            Ok(Action::Widget { widget: Widget::Volume { target } })
        }
        _ => fail(format!("{where_} has an unknown action type.")),
    }
}

/// Absolute http(s) URL in a normalized, percent-encoded form, so no raw
/// spaces or quotes ever reach a launcher. Follows the WHATWG parser for the
/// common cases: lower-case scheme and host, default port dropped, empty path
/// becomes "/", spaces, quotes and non-ASCII percent-encoded.
// shortcut: no IDN (non-ASCII hosts are refused), no user:pass@, no dot-segment folding; add a URL crate if users need them.
fn normalize_url(raw: &str, where_: &str) -> R<String> {
    let invalid = || ConfigError(format!("{where_}: \"{}\" is not a valid web address.", raw.chars().take(60).collect::<String>()));
    let s = raw.trim_matches(' ');
    let (scheme, rest) = s.split_once(':').ok_or_else(invalid)?;
    let scheme_ok = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
    if !scheme_ok {
        return Err(invalid());
    }
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return fail(format!("{where_}: only http and https addresses can be opened."));
    }
    let rest = rest.strip_prefix("//").ok_or_else(invalid)?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, after) = v6.split_once(']').ok_or_else(invalid)?;
        if h.is_empty() || !h.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.') {
            return Err(invalid());
        }
        let port = if after.is_empty() { "" } else { after.strip_prefix(':').ok_or_else(invalid)? };
        (format!("[{}]", h.to_ascii_lowercase()), port)
    } else {
        let (h, p) = authority.split_once(':').unwrap_or((authority, ""));
        if h.is_empty() || !h.chars().all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c)) {
            return Err(invalid());
        }
        (h.to_ascii_lowercase(), p)
    };
    let port = match port {
        "" => String::new(),
        p if p.len() <= 5 && p.bytes().all(|c| c.is_ascii_digit()) => match p.parse::<u32>() {
            Ok(80) if scheme == "http" => String::new(),
            Ok(443) if scheme == "https" => String::new(),
            Ok(n) if n <= 65535 => format!(":{n}"),
            _ => return Err(invalid()),
        },
        _ => return Err(invalid()),
    };
    let (before_frag, frag) = match tail.split_once('#') {
        Some((a, f)) => (a, Some(f)),
        None => (tail, None),
    };
    let (path, query) = match before_frag.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (before_frag, None),
    };
    let mut out = format!("{scheme}://{host}{port}");
    // WHATWG treats a backslash in an http(s) path as a slash.
    let path = path.replace('\\', "/");
    out.push_str(&encode(if path.is_empty() { "/" } else { &path }, " \"<>`{}#?"));
    if let Some(q) = query {
        out.push('?');
        out.push_str(&encode(q, " \"<>'#"));
    }
    if let Some(f) = frag {
        out.push('#');
        out.push_str(&encode(f, " \"<>`"));
    }
    Ok(out)
}

fn encode(s: &str, set: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii() && !c.is_ascii_control() && !set.contains(c) {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

fn collect_prev(buttons: &[Button], apps: &mut HashSet<String>, scenes: &mut HashSet<String>) {
    for b in buttons {
        match &b.action {
            Action::App { app_id } => {
                apps.insert(app_id.clone());
            }
            Action::Lumora { cmd: LumoraCmd::Scene { scene } } => {
                scenes.insert(scene.clone());
            }
            Action::Folder { children } => collect_prev(children, apps, scenes),
            _ => {}
        }
    }
}

/// A normalized copy with defaults filled in. Unknown fields are rejected.
/// `revision` is always 0: the store owns it.
pub fn validate_config(raw: &Value, opts: &ValidateOpts) -> Result<Config, ConfigError> {
    let m = obj(raw, "Config", &["version", "revision", "clock", "weather", "photos", "buttons", "decks"])?;
    if m.get("version").is_some_and(|v| v.as_f64() != Some(1.0)) {
        return fail("This config was made by a newer Lumora.");
    }
    let mut ctx = Ctx { ids: HashSet::new(), opts, prev_apps: HashSet::new(), prev_scenes: HashSet::new() };
    if let Some(p) = opts.previous {
        collect_prev(&p.buttons, &mut ctx.prev_apps, &mut ctx.prev_scenes);
        for d in &p.decks {
            collect_prev(&d.buttons, &mut ctx.prev_apps, &mut ctx.prev_scenes);
        }
    }
    let clock = sub(m, "clock", "Clock settings", &["city", "h24"])?;
    let weather = sub(m, "weather", "Weather settings", &["city", "units"])?;
    let photos = sub(m, "photos", "Photo settings", &["intervalSec", "shuffle", "pan", "showClock", "showWeather", "night"])?;
    let night = sub(&photos, "night", "Night settings", &["enabled", "from", "to"])?;
    let interval = match photos.get("intervalSec") {
        None | Some(Value::Null) => 20,
        Some(v) => match v.as_f64() {
            Some(n) if n.fract() == 0.0 && (3.0..=3600.0).contains(&n) => n as u32,
            _ => return fail("Photo interval must be a whole number of seconds from 3 to 3600."),
        },
    };
    let buttons = button_list(m.get("buttons"), "Buttons", "Button", &mut ctx)?;
    let decks = match m.get("decks") {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(a)) if a.len() <= MAX_DECKS => a.as_slice(),
        Some(Value::Array(_)) => return fail(format!("There can be at most {MAX_DECKS} extra decks.")),
        Some(_) => return fail("Decks must be a list."),
    };
    let mut deck_ids = HashSet::new();
    let decks = decks.iter().enumerate().map(|(i, d)| deck(d, &format!("Deck {}", i + 1), &mut deck_ids, &mut ctx)).collect::<R<Vec<_>>>()?;
    Ok(Config {
        version: 1,
        revision: 0,
        clock: Clock {
            city: text(clock.get("city"), "Clock city", MAX_CITY, Some(""))?,
            h24: boolean(clock.get("h24"), "Clock 24-hour setting", true)?,
        },
        weather: WeatherCfg {
            city: text(weather.get("city"), "Weather city", MAX_CITY, Some(""))?,
            units: one_of(weather.get("units"), "Weather units", &["C", "F"], Some("C"))?,
        },
        photos: PhotosCfg {
            interval_sec: interval,
            shuffle: boolean(photos.get("shuffle"), "Photo shuffle", true)?,
            pan: boolean(photos.get("pan"), "Photo pan", true)?,
            show_clock: boolean(photos.get("showClock"), "Photo clock", true)?,
            show_weather: boolean(photos.get("showWeather"), "Photo weather", false)?,
            night: Night {
                enabled: boolean(night.get("enabled"), "Night mode", false)?,
                from: time(night.get("from"), "Night start", "23:00")?,
                to: time(night.get("to"), "Night end", "07:00")?,
            },
        },
        buttons,
        decks,
    })
}

fn button_list(v: Option<&Value>, list: &str, item: &str, ctx: &mut Ctx) -> R<Vec<Button>> {
    let buttons = match v {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(a)) => a.as_slice(),
        Some(_) => return fail(format!("{list} must be a list.")),
    };
    buttons.iter().enumerate().map(|(i, b)| button(b, &format!("{item} {}", i + 1), ctx, 0)).collect()
}

fn deck(d: &Value, where_: &str, ids: &mut HashSet<String>, ctx: &mut Ctx) -> R<Deck> {
    let m = obj(d, where_, &["id", "name", "buttons"])?;
    let id = match m.get("id") {
        Some(Value::String(s)) if prefixed_id(s, "d_") => s.clone(),
        _ => return fail(format!("{where_} has an invalid id.")),
    };
    if !ids.insert(id.clone()) {
        return fail(format!("Two decks share the id \"{id}\"."));
    }
    let Some(Value::String(raw)) = m.get("name") else { return fail(format!("{where_} name must be text.")) };
    let name = text(Some(&json!(raw.trim())), &format!("{where_} name"), MAX_LABEL, None)?;
    if name.is_empty() {
        return fail(format!("{where_} needs a name."));
    }
    let buttons = button_list(m.get("buttons"), &format!("Deck \"{name}\" buttons"), &format!("Deck \"{name}\" button"), ctx)?;
    Ok(Deck { id, name, buttons })
}

/// Depth-first lookup, folders included.
pub fn find_button<'a>(buttons: &'a [Button], id: &str) -> Option<&'a Button> {
    buttons.iter().find_map(|b| {
        if b.id == id {
            return Some(b);
        }
        match &b.action {
            Action::Folder { children } => find_button(children, id),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::starter_config;

    const APP: &str = "app_aaaaaaaaaaaaaaaaaaaaaaaa";

    fn has_app(id: &str) -> bool {
        id == APP
    }
    fn opts<'a>() -> ValidateOpts<'a> {
        ValidateOpts { has_app: &has_app, allow_missing_apps: false, previous: None, lumora_scenes: None }
    }
    fn btn(n: usize, action: Value) -> Value {
        json!({ "id": format!("b_button{n:04}"), "label": format!("B{n}"), "action": action })
    }
    fn good() -> Value {
        let mut b2 = btn(2, json!({ "type": "url", "url": "https://example.com/a?b=c" }));
        b2["size"] = json!("2x1");
        b2["icon"] = json!("globe");
        json!({
            "version": 1, "revision": 99,
            "clock": { "city": "Cape Town", "h24": false },
            "weather": { "city": "Cape Town", "units": "F" },
            "photos": { "intervalSec": 30, "night": { "enabled": true, "from": "22:30", "to": "06:00" } },
            "buttons": [
                btn(1, json!({ "type": "app", "appId": APP })),
                b2,
                btn(3, json!({ "type": "hotkey", "keys": "Shift + Ctrl + M", "toggle": true })),
                btn(4, json!({ "type": "media", "key": "volup" })),
                btn(5, json!({ "type": "text", "text": "hello\nworld" })),
                btn(6, json!({ "type": "folder", "children": [btn(7, json!({ "type": "photo" })), btn(8, json!({ "type": "system", "cmd": "lock" }))] })),
                btn(9, json!({ "type": "lumora", "cmd": "scene", "scene": "Night" })),
                btn(10, json!({ "type": "lumora", "cmd": "save-replay" })),
            ],
        })
    }

    #[test]
    fn good_config_is_normalized_with_defaults() {
        let c = validate_config(&good(), &opts()).unwrap();
        assert_eq!(c.revision, 0, "revision is owned by the store");
        assert_eq!(c.buttons[2].action, Action::Hotkey { keys: "ctrl+shift+m".into(), toggle: true, on_air: false });
        assert_eq!(c.buttons[0].size, "1x1");
        let p = serde_json::to_value(&c.photos).unwrap();
        assert_eq!(p, json!({ "intervalSec": 30, "shuffle": true, "pan": true, "showClock": true, "showWeather": false, "night": { "enabled": true, "from": "22:30", "to": "06:00" } }));
        assert_eq!(find_button(&c.buttons, "b_button0008").unwrap().action, Action::System { cmd: "lock".into() });
        assert!(find_button(&c.buttons, "b_nothere00").is_none());
    }

    #[test]
    fn serializes_to_the_wire_shape() {
        let c = validate_config(&good(), &opts()).unwrap();
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(v["buttons"][0]["action"], json!({ "type": "app", "appId": APP }));
        assert_eq!(v["buttons"][0].get("icon"), None);
        assert_eq!(v["buttons"][2]["action"], json!({ "type": "hotkey", "keys": "ctrl+shift+m", "toggle": true, "onAir": false }));
        assert_eq!(v["buttons"][5]["action"]["children"][0]["action"], json!({ "type": "photo" }));
        assert_eq!(v["buttons"][6]["action"], json!({ "type": "lumora", "cmd": "scene", "scene": "Night" }));
        assert_eq!(v["buttons"][7]["action"], json!({ "type": "lumora", "cmd": "save-replay" }));
        // A stored config validates back to itself.
        let again = validate_config(&v, &opts()).unwrap();
        assert_eq!(again, c);
    }

    #[test]
    fn empty_config_gets_all_defaults() {
        let c = validate_config(&json!({}), &opts()).unwrap();
        assert_eq!(c.clock, Clock { city: "".into(), h24: true });
        assert_eq!(c.weather, WeatherCfg { city: "".into(), units: "C".into() });
        assert!(c.buttons.is_empty());
        assert_eq!(c.photos.interval_sec, 20);
        assert!(c.decks.is_empty(), "a stored config without decks still loads");
        assert_eq!(serde_json::to_value(&c).unwrap()["decks"], json!([]), "always emitted");
    }

    fn with_decks() -> Value {
        let mut c = good();
        c["decks"] = json!([
            { "id": "d_gamingdeck", "name": "  Gaming ", "buttons": [
                btn(20, json!({ "type": "media", "key": "mute" })),
                btn(21, json!({ "type": "folder", "children": [btn(22, json!({ "type": "system", "cmd": "lock" }))] })),
            ] },
            { "id": "d_kitchen01", "name": "Kitchen", "buttons": [] },
        ]);
        c
    }

    #[test]
    fn decks_round_trip_and_find_button_reaches_them() {
        let c = validate_config(&with_decks(), &opts()).unwrap();
        assert_eq!(c.decks[0].name, "Gaming", "trimmed");
        assert_eq!(c.find_button("b_button0020").unwrap().action, Action::Media { key: "mute".into() });
        assert_eq!(c.find_button("b_button0022").unwrap().action, Action::System { cmd: "lock".into() });
        assert_eq!(c.find_button("b_button0008").unwrap().action, Action::System { cmd: "lock".into() });
        assert!(c.find_button("b_nothere00").is_none());
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(v["decks"][1], json!({ "id": "d_kitchen01", "name": "Kitchen", "buttons": [] }));
        assert_eq!(validate_config(&v, &opts()).unwrap(), c);
    }

    #[test]
    fn rejects_bad_decks() {
        type Mutate = fn(&mut Value);
        let cases: Vec<(&str, Mutate)> = vec![
            ("button id shared with main", |c| c["decks"][0]["buttons"][0]["id"] = json!("b_button0001")),
            ("button id shared across decks", |c| c["decks"][1]["buttons"] = json!([btn(22, json!({ "type": "photo" }))])),
            ("duplicate deck id", |c| c["decks"][1]["id"] = json!("d_gamingdeck")),
            ("button prefix on a deck", |c| c["decks"][0]["id"] = json!("b_gamingdeck")),
            ("short deck id", |c| c["decks"][0]["id"] = json!("d_short")),
            ("bad char in deck id", |c| c["decks"][0]["id"] = json!("d_gaming.deck")),
            ("empty name", |c| c["decks"][0]["name"] = json!("   ")),
            ("missing name", |c| c["decks"][0] = json!({ "id": "d_gamingdeck" })),
            ("name too long", |c| c["decks"][0]["name"] = json!("x".repeat(25))),
            ("control char in name", |c| c["decks"][0]["name"] = json!("a\u{7}")),
            ("unknown deck field", |c| c["decks"][0]["color"] = json!("red")),
            ("decks not a list", |c| c["decks"] = json!({})),
            ("bad button in a deck", |c| c["decks"][0]["buttons"][0]["action"]["key"] = json!("eject")),
            ("nine decks", |c| c["decks"] = json!((0..9).map(|i| json!({ "id": format!("d_deck{i:04}"), "name": "D" })).collect::<Vec<_>>())),
            ("over 200 buttons in total", |c| c["decks"][1]["buttons"] = json!((0..190).map(|i| btn(i + 100, json!({ "type": "photo" }))).collect::<Vec<_>>())),
        ];
        let eight = json!({ "decks": (0..8).map(|i| json!({ "id": format!("d_deck{i:04}"), "name": "D" })).collect::<Vec<_>>() });
        assert!(validate_config(&eight, &opts()).is_ok());
        let mut padded = with_decks();
        padded["decks"][0]["name"] = json!(format!(" {} ", "x".repeat(24)));
        assert!(validate_config(&padded, &opts()).is_ok(), "24 units after trimming is fine");
        for (name, mutate) in cases {
            let mut c = with_decks();
            mutate(&mut c);
            let err = validate_config(&c, &opts()).expect_err(name);
            assert!(!err.0.is_empty(), "{name}");
        }
    }

    #[test]
    fn rejects_bad_configs() {
        type Mutate = fn(&mut Value);
        let cases: Vec<(&str, Mutate)> = vec![
            ("unknown top-level field", |c| c["theme"] = json!({})),
            ("unknown button field", |c| c["buttons"][0]["color"] = json!("red")),
            ("unknown action field", |c| c["buttons"][1]["action"]["cmd"] = json!("x")),
            ("unknown action type", |c| c["buttons"][0]["action"] = json!({ "type": "shell", "cmd": "rm" })),
            ("label too long", |c| c["buttons"][0]["label"] = json!("x".repeat(25))),
            ("text too long", |c| c["buttons"][4]["action"]["text"] = json!("x".repeat(501))),
            ("empty text", |c| c["buttons"][4]["action"]["text"] = json!("")),
            ("url too long", |c| c["buttons"][1]["action"]["url"] = json!(format!("https://e.com/{}", "x".repeat(2000)))),
            ("url too long once encoded", |c| c["buttons"][1]["action"]["url"] = json!(format!("https://e.com/{}", "a ".repeat(700)))),
            ("javascript url", |c| c["buttons"][1]["action"]["url"] = json!("javascript:alert(1)")),
            ("file url", |c| c["buttons"][1]["action"]["url"] = json!("file:///etc/passwd")),
            ("not a url", |c| c["buttons"][1]["action"]["url"] = json!("example.com")),
            ("bad port", |c| c["buttons"][1]["action"]["url"] = json!("http://e.com:99999/")),
            ("duplicate id across folder", |c| c["buttons"][5]["action"]["children"][0]["id"] = json!("b_button0001")),
            ("bad id", |c| c["buttons"][0]["id"] = json!("x")),
            ("folder in folder", |c| {
                let f = btn(99, json!({ "type": "folder", "children": [] }));
                c["buttons"][5]["action"]["children"].as_array_mut().unwrap().push(f);
            }),
            ("bad hotkey", |c| c["buttons"][2]["action"]["keys"] = json!("ctrl+banana")),
            ("bad size", |c| c["buttons"][0]["size"] = json!("3x3")),
            ("bad media key", |c| c["buttons"][3]["action"]["key"] = json!("eject")),
            ("bad system cmd", |c| c["buttons"][5]["action"]["children"][1]["action"]["cmd"] = json!("shutdown")),
            ("bad time", |c| c["photos"]["night"]["from"] = json!("25:00")),
            ("bad units", |c| c["weather"]["units"] = json!("K")),
            ("missing app", |c| c["buttons"][0]["action"]["appId"] = json!("app_bbbbbbbbbbbbbbbbbbbbbbbb")),
            ("bad app id", |c| c["buttons"][0]["action"]["appId"] = json!("../evil")),
            ("bad icon", |c| c["buttons"][1]["icon"] = json!("<svg>")),
            ("control char in label", |c| c["buttons"][0]["label"] = json!("a\u{7}")),
            ("control char in text", |c| c["buttons"][4]["action"]["text"] = json!("a\u{1b}[2J")),
            ("newer version", |c| c["version"] = json!(2)),
            ("buttons not a list", |c| c["buttons"] = json!({})),
            ("bad interval", |c| c["photos"]["intervalSec"] = json!(2.5)),
            ("too many buttons", |c| c["buttons"] = json!((0..201).map(|i| btn(i + 100, json!({ "type": "photo" }))).collect::<Vec<_>>())),
            ("unknown lumora cmd", |c| c["buttons"][7]["action"]["cmd"] = json!("run")),
            ("scene on a non-scene cmd", |c| c["buttons"][7]["action"]["scene"] = json!("Night")),
            ("scene without a name", |c| c["buttons"][6]["action"] = json!({ "type": "lumora", "cmd": "scene" })),
            ("empty scene name", |c| c["buttons"][6]["action"]["scene"] = json!("")),
            ("scene name too long", |c| c["buttons"][6]["action"]["scene"] = json!("x".repeat(41))),
        ];
        for (name, mutate) in cases {
            let mut c = good();
            mutate(&mut c);
            let err = validate_config(&c, &opts()).expect_err(name);
            assert!(!err.0.is_empty(), "{name}");
        }
    }

    #[test]
    fn two_hundred_buttons_is_fine() {
        let buttons: Vec<Value> = (0..200).map(|i| btn(i, json!({ "type": "photo" }))).collect();
        assert_eq!(validate_config(&json!({ "buttons": buttons }), &opts()).unwrap().buttons.len(), 200);
    }

    #[test]
    fn missing_app_is_fine_on_load_and_when_already_saved() {
        let gone = "app_cccccccccccccccccccccccc";
        let cfg = json!({ "buttons": [btn(1, json!({ "type": "app", "appId": gone }))] });
        let loaded = validate_config(&cfg, &ValidateOpts { allow_missing_apps: true, ..opts() }).unwrap();
        assert!(validate_config(&cfg, &ValidateOpts { previous: Some(&loaded), ..opts() }).is_ok());
        let empty = validate_config(&json!({}), &opts()).unwrap();
        let err = validate_config(&cfg, &ValidateOpts { previous: Some(&empty), ..opts() }).unwrap_err();
        assert!(err.0.contains("not installed"), "{err}");
    }

    #[test]
    fn parameterless_lumora_commands_all_validate_and_take_no_extra_fields() {
        for name in LumoraCmd::NAMES.iter().filter(|n| **n != "scene") {
            let ok = json!({ "buttons": [btn(1, json!({ "type": "lumora", "cmd": name }))] });
            let c = serde_json::to_value(validate_config(&ok, &opts()).unwrap()).unwrap();
            assert_eq!(c["buttons"][0]["action"], json!({ "type": "lumora", "cmd": name }));
            let stray = json!({ "buttons": [btn(1, json!({ "type": "lumora", "cmd": name, "amount": 5 }))] });
            assert!(validate_config(&stray, &opts()).is_err(), "{name}");
        }
        let unknown = json!({ "buttons": [btn(1, json!({ "type": "lumora", "cmd": "brightness-set" }))] });
        assert!(validate_config(&unknown, &opts()).is_err());
    }

    #[test]
    fn volume_widgets_validate_round_trip_and_are_found() {
        let w = |t: &str| json!({ "type": "widget", "widget": "volume", "target": t });
        let mut folder = btn(4, json!({ "type": "folder", "children": [btn(5, w("mixer"))] }));
        folder["size"] = json!("1x1");
        let raw = json!({ "buttons": [btn(1, w("output")), btn(2, w("mic")), folder] });
        let c = validate_config(&raw, &opts()).unwrap();
        assert_eq!(c.buttons[0].action, Action::Widget { widget: Widget::Volume { target: "output".into() } });
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(v["buttons"][1]["action"], w("mic"));
        assert_eq!(validate_config(&v, &opts()).unwrap(), c, "a stored widget validates back to itself");
        assert!(c.has_volume_widget());
        let in_folder_only = validate_config(&json!({ "buttons": [btn(4, json!({ "type": "folder", "children": [btn(5, w("mixer"))] }))] }), &opts()).unwrap();
        assert!(in_folder_only.has_volume_widget(), "folders count");
        let in_deck = validate_config(&json!({ "decks": [{ "id": "d_widgetdeck", "name": "W", "buttons": [btn(6, w("output"))] }] }), &opts()).unwrap();
        assert!(in_deck.has_volume_widget(), "other decks count");
        assert!(!validate_config(&good(), &opts()).unwrap().has_volume_widget());
        for bad in [
            json!({ "type": "widget", "widget": "volume", "target": "speakers" }),
            json!({ "type": "widget", "widget": "volume" }),
            json!({ "type": "widget", "widget": "clock", "target": "output" }),
            json!({ "type": "widget", "target": "output" }),
            json!({ "type": "widget", "widget": "volume", "target": "output", "level": 50 }),
            json!({ "type": "widget", "widget": "volume", "target": "output", "app": "x" }),
            json!({ "type": "widget", "widget": "volume", "target": "output", "cmd": "toggle-mic" }),
            json!({ "type": "media", "key": "mute", "target": "output" }),
        ] {
            assert!(validate_config(&json!({ "buttons": [btn(1, bad.clone())] }), &opts()).is_err(), "{bad}");
        }
    }

    #[test]
    fn scenes_are_checked_against_lumora_when_known() {
        let scenes = vec!["Night".to_string()];
        let cfg = |s: &str| json!({ "buttons": [btn(1, json!({ "type": "lumora", "cmd": "scene", "scene": s }))] });
        let with = |prev| ValidateOpts { lumora_scenes: Some(&scenes), previous: prev, ..opts() };
        assert!(validate_config(&cfg("Night"), &with(None)).is_ok());
        assert!(validate_config(&cfg("Party"), &with(None)).unwrap_err().0.contains("no lighting scene"));
        assert!(validate_config(&cfg("Party"), &opts()).is_ok(), "unchecked when the list is unknown");
        let saved = validate_config(&cfg("Party"), &opts()).unwrap();
        assert!(validate_config(&cfg("Party"), &with(Some(&saved))).is_ok(), "a saved scene stays valid");
    }

    #[test]
    fn starter_deck_validates_and_picks_common_apps() {
        let app = |n: char, name: &str| crate::adapter::AppEntry { app_id: format!("app_{}", n.to_string().repeat(24)), name: name.into(), launch: String::new(), icon: String::new() };
        let apps = [app('1', "Google Chrome"), app('2', "Notepad"), app('3', "Visual Studio Code"), app('4', "Microsoft Edge"), app('5', "Hedge Fund")];
        let c = validate_config(&starter_config(&apps), &ValidateOpts { has_app: &|_| true, ..opts() }).unwrap();
        let types: Vec<&Action> = c.buttons.iter().map(|b| &b.action).collect();
        assert!(types[..6].iter().all(|a| matches!(a, Action::Media { .. })));
        assert!(types.iter().any(|a| matches!(a, Action::System { .. })) && types.contains(&&Action::Photo));
        let labels: Vec<&str> = c.buttons.iter().filter(|b| matches!(b.action, Action::App { .. })).map(|b| b.label.as_str()).collect();
        assert_eq!(labels, ["Google Chrome", "Microsoft Edge", "Visual Studio Code"]);
    }

    #[test]
    fn website_addresses_are_stored_in_parsed_form() {
        let url = |u: &str| -> R<String> {
            let c = validate_config(&json!({ "buttons": [{ "id": "b_aaaaaaaa", "action": { "type": "url", "url": u } }] }), &opts())?;
            match &c.buttons[0].action {
                Action::Url { url } => Ok(url.clone()),
                _ => unreachable!(),
            }
        };
        assert_eq!(url("https://example.com/a b \"c\"").unwrap(), "https://example.com/a%20b%20%22c%22");
        assert_eq!(url("HTTPS://Example.COM").unwrap(), "https://example.com/");
        assert_eq!(url("http://example.com:80/x?q=a b#f g").unwrap(), "http://example.com/x?q=a%20b#f%20g");
        assert_eq!(url("https://example.com:8443/caf\u{e9}").unwrap(), "https://example.com:8443/caf%C3%A9");
        assert_eq!(url("http://[::1]:3000/").unwrap(), "http://[::1]:3000/");
        assert!(url("https://user:pw@example.com/").is_err());
        assert!(url("https://exa mple.com/").is_err());
    }
}
