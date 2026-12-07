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

/// Sound state for the deck's volume widgets: the default output and mic, and
/// the apps playing sound. Display data only, like `Live`; the host also uses
/// it to refuse a volume change for a device or app that is not there. Sent
/// about 8 times a second, only while an online phone's config has a volume widget.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct Audio {
    pub output: Option<AudioDevice>,
    pub mic: Option<AudioDevice>,
    /// Busiest first, at most `MAX_APPS`. Empty when per-app volume can't be used.
    pub apps: Vec<AudioApp>,
    /// Per-app volume works on this PC now.
    pub per_app: bool,
    /// Why sound or per-app volume can't be used, as one sentence (no sound server, a permission).
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AudioDevice {
    pub name: String,
    /// Percent, 0..=100.
    pub level: u8,
    pub muted: bool,
    /// Output level for a meter, percent of full scale (linear); None where the PC can't measure it.
    pub peak: Option<u8>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AudioApp {
    /// Opaque: a salted hash of the app's key, so no exe path (with the user's name in it) reaches a phone.
    pub id: String,
    pub name: String,
    pub level: u8,
    pub muted: bool,
    /// Playing sound right now.
    pub active: bool,
    pub peak: Option<u8>,
}

impl Audio {
    pub const MAX_APPS: usize = 8;
    pub const MAX_NAME: usize = 40;
    pub const MAX_NOTE: usize = 160;

    /// Forces every field into its documented range, like `Live::clamped`.
    pub fn clamped(mut self) -> Self {
        let cut = |s: &mut String, max: usize| {
            if let Some((i, _)) = s.char_indices().nth(max) {
                s.truncate(i);
            }
            s.retain(|c| !c.is_control());
        };
        let dev = |d: Option<AudioDevice>| {
            d.map(|mut d| {
                cut(&mut d.name, Self::MAX_NAME);
                d.level = d.level.min(100);
                d.peak = d.peak.map(|p| p.min(100));
                d
            })
        };
        self.output = dev(self.output);
        self.mic = dev(self.mic);
        self.apps.retain(|a| valid_app_id(&a.id));
        self.apps.truncate(Self::MAX_APPS);
        for a in &mut self.apps {
            cut(&mut a.name, Self::MAX_NAME);
            a.level = a.level.min(100);
            a.peak = a.peak.map(|p| p.min(100));
        }
        if let Some(n) = &mut self.note {
            cut(n, Self::MAX_NOTE);
        }
        self.note = self.note.filter(|n| !n.is_empty());
        self
    }
}

/// The shape of `AudioApp::id`: 16 lower-case hex digits.
pub fn valid_app_id(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// Which sound a volume change is for.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum VolumeTarget {
    /// The default output device.
    Output,
    /// The default input device.
    Mic,
    /// One app, by `AudioApp::id`.
    App,
}

/// A volume widget change, checked by the host against the pressed tile and
/// the latest `Audio` before it is sent. Bounded values only: a level of
/// 0..=100 and/or a mute state, never a device id or a path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VolumeSet {
    pub target: VolumeTarget,
    /// `AudioApp::id`, for `VolumeTarget::App` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted: Option<bool>,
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
    /// Sound state for volume widgets, about 8 times a second while `HostStatus::audio` is true.
    Audio { audio: Audio },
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
    /// Change a volume or mute. The app answers with `ToHost::Ran`.
    Volume { req: u64, set: VolumeSet },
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
    /// A device is online and the config has a volume widget: the app should send `Audio`.
    #[serde(default)]
    pub audio: bool,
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
    fn audio_wire_form_and_clamping() {
        let app = |id: &str| AudioApp { id: id.into(), name: "x".repeat(50), level: 200, peak: Some(250), ..AudioApp::default() };
        let mut apps: Vec<AudioApp> = (0..10).map(|i| app(&format!("{i:016x}"))).collect();
        apps.insert(0, app("../../etc/passwd"));
        let a = Audio {
            output: Some(AudioDevice { name: "Speakers\u{7}".into(), level: 150, muted: true, peak: Some(101) }),
            apps,
            note: Some("n".repeat(200)),
            ..Audio::default()
        }
        .clamped();
        let out = a.output.clone().unwrap();
        assert_eq!((out.name.as_str(), out.level, out.peak), ("Speakers", 100, Some(100)));
        assert_eq!(a.apps.len(), Audio::MAX_APPS, "bad ids dropped, list capped");
        assert!(a.apps.iter().all(|x| x.level == 100 && x.peak == Some(100) && x.name.chars().count() == 40));
        assert_eq!(a.note.as_ref().unwrap().len(), 160);
        let json = serde_json::to_value(ToHost::Audio { audio: a }).unwrap();
        assert_eq!(json["t"], "audio");
        assert_eq!(json["audio"]["perApp"], false);
        assert_eq!(json["audio"]["apps"][0]["id"], "0000000000000000");
        assert_eq!(serde_json::from_str::<ToHost>(r#"{"t":"audio","audio":{}}"#).unwrap(), ToHost::Audio { audio: Audio::default() });
    }

    #[test]
    fn volume_set_wire_form_is_bounded() {
        let s: FromHost = serde_json::from_str(r#"{"t":"volume","req":2,"set":{"target":"app","app":"00000000000000ff","level":40}}"#).unwrap();
        assert_eq!(s, FromHost::Volume { req: 2, set: VolumeSet { target: VolumeTarget::App, app: Some("00000000000000ff".into()), level: Some(40), muted: None } });
        let m = FromHost::Volume { req: 1, set: VolumeSet { target: VolumeTarget::Mic, app: None, level: None, muted: Some(true) } };
        assert_eq!(serde_json::to_string(&m).unwrap(), r#"{"t":"volume","req":1,"set":{"target":"mic","muted":true}}"#);
        for bad in [r#""target":"device""#, r#""target":"output","level":300"#, r#""target":"output","level":-1"#, r#""target":"output","level":4.5"#, r#""target":"output","muted":"yes""#] {
            assert!(serde_json::from_str::<FromHost>(&format!(r#"{{"t":"volume","req":1,"set":{{{bad}}}}}"#)).is_err(), "{bad}");
        }
        assert!(valid_app_id("0123456789abcdef") && !valid_app_id("0123456789ABCDEF") && !valid_app_id("abc"));
        // An older host's status still parses: audio defaults to off.
        assert!(!serde_json::from_str::<HostStatus>(r#"{"state":"running","url":null,"reason":null,"hint":null,"pairing":null,"devices":[]}"#).unwrap().audio);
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
