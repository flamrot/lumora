//! The private channel between the Lumora app and its deck host process:
//! JSON, one message per line, over a loopback TCP connection the app listens
//! on and the host dials.
//!
//! This is a privilege boundary. The app may be running as administrator; the
//! host never is, and it talks to phones. So everything the host can ask of
//! the app is one of the fixed `LumoraCmd` values below: never a path, a
//! command line or free text that gets executed. Each side must treat a line
//! it cannot parse as a protocol error and drop the connection.

use serde::{Deserialize, Serialize};

/// Longest line either side accepts.
pub const MAX_LINE: usize = 64 * 1024;

/// What the user sets in Lumora's Deck tab. Stored in Lumora's own config.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DeckSettings {
    pub enabled: bool,
    pub port: u16,
    /// Photo mode folder; None = the user's Pictures folder.
    pub photos_dir: Option<String>,
}

impl Default for DeckSettings {
    fn default() -> Self {
        Self { enabled: false, port: 7777, photos_dir: None }
    }
}

/// A Lumora feature a deck tile can trigger. The whole vocabulary: adding to
/// it is a security decision, not a convenience.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
pub enum LumoraCmd {
    SaveReplay,
    ToggleRecord,
    ToggleOverlay,
    ToggleMic,
    PowerSaver,
    PowerBalanced,
    PowerPerformance,
    /// Apply a lighting scene by its name (at most 40 chars). The app looks it up in its own list.
    Scene { scene: String },
    /// Instant replay buffer: off -> always on, anything else -> off.
    ToggleReplay,
    /// Lighting brightness one step (10%) up or down, within Lumora's own limits.
    BrightnessUp,
    BrightnessDown,
    /// The next lighting effect in Lumora's list, wrapping round.
    NextEffect,
}

impl LumoraCmd {
    /// The `cmd` strings a config may use, in menu order.
    pub const NAMES: [&'static str; 12] = [
        "save-replay", "toggle-record", "toggle-overlay", "toggle-mic",
        "power-saver", "power-balanced", "power-performance", "scene",
        "toggle-replay", "brightness-up", "brightness-down", "next-effect",
    ];
}

/// What the PC and Lumora are doing right now: readings for the deck's stats
/// panel and the state its Lumora tiles show. Display data only: the host
/// forwards it to phones and never acts on it. The app sends it about once a
/// second, and only while a device is online.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct Live {
    /// Readings. None = no such sensor here, or Lumora may not read it.
    /// Percent, 0..=100.
    pub cpu: Option<u8>,
    /// Degrees Celsius.
    pub cpu_temp: Option<i16>,
    pub gpu: Option<u8>,
    pub gpu_temp: Option<i16>,
    /// Memory in use, percent.
    pub ram: Option<u8>,
    /// Frames per second of the fullscreen game in front; None when there is none.
    pub fps: Option<u16>,

    pub recording: bool,
    /// The instant replay buffer is running.
    pub replay: bool,
    pub mic_muted: Option<bool>,
    pub overlay: bool,
    /// `"saver" | "balanced" | "performance"`.
    pub power: Option<String>,
    /// The active lighting scene's name, when the lighting still matches one.
    pub scene: Option<String>,
    /// Lighting brightness, percent.
    pub brightness: u8,
    /// `"static" | "breathing" | "color-cycle" | "rainbow-wave"`.
    pub effect: String,
}

