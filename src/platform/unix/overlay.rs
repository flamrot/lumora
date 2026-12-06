//! The in-game performance overlay on Linux, through MangoHud. Wayland won't
//! let an app draw over a fullscreen game, so the overlay is drawn inside the
//! game by MangoHud's Vulkan layer instead. Lumora turns that layer on for
//! every game (MANGOHUD=1 in the login environment) and writes a MangoHud
//! config of its own from the overlay settings; MangoHud reloads it live.
//! macOS: not yet.

pub use crate::overlay_types::*;
use std::path::PathBuf;

/// MangoHud's own in-game toggle, set to Lumora's usual keys.
pub const HOTKEY_LABEL: &str = "Ctrl+Shift+F9";

/// The config Lumora owns (the user's own MangoHud.conf is left alone).
fn config_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("Lumora/MangoHud.conf"))
}

/// Login environment for every app started after the next login.
fn env_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("environment.d/90-lumora-mangohud.conf"))
}

/// MangoHud is installed (its Vulkan layer is registered).
pub fn available() -> bool {
    cfg!(target_os = "linux")
        && ["/usr/share/vulkan/implicit_layer.d", "/etc/vulkan/implicit_layer.d"].iter().any(|d| {
            std::fs::read_dir(d).is_ok_and(|e| e.flatten().any(|f| f.file_name().to_string_lossy().to_lowercase().contains("mangohud")))
        })
}

/// MangoHud config text for these settings.
fn mangohud_conf(cfg: &OverlayConfig) -> String {
    let on = |b: bool| if b { "1" } else { "0" };
    let position = match cfg.corner {
        Corner::TopLeft => "top-left",
        Corner::TopRight => "top-right",
        Corner::BottomLeft => "bottom-left",
        Corner::BottomRight => "bottom-right",
    };
    let cpu = cfg.show_cpu;
    let gpu = cfg.show_gpu;
    let mut lines = vec![
        "# Written by Lumora from its overlay settings; edits here are overwritten.".to_string(),
        format!("no_display={}", on(!(cfg.enabled && cfg.any_stat()))),
        format!("toggle_hud=Control_L+Shift_L+F9"),
        format!("position={position}"),
        format!("font_size={}", (24.0 * cfg.size.scale()).round() as u32),
        format!("background_alpha={:.2}", cfg.opacity.clamp(0.0, 1.0)),
        format!("horizontal={}", on(cfg.layout == Layout::Horizontal)),
        format!("fps={}", on(cfg.show_fps)),
        "frame_timing=0".into(),
        format!("cpu_stats={}", on(cpu && cfg.cpu_usage)),
        format!("cpu_temp={}", on(cpu && cfg.cpu_temp)),
        format!("cpu_mhz={}", on(cpu && cfg.cpu_clock)),
        format!("gpu_stats={}", on(gpu && cfg.gpu_usage)),
        format!("gpu_temp={}", on(gpu && cfg.gpu_temp)),
        format!("vram={}", on(gpu && cfg.gpu_vram)),
        format!("ram={}", on(cfg.show_ram)),
    ];
    if cfg.show_fps && cfg.fps_range {
        // 1 % and 0.1 % lows, the nearest MangoHud has to Lumora's low/high.
        lines.push("fps_metrics=avg,0.01,0.001".into());
    }
    lines.join("\n") + "\n"
}

fn write_if_changed(path: &std::path::Path, text: &str) {
    if std::fs::read_to_string(path).ok().as_deref() == Some(text) {
        return;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, text);
}

pub fn hotkey_registered() -> bool {
    // MangoHud handles the key inside the game.
    available()
}

pub fn spawn(cfg: OverlayConfig) {
    apply(cfg);
}

pub fn apply(cfg: OverlayConfig) {
    if !available() {
        return;
    }
    let (Some(conf), Some(env)) = (config_path(), env_path()) else { return };
    write_if_changed(&conf, &mangohud_conf(&cfg));
    // The layer stays loaded once on (hiding goes through no_display, live);
    // turning it fully off only takes effect at the next login, like turning it on.
    if cfg.enabled {
        write_if_changed(&env, &format!("MANGOHUD=1\nMANGOHUD_CONFIGFILE={}\n", conf.display()));
    } else {
        let _ = std::fs::remove_file(&env);
    }
}

pub fn shutdown() {}

pub fn on_hotkey_toggle(_cb: fn(bool)) {}

/// Nothing to re-evaluate: MangoHud shows itself only inside games.
pub fn recheck() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conf_follows_settings() {
        let mut cfg = OverlayConfig { enabled: true, corner: Corner::BottomRight, ..Default::default() };
        let text = mangohud_conf(&cfg);
        assert!(text.contains("no_display=0\n") && text.contains("position=bottom-right\n") && text.contains("fps_metrics="));
        cfg.enabled = false;
        assert!(mangohud_conf(&cfg).contains("no_display=1\n"));
        cfg = OverlayConfig { enabled: true, show_gpu: false, ..Default::default() };
        assert!(mangohud_conf(&cfg).contains("gpu_stats=0\n"));
    }
}
