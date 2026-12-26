// Lumora Deck client entry: connection, layout, deck rendering, presses, status bar and toasts.
import { computeLayout, pack, dims, panels } from './layout.js';
import { ICONS } from './icons.js';
import { h, icon, place, say } from './dom.js';
import * as L from './logic.js';
import { createNet, authBlob } from './net.js';
import { clockEl, calendarEl, weatherEl, stripWeather, statsEl, updateStats, tick } from './widgets.js';
import { openEditor, openSettings, onConfig as editOnConfig, onLumora as editOnLumora } from './edit.js';
import { startPhoto, endPhoto, photoActive, photoOnLayout, photoOnNet, initPhoto } from './photo.js';
import { volTile, updateVol, volTap, volBusy, volLater } from './vol.js';

// ---- per-device settings ----
const STORE = 'lumora-deck';
function readLocal() { try { return JSON.parse(localStorage.getItem(STORE) || 'null'); } catch { return null; } }
export const P = L.normLocal(readLocal());
export function saveLocal() { try { localStorage.setItem(STORE, JSON.stringify(P)); } catch { /* private mode or full: settings last for this visit */ } }

export const isIOS = /iPad|iPhone|iPod/.test(navigator.userAgent) || (/Macintosh/.test(navigator.userAgent) && navigator.maxTouchPoints > 1);
const isAndroid = /Android/.test(navigator.userAgent);
const ICON_LIST = Object.keys(ICONS);

export const S = {
  view: 'boot',          // boot | pair | conn | deck
  config: null, caps: {}, apps: null, appSet: null, weather: null,
  pc: null, device: null, photosDir: '', live: null, audio: null, lumora: null, // lumora: { cmds, scenes } once the host has said
  online: false, page: 0, pages: 1, folder: null, folderPage: 0, edit: false,
  L: null, ins: { t: 0, r: 0, b: 0, l: 0 }, pending: 0, sheet: null, down: null,
  lastActivity: Date.now(),
};
export const pcName = () => S.pc?.name || 'your PC';

const appRoot = document.getElementById('app');
export const root = h('div');
let introDone = false;
root.style.position = 'absolute';
root.style.inset = '0';
appRoot.append(root);

// ---- network ----
let pairMsg = null, pairUI = null;
export const net = createNet({
  onOpen() {
    if (P.token) net.send({ t: 'hello', token: P.token });
    else if (pairMsg) net.send(pairMsg);
  },
  onMessage,
  onDown() {
    const was = S.online;
    S.online = false; if (S.live) S.live.at = -Infinity; if (S.audio) S.audio.at = -Infinity; // expired, not dropped: the panel stays (dimmed), tiles lose their state
    if (pairUI && pairMsg) { pairUI.fail("Can't reach your PC. Check Lumora Deck is running, then enter the code again."); pairMsg = null; net.stop(); }
    if (S.view === 'conn') showConn(true);
    if (S.view === 'deck') { render(); if (was) toast('err', `Lost connection to ${pcName()}. Retrying…`, null, 4000); }
    photoOnNet(false);
  },
});

// Highest config revision shown on this connection; pushes can arrive out of order, an older one is ignored.
let shownRev = -1;

function onMessage(m) {
  switch (m.t) {
    case 'paired':
      P.token = m.token;
      P.deviceName = pairMsg?.name || P.deviceName;
      pairMsg = null;
      saveLocal();
      pairUI?.good();
      break;
    case 'ready': {
      const again = !!S.pc;
      S.pc = m.pc; S.device = m.device; S.photosDir = m.photosDir || '';
      S.online = true; if (S.live) S.live.at = -Infinity; if (S.audio) S.audio.at = -Infinity;
      shownRev = -1; // a restarted host may have gone back to an older revision (backup restore)
      net.resetBackoff();
      for (const [k, v] of appIcons) if (v === null) appIcons.delete(k); // retry failed icons after a reconnect
      loadApps(false);
      if (again && S.view === 'deck') say(`Reconnected to ${pcName()}`);
      photoOnNet(true);
      break;
    }
    case 'config':
      if (!(m.config?.revision >= shownRev)) break;
      shownRev = m.config.revision;
      // Entrance animation once, on the first deck this page shows; removed so later renders do not replay it.
      if (!S.config && !introDone) { introDone = true; root.classList.add('deck-intro'); setTimeout(() => root.classList.remove('deck-intro'), 1200); }
      S.config = m.config;
      if (P.deck && !S.config.decks?.some(d => d.id === P.deck)) { P.deck = ''; saveLocal(); } // deleted on another device: back to Main
      if (S.folder && !L.listOf(S.config, S.folder, P.deck)) S.folder = null;
      if (S.view === 'pair') setTimeout(goDeck, 1200);
      else if (S.view !== 'deck') goDeck();
      else render();
      editOnConfig();
      break;
    case 'capabilities': S.caps = m.caps || {}; render(); break;
    case 'lumora': S.lumora = { cmds: Array.isArray(m.cmds) ? m.cmds : [], scenes: Array.isArray(m.scenes) ? m.scenes : [] }; render(); editOnLumora(); break;
    case 'weather': S.weather = m.data || null; render(); break;
    case 'live': S.live = { ...m, at: performance.now() }; liveSync(); break;
    case 'audio': S.audio = { ...m, at: performance.now() }; if (S.view === 'deck') updateVol(); break;
    case 'error':
      if (m.error === 'unauthorized') forget('This device is no longer paired with the PC. Enter a new code to connect again.');
      else if (m.error === 'bad-pin' && pairUI) {
        pairMsg = null; net.stop();
        pairUI.fail(m.triesLeft > 0
          ? `That code didn't match. Check the code on your PC. ${m.triesLeft} ${m.triesLeft === 1 ? 'try' : 'tries'} left.`
          : 'This device used its 5 tries. In Lumora on your PC, open Deck and choose Pair a device to open a new pairing window.');
      } else if (m.error === 'pairing-closed' && pairUI) {
        pairMsg = null; net.stop();
        pairUI.fail('Pairing is closed. In Lumora on your PC, open Deck and choose Pair a device, then enter the new code.');
      } else if (pairUI && pairMsg) { // any other answer to a pair (e.g. 'failed'): don't wait forever
        pairMsg = null; net.stop();
        pairUI.fail('The PC could not save this device. Try again.');
      }
      break;
  }
}

