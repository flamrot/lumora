//! Writes the app icon as a macOS .icns (used by scripts/macos-app.sh).
//!   cargo run --example macos_icns -- path/to/Lumora.icns

include!("../src/icon_art.rs");

fn png(size: u32) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_raw(size, size, icon_rgba(size))
        .expect("icon size")
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("png encode");
    out.into_inner()
}

fn main() {
    let path = std::env::args().nth(1).expect("usage: macos_icns OUT.icns");
    // icns entries that hold PNG data: 16@2x, 32@2x, 128, 256, 512, 1024.
    let mut body = Vec::new();
    for (tag, size) in [
        (b"ic11", 32),
        (b"ic12", 64),
        (b"ic07", 128),
        (b"ic08", 256),
        (b"ic09", 512),
        (b"ic10", 1024),
    ] {
        let data = png(size);
        body.extend_from_slice(tag);
        body.extend_from_slice(&(data.len() as u32 + 8).to_be_bytes());
        body.extend(data);
    }
    let mut file = b"icns".to_vec();
    file.extend_from_slice(&(body.len() as u32 + 8).to_be_bytes());
    file.extend(body);
    std::fs::write(&path, file).expect("write icns");
}
