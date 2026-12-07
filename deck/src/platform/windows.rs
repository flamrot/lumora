//! Windows adapter: direct Win32/COM calls, ported from the StreakDesk Node +
//! PowerShell helper. Apps come from the shell's Apps folder (Start Menu
//! shortcuts and Store apps in one list), input goes through `SendInput`.
//!
//! The risky logic (key sequences, text packets, junk filter, ids, validation,
//! pixel conversion) is pure and tested below; the functions that touch the
//! system are thin. COM work runs on a short-lived thread with its own
//! single-threaded apartment (`on_sta`), so no interface pointer ever leaves
//! the thread that created it, whatever thread or apartment the caller is in.

use crate::adapter::{Adapter, AppEntry, Capabilities, MediaKey, NetworkStatus};
use crate::errors::{ActionError, ActionResult};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::size_of;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BUFFER_OVERFLOW, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, HANDLE, NO_ERROR, SIZE,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP, HDC,
};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GetBestInterface, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
    IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::Networking::NetworkListManager::{
    INetworkListManager, NetworkListManager, NLM_NETWORK_CATEGORY, NLM_NETWORK_CATEGORY_DOMAIN_AUTHENTICATED,
    NLM_NETWORK_CATEGORY_PRIVATE, NLM_NETWORK_CATEGORY_PUBLIC,
};
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR, SOCKADDR_IN};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
    COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, VIRTUAL_KEY,
};
use windows::Win32::UI::Shell::{
    IEnumShellItems, IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SHGetKnownFolderItem,
    SHGetKnownFolderPath, ShellExecuteExW, BHID_EnumItems, FOLDERID_AppsFolder, FOLDERID_Pictures, KF_FLAG_DEFAULT,
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
    SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const MAX_TEXT: usize = 500;
const MAX_URL: usize = 2000;
const MAX_TARGET: usize = 1024;
const MAX_NAME: usize = 80;
/// Inputs per SendInput call when typing text.
const TEXT_CHUNK: usize = 100;
const APPS: &str = "shell:AppsFolder\\";

pub struct WindowsAdapter;

pub fn new_adapter() -> Arc<dyn Adapter> {
    Arc::new(WindowsAdapter)
}

// ---------- pure: keys and text ----------

/// One keyboard event, before it becomes an `INPUT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyStroke {
    /// A virtual key; `ext` sets KEYEVENTF_EXTENDEDKEY.
    Vk { vk: u16, ext: bool, up: bool },
    /// One UTF-16 unit as a KEYEVENTF_UNICODE packet.
    Unit { unit: u16, up: bool },
}

const MODIFIERS: [&str; 4] = ["ctrl", "alt", "shift", "win"];

/// The VK table from windows.js (US-layout OEM keys; other layouts map the same physical key).
fn vk_for(name: &str) -> Option<u16> {
    let b = name.as_bytes();
    if b.len() == 1 && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) {
        return Some(u16::from(b[0].to_ascii_uppercase()));
    }
    if let Some(n) = name.strip_prefix('f') {
        // Digits only and no leading zero, so "f01" and "f+1" are not F1.
        if !n.is_empty() && !n.starts_with('0') && n.bytes().all(|c| c.is_ascii_digit()) {
            return n.parse::<u16>().ok().filter(|n| (1..=24).contains(n)).map(|n| 0x6f + n);
        }
        if !n.is_empty() {
            return None;
        }
    }
    Some(match name {
        "ctrl" => 0x11,
        "alt" => 0x12,
        "shift" => 0x10,
        "win" => 0x5b,
        "space" => 0x20,
        "enter" => 0x0d,
        "tab" => 0x09,
        "esc" => 0x1b,
        "backspace" => 0x08,
        "delete" => 0x2e,
        "insert" => 0x2d,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "up" => 0x26,
        "down" => 0x28,
        "left" => 0x25,
        "right" => 0x27,
        "printscreen" => 0x2c,
        "pause" => 0x13,
        "capslock" => 0x14,
        "-" => 0xbd,
        "=" => 0xbb,
        "[" => 0xdb,
        "]" => 0xdd,
        "\\" => 0xdc,
        ";" => 0xba,
        "'" => 0xde,
        "," => 0xbc,
        "." => 0xbe,
        "/" => 0xbf,
        "`" => 0xc0,
        _ => return None,
    })
}

/// Extended keys need KEYEVENTF_EXTENDEDKEY or Windows treats them as numpad keys.
fn is_extended(name: &str) -> bool {
    matches!(
        name,
        "insert" | "delete" | "home" | "end" | "pageup" | "pagedown" | "up" | "down" | "left" | "right" | "printscreen" | "win"
    )
}

fn invalid(msg: impl Into<String>) -> ActionError {
    ActionError::new("invalid", msg)
}

/// Modifiers down in order, the key down and up, modifiers up in reverse.
fn key_inputs(keys: &[String]) -> Result<Vec<KeyStroke>, ActionError> {
    if keys.is_empty() {
        return Err(invalid("No keys to press."));
    }
    let mut down = Vec::with_capacity(keys.len());
    for (i, k) in keys.iter().enumerate() {
        let last = i + 1 == keys.len();
        let is_mod = MODIFIERS.contains(&k.as_str());
        let vk = vk_for(k).filter(|_| is_mod != last).ok_or_else(|| invalid(format!("Unknown key \"{k}\".")))?;
        down.push(KeyStroke::Vk { vk, ext: is_extended(k), up: false });
    }
    let ups: Vec<KeyStroke> = down.iter().rev().map(|s| s.as_up()).collect();
    down.extend(ups);
    Ok(down)
}