export async function loadApps(refresh) {
  const r = await net.request({ t: 'listApps', refresh: !!refresh }, refresh ? 30000 : 15000);
  if (r.t !== 'apps') return false;
  S.apps = r.apps || [];
  S.appSet = new Set(S.apps.map(a => a.appId));
  render();
  return true;
}

export function forget(message) {
  P.token = null;
  saveLocal();
  net.stop();
  endPhoto(true); // overlay, timers and blobs must not outlive the config
  closeCover(true);
  S.online = false; S.live = null; S.audio = null; S.config = null; S.pc = null; S.edit = false; S.folder = null;
  syncHistory();
  for (const v of appIcons.values()) if (typeof v === 'string') URL.revokeObjectURL(v);
  appIcons.clear();
  showPair(message);
}

// ---- app icons: authenticated fetch -> blob URL, cached per appId ----
const appIcons = new Map(); // appId -> url | null (failed) | Promise
export function appIcon(appId, onReady) {
  const v = appIcons.get(appId);
  if (typeof v === 'string') return v;
  if (v === undefined && P.token) {
    appIcons.set(appId, authBlob(`/icons/${appId}.png`, P.token)
      .then(u => { appIcons.set(appId, u); }, () => { appIcons.set(appId, null); }));
  }
  const p = appIcons.get(appId);
  if (p instanceof Promise && onReady) p.then(() => { const u = appIcons.get(appId); if (typeof u === 'string') onReady(u); });
  return null;
}
export const cachedIcon = appId => { const v = appIcons.get(appId); return typeof v === 'string' ? v : null; };
export const appName = id => S.apps?.find(a => a.appId === id)?.name || '';

export function letterEl(name, px) {
  const el = h('span', { class: 'letter', text: (name.trim()[0] || '?').toUpperCase() });
  el.style.background = L.letterColor(name);
  if (px) { el.style.width = Math.round(px) + 'px'; el.style.fontSize = Math.round(px * 0.52) + 'px'; }
  return el;
}
function appImg(url, px) {
  const img = h('img', { src: url, alt: '', draggable: false });
  img.style.width = img.style.height = Math.round(px) + 'px';
  img.style.objectFit = 'contain';
  img.style.borderRadius = '22%';
  return img;
}

// ---- layout ----
const probe = h('div', { class: 'sa-probe', 'aria-hidden': 'true' });
document.body.append(probe);
function readInsets() {
  const cs = getComputedStyle(probe), n = v => parseFloat(v) || 0;
  return { t: n(cs.paddingTop), r: n(cs.paddingRight), b: n(cs.paddingBottom), l: n(cs.paddingLeft) };
}
let layoutT = 0;
function relayout() {
  clearTimeout(layoutT);
  layoutT = setTimeout(() => { S.ins = readInsets(); render(); photoOnLayout(); }, 100);
}
addEventListener('resize', relayout);
addEventListener('orientationchange', relayout);
visualViewport?.addEventListener('resize', relayout);
document.addEventListener('fullscreenchange', relayout);

