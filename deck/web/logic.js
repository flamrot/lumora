// Pure client logic. No DOM or browser globals at top level, so node --test can import it.

// Copy of the key vocabulary in deck/keys.json (MODIFIERS, ALIASES, KEYS). Keep the two in step:
// the host re-validates on save, this copy only gives instant feedback in the edit sheet.
export const MODIFIERS = ['ctrl', 'alt', 'shift', 'win'];
const ALIASES = { control: 'ctrl', super: 'win', meta: 'win', cmd: 'win', windows: 'win', option: 'alt', escape: 'esc', return: 'enter', del: 'delete', ins: 'insert', pgup: 'pageup', pgdn: 'pagedown', spacebar: 'space', ' ': 'space' };
const NAMED = ['space', 'enter', 'tab', 'esc', 'backspace', 'delete', 'insert', 'home', 'end', 'pageup', 'pagedown', 'up', 'down', 'left', 'right', 'printscreen', 'pause', 'capslock'];
const PUNCT = ['-', '=', '[', ']', '\\', ';', "'", ',', '.', '/', '`'];
export const KEYS = [
  ...'abcdefghijklmnopqrstuvwxyz0123456789',
  ...Array.from({ length: 24 }, (_, i) => 'f' + (i + 1)),
  ...NAMED, ...PUNCT,
];

// "M", " F5 ", "Escape" -> 'm', 'f5', 'esc'; null when the key is not in the vocabulary.
export function normKey(k) {
  if (typeof k !== 'string' || !k) return null;
  const s = k === ' ' ? ' ' : k.trim().toLowerCase();
  const v = ALIASES[s] || s;
  return KEYS.includes(v) ? v : null;
}

// (['shift','ctrl'], 'M') -> 'ctrl+shift+m', or null if the key is invalid.
export function buildHotkey(mods, key) {
  const k = normKey(key);
  if (!k) return null;
  const m = MODIFIERS.filter(x => mods.includes(x));
  return [...m, k].join('+');
}

export function splitHotkey(keys) {
  const parts = String(keys || '').toLowerCase().split('+').map(s => ALIASES[s.trim()] || s.trim()).filter(Boolean);
  const key = parts.pop() || '';
  return { mods: MODIFIERS.filter(m => parts.includes(m)), key };
}

const keyName = k => k.length === 1 ? k.toUpperCase() : /^f\d+$/.test(k) ? k.toUpperCase()
  : ({ esc: 'Esc', pageup: 'Page Up', pagedown: 'Page Down', printscreen: 'Print Screen', capslock: 'Caps Lock' })[k] || k[0].toUpperCase() + k.slice(1);
export const modName = (m, platform) => platform === 'macos' && (m === 'win' || m === 'alt') ? (m === 'win' ? 'Cmd' : 'Option')
  : m === 'win' ? (platform === 'linux' ? 'Super' : 'Win') : m[0].toUpperCase() + m.slice(1);

// 'ctrl+shift+m' -> 'Ctrl + Shift + M' (Win shown as Super on Linux, Cmd on macOS; Alt as Option on macOS).
export function hotkeyLabel(mods, key, platform) {
  const k = normKey(key);
  return [...MODIFIERS.filter(m => mods.includes(m)).map(m => modName(m, platform)), k ? keyName(k) : (key || '…')].join(' + ');
}

// Discord presets for the hotkey form: [chip, key, icon, label, onAir]. Bare F13/F14: no keyboard has
// them, so no game reacts. The user records the same key once under Discord's Keybinds by tapping the tile.
export const DISCORD = [['Mute mic', 'f13', 'mic', 'Discord mic', true], ['Deafen', 'f14', 'phones', 'Headset', false]];

// ---- config edits. Each returns a new config; the input is never changed. ----

const clone = v => structuredClone(v);

// The button list a device is rooted at: the deck with this id, else Main (cfg.buttons), also when the deck was deleted elsewhere.
export const rootOf = (cfg, deckId) => (deckId && cfg.decks?.find(d => d.id === deckId)?.buttons) || cfg.buttons;

