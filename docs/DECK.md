# Lumora Deck: design and build contracts

Deck turns a phone or tablet on the home network into a button deck for the PC: a clock, calendar and weather beside a grid of tiles that launch apps, open websites, send hotkeys, control media, type text, lock the PC, show photos, and trigger Lumora features (save a clip, toggle the overlay, switch a lighting scene or power mode). The phone opens a web page that Lumora serves; nothing is installed on it.

It started life as a Node prototype called StreakDesk (`D:\Claude\streakdesk`). That prototype is the **behaviour reference**: when this file does not say how something should behave, do what the Node code does (`agent/*.js`), and port its tests (`test/*.test.js`). Product behaviour is in `docs/DECK_SPEC.md` (written for StreakDesk; read "StreakDesk" as "Lumora Deck", ignore its Node file layout in sections 11 and 13). The original code contracts are in `docs/DECK_NODE_CONTRACTS.md`; the WebSocket protocol and config shape there still hold, with the additions below.

## Why a separate process

Lumora normally runs **as administrator** (its sign-in task uses the highest privileges). Deck must not: a paired phone can type text, send hotkeys and launch apps, and none of that may happen with admin rights. So:

- All deck code that talks to phones or sends input runs in a **host process**: the same exe started as `lumora --deck-host ...`. It refuses to start if it is elevated (root on Unix).
- The Lumora app (the **supervisor**, `src/deck_sup.rs` in the main crate) starts the host, keeps it running while Deck is enabled, and talks to it over a loopback TCP connection (`deck/src/control.rs`).
  - Not elevated (or Linux/macOS): start the host as a normal child process.
  - Elevated on Windows: ask Explorer to start it (the desktop shell's `IShellDispatch2::ShellExecute`), so it gets the user's normal token. If that fails, Deck stays off with a clear status. Never fall back to starting it elevated.
- The supervisor listens on `127.0.0.1:<random port>`, makes a random 32-byte hex key, and starts the host with `--deck-host --control 127.0.0.1:<port> --key <hex>`. The host dials in and sends `Hello { proof, pid }`, where `proof` is HMAC-SHA256(key, "lumora-deck host") in hex; the key itself never goes on the wire. The supervisor accepts one connection, checks the proof in constant time, and drops anything else. Its first `Settings` carries the app's proof (role `app`), and the host obeys nothing before it.
- The host exits when the control connection closes. The supervisor restarts a host that dies (after 2 s, 5 s, 15 s, then every 60 s for as long as Deck is on; a host that ran for 60 s starts the schedule over).
- **The control channel is a privilege boundary.** The supervisor treats every line from the host as hostile: strict serde types, lines over 64 KB close the connection, and the only thing the host can ask for is a `LumoraCmd` from the fixed list. No paths, no command lines, nothing executed from host-supplied text. Scene names are looked up in Lumora's own scene list.
- Because the host is not elevated, Windows itself stops it from sending input to elevated windows. That is wanted.

Standalone mode (development and tests): `lumora --deck-host --standalone` runs the host with no supervisor. Environment switches:

| Variable | Meaning |
|---|---|
| `LUMORA_DECK_HOST` | Bind address (e.g. `127.0.0.1`). Skips the network trust check. |
| `LUMORA_DECK_PORT` | Port, default 7777. |
| `LUMORA_DECK_DATA` | One folder that replaces the data and cache folders (`data/`, `cache/` under it). |
| `LUMORA_DECK_PHOTOS` | Photo folder. |
| `LUMORA_DECK_DRY_RUN=1` | Actions are logged, not run (wraps the adapter in `DryRun`). Works in every mode. |
| `LUMORA_DECK_FAKE_LIVE=1` | `--standalone` only: the host invents slowly changing `live` readings once a second, and sound state for volume widgets about 8 times a second (volume changes apply to that invented state). Ignored when started with `--control`. |

`--pair` (standalone only) opens a pairing window at start and logs the PIN.

## Ground rules for everyone building this

- **Never touch the real desktop when testing.** No real key presses, typed text, media keys, volume changes, app launches, URL opens or screen locks. Tests use `FakeAdapter` and temp folders. Code that calls `SendInput`, `ShellExecute`, `LockWorkStation` or spawns `xdotool` etc. is tested only up to the point of building its arguments (pure functions). Never run the host without `LUMORA_DECK_DRY_RUN=1`.
- Rust 2021, no async runtime, no new dependencies beyond `deck/Cargo.toml` without asking the head developer. Threads and `std::sync` only.
- Never build a shell command string. `std::process::Command` with separate args; put `--` before any value that could start with a dash.
- The host must never panic on input from a phone or from disk. No `unwrap`/`expect` on anything derived from outside; a failed request closes that connection, not the process. Lock poisoning: `lock().unwrap_or_else(|p| p.into_inner())`.
- Comments say why, in plain English, `//!` module docs on every file (Lumora's style). No emojis, no `todo!`. A known shortcut gets `// shortcut: <the limit>, <when to upgrade>`.
- Tests live in the same file (`#[cfg(test)] mod tests`) and run with `cargo test` in `deck/`. They must not need the network, a display, or admin rights.
- Only edit the files your brief lists. No git commits.
- User-facing text: short, plain, one sentence. Lumora's rule is "no paragraphs".

## Files and owners

```
deck/
  Cargo.toml              head     dependencies (ask before adding)
  src/lib.rs              head     module list, HostOptions, HostDeps, host_main wiring
  src/errors.rs           DONE     ActionError { code, message, hint }, CODES
  src/adapter.rs          DONE     trait Adapter, AppEntry, Capabilities, MediaKey, NetworkStatus, DryRun, FakeAdapter
  src/services.rs         DONE     traits Catalog, PhotoIndex, WeatherSource + fakes
  src/control.rs          DONE     DeckSettings, LumoraCmd, Hello, ToHost, FromHost, HostStatus
  src/keys.rs             core     parse_hotkey / format_hotkey / the key vocabulary
  src/validate.rs         core     config types + validate_config
  src/store.rs            core     load / save / backup / revision, starter deck, durable replace
  src/auth.rs             core     pairing window, PIN, token hashes, device list, revoke
  src/actions.rs          core     run_action: config action -> adapter / Lumora command
  src/http.rs             core     listener, limits, request parsing, static files, /icons, /photos, upgrade
  src/ws.rs               core     WebSocket sessions and the phone protocol
  src/host.rs             core     run_host: ties it together, control client, network watch
  src/assets.rs           core     the embedded web client (include_bytes! table)
  src/apps.rs             services AppCatalog: impl Catalog over an Adapter + disk cache
  src/photos.rs           services Photos: impl PhotoIndex
  src/weather.rs          services OpenMeteo: impl WeatherSource (spawns curl)
  src/platform/windows.rs windows  WindowsAdapter: impl Adapter
  src/platform/unix.rs    unix     UnixAdapter: impl Adapter (Linux tools; macOS built-in tools)
  src/unix_tools.rs       unix     pure helpers for unix.rs (argv builders, .desktop parsing); compiled on every OS so tests run on Windows
  web/                    client   the phone web client (plain HTML/CSS/JS, no build step)
  web-test/               client   node --test for web/layout.js and web/logic.js
src/deck_sup.rs           lumora   supervisor (main crate): spawn, control server, Lumora commands, firewall
src/deck_unelevated.rs    lumora   Windows: start a process through Explorer (Unix stub)
src/ui/deck.rs            design   the Deck tab (Codex)
```

Each platform file exports `pub fn new_adapter() -> std::sync::Arc<dyn crate::adapter::Adapter>`.

## Module contracts (core)

```rust
// keys.rs  (port agent/keys.js; same vocabulary and spellings)
// The vocabulary is deck/keys.json ({ "modifiers": [...], "keys": [...] }), read with include_str!. The web client's test reads the same file.
pub fn modifiers() -> &'static [String];  pub fn key_names() -> &'static [String];
pub fn parse_hotkey(s: &str) -> Result<Vec<String>, String>;   // "Ctrl + Shift + M" -> ["ctrl","shift","m"]; Err = sentence fragment for the user
pub fn format_hotkey(keys: &[String]) -> String;               // -> "ctrl+shift+m"
pub fn is_key(name: &str) -> bool;                             // a non-modifier key in the vocabulary

// validate.rs  (port agent/validate.js)
pub struct Config { pub version: u32, pub revision: u64, pub clock: Clock, pub weather: WeatherCfg, pub photos: PhotosCfg, pub buttons: Vec<Button> }
pub struct Button { pub id: String, pub label: String, pub size: String, pub icon: Option<String>, pub action: Action }
pub enum Action { App{app_id}, Url{url}, Hotkey{keys, toggle, on_air}, Media{key}, Text{text}, Folder{children}, Photo, System{cmd}, Lumora{cmd: control::LumoraCmd} }
pub struct ConfigError(pub String);                            // a sentence fit to show the user
pub struct ValidateOpts<'a> { pub has_app: &'a dyn Fn(&str) -> bool, pub allow_missing_apps: bool, pub previous: Option<&'a Config>, pub lumora_scenes: Option<&'a [String]> }
pub fn validate_config(raw: &serde_json::Value, opts: &ValidateOpts) -> Result<Config, ConfigError>;  // normalized copy; unknown fields rejected; revision set to 0 (the store owns it)
pub fn find_button<'a>(buttons: &'a [Button], id: &str) -> Option<&'a Button>;   // searches folders too
// Config serializes (serde) to exactly the JSON shape in DECK_NODE_CONTRACTS.md "Config", camelCase field names
// (appId, onAir, intervalSec, showClock, showWeather, h24), plus the Lumora action below.

// store.rs  (port agent/store.js)
pub struct Store { .. }
impl Store {
    pub fn open(dir: &Path, validate: Box<dyn Fn(&serde_json::Value, bool /*allow_missing_apps*/, Option<&Config>) -> Result<Config, ConfigError> + Send + Sync>,
                starter: &dyn Fn() -> serde_json::Value) -> std::io::Result<Store>;   // live file, else backup (and report `recovered`), else starter at revision 1
    pub fn get(&self) -> std::sync::Arc<Config>;
    pub fn save(&self, raw: &serde_json::Value, expected_rev: u64) -> Result<SaveOutcome, ConfigError>;  // SaveOutcome::Saved(rev) | Stale(current_rev)
    pub fn recovered(&self) -> bool;
}
pub fn starter_config(apps: &[AppEntry]) -> serde_json::Value;   // media row, Lock, Photo mode, up to 8 common apps
pub fn replace_file(temp: &Path, dest: &Path) -> std::io::Result<()>;   // durable atomic replace, retries EPERM/EBUSY/EACCES briefly

// auth.rs  (port agent/auth.js)
pub struct Auth { .. }
impl Auth {
    pub fn open(dir: &Path) -> std::io::Result<Auth>;            // tokens.json: only sha256 hashes of tokens on disk
    pub fn open_pairing(&self) -> control::Pairing;              // 6 digits, 2 minutes, 5 tries per address and 20 in all, single use
    pub fn close_pairing(&self);
    pub fn pairing(&self) -> Option<control::Pairing>;
    pub fn pair(&self, ip: IpAddr, pin: &str, name: &str) -> Result<(String /*token*/, DeviceInfo), PairError>;  // PairError::Closed | BadPin{tries_left} | Failed
    pub fn verify(&self, token: &str) -> Option<DeviceInfo>;     // constant-time compare over every device
    pub fn devices(&self) -> Vec<DeviceInfo>;                    // id, name, paired_at, last_seen
    pub fn revoke(&self, id: &str) -> Result<bool, String>;      // Ok(false) = no such device; Err = cut off in memory, but the list could not be written
    pub fn touch(&self, id: &str);                               // last_seen, at most once a minute, best effort
}

// actions.rs
pub fn run_action(action: &Action, adapter: &dyn Adapter, catalog: &dyn Catalog, lumora: &dyn Fn(control::LumoraCmd) -> ActionResult) -> ActionResult;

// host.rs
pub struct Host { .. }                                           // a running host (tests drive it directly)
impl Host {
    pub fn start(opts: HostOptions, deps: HostDeps) -> Result<Host, String>;
    pub fn url(&self) -> Option<String>;
    pub fn auth(&self) -> &Auth;
    pub fn stop(self);
}
pub fn run_host(opts: HostOptions, deps: HostDeps) -> i32;       // start, block until told to stop or the control connection closes; exit code

// assets.rs
pub fn asset(path: &str) -> Option<(&'static [u8], &'static str /*content type*/)>;   // "/" -> index.html
```

## Server rules (http.rs, ws.rs, host.rs)

Port `agent/server.js` including the fixes from its two reviews. The rules, all tested:

- Bind only to the address the adapter's `network_status()` returns (or `opts.bind`). Re-check the network every 30 s; if it stops being OK or the address changes, stop listening, drop every connection, and report `blocked` with the reason. Start again when it is OK.
- Accept loop with hard limits: 64 open connections, 10 s to send the request head, 8 KB of headers, GET and HEAD only, no request bodies. One thread per connection is fine.
- Every request: the peer must be loopback or inside the bound interface's IPv4 subnet (403); `Host` must equal `<address>:<port>` exactly (421). WebSocket upgrade: path exactly `/ws` (404), `Origin` must equal `http://<address>:<port>` exactly (403). Compare strings; never parse a hostile request target in a way that can fail the process.
- Every response carries: `Content-Security-Policy: default-src 'self'; img-src 'self' blob:; connect-src 'self'; style-src 'self'; script-src 'self'; frame-ancestors 'none'`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`. Web files: `Cache-Control: no-cache`.
- `GET /icons/<appId>.png` and `GET /photos/<id>`: need `Authorization: Bearer <token>` (401 without; 404 unknown); `Cache-Control: private, max-age=86400` and `Vary: Authorization`. Ids must match `^app_[0-9a-f]{24}$` and `^[0-9a-f]{32}$`. Tokens in query strings are ignored. Static files come only from the embedded table, so there is no path to traverse.
- WebSocket: frames up to 1 MB, JSON text only. Before login only `hello` and `pair` are accepted; anything else closes the socket. At most 8 sockets waiting to log in, at most 4 per IP, 10 s to log in. Ping every 30 s; a peer that misses one is dropped. Outgoing pushes must reach a phone within about 100 ms without a busy loop.
- **Presses**: `{t:'press', req, id, rev}` runs only if `rev` equals the current revision; otherwise reply `stale` then `config`, and run nothing. The action comes from the host's own config, looked up by id; the phone never sends an action. One action runs at a time on the whole host; a press that has waited more than 3 s to start is answered `timeout` ("The PC was busy, so nothing was sent.") and dropped; an action gets 5 s. At most 10 presses queued per device. `folder` and `photo` buttons answer `failed` (they are client-side).
- **Revoke** cuts the device off at once: its sockets get close code 4003 and no further message from them is handled, and its queued presses do not run.
- `saveConfig` with a stale `rev` answers `stale` then pushes `config`. A good save answers `saved` and pushes `config` to every device. Never log a raw id or string a phone sent; log the button's own id.
- Nothing a phone sends may crash or hang the host. A handler error answers `{t:'error', error:'failed'}`.
- `HostStatus` goes to the supervisor on every change (state, url, pairing, devices with `online`). While a pairing window is open, send it once a second so the countdown is right.

Protocol additions for Lumora:

- New action in the config: `{ "type": "lumora", "cmd": "<one of LumoraCmd::NAMES>" }`, with `"scene": "<name, 1..40 chars>"` when and only when `cmd` is `"scene"`.
- New push from host to phones, sent after `capabilities` and whenever it changes: `{ t:'lumora', cmds:[...], scenes:[...] }` (what the supervisor last sent; both empty in standalone mode).
- Pressing a Lumora tile sends `FromHost::Run` to the supervisor and waits up to 5 s for `ToHost::Ran`. No supervisor, or the command is not in `cmds`: `unavailable`, "Lumora is not running this feature on this PC."
- `ready` carries `pc: { name, platform }` as before, plus `app: "lumora"`.

## Module contracts (services and platforms)

- `apps.rs`: `AppCatalog::new(adapter: Arc<dyn Adapter>, cache_dir: PathBuf)`. Port `agent/apps.js`: 10 minute cache in memory and `catalog.json`, icons at `icons/<appId>-<size>.png`, a 10 minute "miss" memory for icons that fail, and one extraction at a time per (app, size) even when several phones ask at once. Icon bytes are only accepted if they start with the PNG signature and are under 512 KB.
- `photos.rs`: `Photos::new(dir: PathBuf, secret: [u8; 32])`. Port `agent/photos.js`: extensions jpg jpeg png webp gif avif (+ heic on request), sub-folders to depth 4, at most 5000 files, rescan at most every 30 s, symlinks not followed, and `open` re-checks that the canonical path is inside the canonical folder at call time.
- `weather.rs`: `OpenMeteo::new(cache_dir: PathBuf)`. Port `agent/weather.js` (same output JSON, see "Weather" in DECK_NODE_CONTRACTS.md), but fetch by spawning `curl` (on Windows the one in System32, by absolute path, no window): `curl --silent --fail --max-time 8 --proto =https --get --data-urlencode name=<city> ... <fixed https URL>`. The city is only ever the value of a `--data-urlencode name=` argument. Parsing is a pure function with tests; the spawn is behind a small function a test can replace.
- `platform/windows.rs`: port `agent/platform/windows.js` + `helper.ps1` to direct Win32/COM calls. Apps: enumerate `shell:AppsFolder` (name + parsing name; this covers Start Menu shortcuts and Store apps), filter the same junk the PowerShell helper filters, launch with `ShellExecuteExW` on `shell:AppsFolder\<parsing name>`. Icons: `IShellItemImageFactory` -> PNG. Keys: `SendInput` with virtual keys (the VK table from windows.js, extended-key flags included) and Unicode packets for text. Media and volume: virtual media keys. Lock: `LockWorkStation`. URL: re-check http(s), then `ShellExecuteW`. Network: the default-route IPv4 interface, OK only when Windows calls its network Private or Domain; the reason/hint sentences from windows.js. Pure, tested parts: the VK table and key-sequence builder, the junk-name filter, app id hashing, the prefix-length maths.
- `platform/unix.rs`: port `agent/platform/linux.js` (argv tools only: `gio launch`, `xdg-open`, `playerctl`/`busctl`, `wpctl`/`pactl`, `xdotool` on X11, `ydotool` on Wayland, `loginctl`; `.desktop` discovery and icon lookup; capability detection with reasons and hints). macOS: see the macOS (2026-12-05) section. Pure, tested parts as in `test/linux.test.js`.

## Supervisor contract (main crate, `src/deck_sup.rs`)

```rust
pub fn spawn(shared: crate::shared::Handle, ctx: egui::Context);      // start the supervisor thread; reads cfg.deck
pub fn apply(settings: lumora_deck::control::DeckSettings);           // called by Shared::update when cfg.deck changed
pub fn status() -> DeckStatus;                                        // cheap snapshot for the UI, any thread
pub fn open_pairing();  pub fn close_pairing();  pub fn revoke(id: &str);
pub struct DeckStatus { pub host: Option<lumora_deck::control::HostStatus>, pub error: Option<String>, pub firewall: Firewall }
pub enum Firewall { Unknown, Allowed, NeedsRule { command: String } }
```

- `Config` gains `deck: DeckSettings` (serde default: off, port 7777).
- Lumora commands run through the existing entry points: `clips::save_clip()`, `clips::toggle_record()`, the overlay toggle the tray uses, `audio::send(ToggleMicMute)`, `power::set(mode)`, and `cfg.apply_scene(name)` through `Shared::update` + `save_now()`. `cmds` sent to the host follow `platform::caps()`.
- Firewall (Windows): when Deck is turned on and Lumora is elevated, add one inbound rule for this exe, TCP, the deck port, Private profile, local subnet only, named "Lumora Deck" (netsh by absolute System32 path, like `autostart.rs`); remove it when Deck is turned off. Not elevated: `NeedsRule` with the command for the user to run.
- Deck data lives under the user's config folder (`dirs::config_dir()/Lumora/deck`), cache under `dirs::cache_dir()/Lumora/deck`.

## Design review (Codex Sol, 2026-12-05)

Taken. These override anything above that disagrees.

- Network: only a Private network is trusted (Domain and Public are blocked). `prefix_len == 0` means unknown and is blocked. A change of interface, address, prefix or trust closes the listener, every socket and the pairing window, drops queued presses, then rebinds.
- Admission starts at TCP accept: connection and per-IP caps count sockets that have not finished their head or login; the 10 s head deadline is absolute; one request per socket; duplicate Host, Origin, Authorization, Upgrade or Sec-WebSocket-Key headers and bodies on GET are rejected; frames and whole messages are capped at 1 MB; a peer that ignores close is force-closed after 2 s.
- Presses are rechecked right before dispatch (still paired, same revision, not past the 3 s wait). Global queue cap 32. A timed-out action is never replayed. A Lumora command reply means submitted, not completed.
- A socket read never holds up pushes to that socket; slow consumers are dropped; slow work stays off the socket thread.
- Control channel: line buffer capped at `MAX_LINE` before allocating; 5 s absolute deadline for connect + Hello; the supervisor accepts one host at a time; a bad line drops the connection. The supervisor shows `HostStatus.url` only if it parses as `http://<ipv4>:<port>`, and looks scenes up in its own list (name at most 40 chars).
- Launch (wave 2): `--deck-host` is matched before any normal startup. The elevation check fails closed (query fails = elevated = refuse). No suitable unelevated Explorer shell in this session = Deck stays off with a plain reason; never a fallback to an elevated host. Launches never request elevation.
- Firewall rule (wave 2): program = the host exe, TCP, the deck port, Private profile, remote = local subnet, edge traversal off, name "Lumora Deck". Reconciled when Deck is turned on, off, or the port changes; turning Deck off stops the listener even if the rule cannot be removed, and says so.
- Weather: `curl --disable` first, `--proto =https`, no redirects, output capped at 256 KB, one fetch per (city, units) at a time.

Not taken, with the reason.

- Named pipe with a DACL instead of loopback TCP + key. A process running as the same desktop user could read the key and pose as the host, but all it gains is the fixed `LumoraCmd` list, which that user can already trigger by hotkey. shortcut: same-user impersonation is possible; upgrade to a named pipe if the command list ever grows past what hotkeys can do.
- Dropping save-replay and toggle-record. They write under user folders while elevated, exactly as the existing hotkeys do; Deck adds no new way to redirect those paths.
- HTTPS. Plain HTTP stays, as an explicit trusted-home-network mode (see DECK_SPEC.md threat model). Someone on the same network who can intercept traffic could take over a paired device's rights. Plain HTTP also leaves open: (a) the phone opens the Deck home-screen icon on another network where some device has the same address and port, and that device's page can read the stored token; (b) another local user binds the deck's address and port while the host is not listening and gets the token the same way.
- `PhotoIndex::open` returning an open handle. Swapping the file needs a same-user local process, which can read the file anyway.
- One writer per data folder across overlapping launches. The supervisor runs one host; a standalone host next to it is a development mistake, not a product state.

## Code review (Codex Sol, 2026-12-05)

Fixed after the review; the details are in the tests next to each change.

- Host: a logged-in phone keeps counting against the 64-connection cap; the login and close deadlines are enforced by a watchdog, not by read(); a network change closes every phone connection; a port still held by the previous host is retried for 3 s; a stuck action answers queued presses as busy and makes the host exit 30 s after its timeout (the app restarts it); one weather fetch at a time; config pushes go out in revision order.
- Supervisor: the host can queue at most 32 messages; nothing queued runs after shutdown or a dropped connection; Settings is written before the UI can reach a new host; the copyable firewall command is PowerShell-only and quoted for it.
- Dry run (`LUMORA_DECK_DRY_RUN`) also covers Lumora commands.

Left as is: a photo download already in progress finishes after its device is removed; a device removal that cannot be written to disk is logged, not shown in the Deck tab; Linux trusts any private address on the default-route interface (no network-profile check).

## Live readings and Lumora control (added 2026-12-05)

The deck is Lumora's remote: tiles run Lumora features, show what Lumora is
doing, and a stats panel shows the PC's readings. Everything still crosses the
same privilege boundary, in the same two shapes: a fixed command from the
phone side, display data from the app side.

**New commands** (`LumoraCmd`, `control.rs`): `toggle-replay` (replay buffer
off -> always, anything else -> off), `brightness-up`, `brightness-down` (to the
next round ten above or below, inside Lumora's own 5..100% range, so 37% goes
to 40% or 30%; refused in per-zone lighting, where brightness does nothing), `next-effect` (next entry of
`EffectKind::ALL`, wrapping). No command takes a number, a colour or text: a
tile cannot set an arbitrary value. `available()` in the supervisor: replay
needs `caps.clips`, the lighting three are always there.

**`ToHost::Live { live }`** (`control::Live`): readings (cpu, cpuTemp, gpu,
gpuTemp, ram, fps) and state (recording, replay, micMuted, overlay, power,
scene, brightness, effect).

- Supervisor: sends one about once a second, only while `HostStatus.devices`
  has a device online. It owns its own `LiveSensors` (FPS trace session
  "Deck", stopped with the other traces at exit), started when the first
  device comes online and stopped when the last one leaves or Deck is turned
  off. Readings come from that sampler; state from `clips::status()`, the
  audio snapshot, `power::current()` and the config. Gathering it must never
  block the supervisor loop on a driver call.
- Host: runs `Live::clamped()`, keeps the latest with the time it arrived,
  and pushes `{ "t": "live", ...fields }` (the struct's own camelCase fields,
  flattened) to every logged-in phone. A phone that logs in gets the latest
  if it is under 5 seconds old. Nothing in it is used for a decision.
- Standalone development: `LUMORA_DECK_FAKE_LIVE=1` makes the host invent
  slowly changing readings itself. Ignored when the app started the host.
- Phone: keeps `S.live` with its arrival time. No `live` for 5 seconds means
  stale: the panel dims and tiles drop their live state. The 1 Hz updates
  change the panel in place; only a change of state (or the first arrival)
  re-renders the deck.

**Stats panel** (per-device setting "PC stats", on by default; shown once a
`live` has arrived): tablet landscape splits the weather column (weather on
top, stats below); tablet portrait shows four panels across; phone landscape
puts clock and stats side by side above the weather; the phone portrait strip
shows one reading (FPS, else GPU temperature, else CPU load) in place of the
date. DOM (classes are the contract between script and stylesheet):

```
div.st[.stale]  role=img, aria-label spells the readings out
  div.st-row[data-k=cpu|gpu|ram][data-level=ok|warm|hot]   one per reading that exists
    span.st-k   "CPU"
    span.st-v   "23%"
    span.st-t   "61°"      (cpu and gpu only, when known)
    span.st-bar > i        i.style.transform = scaleX(0.23)
  div.st-fps               only while fps is known
    strong "144"  span "FPS"
span.s-st                  the strip's single reading
```

`data-level` comes from the temperature (cpu, gpu: warm from 70, hot from 85)
or, for ram, from the load (warm from 80, hot from 92).

**Tile state** from `live` (dropped while stale): `toggle-record` gets `.air`
and the Live label while recording; `toggle-mic` gets `.muted` while the mic
is muted; `toggle-overlay`, `toggle-replay`, the `power-*` tile of the current
mode and the `scene` tile of the active scene get `.on`.

### Review of this section (Codex Sol, 2026-12-05)

Taken:
- At most one config-changing Deck command per 200 ms in the supervisor, and
  no save for a press that changes nothing.
- The new value is worked out inside the same config lock that applies it.
- A `Live` write never happens while the supervisor's `Core` lock is held.
- The sampler stops as soon as the feed gate closes; readings older than 5
  seconds are sent as missing.
- A revoked phone gets no further `live`; the slot is dropped on close.
- Phone: monotonic freshness clock, readings dropped on disconnect, focus kept
  on the same tile across a re-render, `aria-pressed` only when the state is
  known, staleness in the panel's accessible name.
- Tests for the offline transition and the freshness rule.

Not taken:
- Lumora saves its settings under `%APPDATA%` with its own (possibly
  elevated) token. That is how Lumora has always saved, for every setting; the
  deck only adds another trigger. Changing where an elevated Lumora writes is
  its own piece of work.
- A dedicated writer thread with queues for the control connection.
- Tearing down the FPS trace independently of a stuck driver call (the main
  window's sampler has the same shape).
- `mic_muted` is always unknown for now: Lumora only tracks the mic while its
  Audio tab is open.

## Discord (added 2026-12-05)

No Discord API. Discord's local RPC needs voice scopes that only approved
partners get, so the deck drives Discord's own global keybinds instead. The
hotkey form has two presets (`DISCORD` in `logic.js`): "Mute mic" sends F13 and
"Deafen" sends F14, as toggle tiles. The user records the key once in Discord
(Settings, Keybinds, Record Keybind, tap the tile). The tile's on / off state is
the assumed one every toggle tile has: it can drift if Discord is muted another
way. Push to talk is not possible: a tile taps a key, it cannot hold one.

## Supervisor fixes after the audit (2026-12-05)

- Firewall, Lumora not elevated: the supervisor first runs `netsh advfirewall firewall show rule name="Lumora Deck" verbose` (no admin needed) and reports `Allowed` only when one rule block has `TCP`, the deck port as its exact local port, and after them (netsh prints Program after the ports, Rule Name and Description before them) this exe; the same path only in the name or description does not count; otherwise `NeedsRule` as before. Only values are matched, because netsh's labels are translated; for the same reason a disabled, outbound or block rule with that exe, TCP and port is not told apart (known limit).
- The Deck tab shows the supervisor's error while Deck is off too (e.g. the firewall rule could not be removed).
- Restarts never give up: 2 s, 5 s, 15 s, then every 60 s while Deck is on (Explorer may not be ready at sign-in).
- Hello: each accepted control connection gets 300 ms of its own to send its Hello, inside the 5 s overall deadline, so a local process that connects and stays silent can't starve the real host. shortcut: many silent connections can still use up the 5 s; upgrade to a named pipe (see "Not taken") if that matters.
- Key: a plain child (not elevated, and Linux/macOS) gets the key in its environment, `LUMORA_DECK_KEY`, not on its command line. Only the Explorer launch (elevated Lumora) still passes `--key <hex>`, since Explorer can't pass an environment. The host uses an explicit `--key` when given (so a stale variable inherited from Explorer cannot override the fresh key) and reads `LUMORA_DECK_KEY` only otherwise; it removes the variable from its environment at start.
- Scene names are offered and looked up by UTF-16 length (at most 40), the same measure the host validates.
- A host that sends a `blocked` status with a reason and then exits (a start error): the supervisor keeps that reason as its error instead of "Deck stopped unexpectedly.", and still retries on the schedule above. Only the host's start-failure reason ("Deck could not start. ...") is kept; a host blocked by the network or port that then crashes shows the generic reason. While no host is running the Devices card says "Deck is not running." instead of "No devices yet.".
- The live feed reads the power mode once per staleness window (a second before the last reading is 5 s old), not every second.

## Review of the audit fixes (Codex Sol, 2026-12-05)

Taken: the firewall check without admin needs one rule block with this exe,
TCP and the exact local port; a host that has not finished its handshake in
30 s (raised from 15 s when it was extended to cover the whole start) exits by itself (code 4), so endless retries cannot pile up stuck
processes; the broken-config archive is written atomically and a failed
archive stops the start instead of replacing the live file; `--key` wins over
the environment; the 20th bad PIN of a window answers `pairing-closed`; on a
failed start the host half-closes and drains for up to 1 s so the blocked
status is not lost to a reset; the hold ring shows under reduced motion.

Not taken: one LAN host using several addresses can still spend the shared 20
tries and close a pairing window (the hard cap on guesses is the point; open a
new window); a silent control connection accepted in the last 300 ms of the
5 s Hello wait can still cost that start (the next retry follows); a power
reading can be up to 4 s old right after a phone reconnects; a disabled,
outbound or block firewall rule with the right exe, TCP and port still reads
as Allowed without admin (netsh words for those are translated).

Control handshake (2026-12-05): the host used to send the key in its Hello and obey
whoever answered. The supervisor frees the port after 5 s, so a slow host could hand
the key to another local user who had bound it since, and be told to open pairing
(the PIN comes back in the status). Now both sides prove the key with an HMAC, the host
first, and the host exits unless the first Settings carries the app's proof (no nonce:
the key is fresh per launch). When the Hello wait times out the supervisor kills the
plain child it started; the Explorer launch has no handle and relies on the host's 30 s
start watchdog.

## Second audit round and its review (2026-12-05)

Fixed: the two-way control proof (above); one id per editor session so a
retried Add cannot make two buttons, and a retried new folder keeps children
another phone added; after a `stale` reply Save and Delete wait for the newer
config; photo mode keeps 4 blobs and runs one advance at a time; weather retry
is per city; the start watchdog exits with no I/O, covers the whole start
(30 s) and stays armed through a failed start; the first-run app scan is
limited to 10 s (after that the starter deck has no app tiles); every broken
config is archived (`config.broken.json`, `.1` to `.4`) and a failed archive
stops the start; `tries_left` is the smaller of the per-address and shared
counts; disk icons are refreshed after 7 days; the firewall check needs the
exe path after the TCP and port values; the Devices card says "Deck is not
running." without a host.

Not taken (Codex Sol): signing or encrypting every control message after the
handshake (needs an attacker already relaying the loopback connection; no
route to that position was found); keeping a weather backoff per city when a
second city also fails.

## Decks per device (added 2026-12-05)

The shared config keeps its top-level `buttons` (the "Main" deck) and has
`decks`: at most 8 objects `{ id, name, buttons }`. Deck ids follow the button
id rule with `d_` for `b_`; names are 1 to 24 UTF-16 units; button ids are
unique over the whole config and the 200-button limit is the total. The host
always emits `decks` (possibly empty); a stored config without it loads. A
press finds its button in any deck (`Config::find_button`).

Which deck a device shows is that device's own local setting (`P.deck`, ''
for Main): the host keeps no device-to-deck mapping and there is no new
message. A device whose deck was deleted falls back to Main. Decks are made,
renamed and deleted from the Settings sheet and saved like any config edit.


## One-click setup (2026-12-05)

Windows only (`src/deck_setup.rs`, Status card in `src/ui/deck.rs`). When Deck is
on and the firewall rule is missing (`Firewall::NeedsRule`) or the host is blocked
because Windows calls the network Public, the Status card shows "Deck needs
one-time setup.", one muted line naming only what is needed, a "Set up Deck"
button and a low-emphasis "Show the command" link (today's netsh command with
Copy, and the manual Settings steps with `>` for the arrows the font lacks).

- One click, one process: Windows PowerShell by absolute System32 path,
  `-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "<script>"`. The
  script is built only from the System32 netsh path, the rule
  `firewall_add_args` makes (delete, then add; exit 2 if the add fails) and an
  interface index: `Get-NetConnectionProfile -InterfaceIndex <n> | Where-Object
  NetworkCategory -eq 'Public' | Set-NetConnectionProfile -NetworkCategory
  Private`. Every value is a PowerShell single-quoted literal (`ps_quote`); a
  script holding a `"` is refused. No interface name, SSID or other outside
  text goes in.
- Not elevated: one UAC prompt (`ShellExecuteExW` "runas", hidden, waited on,
  exit code read). Cancelled: "Setup was cancelled." and the button stays. Any
  other failure: one sentence, the manual command stays available. Elevated
  (installed, Start with Windows): the rule is already added, so only the
  network part runs, directly, without a prompt.
- Interface: `GetBestInterface(8.8.8.8)`, the same call the host's
  `default_route` uses, so it is the network Deck serves on. Only its Public
  profiles change; Domain and Private are never touched, no other firewall
  profile is enabled and the rule keeps profile=private, remoteip=localsubnet,
  this exe and the port.
- Runs on a short-lived thread ("Setting up..." with the button disabled), then
  `deck_sup::recheck()` re-reads the firewall and restarts a blocked host so it
  checks the network at once instead of within 30 s.
- Only the Deck tab's button calls `deck_setup::start`; no control-channel
  message (`FromHost::Status`, `FromHost::Run`) can reach it or `recheck`.
  shortcut: the Public block is recognised by the host's reason sentence (no
  reason code in `HostStatus`); a host that lies can only make the button
  appear, and the script still changes nothing unless the profile is Public.