impl KeyStroke {
    fn as_up(self) -> Self {
        match self {
            Self::Vk { vk, ext, .. } => Self::Vk { vk, ext, up: true },
            Self::Unit { unit, .. } => Self::Unit { unit, up: true },
        }
    }
    fn is_up(self) -> bool {
        matches!(self, Self::Vk { up: true, .. } | Self::Unit { up: true, .. })
    }
    /// A chunk may start here without splitting a key tap or a surrogate pair.
    fn starts_char(self) -> bool {
        match self {
            Self::Vk { up, .. } => !up,
            Self::Unit { unit, up } => !up && !(0xDC00..=0xDFFF).contains(&unit),
        }
    }
}

fn tap(vk: u16, ext: bool) -> [KeyStroke; 2] {
    [KeyStroke::Vk { vk, ext, up: false }, KeyStroke::Vk { vk, ext, up: true }]
}

/// Unicode packets per UTF-16 unit; newline and tab become real Enter/Tab taps
/// because most apps ignore them as Unicode packets. CR is dropped so CRLF is one Enter.
fn text_inputs(text: &str) -> Result<Vec<KeyStroke>, ActionError> {
    if text.is_empty() {
        return Err(invalid("There is no text to type."));
    }
    if text.encode_utf16().count() > MAX_TEXT {
        return Err(invalid(format!("Text is longer than {MAX_TEXT} characters.")));
    }
    let mut out = Vec::with_capacity(text.len() * 2);
    for c in text.chars() {
        match c {
            '\r' => {}
            '\n' => out.extend(tap(0x0d, false)),
            '\t' => out.extend(tap(0x09, false)),
            c if c.is_control() => return Err(invalid("The text contains a control character that cannot be typed.")),
            c => {
                for &unit in c.encode_utf16(&mut [0; 2]).iter() {
                    out.push(KeyStroke::Unit { unit, up: false });
                    out.push(KeyStroke::Unit { unit, up: true });
                }
            }
        }
    }
    Ok(out)
}

/// Splits text strokes into SendInput batches of at most TEXT_CHUNK, never inside a character.
fn text_chunks(mut s: &[KeyStroke]) -> Vec<&[KeyStroke]> {
    let mut out = Vec::new();
    while !s.is_empty() {
        let mut n = s.len().min(TEXT_CHUNK);
        while n < s.len() && n > 1 && !s[n].starts_char() {
            n -= 1;
        }
        let (a, b) = s.split_at(n);
        out.push(a);
        s = b;
    }
    out
}

fn media_vk(key: MediaKey) -> u16 {
    match key {
        MediaKey::PlayPause => 0xb3,
        MediaKey::Next => 0xb0,
        MediaKey::Prev => 0xb1,
        MediaKey::Mute => 0xad,
        MediaKey::VolDown => 0xae,
        MediaKey::VolUp => 0xaf,
    }
}

// ---------- pure: apps, validation, pixels ----------

/// Port of SKIP_NAME from windows.js (`\b` there is ASCII word boundaries).
fn is_junk(name: &str) -> bool {
    let n = name.to_lowercase();
    const PARTS: [&str; 14] = [
        "uninstall", "deinstall", "readme", "read me", "documentation", "manual", "website", "web site",
        "release notes", "changelog", "license", "licence", "support", "faq",
    ];
    PARTS.iter().any(|p| n.contains(p))
        || n.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).any(|w| matches!(w, "remove" | "help" | "doc" | "docs"))
}

/// Port of SKIP_TARGET: uninstallers, documents and web links by their parsing name.
fn is_junk_target(parsing: &str) -> bool {
    let p = parsing.to_lowercase();
    let file = p.rsplit('\\').next().unwrap_or(&p);
    (p.contains('\\') && file.starts_with("unins") && file.ends_with(".exe"))
        || [".url", ".htm", ".html", ".txt", ".pdf", ".chm", ".md", ".rtf"].iter().any(|e| p.ends_with(e))
        || p.starts_with("http:")
        || p.starts_with("https:")
}

fn app_id_for(parsing_name: &str) -> String {
    let d = Sha256::digest(parsing_name.to_lowercase().as_bytes());
    let hex: String = d[..12].iter().map(|b| format!("{b:02x}")).collect();
    format!("app_{hex}")
}

/// Raw (display name, parsing name) pairs -> catalog: junk and empty names dropped, de-duplicated.
fn catalog(raw: &[(String, String)]) -> Vec<AppEntry> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (name, parsing) in raw {
        let name = name.trim();
        if name.is_empty() || is_junk(name) || is_junk_target(parsing) || !launch_target_ok(parsing) {
            continue;
        }
        let app_id = app_id_for(parsing);
        if seen.insert(app_id.clone()) {
            let name = name.chars().take(MAX_NAME).collect::<String>().trim_end().to_string();
            out.push(AppEntry { app_id, name, launch: parsing.clone(), icon: parsing.clone() });
        }
    }
    out
}

