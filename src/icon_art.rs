// Procedural app icon: a rainbow ring. Shared by build.rs (exe icon) and the
// app (window + tray icon) via `include!`, so it must stay dependency-free.

#[allow(dead_code)]
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(1.0) * 6.0;
    let i = h.floor() as i32;
    let f = h - i as f32;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    let (r, g, b) = match i {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    ((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
}

/// RGBA pixels, row-major, top row first.
#[allow(dead_code)]
pub fn icon_rgba(size: u32) -> Vec<u8> {
    let mut px = vec![0u8; (size * size * 4) as usize];
    let c = size as f32 / 2.0;
    let outer = c * 0.94;
    let inner = c * 0.52;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 + 0.5 - c;
            let dy = y as f32 + 0.5 - c;
            let d = (dx * dx + dy * dy).sqrt();
            // 1px anti-aliased edges
            let a_out = (outer - d + 0.5).clamp(0.0, 1.0);
            let a_in = (d - inner + 0.5).clamp(0.0, 1.0);
            let i = ((y * size + x) * 4) as usize;
            if a_out <= 0.0 {
                continue;
            }
            if a_in > 0.0 {
                let hue = (dy.atan2(dx) / std::f32::consts::TAU) + 0.25;
                let (r, g, b) = hsv_to_rgb(hue, 0.85, 1.0);
                px[i..i + 4].copy_from_slice(&[r, g, b, (a_out * a_in * 255.0) as u8]);
            }
            // centre dot
            let a_dot = (c * 0.22 - d + 0.5).clamp(0.0, 1.0);
            if a_dot > 0.0 {
                px[i..i + 4].copy_from_slice(&[245, 245, 250, (a_dot * 255.0) as u8]);
            }
        }
    }
    px
}