// ---- rendering ----
const btnById = id => S.config && L.locate(S.config, id, P.deck)?.button;
const isToggle = b => b.action.type === 'hotkey' && b.action.toggle;
const capOf = b => { const c = S.caps?.[b.action.type]; return c && c.ok === false ? c : null; };
const lumoraMissing = a => !!S.lumora && (!S.lumora.cmds.includes(a.cmd) || (a.cmd === 'scene' && !S.lumora.scenes.includes(a.scene)));
const isMissing = b => b.action.type === 'app' ? !!S.appSet && !S.appSet.has(b.action.appId) : b.action.type === 'lumora' && lumoraMissing(b.action);
const TYPE_NAME = { app: 'App', url: 'Website', hotkey: 'Hotkey', media: 'Media', text: 'Text', folder: 'Folder', photo: 'Photo mode', system: 'Lock PC', lumora: 'Lumora', widget: 'Volume' };
export const labelOf = b => b.label || (b.action.type === 'app' ? appName(b.action.appId) : '') || (b.action.type === 'widget' ? L.volLabel(L.volTarget(b.action)) : '') || TYPE_NAME[b.action.type] || 'Button';
const showFs = () => isAndroid && document.fullscreenEnabled && !document.fullscreenElement && !matchMedia('(display-mode: standalone)').matches;

function barInner(strip) {
  const st = (txt, hint) => h('span', { class: 'status' + (S.online ? '' : ' warn') + (hint ? ' hint' : '') }, h('i'), h('span', { text: txt }));
  const btn = (cls, ic, text, aria, fn) => h('button', { class: 'bbtn' + cls, type: 'button', 'aria-label': aria, onclick: fn }, icon(ic), text);
  const out = [];
  if (S.edit) {
    out.push(st(S.online ? (strip ? '' : 'Tap a tile to change it') : (strip ? 'Offline' : `Offline. Save again when ${pcName()} is back`)));
    out.push(btn('', 'plus', strip ? null : 'Add', 'Add a button', () => openEditor(null)));
    out.push(btn('', 'settings', null, 'Settings', () => openSettings()));
    out.push(h('button', { class: 'bbtn pri', type: 'button', onclick: () => setEdit(false), text: 'Done' }));
    return out;
  }
  const hint = !P.hintDone && S.online && !strip;
  out.push(st(S.online ? (hint ? 'New here? Tap Edit to add your own buttons' : pcName()) : (strip ? 'Offline' : `Reconnecting to ${pcName()}…`), hint));
  if (showFs()) out.push(btn(' fs', 'expand', strip ? null : 'Full screen', 'Full screen', goFullscreen));
  out.push(btn(!P.hintDone && S.online ? ' pri' : '', 'pencil', strip ? null : 'Edit', 'Edit deck', () => setEdit(true)));
  return out;
}

function goFullscreen() {
  document.documentElement.requestFullscreen?.().catch(() => toast('err', 'Full screen was refused. Use Add to Home screen, or try again.'));
}

function glass(r, child) { return place(h('div', { class: 'glass' }, child), r); }

// Live readings arrive about once a second: repaint the panel in place, and rebuild the deck only when what it shows changes.
const liveFresh = () => L.liveFresh(S.live, performance.now(), S.online);
const showStats = () => P.stats && !!S.live;
let shownSig = '';
const liveSig = () => { const v = S.live, f = liveFresh(); return JSON.stringify([showStats(), f, f && [v.recording, v.replay, v.micMuted, v.overlay, v.power, v.scene], f && S.L?.mode === 'phone-portrait' && !!L.stripReading(v)]); };
function liveSync() {
  if (S.view !== 'deck' || !S.config) return;
  if (liveSig() !== shownSig) render(); else if (showStats()) updateStats(S.live, !liveFresh());
}

function widgets(lay) {
  const b = lay.widgetBox;
  if (!b) return [];
  if (lay.mode === 'phone-portrait') {
    const spacer = h('span'); spacer.style.flex = '1';
    const bar = h('div', { class: 'bar' }, barInner(true)); bar.style.position = 'static';
    const reading = showStats() && liveFresh() && L.stripReading(S.live);
    return [place(h('div', { class: 'rim' }), b),
      place(h('div', { class: 'glass strip' }, h('div', { class: 'digits', role: 'img' }), reading ? h('span', { class: 's-st', text: reading }) : h('span', { class: 'c-date' }), spacer, stripWeather(S.weather), bar), b)];
  }
  const { list, bar } = panels(lay, showStats());
  const make = { clock: () => clockEl(S.config), cal: calendarEl, wx: () => weatherEl(S.weather), st: () => statsEl(S.live, !liveFresh()) };
  return [place(h('div', { class: 'rim' }), b, 6), ...list.map(([k, r]) => glass(r, make[k]())), place(h('div', { class: 'bar' }, barInner(false)), bar)];
}