fn url_ok(url: &str) -> bool {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"));
    matches!(rest, Some(r) if !r.is_empty() && !r.starts_with('/'))
        && url.len() <= MAX_URL
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// A parsing name this adapter could have produced: it is appended to `shell:AppsFolder\`.
fn launch_target_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_TARGET
        && s.trim() == s
        && !s.chars().any(|c| c == '"' || c.is_control())
        && !s.split(['\\', '/']).any(|seg| seg == "..")
}

/// GDI gives premultiplied BGRA; an image with no alpha at all (old-style icon) is opaque.
fn bgra_premul_to_rgba(px: &[u8]) -> Vec<u8> {
    let opaque = px.chunks_exact(4).all(|p| p[3] == 0);
    px.chunks_exact(4)
        .flat_map(|p| {
            let a = if opaque { 255 } else { u32::from(p[3]) };
            let un = |c: u8| if a == 0 { 0 } else { ((u32::from(c) * 255 + a / 2) / a).min(255) as u8 };
            [un(p[2]), un(p[1]), un(p[0]), a as u8]
        })
        .collect()
}

/// Centres a w x h RGBA image on a transparent size x size canvas (the shell keeps the aspect ratio).
fn pad_square(rgba: &[u8], w: u32, h: u32, size: u32) -> Option<Vec<u8>> {
    let (s, w, h) = (size as usize, w as usize, h as usize);
    if w == 0 || h == 0 || w > s || h > s || rgba.len() != w * h * 4 {
        return None;
    }
    let (x0, y0) = ((s - w) / 2, (s - h) / 2);
    let mut out = vec![0u8; s * s * 4];
    for y in 0..h {
        let dst = ((y0 + y) * s + x0) * 4;
        out[dst..dst + w * 4].copy_from_slice(&rgba[y * w * 4..(y + 1) * w * 4]);
    }
    Some(out)
}

fn encode_png(rgba: &[u8], size: u32) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, size, size);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().ok()?;
    w.write_image_data(rgba).ok()?;
    w.finish().ok()?;
    Some(out)
}

// ---------- system: small helpers ----------

/// UTF-16 with an explicit NUL terminator.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A CoTaskMem string from the shell, freed on drop.
struct CoStr(PWSTR);
impl Drop for CoStr {
    fn drop(&mut self) {
        // SAFETY: the pointer came from a shell API that allocates with CoTaskMemAlloc (null is allowed).
        unsafe { CoTaskMemFree(Some(self.0 .0 as *const c_void)) }
    }
}
impl CoStr {
    fn text(&self) -> Option<String> {
        // SAFETY: a non-null, NUL-terminated wide string owned by self.
        (!self.0.is_null()).then(|| unsafe { self.0.to_string() }.ok()).flatten()
    }
}

struct Bitmap(HBITMAP);
impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: we own this bitmap (returned by GetImage) and it is selected into no DC.
        unsafe {
            let _ = DeleteObject(self.0);
        }
    }
}

struct MemDc(HDC);
impl Drop for MemDc {
    fn drop(&mut self) {
        // SAFETY: created by CreateCompatibleDC and owned by us.
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}

/// Balances a successful CoInitializeEx on this thread.
struct Com;
impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: only constructed after CoInitializeEx succeeded on this same thread.
        unsafe { CoUninitialize() }
    }
}

/// Runs `f` on a fresh thread with its own STA (what shell APIs want). Every COM
/// object is created and dropped inside `f`, so nothing crosses threads. None if
/// the thread or COM could not start.
fn on_sta<T: Send>(f: impl FnOnce() -> T + Send) -> Option<T> {
    std::thread::scope(|s| {
        let h = std::thread::Builder::new()
            .name("deck-com".into())
            .spawn_scoped(s, || {
                // SAFETY: initialises COM on this new thread; balanced by `Com`.
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.ok().ok()?;
                let _com = Com;
                Some(f())
            })
            .ok()?;
        h.join().ok().flatten()
    })
}

fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    // SAFETY: plain COM call; the returned string is owned and freed by CoStr.
    CoStr(unsafe { item.GetDisplayName(kind) }.ok()?).text()
}

/// Every item in the Apps folder as (display name, parsing name).
fn apps_folder() -> windows::core::Result<Vec<(String, String)>> {
    // SAFETY: COM is initialised (on_sta); returns an owned interface.
    let folder: IShellItem = unsafe { SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, HANDLE::default()) }?;
    // SAFETY: as above.
    let items: IEnumShellItems = unsafe { folder.BindToHandler(None, &BHID_EnumItems) }?;
    let mut out = Vec::new();
    loop {
        let mut one = [None];
        // SAFETY: a one-slot buffer; S_FALSE with nothing fetched ends the list.
        unsafe { items.Next(&mut one, None) }?;
        let Some(item) = one[0].take() else { break };
        if let (Some(n), Some(p)) = (display_name(&item, SIGDN_NORMALDISPLAY), display_name(&item, SIGDN_PARENTRELATIVEPARSING)) {
            out.push((n, p));
        }
    }
    Ok(out)
}