// The helpers below take the device's deck id as their last, optional argument ('' or undefined = Main).
export function listOf(cfg, folderId, deck) {
  const root = rootOf(cfg, deck);
  if (!folderId) return root;
  const f = root.find(b => b.id === folderId && b.action.type === 'folder');
  return f ? f.action.children : null;
}

// -> { list, index, button, parentId } or null. Searches the deck's root and one folder level.
export function locate(cfg, id, deck) {
  const root = rootOf(cfg, deck);
  let i = root.findIndex(b => b.id === id);
  if (i >= 0) return { list: root, index: i, button: root[i], parentId: null };
  for (const f of root) {
    if (f.action.type !== 'folder') continue;
    i = f.action.children.findIndex(b => b.id === id);
    if (i >= 0) return { list: f.action.children, index: i, button: f.action.children[i], parentId: f.id };
  }
  return null;
}

// Replace the button with the same id wherever it is, or append it to the folder (root when null).
export function upsertButton(cfg, folderId, btn, deck) {
  const c = clone(cfg);
  const at = locate(c, btn.id, deck);
  if (at) at.list[at.index] = clone(btn);
  else (listOf(c, folderId, deck) || rootOf(c, deck)).push(clone(btn));
  return c;
}

export function removeButton(cfg, id, deck) {
  const c = clone(cfg);
  const at = locate(c, id, deck);
  if (!at) return { config: c, removed: null };
  at.list.splice(at.index, 1);
  return { config: c, removed: { button: at.button, parentId: at.parentId, index: at.index } };
}

// Undo a removeButton. If the folder it lived in is gone, it goes back at the end of the root.
export function restoreButton(cfg, removed, deck) {
  const c = clone(cfg);
  if (locate(c, removed.button.id, deck)) return c;
  const list = listOf(c, removed.parentId, deck);
  if (list) list.splice(Math.min(removed.index, list.length), 0, clone(removed.button));
  else rootOf(c, deck).push(clone(removed.button));
  return c;
}

export function moveButton(cfg, id, delta, deck) {
  const c = clone(cfg);
  const at = locate(c, id, deck);
  if (!at || !delta) return c;
  const to = Math.max(0, Math.min(at.list.length - 1, at.index + delta));
  at.list.splice(at.index, 1);
  at.list.splice(to, 0, at.button);
  return c;
}

// ---- decks: Main is cfg.buttons, the rest are cfg.decks = [{ id, name, buttons }] (at most MAX_DECKS) ----

export const MAX_DECKS = 8;
export const deckChoices = cfg => [['', 'Main'], ...(cfg.decks || []).map(d => [d.id, d.name])];
// Buttons in a list, folders' children included.
export const countButtons = list => list.reduce((n, b) => n + 1 + (b.action.type === 'folder' ? b.action.children.length : 0), 0);

// A new empty deck, or the config unchanged when there are already MAX_DECKS or the name is empty.
export function addDeck(cfg, name, id = newId(undefined, 'd_')) {
  const n = clip24(String(name).trim());
  if (!n || (cfg.decks || []).length >= MAX_DECKS) return cfg;
  return { ...clone(cfg), decks: [...clone(cfg.decks || []), { id, name: n, buttons: [] }] };
}
export function renameDeck(cfg, id, name) {
  const n = clip24(String(name).trim());
  return !n || !cfg.decks?.some(d => d.id === id) ? cfg : { ...clone(cfg), decks: cfg.decks.map(d => d.id === id ? { ...clone(d), name: n } : clone(d)) };
}
// Drops the deck and its buttons. Main ('' or an unknown id) cannot be removed.
export const removeDeck = (cfg, id) => cfg.decks?.some(d => d.id === id) ? { ...clone(cfg), decks: clone(cfg.decks.filter(d => d.id !== id)) } : cfg;

// 'b_' (or the prefix, 'd_' for decks) + 10 base36 chars. rand(n) must return n random bytes.
// The host always sends km/h (windKmh); show mph when the weather is in °F.
export const windText = w => w.units === 'F' ? Math.round(w.windKmh / 1.609344) + ' mph' : Math.round(w.windKmh) + ' km/h';

