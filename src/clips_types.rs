//! Clip recorder settings (shared by every platform; the recorder itself is
//! Windows-only for now).

use serde::{Deserialize, Serialize};

/// When the replay buffer runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ReplayMode {
    #[default]
    Off,
    /// While a fullscreen game runs (starts when it comes to the front,
    /// stops when it exits).
    InGames,
    Always,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ClipQuality {
    Standard,
    #[default]
    High,
    Max,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ClipResolution {
    Native,
    #[default]
    P1080,
    P720,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ClipCodec {
    /// Plays everywhere.
    #[default]
    H264,
    /// About a third smaller at the same quality.
    Hevc,
}

/// Which sound goes into clips.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SoundSource {
    /// Everything playing on the output device.
    #[default]
    All,
    /// Only the game in front (and its child processes).
    Game,
    /// Only this program (lower-case exe name, e.g. "spotify.exe").
    App(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipsConfig {
    pub mode: ReplayMode,
    /// Length of a saved clip, in seconds.
    pub seconds: u32,
    pub quality: ClipQuality,
    pub resolution: ClipResolution,
    pub fps: u32,
    pub codec: ClipCodec,
    pub game_audio: bool,
    pub mic: bool,
    /// Which sound to record (when game_audio is on).
    pub sound: SoundSource,
    /// Output device to record from (endpoint id); None = Windows default.
    pub output_device: Option<String>,
    /// Microphone (endpoint id); None = Windows default.
    pub mic_device: Option<String>,
    /// Where clips go; None = Videos\Lumora.
    pub folder: Option<String>,
}

impl Default for ClipsConfig {
    fn default() -> Self {
        Self {
            mode: ReplayMode::Off,
            seconds: 30,
            quality: ClipQuality::High,
            resolution: ClipResolution::P1080,
            fps: 60,
            codec: ClipCodec::H264,
            game_audio: true,
            mic: false,
            sound: SoundSource::All,
            output_device: None,
            mic_device: None,
            folder: None,
        }
    }
}

impl ClipsConfig {
    /// Settings with fps and clip length in a sane range (a hand-edited
    /// config could hold 0 fps or u32::MAX seconds).
    pub fn clamped(&self) -> Self {
        Self { fps: self.fps.clamp(10, 144), seconds: self.seconds.clamp(5, 600), ..self.clone() }
    }

    /// Output size for a source of `w` x `h` (never upscaled; even numbers).
    pub fn output_size(&self, w: u32, h: u32) -> (u32, u32) {
        let target = match self.resolution {
            ClipResolution::Native => h,
            ClipResolution::P1080 => 1080,
            ClipResolution::P720 => 720,
        };
        let (ow, oh) = if target >= h || h == 0 {
            (w, h)
        } else {
            let ow = ((target as f64 * w as f64 / h as f64) / 2.0).round() as u32 * 2;
            (ow, target)
        };
        (ow & !1, oh & !1)
    }

    /// Video bitrate in kbit/s for the given output size.
    pub fn bitrate_kbps(&self, w: u32, h: u32) -> u32 {
        let base = match self.quality {
            ClipQuality::Standard => 12_000.0,
            ClipQuality::High => 20_000.0,
            ClipQuality::Max => 35_000.0,
        };
        let scale = (w as f64 * h as f64 * self.fps.max(1) as f64) / (1920.0 * 1080.0 * 60.0);
        let codec = if self.codec == ClipCodec::Hevc { 0.7 } else { 1.0 };
        ((base * scale.powf(0.8) * codec) as u32).clamp(3_000, 80_000)
    }
}