/// Top-down 32-bit pixels of the item's image: (width, height, premultiplied BGRA).
fn icon_pixels(path: &[u16], size: u32) -> Option<(u32, u32, Vec<u8>)> {
    // SAFETY: path is NUL-terminated; COM is initialised (on_sta).
    let f: IShellItemImageFactory = unsafe { SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None) }.ok()?;
    let want = SIZE { cx: size as i32, cy: size as i32 };
    // Icon only first (no file thumbnails), then any image, like the PowerShell helper.
    // SAFETY: plain COM calls; the HBITMAP is owned by Bitmap.
    let bmp = Bitmap(unsafe { f.GetImage(want, SIIGBF_ICONONLY).or_else(|_| f.GetImage(want, SIIGBF_RESIZETOFIT)) }.ok()?);
    let mut info = BITMAP::default();
    // SAFETY: info is a BITMAP-sized out buffer.
    if unsafe { GetObjectW(bmp.0, size_of::<BITMAP>() as i32, Some(&mut info as *mut BITMAP as *mut c_void)) } == 0 {
        return None;
    }
    let (w, h) = (u32::try_from(info.bmWidth).ok()?, info.bmHeight.unsigned_abs());
    if w == 0 || h == 0 || w > size || h > size {
        return None;
    }
    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // negative: GDI returns rows top-down, whatever the bitmap's own order
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut px = vec![0u8; (w * h * 4) as usize];
    // SAFETY: a memory DC compatible with the screen; owned by MemDc.
    let dc = MemDc(unsafe { CreateCompatibleDC(HDC::default()) });
    if dc.0.is_invalid() {
        return None;
    }
    // SAFETY: px holds exactly h rows of w 32-bit pixels as `bi` describes; the bitmap is in no DC.
    let rows = unsafe { GetDIBits(dc.0, bmp.0, 0, h, Some(px.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS) };
    (rows == h as i32).then_some((w, h, px))
}

fn not_found() -> ActionError {
    ActionError::new("not-found", "This app is not available on the PC any more.").hint("Pick it again in edit mode.")
}

/// ShellExecuteExW with the plain "open" verb, never "runas": an app whose own manifest
/// asks for admin shows Windows' normal prompt on the PC. Call inside `on_sta`.
fn shell_open(target: &str) -> ActionResult {
    let (verb, file) = (wide("open"), wide(target));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // NOASYNC: the COM apartment ends right after this call; NO_UI: never pop an error dialog.
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: info and the strings it points to outlive the call; no process handle is requested.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| {
        let c = e.code();
        if c == ERROR_FILE_NOT_FOUND.to_hresult() || c == ERROR_PATH_NOT_FOUND.to_hresult() {
            not_found()
        } else if c == ERROR_ACCESS_DENIED.to_hresult() {
            ActionError::new("permission", "Windows did not allow this.")
        } else {
            ActionError::failed("Windows could not open it.")
        }
    })
}

fn blocked() -> ActionError {
    ActionError::new("permission", "Windows blocked the input.")
        .hint("A lock screen, UAC prompt or admin window may be in front.")
}

fn to_input(s: &KeyStroke) -> INPUT {
    let (vk, scan, mut flags) = match *s {
        KeyStroke::Vk { vk, ext, .. } => {
            // SAFETY: MapVirtualKeyW only reads its arguments.
            let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } as u16;
            (vk, scan, if ext { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) })
        }
        KeyStroke::Unit { unit, .. } => (0, unit, KEYEVENTF_UNICODE),
    };
    if s.is_up() {
        flags |= KEYEVENTF_KEYUP;
    }
    let ki = KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 };
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } }
}

/// One SendInput call, so nothing can interleave; Windows returns how many it inserted.
fn send(strokes: &[KeyStroke]) -> ActionResult {
    let inputs: Vec<INPUT> = strokes.iter().map(to_input).collect();
    // SAFETY: a valid slice of keyboard INPUTs and the struct's real size.
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    if sent as usize == inputs.len() {
        Ok(())
    } else {
        Err(blocked())
    }
}

struct Route {
    address: Ipv4Addr,
    prefix_len: u8,
    iface: String,
    adapter: String,
}

/// The IPv4 address (not 169.254.x.x) of the interface carrying the default route.
fn default_route() -> Option<Route> {
    let mut index = 0u32;
    // Route lookup only, nothing is sent: which interface would reach a public address.
    // SAFETY: valid out pointer.
    if unsafe { GetBestInterface(u32::from_ne_bytes([8, 8, 8, 8]), &mut index) } != NO_ERROR.0 {
        return None;
    }
    let mut size = 16 * 1024u32;
    let mut buf: Vec<u64> = Vec::new(); // u64: the list needs 8-byte alignment
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    for tries in 1.. {
        buf = vec![0u64; (size as usize).div_ceil(8)];
        // SAFETY: buf is at least `size` bytes; on overflow `size` becomes the needed size.
        let rc = unsafe { GetAdaptersAddresses(u32::from(AF_INET.0), flags, None, Some(buf.as_mut_ptr().cast()), &mut size) };
        if rc == NO_ERROR.0 {
            break;
        }
        if rc != ERROR_BUFFER_OVERFLOW.0 || tries == 3 {
            return None;
        }
    }
    let mut a = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    // SAFETY (all derefs below): the list and everything it points to live inside `buf`, which outlives this loop.
    while let Some(ad) = unsafe { a.as_ref() } {
        a = ad.Next;
        if unsafe { ad.Anonymous1.Anonymous.IfIndex } != index {
            continue;
        }
        let mut u = ad.FirstUnicastAddress;
        while let Some(ua) = unsafe { u.as_ref() } {
            u = ua.Next;
            let sa = ua.Address.lpSockaddr;
            if sa.is_null() || (ua.Address.iSockaddrLength as usize) < size_of::<SOCKADDR_IN>() {
                continue;
            }
            if unsafe { (*sa.cast_const()).sa_family } != AF_INET {
                continue;
            }
            let sin = unsafe { &*(sa as *const SOCKADDR as *const SOCKADDR_IN) };
            let ip = Ipv4Addr::from(unsafe { sin.sin_addr.S_un.S_addr }.to_ne_bytes());
            if ip.is_link_local() {
                continue;
            }
            // Never invent a prefix: 0 means unknown, and the host then refuses to listen.
            let prefix_len = if ua.OnLinkPrefixLength <= 32 { ua.OnLinkPrefixLength } else { 0 };
            let iface = if ad.FriendlyName.is_null() { String::new() } else { unsafe { ad.FriendlyName.to_string() }.unwrap_or_default() };
            let adapter = if ad.AdapterName.is_null() { String::new() } else { unsafe { ad.AdapterName.to_string() }.unwrap_or_default() };
            return Some(Route { address: ip, prefix_len, iface, adapter });
        }
    }
    None
}

