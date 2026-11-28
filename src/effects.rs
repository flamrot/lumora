//! Software lighting effects, rendered by the worker for every zone of
//! every device so all devices stay in step.

use crate::devices::Rgb;
use crate::icon_art::hsv_to_rgb;
use serde::{Deserialize, Serialize};
use std::f32::consts::TAU;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffectKind {
    #[default]
    Static,
    Breathing,
    ColorCycle,
    RainbowWave,
}

impl EffectKind {
    pub const ALL: [EffectKind; 4] =
        [EffectKind::Static, EffectKind::Breathing, EffectKind::ColorCycle, EffectKind::RainbowWave];

    pub fn label(self) -> &'static str {
        match self {
            EffectKind::Static => "Static",
            EffectKind::Breathing => "Breathing",
            EffectKind::ColorCycle => "Colour cycle",
            EffectKind::RainbowWave => "Rainbow wave",
        }
    }

    pub fn uses_color(self) -> bool {
        matches!(self, EffectKind::Static | EffectKind::Breathing)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Effect {
    pub kind: EffectKind,
    pub color: Rgb,
    /// 0.2 (slow) ..= 3.0 (fast)
    pub speed: f32,
    /// 0.05 ..= 1.0
    pub brightness: f32,
}

impl Default for Effect {
    fn default() -> Self {
        Self { kind: EffectKind::Static, color: Rgb::new(0, 160, 255), speed: 1.0, brightness: 1.0 }
    }
}

fn scale(c: Rgb, k: f32) -> Rgb {
    let k = k.clamp(0.0, 1.0);
    Rgb::new(
        (c.r as f32 * k).round() as u8,
        (c.g as f32 * k).round() as u8,
        (c.b as f32 * k).round() as u8,
    )
}

impl Effect {
    pub fn is_animated(&self) -> bool {
        self.kind != EffectKind::Static
    }

    /// Colour at time `t` (seconds) for a zone at `pos` (0..1 along all zones).
    pub fn color_at(&self, t: f32, pos: f32) -> Rgb {
        let speed = self.speed.clamp(0.05, 5.0);
        let base = match self.kind {
            EffectKind::Static => self.color,
            EffectKind::Breathing => {
                let phase = (t * speed / 4.0).fract();
                let l = 0.5 - 0.5 * (phase * TAU).cos();
                scale(self.color, 0.03 + 0.97 * l * l)
            }
            EffectKind::ColorCycle => {
                let (r, g, b) = hsv_to_rgb(t * speed / 10.0, 1.0, 1.0);
                Rgb::new(r, g, b)
            }
            EffectKind::RainbowWave => {
                let (r, g, b) = hsv_to_rgb(t * speed / 5.0 + pos, 1.0, 1.0);
                Rgb::new(r, g, b)
            }
        };
        scale(base, self.brightness)
    }
}