Review (Codex Sol): fixed six findings. The elevated script pins
`$env:PSModulePath` to `$PSHOME\Modules` and calls the NetConnection cmdlets
module-qualified, so no module from the user-writable folder can load elevated;
`run_elevated` waits at most two minutes for the setup helper (WAIT_TIMEOUT or
a failed GetExitCodeProcess shows "Setup did not finish..."; the already
elevated path has no limit yet); a cancelled UAC prompt or a helper that never
started no longer triggers a recheck, and the outcome message stays in the
Deck tab while the host shows Starting; a port still being edited is committed
before the click starts the setup, so the rule names the saved port; netsh
output is decoded from the OEM code page, so an install path like
C:\Users\José\... is matched and the button goes away; the tests now assert the
Public-only filter directly. Not taken: the setup looks up the default-route
interface again at click time, so a VPN that takes over the route within the
host's 30 s sample, or a Wi-Fi switch while the UAC prompt is open, can get its
Public profile marked Private (the card says home network only; upgrade by
carrying the profile name through elevation); the tab row can overflow at 200%
zoom in a 420-point window.

Field finding (2026-12-05, first real run): the rule the script added in the same second as
the Public to Private switch was stored but never enforced; netsh could neither see nor delete
it, and every later add of the same rule failed with 0x6 or 0x8032000a while it existed.
Removing the rules with Remove-NetFirewallRule cleared it. The script now adds the rule before
the network change, removes old rules with NetSecurity\Remove-NetFirewallRule, and retries a
failed add once after 2 s. The cause is inferred from the firewall log, not reproduced. An
elevated Lumora still adds its rule with netsh delete/add only.


