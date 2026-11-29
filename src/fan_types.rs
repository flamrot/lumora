//! Fan control settings (shared by every platform; the controller itself
//! lives in fans.rs on Windows).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Duty never goes below this (%).
pub const MIN_DUTY: u8 = 30;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FanProfile {
    /// Leave the fan on its BIOS curve (default).
    #[default]
    Bios,
    Quiet,
    Balanced,
    Performance,
    Full,
}

impl FanProfile {
    pub const ALL: [FanProfile; 5] =
        [FanProfile::Bios, FanProfile::Quiet, FanProfile::Balanced, FanProfile::Performance, FanProfile::Full];

    pub fn label(self) -> &'static str {
        match self {
            FanProfile::Bios => "BIOS (default)",
            FanProfile::Quiet => "Quiet",
            FanProfile::Balanced => "Balanced",
            FanProfile::Performance => "Performance",
            FanProfile::Full => "Full speed",
        }
    }

    /// Temperature (°C) -> duty (%) points; linear in between.
    fn curve(self) -> &'static [(f32, u8)] {
        match self {
            FanProfile::Bios => &[],
            FanProfile::Quiet => &[(40.0, 30), (60.0, 40), (70.0, 55), (80.0, 80), (85.0, 100)],
            FanProfile::Balanced => &[(40.0, 35), (55.0, 45), (65.0, 60), (75.0, 80), (82.0, 100)],
            FanProfile::Performance => &[(35.0, 50), (50.0, 65), (60.0, 80), (70.0, 100)],
            FanProfile::Full => &[(0.0, 100)],
        }
    }

    pub fn duty_for(self, temp: f32) -> u8 {
        let pts = self.curve();
        let duty = match (pts.first(), pts.last()) {
            (None, _) | (_, None) => 100,
            (Some(&(t0, d0)), _) if temp <= t0 => d0,
            (_, Some(&(t1, d1))) if temp >= t1 => d1,
            _ => pts
                .windows(2)
                .find(|w| temp >= w[0].0 && temp <= w[1].0)
                .map(|w| {
                    let f = (temp - w[0].0) / (w[1].0 - w[0].0);
                    (w[0].1 as f32 + f * (w[1].1 as f32 - w[0].1 as f32)).round() as u8
                })
                .unwrap_or(100),
        };
        duty.clamp(MIN_DUTY, 100)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TempSource {
    #[default]
    Cpu,
    Gpu,
    /// Whichever of CPU/GPU is hotter.
    Hottest,
}

impl TempSource {
    pub const ALL: [TempSource; 3] = [TempSource::Cpu, TempSource::Gpu, TempSource::Hottest];
    pub fn label(self) -> &'static str {
        match self {
            TempSource::Cpu => "CPU",
            TempSource::Gpu => "GPU",
            TempSource::Hottest => "Hottest",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FanSetting {
    pub profile: FanProfile,
    pub source: TempSource,
}

/// Fan header index -> setting. Missing = BIOS.
pub type FanSettings = BTreeMap<usize, FanSetting>;

/// What the controller is doing, for the UI.
#[derive(Clone, Debug, Default)]
pub struct FanStatus {
    /// Fans under Lumora's control -> current duty %.
    pub controlled: BTreeMap<usize, u8>,
    /// Fans handed back to the BIOS by a safeguard, with the reason.
    pub safeguards: BTreeMap<usize, String>,
    /// True while the overheat override forces 100 %.
    pub critical: bool,
    /// Why control isn't possible right now.
    pub error: Option<String>,
}