function tileEl(it, s, p, gap) {
  const k = Math.min(p.w, p.h), fs = Math.round(Math.max(11, Math.min(13, s * 0.125)) * (k > 1 ? 1.25 : 1));
  // A volume widget bigger than 1x1 holds its own controls, so outside edit mode it is a group, not a button.
  const vg = it.b?.action.type === 'widget' && !S.edit && p.w * p.h > 1;
  const el = vg ? h('div', { class: 'tile vg', 'data-id': it.id }) : h('button', { type: 'button', class: 'tile', 'data-id': it.id });
  el.style.setProperty('--d', p.c + p.r); // intro wave: delay by distance from the top-left
  el.style.gridColumn = `${p.c + 1} / span ${p.w}`;
  el.style.gridRow = `${p.r + 1} / span ${p.h}`;
  const tl = h('span', { class: 'tl' });
  tl.style.fontSize = fs + 'px';
  if (it.kind === 'add') { el.classList.add('add'); el.setAttribute('aria-label', 'Add a button'); tl.textContent = 'Add'; el.append(icon('plus'), tl); return el; }
  if (it.kind === 'back') { el.classList.add('back'); el.setAttribute('aria-label', 'Back from ' + it.label); tl.textContent = it.label; el.append(icon('back'), tl); return el; }

  const b = it.b, a = b.action;
  if (a.type === 'widget') return volTile(el, b, p, s, gap, vg);
  let label = labelOf(b), aria = label;
  if (a.type === 'app') {
    el.dataset.app = a.appId;
    const url = appIcon(a.appId, () => swapIcon(a.appId));
    el.append(url ? appImg(url, s * 0.46 * k) : letterEl(label, s * 0.46 * k));
  } else if (isToggle(b)) {
    const v = L.toggleView(b, P.toggles[b.id] !== false, ICON_LIST);
    el.append(icon(v.icon));
    if (v.live) el.append(h('span', { class: 'live', 'aria-hidden': 'true', text: 'Live' }));
    label = b.label ? v.label : label; aria = v.aria;
    if (v.cls) el.classList.add(v.cls); else el.style.setProperty('--c', L.CAT.hotkey);
  } else {
    el.append(icon(b.icon && ICONS[b.icon] ? b.icon : L.defaultIcon(a)));
    el.style.setProperty('--c', L.CAT[a.type] || '#f8f6fa');
  }
  if (b.label || a.type === 'app') { tl.textContent = label; el.append(tl); }
  if (a.type === 'folder') aria += ', folder';
  if (a.type === 'system') aria += ', hold to use';
  const miss = isMissing(b), na = !miss && capOf(b);
  if (miss) { el.classList.add('miss'); aria += a.type === 'lumora' ? `, not available in Lumora on ${pcName()}` : `, app not found on ${pcName()}`; }
  if (na) { el.classList.add('na'); aria += ', not available'; }
  if (a.type === 'lumora' && liveFresh()) {
    const ls = L.lumoraState(a, S.live);
    if (ls) el.classList.add(ls);
    if (ls === 'air') el.append(h('span', { class: 'live', 'aria-hidden': 'true', text: 'Live' }));
    if (ls !== null) el.setAttribute('aria-pressed', String(ls !== '')); // only when the PC knows; muted counts as the active state
  }
  if (S.edit) el.append(h('span', { class: 'eb', 'aria-hidden': 'true' }, icon('pencil')));
  else if (miss || na) el.append(h('span', { class: 'mb', 'aria-hidden': 'true' }, icon('alert')));
  el.setAttribute('aria-label', aria);
  return el;
}

function swapIcon(appId) {
  for (const l of document.querySelectorAll(`.tile[data-app="${CSS.escape(appId)}"] > .letter`)) {
    l.replaceWith(appImg(appIcons.get(appId), parseFloat(l.style.width) || 40));
  }
}