## Linux setup (2026-12-05)

The same card and button on Linux (`deck_sup::linux_*`, `deck_setup::run`). Not yet run on a
real Linux machine: only the pure logic is tested (on Windows) and the Linux build is
type-checked.

- Detection, without root, on the supervisor thread (5 s limit per probe). Tools are looked up
  only in /usr/bin, /usr/sbin, /bin, /sbin, never $PATH. firewalld: `firewall-cmd --state`
  prints `running`, then `firewall-cmd --query-port=<port>/tcp` exit 0 means allowed. Else
  ufw: /etc/ufw/ufw.conf has `ENABLED=yes` (shell syntax: no spaces around `=`, last line
  wins). ufw's rules need root to read, so it counts as allowed when the config's
  `deck_firewall_port` equals the Deck port. Neither (or macOS): nothing is shown.
- The button: one polkit prompt, `pkexec <sh> -c '<script>'`, the script built only from the
  tool's absolute path and the port. firewalld: `--permanent --add-port=N/tcp` and
  `--add-port=N/tcp`. ufw: `allow from <range> to any port N proto tcp` for 10.0.0.0/8,
  172.16.0.0/12 and 192.168.0.0/16. Two minutes, then the child is killed. Exit 0: done (ufw
  also saves `deck_firewall_port`), then `recheck`. 126 (dialog dismissed): "Setup was
  cancelled.". 127, no pkexec, a timeout or anything else: "Setup did not finish...". A root
  Lumora runs nothing. "Show the command" gives the same commands with `sudo`, under "In a
  terminal:".