/// The Network List Manager's category for the connection on this adapter ("{GUID}").
/// Ok(None): Windows has no network for it yet. Call inside `on_sta`.
fn category_of(adapter: &str) -> windows::core::Result<Option<NLM_NETWORK_CATEGORY>> {
    let want = adapter.trim_matches(['{', '}']);
    // SAFETY: COM is initialised; returns an owned interface.
    let nlm: INetworkListManager = unsafe { CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL) }?;
    // SAFETY: plain COM calls on owned interfaces.
    let conns = unsafe { nlm.GetNetworkConnections() }?;
    loop {
        let mut one = [None];
        // SAFETY: a one-slot buffer; S_FALSE with nothing fetched ends the list.
        unsafe { conns.Next(&mut one, None) }?;
        let Some(c) = one[0].take() else { return Ok(None) };
        // GUID's Debug form is the bare upper-case "XXXXXXXX-XXXX-..." string.
        // SAFETY: plain COM calls on owned interfaces.
        if format!("{:?}", unsafe { c.GetAdapterId() }?).eq_ignore_ascii_case(want) {
            return unsafe { c.GetNetwork()?.GetCategory() }.map(Some);
        }
    }
}

impl Adapter for WindowsAdapter {
    fn platform(&self) -> &'static str {
        "windows"
    }

    fn pc_name(&self) -> String {
        let mut buf = [0u16; 256];
        let mut n = buf.len() as u32;
        // SAFETY: n is the buffer length in UTF-16 units; on success it is the name's length without the NUL.
        match unsafe { GetComputerNameExW(ComputerNameDnsHostname, PWSTR(buf.as_mut_ptr()), &mut n) } {
            Ok(()) => String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())]),
            Err(_) => std::env::var("COMPUTERNAME").unwrap_or_default(),
        }
    }

    fn capabilities(&self) -> Capabilities {
        // The host is never elevated, so Windows itself blocks input into elevated windows. That is wanted.
        Capabilities::all()
    }

    fn discover_apps(&self) -> Result<Vec<AppEntry>, ActionError> {
        match on_sta(apps_folder) {
            Some(Ok(raw)) => Ok(catalog(&raw)),
            _ => Err(ActionError::failed("Could not read the list of apps from Windows.")),
        }
    }

    fn app_icon(&self, app: &AppEntry, size: u32) -> Option<Vec<u8>> {
        if !launch_target_ok(&app.icon) {
            return None;
        }
        let size = size.clamp(16, 512);
        let path = wide(&format!("{APPS}{}", app.icon));
        let (w, h, bgra) = on_sta(|| icon_pixels(&path, size)).flatten()?;
        encode_png(&pad_square(&bgra_premul_to_rgba(&bgra), w, h, size)?, size)
    }

    fn launch_app(&self, app: &AppEntry) -> ActionResult {
        if !launch_target_ok(&app.launch) {
            return Err(not_found());
        }
        let target = format!("{APPS}{}", app.launch);
        on_sta(|| {
            let path = wide(&target);
            // An item that left the Apps folder (uninstalled) fails to parse, before anything starts.
            // SAFETY: NUL-terminated path; COM is initialised.
            if unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(path.as_ptr()), None) }.is_err() {
                return Err(not_found());
            }
            shell_open(&target)
        })
        .unwrap_or_else(|| Err(ActionError::failed("Windows could not start the app.")))
    }

    fn open_url(&self, url: &str) -> ActionResult {
        if !url_ok(url) {
            return Err(invalid("Only http and https links can be opened."));
        }
        // ShellExecuteExW rather than ShellExecuteW: only it can wait (NOASYNC) before the apartment ends.
        on_sta(|| shell_open(url)).unwrap_or_else(|| Err(ActionError::failed("Windows could not open the link.")))
    }

    fn send_hotkey(&self, keys: &[String]) -> ActionResult {
        let strokes = key_inputs(keys)?;
        send(&strokes).map_err(|e| {
            // Release anything a partial batch may have left held down.
            let ups: Vec<KeyStroke> = strokes.iter().copied().filter(|s| s.is_up()).collect();
            let _ = send(&ups);
            e
        })
    }

    fn type_text(&self, text: &str) -> ActionResult {
        let strokes = text_inputs(text)?;
        text_chunks(&strokes).into_iter().try_for_each(send)
    }

    fn media(&self, key: MediaKey) -> ActionResult {
        send(&tap(media_vk(key), true))
    }

    fn lock(&self) -> ActionResult {
        // SAFETY: no arguments; asks Windows to show the lock screen.
        unsafe { LockWorkStation() }.map_err(|_| ActionError::failed("Windows did not lock the PC."))
    }

    fn network_status(&self) -> NetworkStatus {
        let Some(r) = default_route() else {
            return NetworkStatus {
                ok: false,
                address: None,
                prefix_len: 0,
                iface: String::new(),
                reason: Some("No network connection found.".into()),
                hint: Some("Connect the PC to your home Wi-Fi or Ethernet.".into()),
            };
        };
        let private_hint = format!("Set it to Private: Settings → Network & internet → {} → Network profile type → Private network.", r.iface);
        let (reason, hint) = match on_sta(|| category_of(&r.adapter)) {
            // Only Private is trusted; a work domain network is not a home network.
            Some(Ok(Some(c))) if c == NLM_NETWORK_CATEGORY_PRIVATE => ("", String::new()),
            Some(Ok(Some(c))) if c == NLM_NETWORK_CATEGORY_PUBLIC => ("This network is set to Public in Windows.", private_hint),
            Some(Ok(Some(c))) if c == NLM_NETWORK_CATEGORY_DOMAIN_AUTHENTICATED => {
                ("This is a work domain network, not a private home network.", "Use Deck on your home network, set to Private in Windows.".to_string())
            }
            Some(Ok(_)) => (
                "Windows has not identified this network yet.",
                "Wait a moment, or set the network to Private in Settings → Network & internet.".to_string(),
            ),
            _ => (
                "Could not read the Windows network profile.",
                "Check the network in Settings → Network & internet, then restart Lumora.".to_string(),
            ),
        };
        let ok = reason.is_empty();
        NetworkStatus {
            ok,
            address: Some(r.address),
            prefix_len: r.prefix_len,
            iface: r.iface,
            reason: (!ok).then(|| reason.to_string()),
            hint: (!ok).then_some(hint),
        }
    }

    fn pictures_dir(&self) -> Option<PathBuf> {
        // SAFETY: on success the path is a CoTaskMem string owned by CoStr. Redirection (OneDrive) is followed.
        let p = CoStr(unsafe { SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DEFAULT, HANDLE::default()) }.ok()?);
        p.text().map(PathBuf::from)
    }
}

