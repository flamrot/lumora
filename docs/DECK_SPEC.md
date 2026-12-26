# StreakDesk — Spec

Turn an iPhone, iPad, or Android phone or tablet into a touch control deck for a Windows or Linux PC: info widgets on one side (clock, calendar, weather), a grid of big tappable buttons on the other (launch apps, open sites, hotkeys, media, volume). The layout adapts to whatever screen it is opened on.

Reference look: dark glass panels, flip-clock, month calendar, weather with 3-day forecast, and a rounded purple button grid with app icons (see `reference.webp` if present).

---

## 1. How it works (architecture)

A phone's browser cannot start apps on a PC by itself, so there are two parts:

```
 Phone / tablet (iOS Safari or Android Chrome)       Windows or Linux PC
 ┌────────────────────────────────┐   Wi-Fi    ┌──────────────────────────────┐
 │  Web app (HTML/CSS/JS)         │ ◄────────► │  StreakDesk Agent (Node.js)  │
 │  - measures screen, lays out   │  WebSocket │  - serves the web app        │
 │  - widgets + button grid       │            │  - stores config.json        │
 │  - edit mode                   │            │  - runs actions (apps, keys) │
 └────────────────────────────────┘            │  - extracts app icons        │
                                               └──────────────────────────────┘
```

- **Agent**: Node.js 24 LTS (Node 20 is end-of-life), runs as the signed-in desktop user. Binds TCP 7777 to the selected LAN IPv4 address only (not `0.0.0.0`), prints the full URL, and recommends a DHCP reservation so the Home Screen origin never changes. Serves static files from `web/` over HTTP and a WebSocket at `/ws`.
- **Platforms**: one Node agent picks a **platform adapter** at startup (Windows or Linux; see §9). Supported Linux: current Ubuntu, Fedora and Arch desktops on GNOME or KDE, Wayland by default, X11 too. Everything else is shared: static serving, WebSocket protocol, pairing, validation, revisioned saves and recovery, action dispatch, catalog and icon caching, weather, photos and the whole client.
- **Client**: plain HTML/CSS/JS, no build step, the same code on iOS Safari and Android Chrome. Opened at `http://<pc-ip>:7777`, then added to the Home Screen (iOS: Share → Add to Home Screen; Android: §10).
- **Dependencies**: `ws` only. Everything else is Node built-ins, browser APIs, and OS tools: PowerShell on Windows; on Linux GLib `gio`, `xdg-open`, D-Bus, `wpctl`/`pactl`, `loginctl`, and for X11 `xdotool` (listed in the README separately from npm, with the per-distro install command).
- **Network setup (Windows)**: first run creates an inbound firewall rule scoped to the Node executable, TCP 7777, Private profile, LocalSubnet. The agent refuses to serve on a Public network profile. Discovery is manual in v1 (type the printed URL). README troubleshooting covers VPNs, guest Wi-Fi client isolation and corporate firewall policy. Never port-forward.
- **Network setup (Linux)**: serve only on an approved network: an explicitly approved NetworkManager connection, or a manually configured interface and subnet. Refuse a NetworkManager `public` zone and metered connections by default; a missing zone is not proof of trust. Recheck on network changes and close listeners when the binding is no longer approved. Never run firewall commands as root silently: print the matching one for the user to review and run:
  - UFW: `sudo ufw allow in on <iface> from <LAN-CIDR> to <LAN-IP> port 7777 proto tcp`
  - firewalld: `sudo firewall-cmd --permanent --zone=<trusted-zone> --add-rich-rule='rule family="ipv4" source address="<LAN-CIDR>" destination address="<LAN-IP>" port port="7777" protocol="tcp" accept'`, then `sudo firewall-cmd --reload`

## 2. Screen-size detection and layout (core feature)

The client measures the screen on load and on every `resize` / `orientationchange`, then builds the layout from the numbers. No hard-coded device list.

### Inputs
- `window.innerWidth`, `window.innerHeight` (CSS px = iOS points)
- Safe-area insets via CSS `env(safe-area-inset-*)` (read back with a probe element) — notch, Dynamic Island, home bar
- Orientation = `width > height ? landscape : portrait`

### Layout modes

| Mode | When | Layout |
|---|---|---|
| `phone-portrait` | short side < 600 and portrait | Small clock strip on top (1 row), button grid fills the rest. Widgets hidden unless enabled. |
| `phone-landscape` | short side < 600 and landscape | **Deck mode** (like the reference): widgets 40% left (clock over weather, status bar below), grid 60% right. |
| `tablet-portrait` | short side ≥ 600 and portrait | Widgets row on top (~30% height: clock, calendar, weather side by side, status bar below), grid below. |
| `tablet-landscape` | short side ≥ 600 and landscape | Widgets 45% left: clock above calendar, weather + forecast as a full-height column beside them (as in the reference), status bar below. Grid 55% right. |

The user can turn widgets off per device ("grid only"), stored in the client's `localStorage` because it is a property of that screen.

### Grid math — pure function `computeLayout(w, h, insets, opts)`

```
usable  = screen minus safe-area insets minus outer padding (16pt)
gridBox = usable area left for the grid (the purple deck) in the current mode
minTile = 72pt on phones, 96pt on tablets   (Apple's minimum touch target is 44pt; a deck wants more)
maxTile = 96pt on phones, 132pt on tablets
large   = 88pt on phones, 120pt on tablets   (target when the device's "Larger tiles" setting is on)
gap     = 10pt on phones, 12pt on tablets   (also the gap between widget panels)
deckPad = 4pt on phones, 12pt on tablets    (inner padding of the purple deck)
dots    = 14pt reserved at the bottom of the deck for page dots
inner   = gridBox minus deckPad on every side, minus dots at the bottom
fit(t)  = cols = floor((inner.w + gap) / (t + gap)), rows = floor((inner.h + gap) / (t + gap))
cols, rows = fit(minTile), or fit(large) with "Larger tiles" on (fall back to fit(minTile) if that gives 0)
tile    = floor(min((inner.w - gap*(cols-1)) / cols, (inner.h - gap*(rows-1)) / rows, maxTile))   // square tiles
perPage = cols * rows
pages   = ceil(items / perPage)
```

Returns `{ mode, cols, rows, tile, gap, perPage, pages, widgetBox, gridBox, inner }`, or `{ mode, tooSmall: true }`. It lives in `web/layout.js` with no DOM access so it can be tested in Node.