impl Live {
    pub const POWER: [&'static str; 3] = ["saver", "balanced", "performance"];
    pub const EFFECTS: [&'static str; 4] = ["static", "breathing", "color-cycle", "rainbow-wave"];

    /// Forces every field into its documented range, so a phone never has to
    /// distrust what it is shown. Unknown words and over-long names are dropped.
    pub fn clamped(mut self) -> Self {
        let pct = |v: Option<u8>| v.map(|p| p.min(100));
        let temp = |v: Option<i16>| v.map(|t| t.clamp(-40, 150));
        (self.cpu, self.gpu, self.ram) = (pct(self.cpu), pct(self.gpu), pct(self.ram));
        (self.cpu_temp, self.gpu_temp) = (temp(self.cpu_temp), temp(self.gpu_temp));
        self.fps = self.fps.map(|f| f.min(999));
        self.power = self.power.filter(|p| Self::POWER.contains(&p.as_str()));
        self.scene = self.scene.filter(|s| !s.is_empty() && s.encode_utf16().count() <= 40);
        self.brightness = self.brightness.min(100);
        if !Self::EFFECTS.contains(&self.effect.as_str()) {
            self.effect.clear();
        }
        self
    }
}

/// Proves knowledge of the control key without sending it: lower-case hex of
/// HMAC-SHA256(key, "lumora-deck " + role), role `"host"` or `"app"`. Each side
/// proves itself first, so whoever answers on the port learns nothing useful and
/// can't give orders. No nonce: the key is fresh for every launch, so a proof
/// can't be replayed against another run.
pub fn proof(key: &str, role: &str) -> String {
    use hmac::{Hmac, Mac};
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(key.as_bytes()).expect("HMAC takes any key length");
    mac.update(format!("lumora-deck {role}").as_bytes());
    mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

/// Constant-time check of a `proof`.
pub fn proof_ok(key: &str, role: &str, given: &str) -> bool {
    let want = proof(key, role);
    want.len() == given.len() && want.bytes().zip(given.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// First line the host sends after connecting.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hello {
    /// `proof(key, "host")` for the key the app passed at launch; the key itself never goes on the wire.
    pub proof: String,
    pub pid: u32,
}

/// App -> host.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum ToHost {
    /// Sent right after a good Hello, and again whenever the user changes them.
    /// The first one carries `proof(key, "app")`; the host obeys nothing before it. Later ones may leave it empty.
    Settings {
        settings: DeckSettings,
        #[serde(default)]
        proof: String,
    },
    /// Which Lumora commands work on this PC, and the scene names (for the tile editor).
    Lumora { cmds: Vec<String>, scenes: Vec<String> },
    /// Readings and Lumora state, about once a second while a device is online.
    Live { live: Live },
    OpenPairing,
    ClosePairing,
    Revoke { id: String },
    /// Answer to `FromHost::Run`.
    Ran { req: u64, ok: bool, message: Option<String> },
    Stop,
}

/// Host -> app.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum FromHost {
    /// The whole state, sent on every change.
    Status { status: HostStatus },
    /// Ask the app to run one Lumora feature. The app answers with `ToHost::Ran`.
    Run { req: u64, cmd: LumoraCmd },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostStatus {
    /// `"starting" | "running" | "blocked"`.
    pub state: String,
    /// The address phones open, when running (e.g. "http://192.168.1.20:7777").
    pub url: Option<String>,
    /// Why it is not serving, as one plain sentence, and what to do.
    pub reason: Option<String>,
    pub hint: Option<String>,
    pub pairing: Option<Pairing>,
    pub devices: Vec<Device>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Pairing {
    pub pin: String,
    /// Seconds until the window closes.
    pub expires_in: u32,
    pub tries_left: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// ISO 8601, UTC.
    pub paired_at: String,
    pub last_seen: String,
    pub online: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lumora_cmd_wire_form() {
        assert_eq!(serde_json::to_string(&LumoraCmd::SaveReplay).unwrap(), r#"{"cmd":"save-replay"}"#);
        let scene: LumoraCmd = serde_json::from_str(r#"{"cmd":"scene","scene":"Night"}"#).unwrap();
        assert_eq!(scene, LumoraCmd::Scene { scene: "Night".into() });
        assert!(serde_json::from_str::<LumoraCmd>(r#"{"cmd":"run","path":"x"}"#).is_err());
        // Every name in NAMES parses (scene needs its field).
        for n in LumoraCmd::NAMES {
            let json = if n == "scene" { r#"{"cmd":"scene","scene":"x"}"#.to_string() } else { format!(r#"{{"cmd":"{n}"}}"#) };
            assert!(serde_json::from_str::<LumoraCmd>(&json).is_ok(), "{n}");
        }
    }

    #[test]
    fn live_wire_form_and_clamping() {
        let l = Live { cpu: Some(250), cpu_temp: Some(900), fps: Some(5000), power: Some("turbo".into()), scene: Some("x".repeat(41)), brightness: 200, effect: "disco".into(), mic_muted: Some(true), ..Live::default() }.clamped();
        assert_eq!((l.cpu, l.cpu_temp, l.fps, l.power.clone(), l.scene.clone(), l.brightness, l.effect.as_str()), (Some(100), Some(150), Some(999), None, None, 100, ""));
        let json = serde_json::to_value(ToHost::Live { live: l }).unwrap();
        assert_eq!(json["t"], "live");
        assert_eq!(json["live"]["cpuTemp"], 150);
        assert_eq!(json["live"]["micMuted"], true);
        // Missing fields take their defaults: an older app and a newer host still talk.
        assert_eq!(serde_json::from_str::<ToHost>(r#"{"t":"live","live":{}}"#).unwrap(), ToHost::Live { live: Live::default() });
    }

    #[test]
    fn proof_differs_by_role_and_key() {
        let k = "ab".repeat(32);
        let (host, app) = (proof(&k, "host"), proof(&k, "app"));
        assert_eq!(host.len(), 64);
        assert!(host.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        assert_ne!(host, app);
        assert_ne!(host, proof(&"cd".repeat(32), "host"));
        assert!(proof_ok(&k, "host", &host) && proof_ok(&k, "app", &app));
        assert!(!proof_ok(&k, "app", &host) && !proof_ok(&k, "host", "") && !proof_ok(&k, "host", &host[..63]));
        // Cross-checked with Python's hmac module, so the other side can be written in anything.
        assert_eq!(proof("Jefe", "host"), "73a6f14c15dd4267e5de1dc64638d4f6be27bd438f7423748112a87516ee5e28");
    }

    #[test]
    fn messages_round_trip() {
        let m = ToHost::Revoke { id: "d_1".into() };
        assert_eq!(serde_json::to_string(&m).unwrap(), r#"{"t":"revoke","id":"d_1"}"#);
        let s = FromHost::Run { req: 3, cmd: LumoraCmd::PowerSaver };
        assert_eq!(serde_json::from_str::<FromHost>(&serde_json::to_string(&s).unwrap()).unwrap(), s);
    }
}