// Tests never call launch_app, open_url, send_hotkey, type_text, media or lock:
// those press keys or change the desktop. They are covered through the pure builders.
#[cfg(test)]
mod tests {
    use super::*;

    fn s(keys: &[&str]) -> Vec<String> {
        keys.iter().map(|k| k.to_string()).collect()
    }
    fn vk(vk: u16, ext: bool, up: bool) -> KeyStroke {
        KeyStroke::Vk { vk, ext, up }
    }
    fn vocab() -> (Vec<String>, Vec<String>) {
        let v: serde_json::Value = serde_json::from_str(include_str!("../../keys.json")).expect("keys.json parses");
        let list = |k: &str| v[k].as_array().expect("array").iter().map(|x| x.as_str().expect("str").to_string()).collect();
        (list("modifiers"), list("keys"))
    }
    fn app_id_shape(id: &str) -> bool {
        id.len() == 28 && id.starts_with("app_") && id[4..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    #[test]
    fn hotkey_sequences() {
        assert_eq!(
            key_inputs(&s(&["ctrl", "shift", "m"])).unwrap(),
            [vk(0x11, false, false), vk(0x10, false, false), vk(0x4d, false, false), vk(0x4d, false, true), vk(0x10, false, true), vk(0x11, false, true)]
        );
        assert_eq!(
            key_inputs(&s(&["win", "left"])).unwrap(),
            [vk(0x5b, true, false), vk(0x25, true, false), vk(0x25, true, true), vk(0x5b, true, true)]
        );
        assert_eq!(key_inputs(&s(&["f5"])).unwrap(), tap(0x74, false));
        assert_eq!(key_inputs(&s(&["alt", "f24"])).unwrap()[1], vk(0x87, false, false));
        for bad in [&[][..], &["m", "ctrl"], &["ctrl"], &["ctrl", "hyper"], &["f25"], &["f01"], &["f+1"], &["f0"], &["M"], &["a", "b"]] {
            let e = key_inputs(&s(bad)).unwrap_err();
            assert_eq!(e.code, "invalid", "{bad:?}");
        }
    }

    #[test]
    fn every_vocabulary_key_has_a_vk() {
        let (mods, keys) = vocab();
        assert_eq!(mods, MODIFIERS);
        let mut seen = HashSet::new();
        for k in &keys {
            let v = vk_for(k).unwrap_or_else(|| panic!("no VK for {k}"));
            assert!(v > 0 && v < 255, "{k}");
            assert!(seen.insert(v), "two keys share VK {v:#x} ({k})");
            assert_eq!(key_inputs(&s(&["ctrl", k])).unwrap().len(), 4, "{k}");
        }
        for k in ["insert", "delete", "home", "end", "pageup", "pagedown", "up", "down", "left", "right", "printscreen", "win"] {
            assert!(is_extended(k), "{k}");
        }
        assert!(!is_extended("a") && !is_extended("enter"));
    }

    #[test]
    fn text_sequences_and_refusals() {
        let t = text_inputs("héllo 👋\nx").unwrap();
        assert_eq!(t.len(), 20); // 9 unicode taps (emoji = 2 units) + Enter
        assert_eq!(&t[..2], [KeyStroke::Unit { unit: 'h' as u16, up: false }, KeyStroke::Unit { unit: 'h' as u16, up: true }]);
        assert_eq!(&t[16..18], tap(0x0d, false));
        assert_eq!(text_inputs("a\r\nb\tc").unwrap()[2..4], tap(0x0d, false));
        assert_eq!(text_inputs("a\r\nb\tc").unwrap()[6..8], tap(0x09, false));
        assert!(text_inputs(&"x".repeat(500)).is_ok());
        for bad in ["", "a\u{7}b", "\u{1b}", "\u{85}", "\u{7f}", "\0"] {
            assert_eq!(text_inputs(bad).unwrap_err().code, "invalid", "{bad:?}");
        }
        assert_eq!(text_inputs(&"x".repeat(501)).unwrap_err().code, "invalid");
        assert_eq!(text_inputs(&"👋".repeat(251)).unwrap_err().code, "invalid"); // 502 UTF-16 units
    }

    #[test]
    fn text_chunks_never_split_a_character() {
        let t = text_inputs(&format!("{}👋", "a".repeat(49))).unwrap();
        let lens: Vec<usize> = text_chunks(&t).iter().map(|c| c.len()).collect();
        assert_eq!(lens, [98, 4]);
        let t = text_inputs(&"a".repeat(500)).unwrap();
        let c = text_chunks(&t);
        assert_eq!(c.len(), 10);
        assert!(c.iter().all(|c| c.len() == TEXT_CHUNK));
        let t = text_inputs(&"é👋\n".repeat(60)).unwrap();
        let c = text_chunks(&t);
        assert_eq!(c.iter().map(|c| c.len()).sum::<usize>(), t.len());
        assert!(c.iter().all(|c| c.len() <= TEXT_CHUNK && c[0].starts_char()));
    }

    #[test]
    fn media_keys_are_extended() {
        assert_eq!(tap(media_vk(MediaKey::PlayPause), true), [vk(0xb3, true, false), vk(0xb3, true, true)]);
        assert_eq!(media_vk(MediaKey::VolUp), 0xaf);
        assert_eq!(media_vk(MediaKey::VolDown), 0xae);
        assert_eq!(media_vk(MediaKey::Mute), 0xad);
        assert_eq!(media_vk(MediaKey::Next), 0xb0);
        assert_eq!(media_vk(MediaKey::Prev), 0xb1);
    }

    #[test]
    fn junk_filter() {
        for n in ["Uninstall Foo", "Foo Website", "Help", "Foo Help", "Read Me", "Docs", "Foo Documentation", "Remove Foo", "Release Notes", "License", "FAQ", "Support Tools"] {
            assert!(is_junk(n), "{n}");
        }
        for n in ["Foo", "Helper Tool", "Docker Desktop", "Removal Tool", "Visual Studio Code", "Calculator"] {
            assert!(!is_junk(n), "{n}");
        }
        for t in [r"{6D809377-6AF0-444B-8957-A3773F02200E}\Foo\unins000.exe", "https://example.com", "http:x", r"C:\Foo\readme.TXT", r"C:\a\guide.pdf", r"C:\a\b.url"] {
            assert!(is_junk_target(t), "{t}");
        }
        for t in ["Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", r"{6D809377-6AF0-444B-8957-A3773F02200E}\Foo\foo.exe", "unins000.exe"] {
            assert!(!is_junk_target(t), "{t}");
        }
    }

    #[test]
    fn catalog_filters_trims_and_dedupes() {
        let raw: Vec<(String, String)> = [
            ("  Calc ", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            ("Calc again", "microsoft.windowscalculator_8wekyb3d8bbwe!app"),
            ("Uninstall Foo", r"C:\Foo\unins000.exe"),
            ("Foo", r"C:\Foo\unins000.exe"),
            ("   ", "Some.App!App"),
            ("Quote", "bad\"id"),
            (&"x".repeat(100), "Long!App"),
        ]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        let c = catalog(&raw);
        assert_eq!(c.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Calc", &"x".repeat(80)]);
        assert_eq!(c[0].launch, "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
        assert_eq!(c[0].icon, c[0].launch);
        assert_eq!(c[0].app_id, app_id_for("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
    }

    #[test]
    fn app_id_shape_and_case() {
        let id = app_id_for(r"C:\X.exe");
        assert!(app_id_shape(&id), "{id}");
        assert_eq!(id, app_id_for(r"c:\x.exe"));
        assert_ne!(id, app_id_for(r"c:\y.exe"));
        // sha256("a") starts ca978112ca1bbdcafac231b3
        assert_eq!(app_id_for("A"), "app_ca978112ca1bbdcafac231b3");
    }

    #[test]
    fn url_edges() {
        for ok in ["https://example.com", "http://192.168.1.2:8080/a?b=c#d", &format!("https://e.com/{}", "a".repeat(1980))] {
            assert!(url_ok(ok), "{ok}");
        }
        for bad in [
            "", "https://", "http:///x", "ftp://x", "file:///c:/x", "HTTPS://x", " https://x", "https://a b", "https://a\tb",
            "https://a\u{0}", "https://a\u{85}", "javascript:alert(1)", &format!("https://e.com/{}", "a".repeat(1990)),
        ] {
            assert!(!url_ok(bad), "{bad}");
        }
    }

    #[test]
    fn launch_target_edges() {
        for ok in ["Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", r"{6D809377-6AF0-444B-8957-A3773F02200E}\Foo\foo.exe", "Chrome", "a..b"] {
            assert!(launch_target_ok(ok), "{ok}");
        }
        for bad in ["", " x", "x ", "a\"b", "a\nb", "a\0b", r"..\..\Windows\System32\cmd.exe", "a/../b", &"x".repeat(1025)] {
            assert!(!launch_target_ok(bad), "{bad}");
        }
    }

    #[test]
    fn pixel_conversion() {
        // Premultiplied BGRA (64, 0, 128, 128) is RGBA (255, 0, 128, 128); a = 0 stays transparent.
        assert_eq!(bgra_premul_to_rgba(&[64, 0, 128, 128, 9, 9, 9, 0]), [255, 0, 128, 128, 0, 0, 0, 0]);
        // No alpha anywhere: an old-style opaque bitmap.
        assert_eq!(bgra_premul_to_rgba(&[1, 2, 3, 0, 4, 5, 6, 0]), [3, 2, 1, 255, 6, 5, 4, 255]);
        let red = [255, 0, 0, 255];
        let img: Vec<u8> = red.repeat(2);
        let sq = pad_square(&img, 2, 1, 4).unwrap();
        assert_eq!(sq.len(), 64);
        assert_eq!(&sq[(4 + 1) * 4..(4 + 3) * 4], &img[..]); // row 1, columns 1..3
        assert!(sq[..16].iter().all(|&b| b == 0));
        assert!(pad_square(&img, 2, 1, 1).is_none());
        assert!(pad_square(&img, 3, 1, 4).is_none());
        let png = encode_png(&sq, 4).unwrap();
        assert_eq!(decode(&png), (4, 4));
    }

    fn decode(png: &[u8]) -> (u32, u32) {
        assert_eq!(&png[..8], [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
        let mut r = png::Decoder::new(png).read_info().expect("png decodes");
        let mut buf = vec![0; r.output_buffer_size()];
        let info = r.next_frame(&mut buf).expect("frame");
        assert_eq!(info.color_type, png::ColorType::Rgba);
        (info.width, info.height)
    }

    // ---- read-only system tests: they look, they change nothing ----

    #[test]
    fn discovers_apps_read_only() {
        let raw = on_sta(apps_folder).expect("thread").expect("apps folder");
        let apps = WindowsAdapter.discover_apps().expect("discover");
        println!("apps folder items: {}, catalog: {}", raw.len(), apps.len());
        assert!(apps.len() > 5, "only {} apps", apps.len());
        let mut ids = HashSet::new();
        for a in &apps {
            assert!(app_id_shape(&a.app_id), "{}", a.app_id);
            assert!(!a.name.is_empty() && a.name.chars().count() <= MAX_NAME && a.name.trim() == a.name);
            assert!(ids.insert(a.app_id.clone()), "duplicate {}", a.launch);
        }
    }

    #[test]
    fn icons_read_only() {
        let apps = WindowsAdapter.discover_apps().expect("discover");
        let mut some = 0;
        for a in apps.iter().take(5) {
            if let Some(png) = WindowsAdapter.app_icon(a, 64) {
                assert_eq!(decode(&png), (64, 64), "{}", a.name);
                some += 1;
            }
        }
        assert!(some > 0, "no icon for the first 5 apps");
        let missing = AppEntry { app_id: "app_x".into(), name: "x".into(), launch: "No.Such.App_0000!App".into(), icon: "No.Such.App_0000!App".into() };
        assert!(WindowsAdapter.app_icon(&missing, 64).is_none());
        let bad = AppEntry { icon: "..\\x".into(), ..missing };
        assert!(WindowsAdapter.app_icon(&bad, 64).is_none());
    }

    #[test]
    fn network_status_read_only() {
        let n = WindowsAdapter.network_status();
        println!("{n:?}");
        assert!(n.prefix_len <= 32);
        if n.ok {
            let a = n.address.expect("address when ok");
            assert!(!a.is_link_local() && !a.is_unspecified());
            assert!(n.reason.is_none() && n.hint.is_none());
        } else {
            assert!(n.reason.is_some() && n.hint.is_some());
        }
    }

    #[test]
    fn folders_and_names_read_only() {
        let p = WindowsAdapter.pictures_dir().expect("pictures folder");
        assert!(p.is_absolute() && p.exists(), "{}", p.display());
        assert!(!WindowsAdapter.pc_name().is_empty());
        assert_eq!(WindowsAdapter.platform(), "windows");
        assert_eq!(WindowsAdapter.capabilities(), Capabilities::all());
    }
}
