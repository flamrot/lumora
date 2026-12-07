# StreakDesk phase 1: build contracts

`SPEC.md` says what the product does. This file says how the code is split, so several people can build parts at the same time without reading each other's work. **If this file and SPEC.md disagree on a code shape, this file wins** (the head developer keeps both in step).

## Ground rules

- Node >= 22, ES modules everywhere (`"type": "module"`), no build step, no TypeScript.
- npm dependencies: `ws` and `qrcode-terminal`. Nothing else. Use Node built-ins.
- Never build shell command strings. Spawn with an argv array, `shell: false`.
- **Testing must never touch the real desktop**: no real key presses, typed text, media keys, volume changes, app launches or screen lock. Test with fakes, dry runs and pure functions.
- Tests use `node --test` and live in `test/<name>.test.js`. They must not touch the user's real data folders: pass a temp dir.
- Only edit the files your brief lists. No git commits.
- Comment only the why. A known shortcut gets `// shortcut: <the limit>, <when to upgrade>`.

## Environment switches (dev and tests)

| Variable | Meaning |
|---|---|
| `STREAKDESK_HOST` | Bind address override (e.g. `127.0.0.1`). Skips the network-trust check. `--dev` sets it to `127.0.0.1`. |
| `STREAKDESK_PORT` | Port, default 7777. |
| `STREAKDESK_DATA` | One folder that replaces all storage paths (`config/`, `state/`, `cache/` under it). `--dev` uses `./.dev-data`. |
| `STREAKDESK_PHOTOS` | Photo folder override. |
| `STREAKDESK_DRY_RUN=1` | Adapters log actions instead of running them. `--dev` does **not** set it. |

## Files and owners

```
agent/
  errors.js        DONE  ActionError(code, message, hint), toErrorJSON(e)
  keys.js          DONE  parseHotkey("ctrl+shift+m") -> ['ctrl','shift','m'], KEYS, MODIFIERS
  main.js          core  entry: reads env/flags, builds real deps, calls createAgent, console UI (pairing window, devices, revoke, QR)
  server.js        core  createAgent(deps) -> { start(), stop(), url, ... }: HTTP static + routes + WebSocket
  auth.js          core  pairing window, PIN, token hashes, device list, revoke
  store.js         core  config load / validate / atomic save / backup / revision; starter deck
  validate.js      core  validateConfig(config, { hasApp }) -> clean config or throws
  actions.js       core  runAction(action, { adapter, catalog }) -> dispatches to the adapter
  apps.js          services  createCatalog({ adapter, cacheDir })
  weather.js       services  createWeather({ fetch, cacheDir })
  photos.js        services  createPhotos({ dir, secret })
  platform/
    index.js       services  loadAdapter(opts) picks windows.js or linux.js by process.platform
    windows.js     windows   createAdapter(opts)
    helper.ps1     windows   long-lived PowerShell helper (JSON lines)
    linux.js       linux     createAdapter(opts)
web/
  layout.js        layout    computeLayout(), pack()  (pure, also imported by tests)
  index.html, styles.css, icons.js, manifest.webmanifest, *.png   design (Codex Terra)
  fonts/           DONE  Inter variable woff2 (latin, latin-ext)
  app.js, net.js, widgets.js, edit.js, photo.js    client
test/
packaging/linux/streakdesk.service   linux
```

## Platform adapter

`createAdapter({ dryRun, log })` returns an object with exactly these members. All `async` unless noted. Failures throw `ActionError` from `agent/errors.js` with one of its `CODES`.

```js
{
  platform,                    // 'windows' | 'linux'
  pcName,                      // os.hostname()
  getCapabilities(),           // -> { app, url, hotkey, text, media, system }, each { ok: boolean, reason?: string, hint?: string }
  discoverApps(),              // -> [{ appId, name, launch, icon }]   launch and icon are opaque JSON, only the adapter reads them
  getAppIcon(app, size),       // app = one entry from discoverApps(). -> Buffer (PNG, size x size) or null
  launchApp(app),
  openUrl(url),                // url is already validated as http(s)
  sendHotkey(keys),            // keys from parseHotkey: ['ctrl','shift','m'], key last
  typeText(text),
  controlMedia(key),           // 'playpause' | 'next' | 'prev'
  adjustVolume(key),           // 'mute' | 'volup' | 'voldown'
  lockSession(),
  getStoragePaths(),           // sync -> { config, state, cache, pictures }  absolute dirs, not created
  getNetworkStatus(),          // -> { ok, address, iface, reason?, hint?, firewallHint? }  picks the LAN IPv4; ok:false on an untrusted network
  replaceFile(temp, dest),     // durable atomic replace (ReplaceFile semantics / fsync+rename+fsync dir)
  dispose(),
}
```