let toastEl = null, toastT = 0, undoAlive = false;
export function render() {
  syncHistory();
  if (S.view !== 'deck' || !S.config) return;
  if (volBusy()) return volLater(render); // a rebuild would drop the fader under the finger
  const items = L.deckItems(S.config, S.folder, S.edit, P.deck);
  const cells = items.reduce((n, t) => n + dims(t, 99, 99).reduce((x, y) => x * y), 0);
  const lay = computeLayout(innerWidth, innerHeight, S.ins, { big: P.bigTiles, gridOnly: P.gridOnly, items: cells });
  S.L = lay;
  shownSig = liveSig();
  if (lay.tooSmall) {
    root.replaceChildren(h('div', { class: 'toosmall' }, h('h1', { text: 'Screen too small' }), h('p', { text: 'Rotate the device or make the window bigger to use the deck.' })));
    return;
  }
  const pages = pack(items, lay.cols, lay.rows);
  S.pages = pages.length;
  S.page = Math.max(0, Math.min(S.page, pages.length - 1));
  const g = lay.gridBox, tw = lay.cols * lay.tile + (lay.cols - 1) * lay.gap, th = lay.rows * lay.tile + (lay.rows - 1) * lay.gap;
  const grid = h('div', { class: 'grid' + (!S.online && !S.edit ? ' off' : '') });
  grid.style.left = lay.inner.x + Math.round((lay.inner.w - tw) / 2) + 'px';
  grid.style.top = lay.inner.y + Math.round((lay.inner.h - th) / 2) + 'px';
  grid.style.gridTemplateColumns = `repeat(${lay.cols}, ${lay.tile}px)`;
  grid.style.gridAutoRows = lay.tile + 'px';
  grid.style.gap = lay.gap + 'px';
  grid.append(...pages[S.page].map(p => tileEl(p.t, lay.tile, p, lay.gap)));
  const folder = S.folder && btnById(S.folder);
  const deck = place(h('div', { class: 'deck' + (S.edit ? ' editing' : ''), id: 'deck', role: 'region', tabindex: '-1',
    'aria-label': (folder ? labelOf(folder) + ' folder' : 'Deck') + (S.pages > 1 ? `, page ${S.page + 1} of ${S.pages}` : '') }, grid), g);
  if (S.pages > 1) {
    deck.append(h('div', { class: 'dots' }, pages.map((_, i) => h('button', {
      type: 'button', 'aria-label': `Page ${i + 1} of ${S.pages}`, 'aria-current': String(i === S.page),
      onclick: () => goPage(i),
    }))));
  }
  // Grid-only has no status bar, so edit mode gets its controls as a bar inside the deck.
  if (!lay.widgetBox && S.edit) deck.append(h('div', { class: 'toast info' }, barInner(false)));
  // A rebuild must not drop keyboard focus, on a tile or on a volume fader or mute button.
  const f = root.contains(document.activeElement) ? document.activeElement : null, vk = f?.closest('[data-vk]');
  const keep = vk ? `[data-vk="${CSS.escape(vk.dataset.vk)}"] .${f.classList.contains('v-mute') ? 'v-mute' : 'vf'}` : f?.classList.contains('tile') ? `.tile[data-id="${CSS.escape(f.dataset.id)}"]` : null;
  root.replaceChildren(...widgets(lay), deck);
  if (keep) root.querySelector(keep)?.focus({ preventScroll: true });
  tick(S.config, true);
  if (toastEl?.isConnected === false && toastEl.dataset.alive) toastHost().append(toastEl);
}

const toastHost = () => root.querySelector('.strip') || root.querySelector('.bar') || root.querySelector('.deck') || root;
export function clearToast() { clearTimeout(toastT); toastEl?.remove(); toastEl = null; undoAlive = false; }
// One toast at a time, in the status bar. A live Undo toast is not replaced by a plain success.
export function toast(kind, msg, btn, ms = 2400) {
  if (undoAlive && toastEl && kind === 'ok' && !btn) { say(msg); return; }
  clearToast();
  const t = h('div', { class: 'toast ' + kind, role: kind === 'err' ? 'alert' : null, 'data-alive': '1' },
    icon(kind === 'ok' ? 'check' : kind === 'err' ? 'alert' : 'info'), h('span', { text: msg }));
  if (btn) t.append(h('button', { type: 'button', text: btn.label, onclick: () => { clearToast(); btn.fn(); } }));
  toastEl = t;
  undoAlive = !!btn?.undo;
  toastHost().append(t);
  if (kind !== 'err') say(msg);
  if (ms) toastT = setTimeout(clearToast, ms);
}

function flash(id, kind) {
  const el = root.querySelector(`.tile[data-id="${CSS.escape(id)}"]`);
  if (!el) return;
  el.classList.remove('ld', 'ok', 'err');
  void el.offsetWidth; // restart the shake when the same tile fails twice
  el.classList.add(kind);
  if (kind === 'ok') el.append(h('span', { class: 'badge', 'aria-hidden': 'true' }, icon('check')));
  setTimeout(() => { el.classList.remove(kind); el.querySelector('.badge')?.remove(); }, 1300);
}

function goPage(i) { S.page = i; render(); say(`Page ${S.page + 1} of ${S.pages}`); }

export function setEdit(on) {
  S.edit = on;
  if (on && !P.hintDone) { P.hintDone = true; saveLocal(); }
  if (!on) clearToast();
  render();
  say(on ? 'Editing. Tap a tile to change it.' : 'Done editing');
}

// ---- pressing ----
export function focusTile(id) {
  setTimeout(() => (root.querySelector(`.tile[data-id="${CSS.escape(id)}"]`) || root.querySelector('.tile') || document.getElementById('deck'))?.focus(), 20);
}