- **Tile size never depends on how many buttons there are.** It depends only on the device, the orientation and the device's own "Larger tiles" setting (stored in `localStorage`, like grid-only). Adding or deleting a button never resizes or moves the others, so people can find a button by its position without looking. A deck with few buttons simply leaves empty cells.
- Buttons flow left-to-right, top-to-bottom, in the order stored in config. So one button list works on every device; a phone just shows fewer per page.
- More buttons than fit → horizontal swipe between pages with page dots.
- Expected results (test cases):
  Safe areas used: iPhone 15 portrait t59 b34, landscape l59 r59 b21; iPads t24 b20. Widget split: phone-portrait 64pt strip + gap, landscape 40% (phone) / 45% (tablet) width, tablet-portrait 30% height. Results are standard tiles, then "Larger tiles" in brackets; the number of buttons doesn't change them.
  - iPhone 15 landscape 852×393 → `phone-landscape`, 5×4, tile 72 (larger: 4×3, tile 93)
  - iPhone 15 portrait 393×852 → `phone-portrait`, 4×7, tile 80 (larger: 3×6, tile 96)
  - iPad 11" landscape 1194×834 → `tablet-landscape`, 5×6, tile 110 (larger: 4×5, tile 132)
  - iPad 11" portrait 834×1194 → `tablet-portrait`, 7×6, tile 100 (larger: 5×5, tile 132)
  - iPad mini portrait 744×1133 → `tablet-portrait`, 6×6, tile 104 (larger: 5×5, tile 128)
  - Grid-only (widgets off), iPad 11" landscape → 10×6, tile 103; add this as a test.
  - Android (CSS px at default zoom, browser chrome excluded; insets are representative, Chrome may report 0 depending on navigation mode and cutout side):
    - Pixel 8 class portrait 412×915, insets t32 b24 → 4×9, tile 72 (larger: 3×7, tile 95)
    - Pixel 8 class landscape 915×412, insets l32 b24 → 6×4, tile 73 (larger: 5×3, tile 90)
    - Small phone portrait 360×800, inset b24 → 4×8, tile 72 (larger: 3×6, tile 96)
    - Small phone landscape 800×360, inset b24 → 5×3, tile 80 (larger: 4×2, tile 96)
    - Galaxy Tab S9 class portrait 800×1280 → 7×7, tile 96 (larger: 5×6, tile 127)
    - Galaxy Tab S9 class landscape 1280×800 → 6×6, tile 98 (larger: 5×5, tile 120)
  These numbers come from the reference implementation in `design/mockup.html`; `layout.test.js` must reproduce them, and also check that adding or removing buttons never changes `cols`, `rows` or `tile`.

### Tile sizes
A button can be **1×1** (Small), **2×1** (Wide), **1×2** (Tall) or **2×2** (Large). The size is saved with the button in the PC's config, so every device shows the same tile as the same size. **Placement happens on each device**, because only the device knows its grid:
- `pack(buttons, cols, rows)` walks the buttons in config order and puts each in the first free cell (row by row) where it fits on the current page; if it doesn't fit, it starts the next page. A later small tile can fill a gap left before a big one on the same page; tiles never jump back to an earlier page.
- A span is clamped to the grid (a 2×2 on a grid one row high becomes 2×1). It is never dropped.
- Pages count cells, not buttons: a 2×2 takes 4.
- The icon and letter scale with the tile's shorter side; labels get 25% bigger on 2×2.
- `pack()` is pure like `computeLayout()` and gets its own tests (gap filling, clamping, page breaks).

- **Tiny viewports**: no forced minimum of 3 columns / 2 rows (it can shrink tiles below target). Floor at 0; if either count is 0, retry grid-only; if still 0, show a compact "Screen too small" message. `computeLayout()` also returns `pages`, clamps the active page, and counts visible Add and Back tiles as items. Recompute only after the viewport settles (debounce resize ~100ms).
- **Widget composition** follows the reference where the pane fits it: clock above calendar, weather + forecast beside them; stacked fallback when narrower.

## 3. Buttons

Each button: icon + optional label + one action + a size (`1x1` default, `2x1`, `1x2`, `2x2`; see §2).

### Action types

| type | params | What the agent does |
|---|---|---|
| `app` | `appId` | Launches the catalog app (shortcut, packaged app or exe; see §4 and §9). |
| `url` | `url` | Opens in the default browser via `ShellExecuteEx` (see §9). |
| `hotkey` | `keys` e.g. `"ctrl+shift+m"`, `toggle?` | Sends the key combo to the focused window. With `toggle: true` the tile shows an on/off state (e.g. "Mic live" / "Mic muted"); see Toggle state below. |
| `media` | `key`: `playpause` `next` `prev` `mute` `volup` `voldown` | Sends the media key. |
| `text` | `text` | Types the text into the focused window. |
| `folder` | `children: Button[]` | Client-side only: opens a sub-grid with a Back tile (like the "APPS" folder in the reference). |
| `photo` | none | Client-side only: starts photo mode (§6b). |
| `widget` | `widget`: `volume`, `target`: `output` `mic` `mixer` | Client-drawn widget tile (§6). The volume widget shows the PC's sound live and changes it with `set` messages (§7), never with `press`. |
| `system` | `cmd`: `lock` | Locks the PC. Needs a 0.7s hold on the tile (a ring fills); a plain tap only shows "Hold Lock PC for a moment". Keyboard users press twice within 2s. (Sleep and shutdown are out of scope for v1: too easy to hit by accident.) |

### Icons
1. **App buttons**: the real app icon from the catalog (§4), served at `/icons/<hash>.png`. Until it loads, or if it fails, a coloured letter tile.
2. **Feature buttons**: a bundled set of SVG icons (vendor only the ~40 Lucide icons needed: play, pause, skip, volume, mic, mic-off, camera, monitor, lock, globe, folder, terminal, music, settings…). Lucide is ISC-licensed; keep its license file.
3. **Fallback**: the first letter of the label on a coloured tile. No emoji or Unicode symbols as icons.
4. **Website buttons**: the site's favicon via `https://www.google.com/s2/favicons?domain=<host>&sz=128`, fetched by the agent and cached like app icons (so the phone never calls third parties directly). This tells Google the domain of every website button; the README and the Website sheet say so. The agent never fetches favicons from the site itself, because that would let a paired device make the PC call any address, including the router.
5. **Category colour**: feature icons are coloured by what they do, so tiles can be found at a glance while looking at the main monitor: media cyan `#7cdef0`, hotkeys sun `#f6e88b`, web, text and folders accent `#b99aff`, system silver `#e7e2ec`. Rose `#ff8f9e` is kept for errors only. The tile background takes a faint tint of the same colour.