export function newId(rand = n => crypto.getRandomValues(new Uint8Array(n)), prefix = 'b_') {
  return prefix + Array.from(rand(10), b => (b % 36).toString(36)).join('');
}

// Deck items for the current view: Back first inside a folder, Add last in edit mode.
export function deckItems(cfg, folderId, edit, deck) {
  const out = [];
  const root = rootOf(cfg, deck);
  const f = folderId && root.find(b => b.id === folderId);
  if (f) out.push({ kind: 'back', id: '__back', label: f.label || 'Folder' });
  for (const b of (f ? f.action.children : root)) out.push({ kind: 'btn', id: b.id, size: b.size, b });
  if (edit) out.push({ kind: 'add', id: '__add' });
  return out;
}

// ---- tile appearance ----

export const CAT = { media: '#7cdef0', hotkey: '#f6e88b', url: '#8fb0ff', text: '#8fb0ff', folder: '#8fb0ff', photo: '#8fb0ff', system: '#e9ecf2', lumora: '#e9ecf2' };
const MEDIA_ICON = { playpause: 'play', next: 'next', prev: 'prev', mute: 'mute', volup: 'vup', voldown: 'vdown' };
// Lumora commands the editor knows: [cmd, select label, default tile label, icon].
export const LUMORA = [['save-replay', 'Save replay', 'Save replay', 'replay'], ['toggle-record', 'Start or stop recording', 'Record', 'record'], ['toggle-overlay', 'Show or hide overlay', 'Overlay', 'overlay'], ['toggle-mic', 'Mute or unmute mic', 'Mic', 'mic'],
  ['power-saver', 'Power: saver', 'Power saver', 'leaf'], ['power-balanced', 'Power: balanced', 'Power balanced', 'balance'], ['power-performance', 'Power: performance', 'Power performance', 'bolt'], ['scene', 'Lighting scene', 'Lighting scene', 'sun'],
  ['toggle-replay', 'Turn instant replay on or off', 'Replay buffer', 'buffer'], ['brightness-up', 'Lights: brighter', 'Brighter', 'brightup'], ['brightness-down', 'Lights: dimmer', 'Dimmer', 'brightdown'], ['next-effect', 'Lights: next effect', 'Next effect', 'effect']];
const lumoraRow = cmd => LUMORA.find(r => r[0] === cmd);
// Cuts at a code point, never over 24 UTF-16 units (the host counts units, deck/src/validate.rs js_len), so no lone surrogate.
export function clip24(s) {
  let out = '';
  for (const c of s) { if (out.length + c.length > 24) break; out += c; }
  return out;
}
// Why a button cannot change to type `type`, or '' when it can: a folder with buttons in it would lose them.
// True while a stale reply named a newer revision (need) than the config this phone has shown (rev): saving now would overwrite it.
export const waitingForRev = (need, rev) => need != null && !(rev >= need);
// Children of the folder with this id, so a retried save keeps buttons added meanwhile.
export const folderChildren = (cfg, id, deck) => locate(cfg, id || '', deck)?.button.action.children || [];
export const folderBlock = (orig, type) => orig?.action.type === 'folder' && type !== 'folder' && orig.action.children.length ? `Delete the ${orig.action.children.length === 1 ? 'button' : orig.action.children.length + ' buttons'} in this folder first, or keep this a folder.` : '';
export const lumoraLabel = (cmd, scene) => cmd === 'scene' && scene ? clip24(scene) : lumoraRow(cmd)?.[2] || 'Lumora';
// '' when the action is valid: a known cmd, and a scene of 1..40 chars when and only when cmd is "scene".
export function lumoraError(a) {
  if (!lumoraRow(a?.cmd)) return 'Choose a Lumora feature.';
  if (a.cmd !== 'scene') return 'scene' in a ? 'Only the lighting scene feature takes a scene.' : '';
  return typeof a.scene === 'string' && a.scene.length >= 1 && a.scene.length <= 40 ? '' : 'Choose a lighting scene.';
}
// A reading is fresh while its monotonic arrival time (live.at, performance.now()) is under 5 s old and the socket is up.
export const liveFresh = (live, now, online) => !!online && !!live && now - live.at < 5000;
// The class a lumora tile takes from a fresh live: 'air' | 'muted' | 'on' | '' (known, not active), or null when the tile has no state or the PC cannot tell.
export function lumoraState(a, live) {
  if (!live) return null;
  const bool = v => typeof v === 'boolean';
  switch (a.cmd) {
    case 'toggle-record': return bool(live.recording) ? live.recording ? 'air' : '' : null;
    case 'toggle-mic': return bool(live.micMuted) ? live.micMuted ? 'muted' : '' : null;
    case 'toggle-overlay': return bool(live.overlay) ? live.overlay ? 'on' : '' : null;
    case 'toggle-replay': return bool(live.replay) ? live.replay ? 'on' : '' : null;
    case 'power-saver': case 'power-balanced': case 'power-performance': return typeof live.power === 'string' ? live.power === a.cmd.slice(6) ? 'on' : '' : null;
    case 'scene': return typeof live.scene === 'string' ? live.scene === a.scene ? 'on' : '' : null;
    default: return null;
  }
}