function activate(id, viaKey) {
  if (id === '__back') { const f = S.folder; S.folder = null; S.page = S.folderPage; render(); say('Back to the main deck'); if (viaKey) focusTile(f); return; }
  if (id === '__add') return openEditor(null);
  const b = btnById(id);
  if (!b) return;
  if (S.edit) return openEditor(b);
  const t = b.action.type;
  if (t === 'folder') { S.folderPage = S.page; S.folder = id; S.page = 0; render(); say(labelOf(b) + ' opened'); if (viaKey) focusTile('__back'); return; }
  if (t === 'photo') return startPhoto('tile', id);
  if (t === 'widget') return volTap(b); // only a 1x1 volume tile is a button; bigger ones have their own controls
  if (t === 'system' && S.online && !capOf(b)) {
    if (!viaKey) return toast('info', `Hold ${labelOf(b)} for a moment to lock your PC.`);
    if (Date.now() - lastLockKey < 2000) { lastLockKey = 0; return press(b); }
    lastLockKey = Date.now();
    return toast('info', 'Press again to lock your PC.', null, 2000);
  }
  press(b);
}
let lastLockKey = 0;

function editTile(b) { setEdit(true); openEditor(b); }

async function press(b, rev = S.config.revision) {
  const id = b.id, label = labelOf(b);
  if (!S.online) { flash(id, 'err'); return toast('err', `Not connected. Presses are paused until ${pcName()} is back.`); }
  const cap = capOf(b);
  if (cap) return toast('err', [cap.reason || `${TYPE_NAME[b.action.type]} isn't available on ${pcName()}.`, cap.hint].filter(Boolean).join(' '), null, 6000);
  if (isMissing(b)) {
    flash(id, 'err');
    return toast('err', b.action.type === 'lumora' ? `Lumora on ${pcName()} doesn't have ${label} any more. Edit the tile to pick another.` : `${label} isn't installed on ${pcName()} any more. Edit the tile to pick another app.`, { label: 'Edit', fn: () => editTile(b) }, 6000);
  }
  navigator.vibrate?.(10); // Android haptic on a committed press; iOS has no vibration API
  if (!P.hintDone) { P.hintDone = true; saveLocal(); render(); }
  const app = b.action.type === 'app';
  if (app) root.querySelector(`.tile[data-id="${CSS.escape(id)}"]`)?.classList.add('ld');
  S.pending++;
  const r = await net.request({ t: 'press', id, rev });
  S.pending--;
  root.querySelector(`.tile[data-id="${CSS.escape(id)}"]`)?.classList.remove('ld');
  if (r.t === 'result' && r.ok) {
    if (isToggle(b)) {
      const on = !(P.toggles[id] !== false);
      P.toggles[id] = on; saveLocal(); render();
      const v = L.toggleView(b, on, ICON_LIST);
      flash(id, 'ok');
      return toast('ok', `${label} ${v.word}`);
    }
    flash(id, 'ok');
    return toast('ok', app ? `Opening ${label} on ${pcName()}` : b.action.type === 'system' ? `${pcName()} locked` : `${label} sent`);
  }
  if (r.t === 'stale') return toast('info', 'The deck changed. Try again.');
  flash(id, 'err');
  if (r.t === 'result') {
    const e = r.error || {};
    const msg = [e.message || `${label} didn't work.`, e.hint].filter(Boolean).join(' ');
    return toast('err', msg, app && e.code === 'not-found' ? { label: 'Edit', fn: () => editTile(b) } : null, 6000);
  }
  if (r.t === 'timeout') return toast('err', `${pcName()} didn't answer within 6 seconds, so ${label} may not have run. Check the PC and try again.`, null, 6000);
  if (r.t === 'offline') return toast('err', `Lost connection to ${pcName()} before it answered. ${label} may not have run.`, null, 6000);
  toast('err', r.message || `${label} didn't work.`, null, 6000);
}

function resetToggle(b) {
  delete P.toggles[b.id]; saveLocal(); render();
  toast('info', `${labelOf(b)} state reset`);
}