- shortcut: the remembered ufw port. If the ufw rules are deleted by hand the button does not
  come back; `sudo ufw status` shows them.
- Not handled: systems with only iptables/nftables rules (nothing is shown); firewalld opens the
  port to every source (upgrade: a rich rule with the home ranges); firewalld zones other than
  the default one.

Review (Codex Sol): `deck_setup::start` refuses a port below 1024 (the tab's own minimum) with
"Setup did not finish..." and runs nothing; the Windows script removes only the 'Lumora Deck'
rules whose program is this exe (Get-NetFirewallRule | Where-Object on
Get-NetFirewallApplicationFilter), so another Lumora copy keeps its rule; an elevated Lumora
leaves a matching rule alone instead of deleting and re-adding it on every check, so the
recheck right after setup adds nothing in the second after the profile switch; the port field
and the Deck toggle are disabled while the setup runs; Linux runs no probes while Deck is off,
and a firewalld `--query-port` that could not run or timed out shows nothing (Unknown) instead
of the button, while an answer of no still shows it; `ENABLED=yes # comment` in ufw.conf counts
as on; pkexec 126 and 127 mean the helper never ran, so they keep their messages but skip the
recheck; the wording test asserts the exact text per platform, so the non-Windows rule text
cannot say Windows Firewall; no dead-code or unused-import warnings on the Windows or Linux
builds. Not taken: rules for an old port are left in place when the port changes or Deck is
turned off (remove with `sudo ufw status numbered` / `firewall-cmd --permanent --remove-port`);
a root helper that hangs past the 120 s limit may still finish later; probes run on the
supervisor thread (up to 5 s each, only on start, port change and after setup); a firewalld zone
that allows the port through a service still shows the button; after running the ufw commands
by hand the button stays until it is clicked once.

## macOS (2026-12-05)

The host now runs on macOS through `platform/unix.rs` using only tools that ship
with macOS, each by absolute path and never through a shell: `/usr/bin/open`
(apps, links), `/usr/bin/osascript` (hotkeys, typing, volume, lock),
`/usr/bin/plutil` + `/usr/bin/sips` (app icons), `/sbin/route` (default route).

What works: app discovery (`.app` bundles one level deep in /Applications,
/Applications/Utilities, /System/Applications, /System/Applications/Utilities and
~/Applications; launched with `open -a <bundle path>`), app icons from the
bundle's CFBundleIconFile, opening http(s) links, hotkeys through System Events
`key code` with Cmd/Control/Option/Shift (Win maps to Cmd, Alt to Option; F1-F20
including the Discord F13/F14 presets), typing text (passed to osascript as an
argument, never put into the script), volume up/down in 5% steps and mute, and
lock (Control-Command-Q). The Lumora tiles for lighting work; clips, power,
overlay and mic are Windows features.

Play/pause, next and previous (added 2026-12-07) post the keyboard's media keys
(NX system-defined events) through osascript's JavaScript bridge; they need the
same Accessibility permission and fail with its hint when it is missing.

What does not work yet: F21-F24, Print Screen, Pause and Insert; the firewall check (reports
unknown, and "Set up Deck" has no macOS step).

Permissions the user must grant: Accessibility for Lumora (System Settings >
Privacy & Security > Accessibility) for hotkeys, typing and lock, and, when macOS
asks, permission for Lumora to control "System Events" (Automation). If the macOS
firewall is on, macOS asks once whether Lumora may accept incoming connections.

This code was written and checked on Windows only (pure tests plus
`cargo check --target aarch64-apple-darwin` on the deck crate). It has never run
on a Mac. Test it first with `LUMORA_DECK_DRY_RUN=1`: without it tiles press real
keys, type real text and lock the screen.


Review (Codex Sol), macOS: launch and icon lookup share one resolver that
canonicalizes the bundle and accepts only a `.app` folder below an approved root
(/Applications, /System/Applications, the Cryptexes path Safari resolves to,
~/Applications), with Info.plist and the .icns required to be regular files
inside the bundle; `open` and every `osascript` run are killed after 4 s and
report a timeout (a long text typed slowly is cut off partway); text with any
non-ASCII character is refused before anything runs; error -1743 points to the
Automation setting, the other permission errors to Accessibility; Insert is
refused (key code 114 is Help); discovery filters `*.app` names before the
5000-entry cap; the key map is tested against a fixed table and one app id is
pinned. Not taken: the icon PNG has a predictable name in the per-user temp
folder; no limit on simultaneous icon conversions; apps with only an
asset-catalog icon get the fallback icon; the editor still offers Play/pause,
Next, Previous and F21-F24, which fail on a Mac when pressed.

## Volume widget (added 2026-12-07)

A tile that shows and changes the PC's sound: the output device, the
microphone, or a small mixer with the apps playing sound. It is the first
**widget** action: a tile the phone draws itself, with live data, instead of a
button the host runs. The look follows the audiocn.dev Fader, Level Meter and
Channel Toggle (MIT; ideas only, no code copied), drawn in the deck's own
style with the media cyan `#7cdef0`.

**Config.** `action: { "type": "widget", "widget": "volume", "target": "output" | "mic" | "mixer" }`.
In `validate.rs` this is `Action::Widget { widget: Widget }` with `Widget` an
enum tagged by `"widget"`, so a later widget is one more variant and one more
match arm in validation; no other field is accepted. Stored configs without
the new type load as before. An older Lumora rejects a config that has a
volume tile (unknown action type). The tile keeps `label` and `size`; `icon`
is not offered by the editor and is ignored. A `press` on a widget answers
`ok:false, code:'failed'`, as `folder` and `photo` do.

**What each size draws** (`web/vol.js`, kind from `logic.volKind` on the
placed span, so a 2x2 clamped to 2x1 draws as 2x1):

| Size | Output or mic | Mixer |
|---|---|---|
| 1x1 | A mute key: icon, value, and a 270-degree level ring. Tap toggles mute. | Same, for the output. |
| 2x1 | Name, value, mute key and a horizontal fader. | Same, for the output. |
| 1x2 | Name, value, a vertical fader and the mute key below it. | Same, for the output. |
| 2x2 | Device name, big value, mute key and a tall fader with a level meter (no meter for the mic). | A master strip plus the busiest app strips: value, fader with meter, mute, name. As many strips as fit (about 64 px each, at most 5). |

**Touch and keys.** Outside edit mode a tile bigger than 1x1 is a `div.tile.vg`
(`role=group`), not a button: its controls take the input, and the deck's
press, hold and swipe code skips it (`.tile:not(.vg)`). A fader:

- Uses pointer events with pointer capture. The whole grid cell is the hit
  area; the drawn track is only a guide.
- Is relative: the value moves with the finger from where it was, so a touch
  never makes it jump.
- Has an axis lock (`logic.dragIntent`): it starts only after 8 px of movement
  mostly along the fader. A movement mostly across lets go, so a page swipe
  that starts on a fader still turns the page and changes nothing.
- Is `role=slider` with `aria-valuenow`, `aria-valuetext` and
  `aria-orientation`. Arrow keys move it 2, Page Up and Page Down 10, Home and
  End go to 0 and 100.
- A mute key is a button with `aria-pressed`. In edit mode every control is
  inert and `aria-hidden`, the tile is a button again, and tapping it opens
  the editor.

**Sending and showing.** Changes are optimistic: the phone shows its own value
at once. While a finger drags, at most one `set` leaves every 100 ms
(`VOL_SEND_MS`), and the last value is always sent on release. The phone
keeps showing its own value (`logic.volHold`):

- while the finger is down;
- while a change is queued or unanswered;
- for up to 700 ms after the answer, until the PC's next report carries it;
- never longer than 4 s after the last change.

So the value does not jump back during a drag or just after release. A
refused or lost change lets the PC's value show again. It says why in a toast
at most once every 3 s per control, and a `stale` answer shows no toast. A
deck rebuild asked for during a drag waits until the finger lifts. Focus on a
fader or mute key survives rebuilds.

**Meters.** `peak` is a linear percent of full scale, drawn on a dB scale from
-48 to 0 dBFS. Zones: green below -20 dBFS, amber to -9, red above. The
highest reading is held for 1200 ms, then falls at full scale per second. The
output's meter is the loudest app's peak. Windows and macOS have meters; Linux
(pactl) has none, so there `peak` is absent and no meter is drawn. The mic has
no meter.

**Unavailable states** (the tile is striped and dimmed with the alert badge,
like other unavailable tiles; bigger tiles say why, a 1x1 says why on tap):

- "No sound data from the PC yet.": no `audio` for 5 s, or offline.
- "No microphone found on the PC." and "No speakers or headphones found on
  the PC.": the device is missing.
- In the mixer, without per-app control, only the master strip shows, with
  the reason as a note:
  - "Per-app volume isn't available on this PC." when `caps.audio_per_app`
    is false, for example Linux without pactl;
  - on macOS, the System Settings path for Screen & System Audio Recording,
    until that permission is granted.
- "No apps are playing sound." when there are none.
- An app that went away loses its strip. A change for it answers
  "That app isn't playing sound any more."

**Protocol.**

- Host to phone: `{ t:'audio', output, mic, apps, perApp, note }`.
  - `output` and `mic` are `{ name, level 0..100, muted, peak? }` or null.
  - `apps` is at most 8 items `{ id, name, level, muted, active, peak? }`,
    busiest first.
  - `id` is 16 lowercase hex characters: a hash of the app's key, salted once
    per Lumora run, so no exe path reaches a phone.
  - Each session keeps only the newest `audio`, like `live`. A phone that
    logs in gets the latest if it is under 5 s old.
- Phone to host: `{ t:'set', req, id, rev, app?, level?, muted? }`.
  - The answer is `{ t:'setResult', req, id, ok, error? }`, with error codes
    `not-found`, `failed` and `unavailable`.
  - If `rev` is not current, the answer is `{ t:'stale', req, rev }` and then
    `config`.
- The host checks a `set` against its own config and the latest fresh sound
  state (`ws::check_set`):
  - the button exists and is a volume widget;
  - `level` is an integer from 0 to 100, `muted` is a boolean, and at least
    one of them is present;
  - `app` is allowed only on a mixer tile, must be a valid id, and must be in
    the current state with `perApp` true;
  - the target device exists.
- Coalescing (`VolumeQueue`): at most one waiting change per control. A newer
  change folds into the waiting one (its level and mute win), and the replaced
  request is answered ok.
- One `deck-volume` thread sends the changes one at a time, at least 60 ms
  apart. Before each one it checks again that the phone is still connected
  and paired and that the config revision has not changed.
- Host to app: `FromHost::Volume { req, set: VolumeSet { target: output|mic|app, app?, level?, muted? } }`.
  The app answers with the existing `ToHost::Ran { req, ok, message }`, and
  the host waits up to 2 s.
- Standalone, with no app: "Volume needs Lumora running on this PC." With
  `LUMORA_DECK_DRY_RUN` the change is logged and answered ok. With
  `LUMORA_DECK_FAKE_LIVE` the host also invents sound state at about 8 Hz, and
  changes apply to that invented state. Nothing reaches the real audio.

**Supervisor.**

- The host sets `HostStatus.audio` while a device is online and the config
  has a volume widget in any deck or folder (`Config::has_volume_widget`).
- Only then does the supervisor:
  - turn on `audio::watch_deck(true)`;
  - read `audio::latest()` every 125 ms (about 8 Hz);
  - send `ToHost::Audio`. Unchanged state is sent again only once a second.
- When it is no longer wanted, the watch turns off. The audio watcher is a
  bitmask (`audio_types::watched`), so the Audio tab and the deck never turn
  each other's watching off.
- Only apps with an output stream are listed.
- `FromHost::Volume` runs only for the current host (`may_run`).
  `plan_volume` maps it to `audio::Command::DeviceVolume`, `DeviceMute`,
  `AppVolume` and `AppMute` for the default device or the app found by its
  hashed id, and sends them through `audio::send`.
- Per-app control needs `caps.audio_per_app`. On macOS it also needs the
  capture permission to be granted already, so a fader on a phone can never
  put the permission prompt on the Mac's screen.

**DOM** (classes are the contract with `styles.css`): `.tile.vol.v-ring|v-h|v-v|v-big|v-mix`
(`.vg` when it is a group), `.v-dial > .v-track + .v-arc` (the ring,
`stroke-dasharray` = level), `.v-ctl` or `.v-strips > .v-strip(.master)`, each
with `data-vk="<buttonId>|<appId>"` and `--v` (level 0..1). Inside:
`.v-name`, `.v-val`, `.vf(.vert)(.drag) > .vf-track > .vf-fill + .vf-cap`,
`.vm[data-zone=ok|warn|clip] > .vm-lvl + .vm-hold` (`--m`, `--mh`),
`.v-mute[aria-pressed] > .v-ic`. Also `.v-why` and `.v-note` for the reasons.
`.muted` marks a muted control or ring.

**Limits.**

- The mic has no meter.
- Linux has no meters at all.
- The mixer shows app strips only at 2x2.
- App ids change when Lumora restarts, so a strip can move once after a
  restart.
- macOS per-app control works only after the permission was granted in
  Lumora.

## Pairing that survives a new PC address (added 2026-12-07)

A phone keeps its pairing (the token, in `localStorage`) per web address, so
a PC that got a new IP used to mean pairing again. The host now also answers
under the PC's mDNS name, which follows the PC to any IP:

- The name: macOS `scutil --get LocalHostName`, Windows `COMPUTERNAME`,
  Linux `/proc/sys/kernel/hostname` (avahi announces it), first label only,
  lower case, a plain DNS label, plus `.local` (`host.rs` `local_name`). The
  host does not announce it itself; the OS does.
- The Host header may be the IP or that name; a WebSocket `Origin` must be
  `http://` plus the Host the request came to (`http.rs`).
- `GET /probe` (no login): `{id, name}`, where `id` is random per host run
  and `name` is `"<name>.local:<port>"` or null.
  `Access-Control-Allow-Origin` is the IP origin, and the CSP allows
  `connect-src http://*.local:*`, so the IP page can read it from the name.
- An unpaired page opened by IP reads `/probe` from both addresses and moves
  to the name when the ids match (`logic.js` `nameTarget`). Pairing and the
  Home Screen icon then use the name. A phone that can't resolve `.local`
  (some Android versions) stays on the IP, as before.
- Phones paired before this change stay on the IP until they pair again.
- Checked: Deck tests for the Host, Origin and `/probe` rules; in headless
  Chrome an unpaired page at the IP moved to `roaid-mac.local`. Not checked
  on a real phone, or across a real address change.
