//! Global hotkeys on Linux through the desktop's GlobalShortcuts portal
//! (KDE Plasma, GNOME 48+, Hyprland): save a clip, start or stop recording,
//! mute the mic. The desktop asks once to confirm them and lets the user change
//! them, so a hotkey only counts as working when it got the keys Lumora shows.
//! (The overlay's key is MangoHud's own, inside the game.)

use anyhow::{bail, ensure, Context, Result};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{DeserializeDict, ObjectPath, OwnedObjectPath, OwnedValue, Type, Value};

const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";

/// (id, description, the keys asked for, the keys as Lumora shows them).
const KEYS: [(&str, &str, &str, &str); 3] = [
    ("save-clip", "Save a clip", "CTRL+SHIFT+F8", crate::ui::clips::SAVE_KEY),
    ("record", "Start or stop recording", "CTRL+SHIFT+F7", crate::ui::clips::RECORD_KEY),
    ("mic", "Mute or unmute the microphone", "CTRL+SHIFT+F10", crate::toast::MIC_HOTKEY_LABEL),
];

static CLIPS_OK: AtomicBool = AtomicBool::new(false);
static MIC_OK: AtomicBool = AtomicBool::new(false);

/// Do the save-clip and record hotkeys work?
pub fn clips_ok() -> bool {
    CLIPS_OK.load(Ordering::Relaxed)
}

/// Does the mic hotkey work?
pub fn mic_ok() -> bool {
    MIC_OK.load(Ordering::Relaxed)
}

pub fn spawn() {
    std::thread::Builder::new()
        .name("hotkeys".into())
        .spawn(|| {
            if let Err(e) = run() {
                crate::log::line(&format!("hotkeys: {e:#}"));
            }
        })
        .ok();
}

#[derive(DeserializeDict, Type)]
#[zvariant(signature = "a{sv}")]
struct Bound {
    shortcuts: Option<Vec<(String, Info)>>,
}

#[derive(DeserializeDict, Type)]
#[zvariant(signature = "a{sv}")]
struct Info {
    trigger_description: Option<String>,
}

fn run() -> Result<()> {
    // Its own connection: the app id must be its first portal call.
    let conn = Connection::session()?;
    // Non-sandboxed apps tell the portal who they are (lumora.desktop, see autostart.rs).
    // Older portals don't have this; they still work, under a generic name.
    let _ = conn.call_method(Some(DEST), PATH, Some("org.freedesktop.host.portal.Registry"), "Register", &("lumora", HashMap::<&str, Value>::new()));
    let shortcuts = Proxy::new(&conn, DEST, PATH, SHORTCUTS)?;
    let activated = shortcuts.receive_signal("Activated")?;

    let opts = HashMap::from([("handle_token", Value::from("lumora_session")), ("session_handle_token", Value::from("lumora"))]);
    let reply = request(&conn, "lumora_session", "CreateSession", &(opts,))?;
    let (code, results): (u32, HashMap<String, OwnedValue>) = reply.body().deserialize()?;
    ensure!(code == 0, "the desktop didn't open a shortcuts session ({code})");
    let session = match results.get("session_handle").map(|v| &**v) {
        Some(Value::Str(s)) => s.to_string(),
        Some(Value::ObjectPath(p)) => p.to_string(),
        _ => bail!("no shortcuts session"),
    };
    let session = ObjectPath::try_from(session.as_str())?;

    let wanted: Vec<(&str, HashMap<&str, Value>)> = KEYS
        .iter()
        .map(|&(id, what, keys, _)| (id, HashMap::from([("description", Value::from(what)), ("preferred_trigger", Value::from(keys))])))
        .collect();
    let opts = HashMap::from([("handle_token", Value::from("lumora_bind"))]);
    let reply = request(&conn, "lumora_bind", "BindShortcuts", &(&session, wanted, "", opts))?;
    let (code, bound): (u32, Bound) = reply.body().deserialize()?;
    ensure!(code == 0, "the hotkeys weren't allowed ({code})");
    let got: HashMap<String, String> =
        bound.shortcuts.unwrap_or_default().into_iter().map(|(id, info)| (id, info.trigger_description.unwrap_or_default())).collect();
    let works = |id: &str| KEYS.iter().any(|&(k, _, _, label)| k == id && got.get(id).is_some_and(|t| same_keys(t, label)));
    CLIPS_OK.store(works("save-clip") && works("record"), Ordering::Relaxed);
    MIC_OK.store(works("mic"), Ordering::Relaxed);
    crate::log::line(&format!("hotkeys: {got:?}"));

    for msg in activated {
        let Ok((from, id, ..)) = msg.body().deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>() else { continue };
        if from.as_str() != session.as_str() {
            continue;
        }
        match id.as_str() {
            "save-clip" => crate::clips::save_clip(),
            "record" => crate::clips::toggle_record(),
            "mic" => crate::audio::send(crate::audio::Command::ToggleMicMute),
            _ => {}
        }
    }
    Ok(())
}

/// Call a portal method that answers through a Request object's Response
/// signal; subscribed first, so the answer can't be missed.
fn request<B: serde::Serialize + Type>(conn: &Connection, token: &str, method: &str, body: &B) -> Result<zbus::Message> {
    let sender = conn.unique_name().context("no bus name")?.trim_start_matches(':').replace('.', "_");
    let path = format!("{PATH}/request/{sender}/{token}");
    let req = Proxy::new(conn, DEST, path.as_str(), "org.freedesktop.portal.Request")?;
    let mut responses = req.receive_signal("Response")?;
    conn.call_method(Some(DEST), PATH, Some(SHORTCUTS), method, body).with_context(|| format!("{method} failed (no GlobalShortcuts portal?)"))?;
    responses.next().context("the desktop didn't answer")
}

/// "Ctrl+Shift+F8" and "Shift+Ctrl+F8" are the same keys.
fn same_keys(a: &str, b: &str) -> bool {
    let parts = |s: &str| {
        let mut v: Vec<String> = s.split('+').map(|p| p.trim().to_lowercase()).filter(|p| !p.is_empty()).collect();
        v.sort();
        v
    };
    !a.trim().is_empty() && parts(a) == parts(b)
}

#[cfg(test)]
mod tests {
    #[test]
    fn same_keys_ignores_order_and_case() {
        assert!(super::same_keys("Ctrl+Shift+F8", "Ctrl+Shift+F8"));
        assert!(super::same_keys("Shift+Ctrl+F8", "CTRL+SHIFT+F8"));
        assert!(!super::same_keys("Ctrl+Shift+F9", "Ctrl+Shift+F8"));
        assert!(!super::same_keys("", ""));
    }
}