- `appId`: `'app_' + first 24 hex chars of sha256(stable launch identity)`. Must match `/^app_[0-9a-f]{24}$/`.
- With `dryRun`, action methods log `{ method, args }` through `log` and return without touching the desktop. Discovery and icons still work.
- The agent never elevates itself and never changes firewall or network settings: `firewallHint` is a command string the console prints for the user to run.

## Services

```js
// apps.js
createCatalog({ adapter, cacheDir }) -> {
  list({ refresh }),     // async -> [{ appId, name }] sorted by name; cached 10 min in memory and catalog.json
  get(appId),            // async -> full app entry or null
  has(appId),            // sync, against the last loaded list
  icon(appId, size=128)  // async -> Buffer PNG or null; cached on disk as cacheDir/icons/<appId>-<size>.png
}

// weather.js   (Open-Meteo geocoding + forecast; cache 15 min; on failure return last data with stale: true)
createWeather({ fetch = globalThis.fetch, cacheDir }) -> {
  get({ city, units })   // async -> Weather or null
}
// Weather = { place, tz, units: 'C'|'F', temp, code, text, high, low, sunrise: 'HH:MM', sunset: 'HH:MM', windKmh,
//             days: [{ date: 'YYYY-MM-DD', code, text, high, low }] (next 3 days), fetchedAt: ISO, stale: boolean }
// `code` is the WMO weather code; `text` is plain English ("Mostly sunny").

// photos.js
createPhotos({ dir, secret }) -> {
  list(),                // async -> [{ id, mtime }]  mtime = epoch ms. id = first 32 hex of HMAC-SHA256(secret, relPath + '\n' + mtimeMs); rescans at most every 30s
  open(id),              // async -> { path, type, size } or null. Re-checks realpath is inside realpath(dir) at call time.
  dir                    // the folder, for the empty-state message
}
// Extensions: .jpg .jpeg .png .webp .gif .avif (+ .heic only when list({ heic: true })). Sub-folders included, max depth 4, max 5000 files.
// shortcut: no EXIF or dimensions on the server; browsers apply EXIF rotation and the client reads the size after decode.
```

## Config (stored by the agent, sent whole to clients)

```jsonc
{
  "version": 1,
  "revision": 12,
  "clock":   { "city": "Cape Town", "h24": true },
  "weather": { "city": "Cape Town", "units": "C" },
  "photos":  { "intervalSec": 20, "shuffle": true, "pan": true, "showClock": true, "showWeather": false,
               "night": { "enabled": false, "from": "23:00", "to": "07:00" } },
  "buttons": [ /* Button */ ]
}
// Button = { "id": "b_<8+ chars>", "label": "<= 24 chars", "size": "1x1" | "2x1" | "1x2" | "2x2",
//            "icon": "<name from web/icons.js>"   (optional; ignored for app buttons, whose icon is /icons/<appId>.png),
//            "action": Action }
// Action =
//   { "type": "app", "appId": "app_..." }
//   { "type": "url", "url": "https://..." }                       http(s) only, <= 2000 chars
//   { "type": "hotkey", "keys": "ctrl+shift+m", "toggle": false, "onAir": false }   keys must pass parseHotkey
//   { "type": "media", "key": "playpause" | "next" | "prev" | "mute" | "volup" | "voldown" }
//   { "type": "text", "text": "<= 500 chars" }
//   { "type": "folder", "children": [ Button ] }                  one level only: no folder inside a folder
//   { "type": "photo" }
//   { "type": "system", "cmd": "lock" }
//   { "type": "widget", "widget": "volume", "target": "output" | "mic" | "mixer" }   drawn by the client; added 2026-12-07
```