// Pointer handling on the deck: press feedback, holds, swipes between pages.
let holdT = 0;
root.addEventListener('pointerdown', e => {
  if (e.button > 0 || photoActive()) return;
  const tile = e.target.closest('.tile:not(.vg)'), deck = e.target.closest('.deck');
  const clock = e.target.closest('.ck, .strip .digits');
  const d = S.down = { x: e.clientX, y: e.clientY, id: tile?.dataset.id, deck: !!deck, held: false, moved: false };
  const rev = S.config?.revision; // a held press runs the action the user saw, not a newer one
  clearTimeout(holdT);
  const hold = (ms, fn) => { holdT = setTimeout(() => { if (S.down !== d) return; d.held = true; root.querySelectorAll('.tile.pr,.tile.hold').forEach(x => x.classList.remove('pr', 'hold')); fn(); }, ms); };
  if (tile) {
    tile.classList.add('pr');
    // A mouse released outside the tile must not fire the hold; touch keeps its pointer captured so this fires only after release.
    // Dropped on pointerup/cancel (via d.off) so a release inside the tile leaves no listener behind.
    const leave = () => { if (S.down !== d) return; d.moved = true; clearTimeout(holdT); tile.classList.remove('pr', 'hold'); };
    tile.addEventListener('pointerleave', leave, { once: true });
    d.off = () => tile.removeEventListener('pointerleave', leave);
    const b = btnById(d.id);
    if (b?.action.type === 'system' && !S.edit && S.online && !capOf(b)) { tile.classList.add('hold'); hold(700, () => press(b, rev)); }
    else if (b && S.edit && isToggle(b)) hold(600, () => resetToggle(b));
  } else if (clock && !S.edit) hold(700, () => startPhoto('clock'));
  else if (deck && !S.edit && !S.L?.widgetBox && !e.target.closest('button')) hold(600, () => setEdit(true));
});
root.addEventListener('pointermove', e => {
  const d = S.down;
  if (!d || d.moved) return;
  if (Math.hypot(e.clientX - d.x, e.clientY - d.y) > 10) {
    d.moved = true;
    clearTimeout(holdT);
    root.querySelectorAll('.tile.pr,.tile.hold').forEach(x => x.classList.remove('pr', 'hold'));
  }
});
function endPress(e, cancel) {
  const d = S.down;
  if (!d) return;
  S.down = null;
  d.off?.();
  clearTimeout(holdT);
  root.querySelectorAll('.tile.pr,.tile.hold').forEach(x => x.classList.remove('pr', 'hold'));
  if (cancel) return;
  const dx = e.clientX - d.x, dy = e.clientY - d.y;
  if (d.deck && Math.abs(dx) > 40 && Math.abs(dx) > Math.abs(dy) && S.pages > 1) {
    const next = Math.max(0, Math.min(S.pages - 1, S.page + (dx < 0 ? 1 : -1)));
    if (next !== S.page) goPage(next);
    return;
  }
  if (!d.id || d.held || d.moved) return;
  activate(d.id, false);
}
root.addEventListener('pointerup', e => endPress(e, false));
root.addEventListener('pointercancel', e => endPress(e, true));
// Keyboard and assistive tech activate tiles through click with detail 0; touch and mouse go through pointerup.
root.addEventListener('click', e => {
  const tile = e.target.closest('.tile:not(.vg)');
  if (tile && e.detail === 0) activate(tile.dataset.id, true);
});
root.addEventListener('contextmenu', e => { if (e.target.closest('.tile, .ck, .strip')) e.preventDefault(); });

// ---- sheets (edit, settings): one at a time, background inert, focus in and back ----
export function openCover(panel, { opener, onClose, z } = {}) {
  closeCover(true);
  const c = h('div', { class: 'cover' }, panel);
  if (z) c.style.zIndex = z;
  c.addEventListener('pointerdown', e => { if (e.target === c) closeCover(); });
  S.sheet = { c, opener, onClose };
  root.inert = true;
  document.querySelector('.photo')?.setAttribute('inert', '');
  appRoot.append(c);
  syncHistory();
  setTimeout(() => (panel.querySelector('[aria-pressed=true]') || panel.querySelector('input,select,textarea,button'))?.focus(), 20);
  return c;
}
export function closeCover(silent) {
  const s = S.sheet;
  if (!s) return;
  S.sheet = null;
  s.c.remove();
  root.inert = photoActive(); // the deck stays inert for the whole photo session
  document.querySelector('.photo')?.removeAttribute('inert');
  s.onClose?.();
  syncHistory();
  if (!silent) setTimeout(() => s.opener?.()?.focus(), 20);
}
// Android Back closes the top layer (sheet, photo mode, folder): one history entry while any layer is open.
let histPushed = false, backing = false;
export function syncHistory() {
  if (backing) return;
  const any = !!S.sheet || photoActive() || !!S.folder;
  if (any && !histPushed) { history.pushState({ sd: 1 }, ''); histPushed = true; }
  else if (!any && histPushed) { histPushed = false; backing = true; history.back(); }
}
addEventListener('popstate', () => {
  if (backing) { backing = false; return syncHistory(); }
  if (!histPushed) return;
  histPushed = false;
  if (S.sheet) closeCover(); else if (photoActive()) endPhoto(); else if (S.folder) activate('__back', false);
  syncHistory();
});
document.addEventListener('keydown', e => { if (e.key === 'Escape' && S.sheet) { e.preventDefault(); closeCover(); } });