### Press feedback
- On `pointerdown`: tile scales to 0.94 and brightens.
- On the agent's reply: green inset ring plus a small check badge that draws itself (ok), or red ring and a short shake (error). Never show success before the reply.
- App launches take longer: the tile fills from the bottom while Windows opens the app, then shows the ok or error state.
- Toasts never cover tiles: they appear in the **status bar** under the widgets (in phone portrait, over the clock strip), growing upward over the widgets when the text needs more lines. Success toasts name the action ("Opening Music on Desk PC"). Error toasts are dark with a red edge and an alert icon, name the cause and the next step ("Games isn't installed on Desk PC any more. Edit the tile to pick another app.") and can carry one action button (Edit, Retry, Undo).
- Swiping or dragging off a tile cancels the press. On Android, feature-detect `navigator.vibrate` and give a brief pulse on a committed press; iOS Safari has no vibration API, so feedback there is visual only.
- A catalog app that is missing on the PC shows at rest: dimmed icon and a small alert badge, read as "app not found on Desk PC". A tap shows the error toast with Edit straight away, with no fake launch.

### Capabilities
The agent sends a capability list per action type and backend (for example "hotkeys: unavailable, Wayland input not approved"), with a reason and a setup hint. Tiles for unavailable actions are dimmed, keep their settings, and explain why on tap. Errors distinguish: missing dependency, permission denied, no media player, text that can't be typed, and execution failure.

### Toggle state
A toggle can be marked **on air** (`onAir: true`, the default for mic and camera buttons). When it is on, the tile turns solid broadcast red (`#c8323d`, white icon and label) with a small white "Live" tag: the loudest thing on the deck, readable at a glance from the main monitor. When it is off, the tile is neutral grey with a slashed icon and says "Mic muted". Error red stays a rose ring and shake, never a filled tile, so live and error can't be confused.

The agent can't read the real mic or camera state from a hotkey, so a toggle tile keeps an **assumed** state on the device: each successful press flips it (only after the agent replies), and the tile shows the state in words and icon (red on-air tile when live; grey with a slashed mic when muted). Long-press in edit mode resets it. The edit sheet says "assumed" so users know it can drift if they toggle on the PC directly.

## 4. App discovery ("icons for apps")

The agent builds the list of installed apps so the user picks from a list rather than typing paths.

### Windows

