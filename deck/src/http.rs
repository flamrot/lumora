//! One HTTP request per connection: limits, the peer/Host/Origin checks, the
//! embedded web files, `/icons` and `/photos`, and the WebSocket upgrade.
//! Request targets are only ever compared as strings, so a hostile target
//! cannot fail a parser.

use crate::assets::asset;
use crate::host::{AdmitGuard, Listen, Shared};
use crate::validate::valid_app_id;
use crate::ws;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

// connect-src also allows .local: the page opened by IP checks the PC's
// .local name (/probe) before moving there.
pub const CSP: &str = "default-src 'self'; img-src 'self' blob:; connect-src 'self' http://*.local:*; style-src 'self'; script-src 'self'; frame-ancestors 'none'";
const MAX_HEAD: usize = 8 * 1024;
/// From accept, however slowly the bytes arrive.
const HEAD_TIMEOUT: Duration = if cfg!(test) { Duration::from_millis(1500) } else { Duration::from_secs(10) };
const PRIVATE: (&str, &str) = ("Cache-Control", "private, max-age=86400");
const VARY: (&str, &str) = ("Vary", "Authorization");

fn reason(status: u16) -> &'static str {
    match status {
        101 => "Switching Protocols",
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        421 => "Misdirected Request",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

fn head(status: u16, content_type: &str, len: u64, extra: &[(&str, &str)]) -> String {
    let mut h = format!(
        "HTTP/1.1 {status} {}\r\nContent-Security-Policy: {CSP}\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n",
        reason(status)
    );
    if status != 101 {
        h += &format!("Content-Type: {content_type}\r\nContent-Length: {len}\r\nConnection: close\r\n");
    }
    for (k, v) in extra {
        h += &format!("{k}: {v}\r\n");
    }
    h + "\r\n"
}

fn respond(s: &mut TcpStream, status: u16, content_type: &str, body: &[u8], extra: &[(&str, &str)], head_only: bool) {
    let _ = s.write_all(head(status, content_type, body.len() as u64, extra).as_bytes());
    if !head_only {
        let _ = s.write_all(body);
    }
    let _ = s.flush();
}

fn plain(s: &mut TcpStream, status: u16, head_only: bool) {
    respond(s, status, "text/plain; charset=utf-8", reason(status).as_bytes(), &[], head_only);
}

/// Over the connection caps: answer 503 and hang up, without a thread.
pub(crate) fn busy(mut s: TcpStream) {
    let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
    plain(&mut s, 503, false);
    let _ = s.shutdown(Shutdown::Write);
}

struct Req<'a> {
    method: &'a str,
    target: &'a str,
    headers: &'a [httparse::Header<'a>],
}

impl Req<'_> {
    fn all(&self, name: &str) -> impl Iterator<Item = &[u8]> + '_ {
        let name = name.to_string();
        self.headers.iter().filter(move |h| h.name.eq_ignore_ascii_case(&name)).map(|h| h.value)
    }
    /// The header's value; None if missing or not text.
    fn get(&self, name: &str) -> Option<&str> {
        self.all(name).next().and_then(|v| std::str::from_utf8(v).ok())
    }
    fn has(&self, name: &str) -> bool {
        self.all(name).next().is_some()
    }
}

/// Reads the request head within HEAD_TIMEOUT of accept. Returns the buffer and the head length.
fn read_head(s: &mut TcpStream) -> Result<(Vec<u8>, usize), Option<u16>> {
    let deadline = Instant::now() + HEAD_TIMEOUT;
    let mut buf = vec![0u8; MAX_HEAD];
    let mut len = 0;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(None);
        }
        s.set_read_timeout(Some(left)).map_err(|_| None)?;
        if len == buf.len() {
            return Err(Some(431));
        }
        match s.read(&mut buf[len..]) {
            Ok(0) | Err(_) => return Err(None),
            Ok(n) => len += n,
        }
        let mut headers = [httparse::EMPTY_HEADER; 32];
        match httparse::Request::new(&mut headers).parse(&buf[..len]) {
            Ok(httparse::Status::Complete(n)) => {
                buf.truncate(len);
                return Ok((buf, n));
            }
            Ok(httparse::Status::Partial) => {}
            Err(httparse::Error::TooManyHeaders) => return Err(Some(431)),
            Err(_) => return Err(Some(400)),
        }
    }
}