// ---- pairing and connection screens ----
function showPair(message) {
  S.view = 'pair';
  root.replaceChildren();
  document.querySelectorAll('.cover').forEach(c => c.remove());
  const spans = Array.from({ length: 6 }, () => h('span', { 'aria-hidden': 'true' }));
  const pin = h('input', { id: 'pin', inputmode: 'numeric', autocomplete: 'one-time-code', maxlength: '6', 'aria-label': 'Pairing code', enterkeyhint: 'go' });
  const cells = h('div', { class: 'cells' }, spans, pin);
  const msg = h('div', { class: 'pmsg', role: 'status', text: message || '' });
  const name = h('input', { id: 'dname', maxlength: '40', autocomplete: 'off', value: P.deviceName || L.guessDeviceName(navigator.userAgent, navigator.maxTouchPoints) });
  const draw = () => {
    const v = pin.value;
    spans.forEach((s, i) => { s.textContent = v[i] || ''; s.classList.toggle('cur', i === Math.min(v.length, 5) && document.activeElement === pin); });
  };
  let busy = false, failT = 0;
  pin.addEventListener('input', () => {
    pin.value = pin.value.replace(/\D/g, '').slice(0, 6);
    cells.classList.remove('bad');
    draw();
    if (pin.value.length === 6 && !busy) submit();
  });
  pin.addEventListener('focus', draw);
  pin.addEventListener('blur', draw);
  function submit() {
    busy = true;
    msg.className = 'pmsg';
    msg.textContent = 'Checking the code…';
    pairMsg = { t: 'pair', pin: pin.value, name: name.value.trim().slice(0, 40) || L.guessDeviceName(navigator.userAgent, navigator.maxTouchPoints) };
    if (net.open) net.send(pairMsg); else net.start();
    clearTimeout(failT);
    failT = setTimeout(() => { if (busy && pairMsg) { pairMsg = null; net.stop(); pairUI.fail("Your PC didn't answer. Check Lumora Deck is running, then enter the code again."); } }, 8000);
  }
  pairUI = {
    fail(text) {
      busy = false; clearTimeout(failT);
      cells.classList.remove('bad'); void cells.offsetWidth; cells.classList.add('bad');
      msg.className = 'pmsg err'; msg.textContent = text;
      pin.value = ''; draw();
      setTimeout(() => pin.focus(), 30);
    },
    good() {
      clearTimeout(failT);
      cells.classList.add('good');
      msg.className = 'pmsg ok';
      msg.replaceChildren(icon('check'), 'Paired');
      pin.disabled = true;
    },
  };
  const panel = h('div', { class: 'pair', role: 'dialog', 'aria-modal': 'true', 'aria-labelledby': 'pr-t' },
    h('h2', { id: 'pr-t', text: 'Connect to your PC' }),
    h('p', { text: 'In Lumora on your PC, open Deck and choose Pair a device to show a 6-digit code, then enter it here.' }),
    cells, msg,
    h('label', { for: 'dname', text: 'Name for this device' }), name);
  appRoot.append(h('div', { class: 'cover' }, panel));
  setTimeout(() => pin.focus(), 30);
}

function goDeck() {
  if (S.view === 'deck' || !S.config) return;
  const fromPair = S.view === 'pair';
  pairUI = null;
  document.querySelectorAll('.cover').forEach(c => c.remove());
  S.view = 'deck';
  S.ins = readInsets();
  render();
  if (fromPair) toast('ok', `Connected to ${pcName()}`);
}

function showConn(failed) {
  S.view = 'conn';
  root.replaceChildren(h('div', { class: 'conn' },
    h('h1', { text: failed ? "Can't reach your PC" : 'Connecting to your PC…' }),
    h('p', { text: failed ? `Lumora Deck isn't answering at ${location.host}. Check it's running on your PC and that this device is on the same Wi-Fi. Retrying…` : `Looking for Lumora Deck at ${location.host}.` }),
    failed ? h('button', { class: 'bbtn pri', type: 'button', text: 'Retry', onclick: () => { showConn(false); net.retryNow(); } }) : null));
}

// ---- timers and lifecycle ----
let lastDay = new Date().getDate();
setInterval(() => {
  if (S.view !== 'deck') return;
  if (new Date().getDate() !== lastDay) { lastDay = new Date().getDate(); render(); }
  else { tick(S.config, false); liveSync(); updateVol(); } // updateVol: a feed that stopped shows as unavailable
}, 1000);
document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible' && P.token) { net.check(); relayout(); } });
const activity = () => { S.lastActivity = Date.now(); };
document.addEventListener('pointerdown', activity, true);
document.addEventListener('keydown', activity, true);

// Not paired yet and opened by IP: pair under the PC's .local name instead
// when this phone can reach it, so the pairing survives a new PC address.
// Phones that can't resolve .local (some Android) pair on the IP as before.
async function moveToName() {
  const get = async url => {
    const ctl = new AbortController();
    const t = setTimeout(() => ctl.abort(), 2500);
    try { const r = await fetch(url, { cache: 'no-store', signal: ctl.signal }); return r.ok ? await r.json() : null; }
    finally { clearTimeout(t); }
  };
  try {
    if (!/^\d/.test(location.hostname)) return false;
    const here = await get('/probe');
    if (!here?.name) return false;
    const url = L.nameTarget(location.hostname, here, await get(`http://${here.name}/probe`));
    if (url) { location.replace(url); return true; }
  } catch { /* not reachable by name: stay on the IP */ }
  return false;
}

initPhoto();
if (P.token) { showConn(false); net.start(); } else { showConn(false); moveToName().then(moved => { if (!moved) showPair(); }); }
