//! The hotkey vocabulary. Config stores "ctrl+shift+m"; adapters get
//! `["ctrl", "shift", "m"]`. The names live in `keys.json` so the web
//! client's test checks against the same list.

use serde::Deserialize;
use std::sync::OnceLock;

#[derive(Deserialize)]
struct Vocab {
    modifiers: Vec<String>,
    keys: Vec<String>,
}

fn vocab() -> &'static Vocab {
    static V: OnceLock<Vocab> = OnceLock::new();
    // Compiled in and covered by a test, so a parse failure is a build bug, not input.
    V.get_or_init(|| serde_json::from_str(include_str!("../keys.json")).expect("keys.json is valid"))
}

pub fn modifiers() -> &'static [String] {
    &vocab().modifiers
}

pub fn key_names() -> &'static [String] {
    &vocab().keys
}

/// A non-modifier key in the vocabulary.
pub fn is_key(name: &str) -> bool {
    key_names().iter().any(|k| k == name)
}

fn alias(p: &str) -> &str {
    match p {
        "control" => "ctrl",
        "super" | "meta" | "cmd" | "windows" => "win",
        "option" => "alt",
        "escape" => "esc",
        "return" => "enter",
        "del" => "delete",
        "ins" => "insert",
        "pgup" => "pageup",
        "pgdn" => "pagedown",
        "spacebar" | " " => "space",
        _ => p,
    }
}

/// "Ctrl + Shift + M" -> ["ctrl","shift","m"]: modifiers in vocabulary order, the key last.
/// The error is a sentence fragment for the user.
pub fn parse_hotkey(s: &str) -> Result<Vec<String>, String> {
    if s.trim().is_empty() || s.encode_utf16().count() > 64 {
        return Err("Hotkey is empty or too long".into());
    }
    let lower = s.to_lowercase();
    // '+' is never a key name, so splitting on it is safe ("ctrl++" is simply not supported).
    let mut parts: Vec<&str> = lower.split('+').map(|p| alias(p.trim())).collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err("Hotkey has an empty part".into());
    }
    let key = parts.pop().unwrap_or_default();
    if !is_key(key) {
        return Err(format!("Unknown key \"{key}\""));
    }
    let mods = modifiers();
    let mut out: Vec<String> = Vec::new();
    for m in parts {
        if !mods.iter().any(|x| x == m) {
            return Err(format!("Unknown modifier \"{m}\""));
        }
        if !out.iter().any(|x| x == m) {
            out.push(m.to_string());
        }
    }
    out.sort_by_key(|m| mods.iter().position(|x| x == m));
    out.push(key.to_string());
    Ok(out)
}

pub fn format_hotkey(keys: &[String]) -> String {
    keys.join("+")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vocabulary_loads() {
        assert_eq!(modifiers(), ["ctrl", "alt", "shift", "win"]);
        assert!(is_key("f24") && is_key("`") && is_key("pagedown"));
        assert!(!is_key("ctrl") && !is_key("+"));
    }

    #[test]
    fn parses_and_normalizes() {
        assert_eq!(parse_hotkey("Shift + Ctrl + M").unwrap(), ["ctrl", "shift", "m"]);
        assert_eq!(parse_hotkey("cmd+option+Escape").unwrap(), ["alt", "win", "esc"]);
        assert_eq!(parse_hotkey("ctrl+ctrl+pgdn").unwrap(), ["ctrl", "pagedown"]);
        assert_eq!(parse_hotkey("F5").unwrap(), ["f5"]);
        assert_eq!(format_hotkey(&parse_hotkey("Control+Return").unwrap()), "ctrl+enter");
    }

    #[test]
    fn rejects_bad_hotkeys() {
        for bad in ["", "   ", "ctrl+", "ctrl++", "ctrl+banana", "banana+m", "ctrl+shift", &"a+".repeat(40)] {
            assert!(parse_hotkey(bad).is_err(), "{bad:?}");
        }
        assert_eq!(parse_hotkey("ctrl+banana").unwrap_err(), "Unknown key \"banana\"");
        assert_eq!(parse_hotkey("hyper+m").unwrap_err(), "Unknown modifier \"hyper\"");
    }
}