/// Handles one connection from accept to close.
pub(crate) fn serve(shared: &Arc<Shared>, listen: &Arc<Listen>, mut s: TcpStream, peer: SocketAddr, mut guard: AdmitGuard) {
    let (buf, head_len) = match read_head(&mut s) {
        Ok(h) => h,
        Err(status) => {
            if let Some(status) = status {
                plain(&mut s, status, false);
            }
            return;
        }
    };
    let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut parsed = httparse::Request::new(&mut headers);
    if parsed.parse(&buf[..head_len]).is_err() {
        return plain(&mut s, 400, false);
    }
    let req = Req { method: parsed.method.unwrap_or(""), target: parsed.path.unwrap_or(""), headers: parsed.headers };
    let head_only = req.method == "HEAD";

    if !listen.peer_allowed(peer.ip()) {
        return plain(&mut s, 403, head_only);
    }
    // A second copy of any of these could be read differently by us and a proxy or browser.
    if ["Host", "Origin", "Authorization", "Upgrade", "Sec-WebSocket-Key"].iter().any(|h| req.all(h).count() > 1) {
        return plain(&mut s, 400, head_only);
    }
    let Some(host) = req.get("Host").filter(|h| listen.host_ok(h)) else {
        return plain(&mut s, 421, head_only);
    };
    if req.method != "GET" && !head_only {
        return respond(&mut s, 405, "text/plain; charset=utf-8", b"Method Not Allowed", &[("Allow", "GET, HEAD")], false);
    }
    if req.has("Content-Length") || req.has("Transfer-Encoding") {
        return plain(&mut s, 400, head_only);
    }

    if req.get("Upgrade").is_some_and(|u| u.eq_ignore_ascii_case("websocket")) {
        if req.target != "/ws" {
            return plain(&mut s, 404, head_only);
        }
        // Same origin as the address the page was loaded from (IP or .local name).
        if req.get("Origin").and_then(|o| o.strip_prefix("http://")) != Some(host) {
            return plain(&mut s, 403, head_only);
        }
        let upgrade_token = req.get("Connection").is_some_and(|c| c.split(',').any(|t| t.trim().eq_ignore_ascii_case("upgrade")));
        let key = req.get("Sec-WebSocket-Key").filter(|k| !k.is_empty());
        let (Some(key), true, Some("13"), false) = (key, upgrade_token, req.get("Sec-WebSocket-Version"), head_only) else {
            return plain(&mut s, 400, head_only);
        };
        if !guard.start_login() {
            return plain(&mut s, 503, false);
        }
        let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
        let reply = head(101, "", 0, &[("Upgrade", "websocket"), ("Connection", "Upgrade"), ("Sec-WebSocket-Accept", &accept)]);
        if s.write_all(reply.as_bytes()).is_err() {
            return;
        }
        // Frames the client sent right behind its head belong to the WebSocket.
        let rest = buf[head_len..].to_vec();
        return ws::run_session(shared, listen, s, rest, guard);
    }
    guard.done();

    // The query string is dropped here, so ?token= can never authenticate anything.
    let path = req.target.split('?').next().unwrap_or("");
    if path == "/probe" {
        // Which PC this is (a random id per run) and its .local name. The page
        // opened by IP reads it from both addresses; the same id means the name
        // leads here. Readable from the IP page only.
        let body = serde_json::json!({ "id": shared.instance, "name": listen.name_host }).to_string();
        let extra = [("Cache-Control", "no-store"), ("Access-Control-Allow-Origin", listen.origin.as_str())];
        return respond(&mut s, 200, "application/json", body.as_bytes(), &extra, head_only);
    }
    if path.starts_with("/icons/") || path.starts_with("/photos/") {
        let token = req.get("Authorization").and_then(|a| a.strip_prefix("Bearer "));
        let token_ok = token.is_some_and(|t| (20..=200).contains(&t.len()) && t.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'));
        if !token_ok || token.and_then(|t| shared.auth.verify(t)).is_none() {
            return plain(&mut s, 401, head_only);
        }
        if let Some(app_id) = path.strip_prefix("/icons/").and_then(|p| p.strip_suffix(".png")).filter(|id| valid_app_id(id)) {
            return match shared.deps.catalog.icon(app_id, 128) {
                Some(png) => respond(&mut s, 200, "image/png", &png, &[PRIVATE, VARY], head_only),
                None => plain(&mut s, 404, head_only),
            };
        }
        let photo_id = path.strip_prefix("/photos/").filter(|id| id.len() == 32 && id.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')));
        // Over 50 MB is no slideshow photo, and would tie up this connection for minutes.
        if let Some(file) = photo_id.and_then(|id| shared.deps.photos.open(id)).filter(|f| f.size <= 50 << 20) {
            return send_file(&mut s, &file.path, file.content_type, head_only);
        }
        return plain(&mut s, 404, head_only);
    }
    match asset(path) {
        Some((body, content_type)) => respond(&mut s, 200, content_type, body, &[("Cache-Control", "no-cache")], head_only),
        None => plain(&mut s, 404, head_only),
    }
}

fn send_file(s: &mut TcpStream, path: &std::path::Path, content_type: &str, head_only: bool) {
    let Ok(mut f) = std::fs::File::open(path) else { return plain(s, 404, head_only) };
    let Ok(len) = f.metadata().map(|m| m.len()) else { return plain(s, 404, head_only) };
    if s.write_all(head(200, content_type, len, &[PRIVATE, VARY]).as_bytes()).is_err() || head_only {
        return;
    }
    let _ = std::io::copy(&mut (&mut f).take(len), s);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::*;

    #[test]
    fn wrong_host_is_421_and_wrong_origin_is_403() {
        let ctx = setup();
        assert_eq!(get(&ctx, "/", &[("Host", "evil.example:80")]).status, 421);
        assert_eq!(get(&ctx, "/", &[("Host", &format!("localhost:{}", ctx.port))]).status, 421);
        assert_eq!(connect_with(&ctx, "http://evil.example").err(), Some(403));
        assert_eq!(connect_with(&ctx, &format!("http://localhost:{}", ctx.port)).err(), Some(403));
        let r = raw(ctx.port, "GET /ws HTTP/1.1\r\nHost: evil.example\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n");
        assert!(r.starts_with("HTTP/1.1 421"), "{r}");
    }

    #[test]
    fn the_local_name_works_like_the_address() {
        let ctx = setup();
        let (name, ip) = (format!("lumora-test.local:{}", ctx.port), format!("127.0.0.1:{}", ctx.port));
        assert_eq!(get(&ctx, "/", &[("Host", &name)]).status, 200);
        assert_eq!(get(&ctx, "/", &[("Host", &format!("other.local:{}", ctx.port))]).status, 421);
        // /probe gives the same id on both addresses, readable from the IP page.
        let (a, b) = (get(&ctx, "/probe", &[]), get(&ctx, "/probe", &[("Host", &name)]));
        let (ja, jb): (serde_json::Value, serde_json::Value) = (serde_json::from_str(&a.body).unwrap(), serde_json::from_str(&b.body).unwrap());
        assert!(ja["id"].as_str().is_some_and(|id| id.len() == 16) && ja["id"] == jb["id"], "{ja} {jb}");
        assert_eq!(ja["name"].as_str(), Some(name.as_str()));
        assert_eq!(b.header("access-control-allow-origin"), Some(format!("http://{ip}")));
        // The WebSocket origin must be the address the request came to.
        let ws = |host: &str, origin: &str| raw(ctx.port, &format!("GET /ws HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{origin}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"));
        let r = ws(&name, &name);
        assert!(r.starts_with("HTTP/1.1 101"), "{r}");
        let r = ws(&name, &ip);
        assert!(r.starts_with("HTTP/1.1 403"), "{r}");
        let r = ws(&ip, &name);
        assert!(r.starts_with("HTTP/1.1 403"), "{r}");
    }

    #[test]
    fn duplicate_headers_methods_and_bodies_are_refused() {
        let ctx = setup();
        let host = format!("127.0.0.1:{}", ctx.port);
        assert_eq!(get(&ctx, "/", &[("Host", &host), ("Host", &host)]).status, 400);
        assert_eq!(get(&ctx, "/", &[("Origin", "a"), ("Origin", "b")]).status, 400);
        assert_eq!(get(&ctx, "/", &[("Content-Length", "0")]).status, 400);
        assert_eq!(get(&ctx, "/", &[("Transfer-Encoding", "chunked")]).status, 400);
        let r = raw(ctx.port, &format!("POST / HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        assert!(r.starts_with("HTTP/1.1 405") && r.contains("Allow: GET, HEAD"), "{r}");
        let r = raw(ctx.port, &format!("HEAD /app.js HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        assert!(r.starts_with("HTTP/1.1 200") && r.ends_with("\r\n\r\n"), "HEAD has no body");
        let huge = format!("GET / HTTP/1.1\r\nHost: {host}\r\nX: {}\r\n\r\n", "a".repeat(9000));
        assert!(raw(ctx.port, &huge).starts_with("HTTP/1.1 431"));
    }

    #[test]
    fn a_slow_head_is_cut_at_the_absolute_deadline() {
        let ctx = setup();
        let mut s = TcpStream::connect(("127.0.0.1", ctx.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let t = Instant::now();
        // One byte every 100 ms would keep a per-read timeout alive forever.
        loop {
            assert!(t.elapsed() < Duration::from_secs(4), "slow head was not cut off");
            if s.write_all(b"X").is_err() {
                break;
            }
            let mut b = [0u8; 16];
            match s.read(&mut b) {
                Ok(0) => break,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                _ => break,
            }
        }
        assert!(t.elapsed() >= HEAD_TIMEOUT - Duration::from_millis(200));
    }

    #[test]
    fn photos_and_icons_need_a_bearer_token_and_ignore_query_tokens() {
        let ctx = setup();
        let bearer = format!("Bearer {}", ctx.token);
        for p in [format!("/photos/{PHOTO_ID}"), format!("/icons/{APP}.png")] {
            assert_eq!(get(&ctx, &p, &[]).status, 401);
            assert_eq!(get(&ctx, &format!("{p}?token={}", ctx.token), &[]).status, 401);
            assert_eq!(get(&ctx, &p, &[("Authorization", &format!("Bearer {}", "x".repeat(43)))]).status, 401);
            let ok = get(&ctx, &p, &[("Authorization", &bearer)]);
            assert_eq!(ok.status, 200, "{p}");
            assert_eq!(ok.header("cache-control").as_deref(), Some("private, max-age=86400"));
            assert_eq!(ok.header("vary").as_deref(), Some("Authorization"));
        }
        assert_eq!(get(&ctx, &format!("/photos/{PHOTO_ID}"), &[("Authorization", &bearer)]).body, "jpegbytes");
        assert_eq!(get(&ctx, &format!("/photos/{}", "0".repeat(32)), &[("Authorization", &bearer)]).status, 404);
        assert_eq!(get(&ctx, "/photos/../../x", &[("Authorization", &bearer)]).status, 404);
        assert_eq!(get(&ctx, &format!("/icons/app_{}.png", "b".repeat(24)), &[("Authorization", &bearer)]).status, 404);
    }

    #[test]
    fn every_response_carries_the_safety_headers() {
        let ctx = setup();
        for p in ["/", "/index.html", "/app.js", "/missing.html", &format!("/photos/{PHOTO_ID}")] {
            let r = get(&ctx, p, &[]);
            assert_eq!(r.header("content-security-policy").as_deref(), Some(CSP), "{p}");
            assert_eq!(r.header("x-content-type-options").as_deref(), Some("nosniff"));
            assert_eq!(r.header("referrer-policy").as_deref(), Some("no-referrer"));
        }
        let js = get(&ctx, "/app.js?v=2", &[]);
        assert_eq!(js.status, 200);
        assert_eq!(js.header("content-type").as_deref(), Some("text/javascript; charset=utf-8"));
        assert_eq!(js.header("cache-control").as_deref(), Some("no-cache"));
        assert_eq!(js.body.len(), asset("/app.js").unwrap().0.len());
    }

    #[test]
    fn static_path_traversal_is_not_served() {
        let ctx = setup();
        for p in ["/..%2f..%2fCargo.toml", "/..%2fCargo.toml", "/%2e%2e/Cargo.toml", "/..%5cCargo.toml", "/a/../../Cargo.toml", "/../Cargo.toml", "//"] {
            let r = get(&ctx, p, &[]);
            assert_eq!(r.status, 404, "{p}");
            assert!(!r.body.contains("[package]"), "{p}");
        }
    }

    #[test]
    fn hostile_upgrade_targets_get_a_4xx_and_the_host_keeps_serving() {
        let ctx = setup();
        for target in ["http://[", "//", "/ws?x=1", "/WS", "*"] {
            let r = raw(
                ctx.port,
                &format!(
                    "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nOrigin: {}\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
                    ctx.port,
                    ctx.origin()
                ),
            );
            assert!(r.starts_with("HTTP/1.1 4"), "{target}: {r}");
        }
        assert_eq!(get(&ctx, "/", &[]).status, 200, "still serving");
    }

    #[test]
    fn one_address_cannot_take_every_pre_auth_slot() {
        let ctx = setup();
        let open: Vec<_> = (0..4).map(|_| connect(&ctx)).collect();
        assert_eq!(connect_with(&ctx, &ctx.origin()).err(), Some(503));
        drop(open);
        // Slots come back once those sockets are gone.
        let t = Instant::now();
        while connect_with(&ctx, &ctx.origin()).is_err() {
            assert!(t.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
