//! Performance overlay settings (shared by every platform; the overlay
//! itself lives in overlay.rs on Windows).

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Corner {
    #[default]
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// When the bar is on screen (while `enabled`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum When {
    Always,
    /// Only while a fullscreen or borderless game is in front.
    #[default]
    InGames,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Layout {
    /// One line.
    #[default]
    Horizontal,
    /// One line per group (FPS, CPU, GPU, RAM).
    Vertical,
}

/// How big the bar is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Size {
    #[default]
    Small,
    Medium,
    Large,
}

impl Size {
    pub fn scale(self) -> f32 {
        match self {
            Size::Small => 0.8,
            Size::Medium => 1.0,
            Size::Large => 1.25,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayConfig {
    /// Master switch (the hotkey and tray item flip this). Off = never shown.
    pub enabled: bool,
    pub when: When,
    pub layout: Layout,
    pub size: Size,
    pub corner: Corner,
    pub show_fps: bool,
    pub show_cpu: bool,
    pub show_gpu: bool,
    pub show_ram: bool,
    /// Details inside the groups above.
    pub fps_range: bool,
    pub cpu_usage: bool,
    pub cpu_temp: bool,
    pub cpu_clock: bool,
    pub gpu_usage: bool,
    pub gpu_temp: bool,
    pub gpu_vram: bool,
    /// 0.3 ..= 1.0
    pub opacity: f32,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            when: When::InGames,
            layout: Layout::Horizontal,
            size: Size::Small,
            corner: Corner::TopLeft,
            show_fps: true,
            show_cpu: true,
            show_gpu: true,
            show_ram: true,
            fps_range: true,
            cpu_usage: true,
            cpu_temp: true,
            cpu_clock: true,
            gpu_usage: true,
            gpu_temp: true,
            gpu_vram: true,
            opacity: 0.85,
        }
    }
}

impl OverlayConfig {
    /// Is at least one stat chosen? (Otherwise there is nothing to draw.)
    pub fn any_stat(&self) -> bool {
        self.show_fps
            || (self.show_cpu && (self.cpu_usage || self.cpu_temp || self.cpu_clock))
            || (self.show_gpu && (self.gpu_usage || self.gpu_temp || self.gpu_vram))
            || self.show_ram
    }
}