Limits: 200 buttons in total, ids unique across the whole tree, unknown fields rejected. `validateConfig` returns a normalized copy (defaults filled in) or throws `Error` with a message fit to show the user. `revision` is owned by the store; the client's value is ignored on save.

## WebSocket protocol (`/ws`, JSON text frames, max 1 MB)

Before auth only `hello` and `pair` are accepted; anything else closes the socket. `req` is a client-chosen number echoed back.

| Client sends | Agent replies |
|---|---|
| `{ t:'hello', token }` | `{ t:'ready', device:{ id, name }, pc:{ name, platform }, photosDir }` then `config`, `capabilities`, `weather`. Bad token: `{ t:'error', error:'unauthorized' }` and close. |
| `{ t:'pair', pin, name }` | `{ t:'paired', token }` then the same as a good `hello`. Else `{ t:'error', error:'pairing-closed' }` or `{ t:'error', error:'bad-pin', triesLeft }`. |
| `{ t:'press', req, id, rev }` | `{ t:'result', req, id, ok:true }` or `{ t:'result', req, id, ok:false, error:{ code, message, hint } }`. If `rev` is not current: `{ t:'stale', req, rev }` then `config`, and nothing runs. `folder`, `photo` and `widget` buttons are client-side: pressing one returns `ok:false, code:'failed'`. |
| `{ t:'saveConfig', req, rev, config }` | `{ t:'saved', req, rev }` and `config` broadcast to every device; or `{ t:'stale', req, rev }`; or `{ t:'error', req, error:'invalid', message }`. |
| `{ t:'listApps', req, refresh? }` | `{ t:'apps', req, apps:[{ appId, name }] }` |
| `{ t:'listPhotos', req, heic? }` | `{ t:'photos', req, photos:[{ id, mtime }] }` |
| `{ t:'set', req, id, rev, app?, level?, muted? }` | Volume widgets only (DECK.md "Volume widget"). `{ t:'setResult', req, id, ok:true }` or `ok:false, error:{ code: 'not-found' \| 'failed' \| 'unavailable', message }`. Stale `rev`: `{ t:'stale', req, rev }` then `config`. `level` 0..100, `muted` boolean, at least one; `app` only on a mixer tile and only an id from the latest `audio`. |
| `{ t:'ping' }` | `{ t:'pong' }` |

Pushed by the agent at any time: `{ t:'config', config }`, `{ t:'capabilities', caps }`, `{ t:'weather', data }` (data may be null), and, while the config has a volume widget, `{ t:'audio', output, mic, apps, perApp, note }` about 8 times a second (each device keeps only the newest).

## HTTP

- `GET /` and files under `web/`: public. Every response carries the CSP header from SPEC §8 plus `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `Cache-Control: no-cache` for web files.
- `GET /icons/<appId>.png` and `GET /photos/<id>`: need `Authorization: Bearer <token>`; 401 without, 404 unknown. Photos: `Cache-Control: private, max-age=86400`.
- Every request: `Host` must equal the agent's own `address:port` (421 otherwise). WebSocket upgrade: `Origin` must equal `http://address:port` (403 otherwise).
- Tokens in query strings are ignored.

## Client (web/)

- CSP is `default-src 'self'; style-src 'self'; script-src 'self'; img-src 'self' blob:; connect-src 'self'`: **no inline `<script>`, no `style="..."` in markup or HTML strings.** Build DOM with `document.createElement`; set dynamic positions with `el.style.left = ...` (allowed). Every string from the agent goes in through `textContent`.
- `web/index.html` loads `styles.css` and `<script type="module" src="app.js">`.
- `web/icons.js` exports `ICONS` (name -> SVG inner markup, 24x24 viewBox, stroke 2, from `design/mockup.html`) and `icon(name)` returning an `SVGElement`.
- Class names come from `design/mockup.html` and `design/photo-mode.html`: `styles.css` keeps them, so the client logic can rely on them.
- Per-device settings in `localStorage` under one key `streakdesk`: `{ token, deviceName, bigTiles, gridOnly, hintDone, toggles: { [buttonId]: boolean }, photoIdleMin }`.
- Icons and photos are loaded with `fetch(url, { headers: { Authorization } })` and shown through `URL.createObjectURL` (revoke when replaced).