- Scan Start Menu shortcuts in `%ProgramData%\Microsoft\Windows\Start Menu\Programs` and `%APPDATA%\Microsoft\Windows\Start Menu\Programs` (recursive `*.lnk`), **and** enumerate the user's `shell:AppsFolder` so Store/packaged apps (which have no `.lnk`) appear too.
- Give each entry a stable catalog `appId`. Merge true duplicates by launch identity, but keep distinct shortcuts (different arguments, working folder or icon are different apps).
- Buttons store `appId`, not a raw path. The PC-local catalog holds the path/AUMID, arguments and icon. A saved app that disappears is shown as "unavailable", not deleted.
- Icons come from the Shell item image (honours a shortcut's custom icon), extracted on a worker, PNG-cached by identity + size + source version, with a fallback tile on failure.
- Return `[{ appId, name, iconUrl }]`, sorted by name. One PowerShell call for the scan; cache 10 minutes; manual Refresh in the app picker.

### Linux
- Scan `applications/` under `$XDG_DATA_HOME` (default `~/.local/share`), then each of `$XDG_DATA_DIRS` in order (default `/usr/local/share:/usr/share`), then the Flatpak and Snap export roots if missing: `~/.local/share/flatpak/exports/share`, `/var/lib/flatpak/exports/share`, `/var/lib/snapd/desktop`.
- Desktop Entry ID = path relative to `applications/` with `/` replaced by `-`; first one wins, and a higher-priority `Hidden=true` masks lower ones. Catalog only `Type=Application` entries; honour `NoDisplay`, `OnlyShowIn`, `NotShowIn`, `TryExec`, localized `Name` and `Icon`.
- `appId` derives from the platform and Desktop Entry ID, so it survives version updates and moves.
- Icons: absolute paths as-is; named icons through the active theme, its parents, `hicolor`, then `/usr/share/pixmaps`, honouring size and scale. Prefer PNG; rasterize SVG locally with resource limits and external references disabled, and serve only validated, size-bounded PNGs by hash. Never serve raw SVG to the client.

First run: if `config.json` is missing, the agent creates a starter deck: media row (prev / play-pause / next / mute / vol− / vol+), lock, and the first 8 apps it finds that match a short list of common names (Chrome, Edge, Spotify, Discord, OBS, Steam, VS Code, Explorer).

## 5. Edit mode (on the phone or tablet)

- A **status bar** sits under the widgets (in phone portrait, at the end of the clock strip): connection status on the left ("Desk PC" with a green dot, or "Reconnecting to Desk PC…" in amber; on the phone strip the word "Offline" is always shown, never a colour-only dot) and a 44pt **Edit** button on the right. The status stays visible in every mode, edit mode included ("Offline. Changes save when Desk PC is back"). In grid-only mode, long-press an empty part of the deck to edit.
- In edit mode the bar reads "Tap a tile to change it" with **Add** and **Done** buttons; tiles wiggle slightly and show a small pencil badge; a dashed "+" tile appears at the end.
- Tap a tile → edit sheet (`role=dialog`; focus moves in; Escape or tapping outside closes; focus returns to the tile). The sheet asks **"What should it do?" first**, as a row of chips (App, Website, Hotkey, Media, Text, Folder, Lock), then shows only that type's fields, then the label:
  - App: searchable list from §4 (a search button that expands into a field).
  - Website: address field with inline validation, and a one-line note that the PC asks Google for the site's icon.
  - Every type: a **Size** row (Small, Wide, Tall, Large) with a small drawn preview of the cells it takes.
  - Hotkey: Ctrl / Alt / Shift / Win chips (Win is labelled **Super** when the PC runs Linux) and one key field, with a live preview ("Sends Ctrl + Shift + M to the window in front on your PC"), plus "Show on / off state on the tile".
  - Media: one select. Text: a text area. Folder and Lock: one line explaining what it does.
- **Delete** sits on the left of the sheet, away from Save. It deletes at once and shows "“Vol up” deleted" with **Undo** for 5 seconds. Undo, not a confirm dialog.
- Drag to reorder (pointer events; long-press 300ms to pick up, drop on a slot); also Move earlier / Move later buttons in the sheet for keyboard and VoiceOver users.
- A first-run hint lives in the status bar, not over the tiles: "New here? Tap Edit to add your own buttons" with the Edit button highlighted, until the first edit or the first press.
- Changes are sent to the agent, saved to `config.json`, and pushed to every connected device so iPhone and iPad stay in sync.

## 6. Widgets

All drawn client-side, styled like the reference (dark frosted panels, rounded 20pt corners, subtle gradient border).

- **Flip clock**: HH:MM (no seconds: a digit flipping every second distracts in peripheral vision), 24h or 12h (setting), city label, date line ("Sat 5 Dec"). Digits flip when they change; respects `prefers-reduced-motion`.
- **Calendar**: current month grid, today highlighted, weekends tinted. Big day number, weekday and month above or beside the grid when the panel has room; grid only when it doesn't. Read by VoiceOver as one label ("Saturday 5 December 2026").
- **Weather**: current temp, condition icon, high/low, sunrise/sunset, wind; 3-day forecast rows. Data from **Open-Meteo** (free, no API key). City is set in agent config and geocoded once with Open-Meteo's geocoding API; the **agent** fetches weather every 15 minutes and pushes it to clients (so the device needs no location permission, which iOS blocks on plain HTTP anyway). Units: °C/°F setting. Store the chosen place's coordinates and IANA timezone; weather dates use that zone, the clock uses the device's own time. If a fetch fails, keep the last good data with a stale mark, or show 'Weather unavailable'. Show the Open-Meteo attribution; its free endpoint is for non-commercial use.

- **Volume** (a deck tile, not a panel; added 2026-12-07, full contract in `docs/DECK.md` "Volume widget"): `target` output, mic or mixer. 1x1 is a mute key with a level ring (tap toggles mute); 2x1 and 1x2 are a fader with a mute key and the value; 2x2 is a big fader with a level meter, or for mixer a master strip plus the busiest app strips (name, fader, mute, meter). Faders use pointer capture, a relative drag and an axis lock, so a swipe across them still turns the page; they are `role=slider` with arrow keys. Changes are optimistic and throttled to about 10 a second while dragging, with the final value always sent on release; the phone's value holds until the PC reports it. In edit mode the controls are inert and a tap edits the tile. Meters use -20 and -9 dBFS zones and a 1200 ms peak hold (ideas from audiocn.dev, MIT). Unavailable states say why: no sound data, no microphone, app gone, per-app volume not available (Linux without pactl, macOS before the permission).

## 6b. Photo mode (digital photo frame)

When the deck isn't being used, the device can become a photo frame. Design details live in `design/PHOTO_MODE.md` and the prototype `design/photo-mode.html`; this section is the contract.

- **Start**: a `photo` action tile, a long-press on the clock widget, automatically after an idle time (default 5 minutes, off by default until photos exist), or on a schedule. Idle start is a per-device setting (stored in `localStorage`), like grid-only.
- **Exit**: any tap returns straight to the deck. The whole pointer sequence of that tap is swallowed (down, up and the synthetic click), so it never presses the tile underneath. The deck comes back exactly as it was (page, folder), with focus on the Photo mode tile. "Tap to return to deck" shows for 4s after entry, rotation or reconnection.
- **Controls**: a 0.7s hold (or a named VoiceOver/keyboard action) shows Pause/Play, Next, Settings and Back to deck, without leaving photo mode; they hide after 8s unless paused. Don't enter photo mode during an edit, an open sheet, an active touch or a pending action.
- **Photo source**: one folder on the PC, default `%USERPROFILE%\Pictures\StreakDesk` on Windows and `~/Pictures/StreakDesk` (XDG Pictures dir) on Linux, changeable on the PC only. Sub-folders included. Files: `.jpg .jpeg .png .webp .gif .avif`; `.heic` is listed only for iOS devices (Android Chrome can't show it). The agent reads EXIF orientation and capture date.
- **Serving**: `GET /photos/<photoId>`, never by path. The client loads each photo with `fetch(url, { headers: { Authorization: 'Bearer <token>' } })` and shows it through `URL.createObjectURL()`, because an `<img src>` can't send a header and the token must never go in a URL. Photo ids are **stable and unguessable**: an HMAC-SHA256 (a keyed hash) of the file's path relative to the folder plus its modified time, keyed with a random secret the agent keeps in its state folder, cut to 128 bits. A rescan keeps the same ids, so the device's cache stays valid. **At serve time** the agent resolves the file's real path and refuses it (404) unless it is still inside the real path of the photo folder, so a file swapped for a symlink after the scan is never served. Only paired devices get the list or the files. `Cache-Control: private, max-age=86400` so the device keeps a working set when the PC is offline.
- **Size**: the client asks for `?w=<screen width × devicePixelRatio>`. v1 serves the original file (shortcut: large originals cost bandwidth on Wi-Fi; add server-side resizing with the platform's image tools in v1.1 if 20MB photos turn out to be common). The client decodes the next photo before showing it (`img.decode()`) so transitions never show a half-loaded image.
- **Playback**: crossfade, interval default 20s, shuffle on by default, slow pan/zoom off under `prefers-reduced-motion`. In landscape, two portrait photos may be paired side by side.
- **Overlay**: small time (and optional weather) in a corner, low contrast, shifting position every few minutes to avoid OLED burn-in.
- **Night**: optional schedule (default 23:00 to 07:00) that dims with a dark overlay or shows a clock-only night screen. A web page can't change screen brightness, so the README suggests iOS/Android auto-brightness.
- **Empty and offline**: with no photos, photo mode shows where to put them (both OS paths) instead of starting. If the PC goes offline, keep cycling cached photos and show a subtle offline mark.
- **Privacy**: photos are shown only on paired devices; the README notes that anyone at the desk can see them.

## 7. Protocol (WebSocket JSON)

Client → agent:
```json
{ "t": "hello", "token": "..." }
{ "t": "pair", "pin": "123456" }
{ "t": "press", "req": 41, "id": "btn_abc", "rev": 12 }
{ "t": "saveConfig", "req": 42, "rev": 12, "config": { ... } }
{ "t": "listApps" }
{ "t": "listPhotos" }
{ "t": "set", "req": 43, "id": "b_vol", "rev": 12, "app": "0123456789abcdef", "level": 40, "muted": false }
```
(`set`: volume widgets only; `app` only on a mixer tile; `level` and `muted` are each optional, at least one is present.)
Agent → client:
```json
{ "t": "paired", "token": "..." }
{ "t": "config", "config": { ... } }
{ "t": "result", "req": 41, "id": "btn_abc", "ok": true, "error": null }
{ "t": "saved", "req": 42, "rev": 13 }
{ "t": "stale", "req": 42, "rev": 13 }
{ "t": "apps", "apps": [ ... ] }
{ "t": "weather", "data": { ... } }
{ "t": "capabilities", "caps": { "hotkey": { "ok": false, "reason": "wayland-input-not-approved", "hint": "Approve keyboard access on the PC" } } }
{ "t": "photos", "photos": [ { "id": "p_9f2c41d0b7e3a8c65d1f04b2e9a7c318", "w": 4032, "h": 3024, "taken": "2026-07-14" } ] }
{ "t": "audio", "output": { "name": "Speakers", "level": 40, "muted": false, "peak": 12 }, "mic": null, "apps": [ { "id": "0123456789abcdef", "name": "Spotify", "level": 70, "muted": false, "active": true, "peak": 30 } ], "perApp": true, "note": "" }
{ "t": "setResult", "req": 43, "id": "b_vol", "ok": true }
{ "t": "error", "error": "unauthorized" }
```
`audio` is pushed about 8 times a second, only while a paired device is online and the config has a volume widget.

**Rule: a press only sends the button id.** The agent looks the action up in its own `config.json`. The client never sends a command or path to run. A `set` sends the button id and a level or mute state: the agent checks it against that button's own target and the current sound state, so a phone can only move the volumes its tiles show.

## 8. Security

v1 is a **trusted home-LAN prototype over plain HTTP**: someone on the same Wi-Fi could in theory watch the PIN or token. State this in the README. HTTPS/WSS is the upgrade path for anything wider (§15).

- **Pairing**: pairing is off by default. The user opens a 2-minute pairing window from the PC (agent console key or tray). The agent shows a single-use random 6-digit PIN; 5 wrong attempts close the window. A paired device gets a random 32-byte token, stored in the installed web app's `localStorage`; the agent stores only a **hash** of each token, per device, with a device name. Before auth, the socket accepts only `hello` or `pair`; config, app lists and weather are sent only after auth. Tokens never go in URLs or logs. Revoking a device closes its open sockets.
- **Routes**: only the static web files (`web/`) are public. Every other HTTP route (`/photos/*`, `/icons/*`) needs a valid token in the `Authorization` header and answers 401 otherwise; the client loads icons the same way as photos. Ids in those URLs are at least 128 bits.
- **Request checks**: validate the HTTP `Host` header and the exact WebSocket `Origin` against the agent's own URL; check the peer is on the local subnet; cap frame size, pending sockets and time-to-authenticate.
- **Config validation** (`saveConfig`): known action types only, recursive through folders with a depth limit, globally unique ids, `appId` must exist in the catalog, `url` must be `http(s)`, lengths capped. Icons must be bundled or catalog-backed.
- **No injected HTML**: every string that comes from the agent renders as text only (`textContent`, never `innerHTML`): labels, app names from shortcuts and `.desktop` files, device names, weather text, error messages and capability hints. The agent serves every page with `Content-Security-Policy: default-src 'self'; img-src 'self' blob:; connect-src 'self'; style-src 'self'; script-src 'self'; frame-ancestors 'none'`, so even a missed spot can't run a script that reads the token. No inline scripts or `style="…"` attributes in HTML strings (set layout positions through `element.style`, which the policy allows), no third-party requests: the Inter font is bundled in `web/fonts/`. Invalid config is rejected and the old one kept.
- **Concurrent edits**: config carries a `revision` number. Presses and saves include the revision the device is showing.
  - A **stale press** (its revision is not the current one) runs nothing: the agent replies `stale` with the current revision and sends the new config. Editing a tile keeps its id, so without this rule a device that hasn't caught up could run a different action than the one it shows.
  - A stale save is rejected with the current revision, and the device keeps the user's draft so they can re-apply it.
  - Only committed revisions are broadcast.
- **Storage**: config, tokens and icon cache live under `%LOCALAPPDATA%\StreakDesk` with user-only permissions. Writes are serialized through the agent: flush a unique temp file in the same folder, refresh `config.backup.json` from the previous valid revision, then replace the live file (`ReplaceFileW` semantics on NTFS) with bounded retries on sharing violations; never delete the live file to make a replace succeed. On start, validate primary, then backup, and tell the user if recovery happened, before ever creating a starter deck.
- **Storage on Linux**: config and backup in `${XDG_CONFIG_HOME:-~/.config}/streakdesk`, token hashes in `${XDG_STATE_HOME:-~/.local/state}/streakdesk`, catalog and icons in `${XDG_CACHE_HOME:-~/.cache}/streakdesk`, sockets under `$XDG_RUNTIME_DIR`. Directories 0700, files 0600, umask 077. Atomic save: write a unique temp file beside the destination, `fsync` it, `rename` over the destination, `fsync` the parent directory; commit the backup the same way first, and acknowledge only after the live commit.
- **Known risk, stated plainly in the README**: a paired device is a remote keyboard for your PC. Text and Hotkey buttons type into whatever window is in front, so with a terminal focused a paired device can run any command as you. Over plain HTTP, anyone who captures a device's token on your Wi-Fi keeps that power until the device is revoked. Use StreakDesk only on a home network you trust, until HTTPS lands in phase 1.1.
- **Devices list on the PC**: every paired device with its name, when it paired and when it was last seen, and a one-click Revoke that deletes its token hash and closes its sockets at once.

## 9. Running actions

### Platform adapter
`agent/platform/index.js` picks `windows.js` or `linux.js`. Both implement: `getCapabilities()`, `discoverApps()`, `getAppIcon(appId, size)`, `launchApp(appId)`, `openUrl(url)`, `sendHotkey(keys)`, `typeText(text)`, `controlMedia(key)`, `adjustVolume(key)`, `lockSession()`, `getStoragePaths()`, `getNetworkStatus(iface)`, `replaceFile(temp, dest)`. Never build shell strings on either platform: argv only, shell disabled.

### Windows

- **Never build a shell command string** from a path or URL (`cmd /c start "" ...` is an injection risk). Shortcuts and validated `http(s)` URLs launch with `ShellExecuteEx`; packaged apps launch by AUMID via `IApplicationActivationManager.ActivateApplication`; plain executables spawn directly with an argument array (`detached: true, stdio: 'ignore'`, `unref()`). The reply means "launch accepted", not "app is ready".
- `hotkey`, `media`, `text`, `lock`: one **long-lived Windows PowerShell 5.1 process** (`-NoProfile -NonInteractive -WindowStyle Hidden`, in the interactive user session), started at agent boot. It compiles a small C# helper via `Add-Type` once and prints a `ready` line. The helper wraps `SendInput` (keys, media virtual keys `VK_MEDIA_PLAY_PAUSE` etc., Unicode text as UTF-16 units) and `LockWorkStation`.
- Protocol to the helper: UTF-8 JSON lines with a request id, one result line per request, diagnostics on stderr. Requests run one at a time with a 2s timeout. If the helper exits: fail pending requests (never replay them), restart with backoff, and surface compile or execution-policy errors to the client.
- `SendInput` details: marshal the full `INPUT` union with correct 64-bit alignment; send key-downs then key-ups in reverse order in one batch; set the extended-key flag where needed; check the inserted count and release any stuck modifiers on partial failure.
- Known limits (say so in errors and the README): keys go to the focused window; the lock screen and UAC prompts can't receive input; an elevated (admin) target window can silently block input from a non-elevated agent; media keys depend on the player. Results report "sent", not "played" or "locked".

### Linux
- **App**: `gio launch <absolute .desktop path>` (GLib honours `Exec` quoting and field codes, `DBusActivatable`, working folder and `Terminal=`); GLib `DesktopAppInfo` via a small helper as fallback. Pass no documents, so file and URL placeholders expand to nothing. Flatpak and Snap exports keep their own launch arguments.
- **URL**: a validated absolute http(s) URL as one argument to `xdg-open` in the desktop session; fall back to the OpenURI portal.
- **Media**: MPRIS over the session D-Bus (`PlayPause`, `Next`, `Previous`), preferring the player that is playing, with a stable tie-break; report "no media player" if there is none. **Volume**: `wpctl set-volume` / `set-mute` on `@DEFAULT_AUDIO_SINK@` (PipeWire), or `pactl` on `@DEFAULT_SINK@`; 5% steps, capped at 100%.
- **Hotkeys and text, X11**: `xdotool key` / `xdotool type` with the session's `DISPLAY` and `XAUTHORITY`.
- **Hotkeys and text, Wayland**: the RemoteDesktop portal with keyboard only (GNOME via Mutter, KDE via KWin); the user approves once on the PC, and the agent handles revoked or expired grants by asking again. Fallback: `ydotool`. A user's own `ydotoold` is used when its socket answers; otherwise, if the user can open `/dev/uinput` (Bazzite and some distros grant it to the seat user), the agent starts its own keyboard-only `ydotoold` on a private socket under `$XDG_RUNTIME_DIR/lumora/` on the first key action and it exits with the agent. Without that access the tile says what to do (a one-off admin step; the agent is never elevated). Wayland text is key injection and depends on the keyboard layout: reject text that can't be mapped before sending anything, and never replay partial input. XWayland can't inject into native Wayland apps.
- **Lock**: `loginctl lock-session <id>` for the verified local graphical session; fall back to `org.freedesktop.ScreenSaver.Lock` (KDE) or `xdg-screensaver lock` on X11; otherwise report unavailable.
- **Runtime**: a systemd user unit (`packaging/linux/streakdesk.service`) with `PartOf=graphical-session.target`, started once the desktop has exported `WAYLAND_DISPLAY`/`DISPLAY`, the session D-Bus address and XDG variables; where a desktop lacks that target, use XDG autostart. Pairing in service mode goes through a local command over a user-only socket.
- Known limits as on Windows: keys go to the focused app, compositor shortcuts can swallow them, results say "sent".
- Hotkey parsing: `ctrl alt shift win` + one key (`a`–`z`, `0`–`9`, `f1`–`f24`, `enter tab esc space up down left right home end pageup pagedown delete`). Reject anything else with a clear error.

## 10. Phone and tablet details

### iOS (Safari)

- `<meta name="apple-mobile-web-app-capable" content="yes">`, `apple-mobile-web-app-status-bar-style = black-translucent`, `viewport-fit=cover`, a `manifest.webmanifest`, and a 180×180 `apple-touch-icon`.
- Disable page bounce, text selection, double-tap zoom and the long-press callout on tiles (`touch-action: manipulation`, `user-select: none`, `-webkit-touch-callout: none`).
- On iOS/iPadOS 26, turn on **Open as Web App** when adding to the Home Screen; older versions rely on the manifest `display: standalone` + Apple meta tags above.
- **Pair from the installed Home Screen icon**, not from Safari: the installed app has its own separate `localStorage`, so a token saved in Safari is not seen by the icon.
- No service worker, geolocation or wake lock: all need HTTPS, and a self-signed cert on iOS is painful. A cold start needs the agent running. README tells the user to set **Settings → Display & Brightness → Auto-Lock → Never** (or use Guided Access) while the device is docked.
### Android (Chrome)
- Over plain LAN HTTP, Chrome offers **Add to Home screen → Create shortcut**, which opens in a Chrome tab; a standalone installed app (WebAPK) needs HTTPS. So the client shows a **Full screen** button that calls `requestFullscreen()` on tap, and handles refusal and exit. Android screen pinning keeps it in front.
- No Wake Lock over HTTP: README suggests Developer options → **Stay awake** while charging, or a long system screen timeout.
- `viewport-fit=cover` and live `env(safe-area-inset-*, 0px)`; recompute after rotation, fullscreen and viewport changes. `overscroll-behavior: none` on the root stops pull-to-refresh; deck swipes stay inside the deck.
- Text uses rem and zoom stays allowed; edit sheets scroll at large text sizes.
- Folders and sheets push history entries, so the Back gesture closes the top layer instead of leaving the deck; at the deck root Back behaves normally.
- Pair from the surface you'll launch from; if storage is cleared or the origin changes, the client asks to pair again.
- HEIC photos are not listed for Android devices.

### Both
- Auto-reconnect: if the socket drops, show a small "Reconnecting…" pill and retry with backoff (1s, 2s, 5s, max 10s). The deck stays visible but presses are disabled (with a clear reason) until re-synced. Send a heartbeat every 15s; on returning to the foreground, re-authenticate and fetch a fresh config snapshot.

### Native shells (phase 2)
Phase 1 is a web app on every device, hosted by the PC. In phase 2, thin native shells fix what plain HTTP can't: keeping the screen awake, haptics on iOS, and finding the PC without typing an address. Each shell is a full-screen web view that loads the agent's own web app, so there is still **one UI** to maintain, plus a few native bridges exposed to the page as `window.streakdesk.*`:
- `keepAwake(on)`: iOS `isIdleTimerDisabled`; Android `FLAG_KEEP_SCREEN_ON`.
- `haptic(kind)`: iOS `UIImpactFeedbackGenerator`; Android `Vibrator`. The page falls back to `navigator.vibrate` or nothing.
- `discover()`: finds agents on the LAN by mDNS/Bonjour (`_streakdesk._tcp`). iOS `NWBrowser` with `NSBonjourServices` and `NSLocalNetworkUsageDescription`; Android `NsdManager`. The agent advertises the service (Avahi on Linux, Bonjour or an mDNS package on Windows). The typed address and a QR code on the PC stay as fallbacks.
- **iOS shell**: SwiftUI + `WKWebView`, built on Linux with **xtool** (https://github.com/xtool-org/xtool), stable 1.x, not the 2.0 beta. Needs Swift 6.4, usbmuxd and an `Xcode.xip` downloaded once from Apple; no Mac at any step. Plain LAN HTTP is allowed with the ATS key `NSAllowsLocalNetworking`. Limits: no storyboards, asset catalogs or extensions (none needed here), and no App Store or TestFlight upload from Linux.
- **Signing**: a free Apple ID works but the app expires after 7 days (re-sign over USB) and xtool's free login uses private Apple APIs that can break; that's fine for the developer's own devices. The $99/yr Apple Developer Program gives 1-year signing. Sharing with others needs TestFlight, which needs a Mac step (or a cloud Mac such as Codemagic's free minutes, building the same Swift code).
- **Android shell**: a plain `WebView` app (not a Trusted Web Activity, which needs HTTPS and Digital Asset Links), built on Linux with the Android SDK and Gradle, `usesCleartextTraffic` limited to the LAN, installed as a normal APK with no expiry.
- Not fixed by shells: iOS still suspends apps in the background, so the socket reconnects on return to the foreground as it does today.
- Rejected: Capacitor, React Native, Flutter and Expo add a framework and still need a Mac or cloud Mac for iOS, for a few hundred lines of native code.

## 11. Files

```
streakdesk/
  package.json            # "start": "node agent/server.js", dep: ws
  agent/
    server.js             # HTTP static + WebSocket + pairing + config
    actions.js            # validates and dispatches actions to the platform adapter
    platform/
      index.js            # picks the adapter
      windows.js          # ShellExecuteEx, AppsFolder, owns the PowerShell helper
      helper.ps1          # SendInput / media / lock helper (stdin JSON lines)
      linux.js            # gio, xdg-open, MPRIS, wpctl/pactl, portal/xdotool, loginctl
    apps.js               # catalog + icon cache (scan is per platform)
    weather.js            # Open-Meteo fetch + cache
    photos.js             # photo folder index, EXIF, /photos/<id> serving
    # runtime data: %LOCALAPPDATA%\StreakDesk on Windows, XDG dirs on Linux (§8): config.json, config.backup.json, tokens.json (hashes), catalog.json, icons/
  web/
    index.html
    app.js                # socket, rendering, edit mode
    layout.js             # computeLayout() — pure, no DOM
    widgets.js            # clock, calendar, weather
    styles.css
    icons/lucide/*.svg    # vendored subset + LICENSE
    fonts/                # Inter, bundled (no Google Fonts: CSP and LAN-only)
    manifest.webmanifest
    apple-touch-icon.png
    icon-192.png, icon-512.png  # Android manifest icons
  packaging/linux/streakdesk.service
  test/
    layout.test.js        # node --test: the iOS and Android cases in §2, plus pack() for tile sizes
    validate.test.js      # node --test: config validation + hotkey parsing
  README.md               # install on Windows and Linux, pair, add to home screen on iOS and Android, stay-awake tips
```

## 12. Config shape

The exact shape, limits and validation rules live in `docs/BUILD.md` ("Config"). In short:

```json
{
  "version": 1,
  "revision": 12,
  "clock": { "city": "Cape Town", "h24": true },
  "weather": { "city": "Cape Town", "units": "C" },
  "photos": { "intervalSec": 20, "shuffle": true, "pan": true, "showClock": true, "showWeather": false,
              "night": { "enabled": false, "from": "23:00", "to": "07:00" } },
  "buttons": [
    { "id": "b_4f1a9c2e77d0", "label": "Spotify", "size": "1x1",
      "action": { "type": "app", "appId": "app_0123456789abcdef01234567" } },
    { "id": "b_91c3aa0b5e12", "label": "Play", "size": "2x1", "icon": "play",
      "action": { "type": "media", "key": "playpause" } },
    { "id": "b_7730fbd1c9a4", "label": "Mic", "size": "2x1", "icon": "mic",
      "action": { "type": "hotkey", "keys": "ctrl+shift+m", "toggle": true, "onAir": true } },
    { "id": "b_0e5d2c8841f6", "label": "Apps", "icon": "folder",
      "action": { "type": "folder", "children": [] } },
    { "id": "b_5c2e91d0a7f3", "label": "", "size": "2x2",
      "action": { "type": "widget", "widget": "volume", "target": "mixer" } }
  ]
}
```

`icon` is a name from `web/icons.js`. App buttons ignore it and load `/icons/<appId>.png`. There is no theme setting: the look is fixed.

## 13. Milestones

**Phase 1: the PC hosts the app, the device browses to it.** Nothing to install or sign on the phone: open `http://<pc>:7777` (or scan the QR code the agent shows on the PC) and add it to the Home Screen. Milestones 1–7 below.
**Phase 1.1: HTTPS from the PC.** The agent creates a local certificate authority (CA), installed once on each device. A secure page unlocks the Screen Wake Lock API (screen stays on, to be confirmed on a real iPhone Home Screen app), a real installed app on Android, and encrypted pairing. Devices pair again, because the address changes from http to https.
**Phase 2: native shells** (milestone 8), only for what phase 1 can't do: iPhone haptics, finding the PC automatically, and keeping the screen on where Wake Lock fails. They load the same web app, so phase 1 work carries over unchanged.

1. **Agent skeleton**: static server, WebSocket, pairing, config load/save with validation. Gate: on a real iPhone, iPad and Android phone, launch from the Home Screen icon, pair, background the app and resume; it must reconnect without re-pairing. Startup and storage work on Windows and Linux.
2. **Layout**: `computeLayout()` + `pack()` + tests incl. Android fixtures and tile sizes, grid renders with placeholder tiles, adapts live on rotate.
3. **Actions**: platform adapter; Windows PowerShell helper; Linux backends incl. opt-in Wayland input and capability reporting. All action types work from the grid on both.
4. **Apps + icons**: Start Menu/AppsFolder scan on Windows, Desktop Entry scan and icon themes on Linux, starter deck on first run.
5. **Edit mode**: add / edit / delete / reorder / folders, sync across devices.
6. **Widgets**: clock, calendar, weather.
6b. **Photo mode**: folder index and serving, slideshow, idle start, night schedule, empty and offline states.
7. **Polish**: a QR code for the deck's address in the agent's console and tray, reference styling, press feedback, reconnect pill, Linux autostart, Android full screen and Back handling, README for both PCs and both phone families.
8. **Native shells (phase 2)**: Android WebView shell, then the iOS xtool shell, with keep-awake, haptics and mDNS discovery; the agent advertises `_streakdesk._tcp`.

### Phase 1 as built

Phase 1 (milestones 1 to 7) is built. Where the code is simpler than the text above, the code is right for now and the gap is listed here:

- **Node**: runs on Node 22 or newer (the text says 24 LTS; 24 is still the one to install).
- **Windows firewall**: the agent does not create a firewall rule. It prints the command for the user to run. It never elevates itself.
- **Linux, Wayland keys**: no RemoteDesktop portal yet. Hotkeys and text use `xdotool` on X11 and `ydotool` on Wayland (the user's `ydotoold`, or one the host starts when `/dev/uinput` is open to the user); without them the tiles show as unavailable.
- **Linux**: network trust is checked at start only (not on change), and there is no approved-networks list yet.
- **Website tiles**: use the globe icon. The favicon route (and the Google note that goes with it) is not built.
- **Edit mode**: reorder is by Move earlier / Move later buttons, not drag.
- **Photo mode**: slow pan and the "start at a set time" schedule are not built; idle start, night clock, shuffle, two-up portraits and offline cycling are.
- **Pairing without a keyboard**: `node agent/main.js --pair` opens a pairing window at start (for a service or a task with no console input). No tray icon yet: the QR code is in the console.
- **Review fixes done** (Codex Sol and an Opus security review, 5 Dec 2026): a bad request can no longer crash the agent; a revoked device is cut off at once; a deck file that cannot be read stops the start instead of being replaced; a press that waited too long on Windows is dropped, not sent late; an editor no longer overwrites another device's change without a warning; Android Back closes the open sheet, folder or photo mode.
- **Review items still open**: the network is checked at start only, on both PCs (a laptop moved to another network with the same address range keeps serving until restart); on Linux a launch that fails after it starts still shows as sent, and a service install has no pairing command (run it once in a terminal to pair); icon names are not checked against the icon list (an unknown name shows the default icon).
- **Not yet tried on real hardware**: a real Linux PC, a real iPhone, iPad or Android device. The milestone 1 gate (pair, background, resume without pairing again) still needs those.

## 14. Done when

- Opening the URL on an iPhone, an iPad, an Android phone and an Android tablet (both orientations) gives a layout with no overflow, no scrollbars, nothing under the notch or home bar, and tiles at least 72pt.
- Rotating the device re-lays out within one frame, without reload.
- Every action type works from a tap; a warm press-to-acknowledge round trip on home Wi-Fi is under 100ms (measured separately from how long an app takes to open).
- Adding an app from the picker shows its real icon.
- An edit on the iPad appears on the iPhone without refresh.
- An unpaired device cannot press buttons, read config, list or fetch photos, or fetch icons.
- Security tests in `npm test`: a wrong `Host` or `Origin` is rejected; any message other than `hello` or `pair` before auth closes the socket; a stale press runs nothing and returns `stale`; a photo id whose file now points outside the folder (symlink) returns 404; a token in a query string is ignored; every page carries the CSP header.
- Android: full screen, Back gesture, display cutouts, no pull-to-refresh, and large text all behave.
- Linux: tested on GNOME and KDE under Wayland and on X11, including denied and revoked input permission, no media player, native/Flatpak/Snap app launches, icon fallback, session lock, refusing a public network, recovery from a failed save, and the service stopping at logout.
- Tile sizes: a 2×2, a 2×1 and a 1×2 render at the same size on iPhone and iPad and never overflow the grid; changing a size on one device shows on the others.
- Photo mode: the first tap after it starts never triggers a tile; a 30-minute slideshow on an iPad and an Android tablet shows no blank frame between photos.
- `npm test` passes: the layout cases in §2 incl. Larger tiles, item count not changing tile size, grid-only and too-small, config validation, hotkey parsing; plus integration tests for device revocation, two devices saving at once, a blocked file replace, a shortcut with a custom icon, and launching a packaged app.

## 15. Out of scope for v1

Mac agent, OBS/Discord/Twitch plugin integrations, multi-step macros, per-button colours, multiple profiles, HTTPS/WSS (planned for **phase 1.1**: an agent-generated local CA installed once per device would give Android a real installed app, Wake Lock on both phone families, and encrypted pairing; it changes the origin, so devices pair again; required before use beyond a trusted home LAN), App Store and TestFlight distribution (the phase 2 native shells are sideloaded), cloud sync, cloud photo sources (Google Photos, iCloud), sleep/shutdown buttons. All can be added later without changing the architecture.