// ---- PC stats from `live` ----
const has = v => Number.isFinite(v);
// cpu/gpu are judged by temperature (warm 70, hot 85), ram by load (warm 80, hot 92); unknown is ok.
export const statLevel = (k, v) => !has(v) ? 'ok' : v >= (k === 'ram' ? 92 : 85) ? 'hot' : v >= (k === 'ram' ? 80 : 70) ? 'warm' : 'ok';
// One entry per load reading that exists: { k, v: load, t: temperature or null, level }.
export const statRows = live => ['cpu', 'gpu', 'ram'].filter(k => has(live?.[k])).map(k => {
  const t = k === 'ram' || !has(live[k + 'Temp']) ? null : live[k + 'Temp'];
  return { k, v: live[k], t, level: statLevel(k, k === 'ram' ? live.ram : t) };
});
export const statsAria = (live, stale) => (stale ? 'Readings are out of date. ' : '') + [...statRows(live).map(r => `${r.k.toUpperCase()} ${Math.round(r.v)} percent${r.t == null ? '' : `, ${Math.round(r.t)} degrees`}`), ...has(live?.fps) ? [`${Math.round(live.fps)} FPS`] : []].join('. ') + '.';
// The phone portrait strip's single reading: fps, else GPU temperature, else CPU load, else ''.
export const stripReading = live => has(live?.fps) ? `${Math.round(live.fps)} FPS` : has(live?.gpuTemp) ? `GPU ${Math.round(live.gpuTemp)}°` : has(live?.cpu) ? `CPU ${Math.round(live.cpu)}%` : '';

export const defaultIcon = a => a.type === 'media' ? MEDIA_ICON[a.key] || 'play'
  : a.type === 'lumora' ? lumoraRow(a.cmd)?.[3] || 'key'
  : ({ hotkey: 'key', url: 'globe', text: 'text', folder: 'folder', photo: 'image', system: 'lock', app: 'app' })[a.type] || 'key';

export const LETTERS = ['#b15a6d', '#99673e', '#766bb3', '#447e7e', '#6273a2', '#9e5f88', '#8469a2', '#647c57'];
export function letterColor(name) {
  let h = 0;
  for (const ch of String(name)) h = (h * 31 + ch.codePointAt(0)) >>> 0;
  return LETTERS[h % LETTERS.length];
}

// Toggle tiles keep an assumed state per device. Default is on, as in the prototype.
export function toggleView(b, on, iconNames = []) {
  const base = b.icon || 'key';
  const off = iconNames.includes(base + 'off') ? base + 'off' : base;
  const [onW, offW] = base === 'mic' ? ['live', 'muted'] : ['on', 'off'];
  const word = on ? onW : offW;
  const air = on && !!b.action.onAir;
  const label = b.label || 'Hotkey';
  return {
    icon: on ? base : off,
    label: air ? label : `${label} ${word}`,
    cls: air ? 'air' : on ? '' : 'muted',
    live: air,
    word,
    aria: `${label}, ${word}`,
  };
}

