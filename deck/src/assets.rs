//! The phone web client, embedded in the binary. Static files are served only
//! from this table, so there is no file system path a request could traverse.

macro_rules! files {
    ($($p:literal),* $(,)?) => {
        &[$((concat!("/", $p), include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/web/", $p)) as &[u8])),*]
    };
}

static FILES: &[(&str, &[u8])] = files![
    "index.html",
    "app.js",
    "dom.js",
    "edit.js",
    "icons.js",
    "layout.js",
    "logic.js",
    "net.js",
    "photo.js",
    "vol.js",
    "widgets.js",
    "styles.css",
    "manifest.webmanifest",
    "apple-touch-icon.png",
    "icon-192.png",
    "icon-512.png",
    "fonts/Barlow-Regular.ttf",
    "fonts/Barlow-SemiBold.ttf",
    "fonts/BarlowSemiCondensed-SemiBold.ttf",
    "fonts/BarlowSemiCondensed-Bold.ttf",
    "fonts/LICENSE-Barlow.txt",
];

fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, e)| e) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("webmanifest") => "application/manifest+json",
        Some("png") => "image/png",
        Some("ttf") => "font/ttf",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// The file at a request path ("/" is index.html), with its content type.
pub fn asset(path: &str) -> Option<(&'static [u8], &'static str)> {
    let path = if path == "/" { "/index.html" } else { path };
    FILES.iter().find(|(p, _)| *p == path).map(|(p, b)| (*b, content_type(p)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, base, out);
            } else {
                out.push(format!("/{}", p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/")));
            }
        }
    }

    #[test]
    fn every_web_file_is_embedded() {
        let web = Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
        let mut on_disk = Vec::new();
        walk(&web, &web, &mut on_disk);
        for f in &on_disk {
            assert!(asset(f).is_some(), "web{f} is missing from the assets table");
        }
        assert_eq!(on_disk.len(), FILES.len());
        for f in &on_disk {
            assert_ne!(asset(f).unwrap().1, "application/octet-stream", "{f} has no content type");
        }
    }

    #[test]
    fn lookups() {
        assert_eq!(asset("/").unwrap().1, "text/html; charset=utf-8");
        assert_eq!(asset("/app.js").unwrap().1, "text/javascript; charset=utf-8");
        assert!(asset("/../Cargo.toml").is_none() && asset("app.js").is_none() && asset("/fonts/").is_none());
    }
}