// WMO weather code -> an icon from web/icons.js. Only sun and partly exist, so anything
// beyond clear sky uses the cloud icon and the text says what it is.
export const wmoIcon = code => (code === 0 || code === 1) ? 'sun' : 'partly';

// ---- time ----

const mins = s => { const [h, m] = String(s).split(':').map(Number); return h * 60 + m; };
// True when date's local time is within [from, to). Overnight ranges (23:00 -> 07:00) wrap.
export function nightActive(date, from, to) {
  const n = date.getHours() * 60 + date.getMinutes(), a = mins(from), b = mins(to);
  if (a === b || Number.isNaN(a) || Number.isNaN(b)) return false;
  return a < b ? n >= a && n < b : n >= a || n < b;
}

export function clockText(date, h24) {
  const m = String(date.getMinutes()).padStart(2, '0');
  if (h24) return String(date.getHours()).padStart(2, '0') + ':' + m;
  return ((date.getHours() % 12) || 12) + ':' + m;
}

export const backoff = attempt => [1000, 2000, 5000, 10000][Math.min(attempt, 3)];

// ---- photos ----

// Shuffled (or folder-order) queue without repeats until every id was shown once.
export function createQueue(ids, shuffle, rand = Math.random) {
  let order = [], last = null, cycle = 0;
  const refill = () => {
    cycle++;
    order = ids.slice();
    if (shuffle) {
      for (let i = order.length - 1; i > 0; i--) { const j = Math.floor(rand() * (i + 1)); [order[i], order[j]] = [order[j], order[i]]; }
      if (order.length > 1 && order[0] === last) order.push(order.shift());
    }
  };
  return {
    next() { if (!ids.length) return null; if (!order.length) refill(); last = order.shift(); return last; },
    peek() { if (!ids.length) return null; if (!order.length) refill(); return order[0]; },
    setIds(next) { ids = next.slice(); order = order.filter(id => ids.includes(id)); },
    get size() { return ids.length; },
    get cycle() { return cycle; }, // counts refills, so callers can tell the list wrapped
  };
}

// Full-bleed when the photo's aspect is within 25% of its slot, otherwise contain on a dark matte.
export function fitMode(w, h, slotW, slotH) {
  const r = (w / h) / (slotW / slotH);
  return r >= 0.75 && r <= 1.25 ? 'cover' : 'contain';
}

export const isPortrait = p => !!p && p.h > p.w;
export const shouldPair = (screenLandscape, a, b) => screenLandscape && isPortrait(a) && isPortrait(b);

// ---- per-device settings in localStorage ----

export function normLocal(v) {
  const o = v && typeof v === 'object' && !Array.isArray(v) ? v : {};
  const toggles = {};
  if (o.toggles && typeof o.toggles === 'object') for (const [k, x] of Object.entries(o.toggles)) if (typeof x === 'boolean') toggles[k] = x;
  return {
    token: typeof o.token === 'string' && o.token ? o.token : null,
    deviceName: typeof o.deviceName === 'string' ? o.deviceName.slice(0, 40) : '',
    bigTiles: o.bigTiles === true,
    gridOnly: o.gridOnly === true,
    stats: o.stats !== false,
    hintDone: o.hintDone === true,
    deck: typeof o.deck === 'string' && /^d_[A-Za-z0-9_-]{8,40}$/.test(o.deck) ? o.deck : '',
    toggles,
    photoIdleMin: [0, 5, 10, 15].includes(o.photoIdleMin) ? o.photoIdleMin : 0,
  };
}

export function guessDeviceName(ua = '', touchPoints = 0) {
  if (/iPad/.test(ua) || (/Macintosh/.test(ua) && touchPoints > 1)) return 'iPad';
  if (/iPhone/.test(ua)) return 'iPhone';
  if (/Android/.test(ua)) return /Mobile/.test(ua) ? 'Android phone' : 'Android tablet';
  return 'Browser';
}
