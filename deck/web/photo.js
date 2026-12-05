// Photo mode (SPEC §6b, design/PHOTO_MODE.md): slideshow from the PC's photo folder over the deck.
import { h, icon, say } from './dom.js';
import * as L from './logic.js';
import { authBlob } from './net.js';
import { S, P, net, isIOS, root, render, focusTile, closeCover, syncHistory, pcName } from './app.js';
import { openSettings } from './edit.js';

const MAX_BLOBS = 4; // a pair on screen plus the next pair preloading = 4 alive; 3 revoked the next pair's first photo
const cache = new Map();   // id -> { id, url, w, h }, oldest first; survives exits so offline can keep cycling
let ids = null;            // last photo list from the agent, null until loaded
let PH = null;             // live photo-mode state, null when the deck is showing

export const photoActive = () => !!PH;
export const endPhoto = quiet => exit(quiet);

export function initPhoto() {
  setInterval(() => {
    if (!P.photoIdleMin || PH || ids?.length === 0) return;
    if (Date.now() - S.lastActivity > P.photoIdleMin * 60000) startPhoto('idle');
  }, 15000);
}

async function refreshList() {
  if (!S.online) return;
  const r = await net.request({ t: 'listPhotos', heic: isIOS }, 15000);
  if (r.t !== 'photos') return;
  ids = r.photos.map(p => p.id);
  PH?.queue.setIds(ids);
}

async function load(id) {
  const hit = cache.get(id);
  if (hit) { cache.delete(id); cache.set(id, hit); return hit; }
  const url = await authBlob(`/photos/${id}`, P.token);
  const img = new Image();
  img.src = url;
  try { await img.decode(); } catch (e) { URL.revokeObjectURL(url); throw e; }
  const entry = { id, url, w: img.naturalWidth, h: img.naturalHeight };
  cache.set(id, entry);
  // Keep a small working set: revoke the oldest blobs that are not on screen.
  for (const [k, v] of cache) {
    if (cache.size <= MAX_BLOBS) break;
    if (PH?.shown.includes(k) || k === id) continue;
    URL.revokeObjectURL(v.url);
    cache.delete(k);
  }
  return entry;
}

export function startPhoto(source, tileId) {
  if (PH || S.edit || S.sheet || S.view !== 'deck' || S.pending > 0) return;
  if (source === 'idle' && S.down) return;
  S.down = null;
  const el = h('div', { class: 'photo', role: 'button', tabindex: '0', 'aria-label': 'Photo mode. Tap to return to deck. Hold for controls.' });
  const ctrlBtn = h('button', { type: 'button', class: 'sr', text: 'Show photo controls', onclick: () => showControls(true) });
  el.append(ctrlBtn);
  PH = {
    el, mode: '', layers: [], shown: [], current: null, seq: 0, paused: false, armed: false, held: false,
    page: S.page, folder: S.folder, tileId, misses: 0, corner: 0, offI: 0, lastList: Date.now(),
    queue: L.createQueue(ids || [], S.config.photos.shuffle !== false),
    timer: 0, holdT: 0, ctrlT: 0, hintT: 0, ctrl: null, clock: null, off: null,
    tickT: setInterval(tickPhoto, 20000),
    clockT: setInterval(updateClock, 1000), // the photo and night clocks show seconds-fresh minutes
    cornerT: setInterval(() => { PH.corner = (PH.corner + 1) % 4; placeClock(); }, 5 * 60000),
  };
  bind(el);
  root.inert = true; // keep Tab and Enter off the hidden tiles until exit
  document.getElementById('app').append(el);
  setDotsPaused(true);
  syncHistory();
  el.focus();
  hint();
  say('Photo mode. Tap to return to deck.');
  decide();
  refreshList().then(decide);
}

function bind(el) {
  el.addEventListener('pointerdown', e => {
    e.stopPropagation();
    if (e.target.closest('.ph-ctrl, button')) return;
    PH.armed = true; PH.held = false;
    clearTimeout(PH.holdT);
    PH.holdT = setTimeout(() => { if (PH) { PH.held = true; showControls(); } }, 700);
  });
  el.addEventListener('pointerup', e => {
    e.stopPropagation();
    if (!PH) return;
    clearTimeout(PH.holdT);
    // A release whose press began before photo mode (clock hold) or a hold that opened controls never exits.
    const tap = PH.armed && !PH.held && !e.target.closest('.ph-ctrl, button');
    PH.armed = false;
    if (tap) exit();
  });
  el.addEventListener('pointercancel', e => { e.stopPropagation(); if (PH) { clearTimeout(PH.holdT); PH.armed = false; } });
  el.addEventListener('click', e => e.stopPropagation());
  el.addEventListener('contextmenu', e => e.preventDefault());
  el.addEventListener('keydown', e => {
    if (e.target !== el) return;
    if (e.key === 'Enter' || e.key === ' ' || e.key === 'Escape') { e.preventDefault(); exit(); }
  });
}

// quiet: tear everything down without touching the deck (used when the device is forgotten).
// The forecast dot runs a Web Animation, which CSS cannot pause; widgets.js pauses new ones while .photo exists.
function setDotsPaused(on) { document.querySelectorAll('.forecast-dot').forEach(d => d.getAnimations().forEach(a => on ? a.pause() : a.play())); }

function exit(quiet) {
  if (!PH) return;
  const p = PH;
  PH = null;
  for (const t of [p.timer, p.holdT, p.ctrlT, p.hintT]) clearTimeout(t);
  clearInterval(p.tickT); clearInterval(p.clockT); clearInterval(p.cornerT);
  if (S.sheet) closeCover(true);
  p.el.remove();
  setDotsPaused(false);
  root.inert = false;
  if (quiet) {
    for (const v of cache.values()) URL.revokeObjectURL(v.url);
    cache.clear(); ids = null;
    return;
  }
  // Swallow the click that follows the waking tap (or Space keyup) so nothing underneath is pressed.
  const swallow = e => { e.preventDefault(); e.stopPropagation(); };
  addEventListener('click', swallow, true);
  setTimeout(() => removeEventListener('click', swallow, true), 700);
  S.page = p.page; S.folder = p.folder; S.down = null;
  render();
  const photoTile = p.tileId || L.deckItems(S.config, S.folder, false, P.deck).find(i => i.b?.action.type === 'photo')?.id;
  focusTile(photoTile);
  say('Back to the deck');
}

function clearLayers() { PH.layers.forEach(x => x.remove()); PH.layers = []; PH.shown = []; PH.current = null; }

function decide() {
  if (!PH) return;
  const cfg = S.config.photos || {};
  let mode;
  if (cfg.night?.enabled && L.nightActive(new Date(), cfg.night.from, cfg.night.to)) mode = 'night';
  else if (!S.online) mode = cache.size ? 'play' : 'offline';
  else if (ids === null) mode = PH.mode || 'loading';
  else mode = ids.length ? 'play' : 'empty';
  offMark();
  if (mode === PH.mode) return;
  PH.mode = mode;
  clearTimeout(PH.timer);
  PH.seq++; PH.busy = 0;
  clearLayers();
  PH.clock?.remove(); PH.clock = null;
  if (mode === 'night') {
    const strong = h('strong', { text: L.clockText(new Date(), S.config.clock?.h24 !== false) });
    addLayer(h('div', { class: 'ph-night' }, strong, h('span', { text: 'Night dim' })));
    PH.nightClock = strong;
    placeClock();
  } else if (mode === 'empty') {
    addLayer(h('div', { class: 'ph-empty' }, h('h2', { text: 'No photos yet' }),
      h('p', { text: `Add photos to ${S.photosDir || 'your Pictures folder'} on ${pcName()}. They appear here when Lumora Deck finds them.` })));
  } else if (mode === 'offline') {
    addLayer(h('div', { class: 'ph-empty' }, h('h2', { text: `${pcName()} is offline` }),
      h('p', { text: 'Photos load from your PC. Start Lumora Deck on it and they will appear here.' })));
  } else if (mode === 'play') {
    if (cfg.showClock !== false) { PH.clock = h('div', { class: 'ph-clock', 'aria-hidden': 'true' }); PH.el.append(PH.clock); updateClock(); placeClock(); }
    advance();
  }
}

function addLayer(el) { PH.el.prepend(el); PH.layers.push(el); }

function offMark() {
  const want = !S.online && PH.mode === 'play';
  if (want && !PH.off) { PH.off = h('div', { class: 'ph-off', text: 'PC offline · Cached photos' }); PH.el.append(PH.off); }
  if (!want && PH.off) { PH.off.remove(); PH.off = null; }
}

async function nextShot() {
  if (!S.online) {
    const list = [...cache.values()];
    if (!list.length) return null;
    return [list[PH.offI++ % list.length]];
  }
  let a = null;
  for (let i = 0; i < 3 && !a; i++) {
    const id = PH.queue.next();
    if (!id) return null;
    a = await load(id).catch(() => null);
    if (!PH) return null;
    if (a) PH.misses = 0;
    else if (++PH.misses >= 2) { PH.misses = 0; refreshList(); } // ids may be gone from the PC
  }
  if (PH.cycle !== undefined && PH.cycle !== PH.queue.cycle) refreshList(); // wrapped to the start of the list
  PH.cycle = PH.queue.cycle;
  if (!a) return null;
  if (innerWidth > innerHeight && L.isPortrait(a) && PH.queue.size > 1) {
    const peek = PH.queue.peek();
    const b = peek && peek !== a.id ? await load(peek).catch(() => null) : null;
    if (PH && L.shouldPair(true, a, b)) { PH.queue.next(); return [a, b]; }
  }
  return [a];
}

async function advance() {
  if (!PH || PH.mode !== 'play' || PH.busy) return; // one advance at a time: a second would evict the pending pair's blob
  clearTimeout(PH.timer);
  const seq = PH.busy = ++PH.seq;
  let shot;
  try { shot = await nextShot(); } finally { if (PH && PH.busy === seq) PH.busy = 0; }
  if (!PH || seq !== PH.seq || PH.mode !== 'play') return;
  if (shot && !(shot.length === 1 && PH.current?.length === 1 && PH.current[0].id === shot[0].id)) show(shot);
  if (!PH.paused) PH.timer = setTimeout(advance, (S.config.photos?.intervalSec || 20) * 1000);
}

function show(shot) {
  if (innerWidth <= innerHeight && shot.length > 1) shot = [shot[0]];
  const pair = shot.length > 1;
  const layers = shot.map((it, i) => {
    const img = h('img', { src: it.url, alt: '', draggable: false });
    img.style.objectFit = L.fitMode(it.w, it.h, pair ? innerWidth / 2 : innerWidth, innerHeight);
    const layer = h('div', { class: 'ph' + (pair ? (i ? ' pair-r' : ' pair-l') : '') }, img);
    layer.style.zIndex = '2';
    return layer;
  });
  const old = PH.layers;
  old.forEach(x => { x.style.zIndex = '1'; });
  PH.el.prepend(...layers);
  PH.layers = layers;
  PH.current = shot;
  PH.shown = shot.map(s => s.id);
  setTimeout(() => old.forEach(x => x.remove()), 1000); // crossfade: the new layer fades in over the old one
}

function updateClock() {
  if (!PH) return;
  const t = L.clockText(new Date(), S.config.clock?.h24 !== false);
  if (PH.clock) {
    const w = S.config.photos?.showWeather && S.weather ? ` · ${Math.round(S.weather.temp)}°` : '';
    PH.clock.textContent = t + w;
  }
  if (PH.nightClock?.isConnected) PH.nightClock.textContent = t;
}

// Moves the overlay among four safe-area corners every 5 minutes to spread OLED wear.
function placeClock() {
  if (!PH) return;
  const c = PH.corner, ins = S.ins, s = PH.clock?.style;
  if (s) {
    s.left = c === 0 || c === 3 ? ins.l + 28 + 'px' : '';
    s.right = c === 1 || c === 2 ? ins.r + 28 + 'px' : '';
    s.top = c < 2 ? ins.t + 32 + 'px' : '';
    s.bottom = c >= 2 ? ins.b + 32 + 'px' : '';
  }
  if (PH.nightClock) PH.nightClock.style.transform = `translate(${[-12, 12, 12, -12][c]}vw, ${[-12, -12, 12, 12][c]}vh)`;
}

function hint() {
  if (!PH) return;
  PH.el.querySelector('.ph-hint')?.remove();
  const el = h('div', { class: 'ph-hint', 'aria-hidden': 'true', text: 'Tap to return to deck' });
  PH.el.append(el);
  clearTimeout(PH.hintT);
  PH.hintT = setTimeout(() => el.remove(), 4500);
}

function tickPhoto() {
  if (!PH) return;
  if (PH.mode === 'empty' && Date.now() - PH.lastList > 30000) { PH.lastList = Date.now(); refreshList().then(decide); }
  decide();
}

function showControls(focus) {
  if (!PH) return;
  if (!PH.ctrl) {
    const pause = h('button', { type: 'button', onclick: () => {
      PH.paused = !PH.paused;
      if (PH.paused) clearTimeout(PH.timer); else PH.timer = setTimeout(advance, (S.config.photos?.intervalSec || 20) * 1000);
      say(PH.paused ? 'Slideshow paused' : 'Slideshow resumed');
      drawPause(); armHide();
    } });
    const drawPause = () => { pause.replaceChildren(icon(PH.paused ? 'play' : 'pause'), PH.paused ? ' Play' : ' Pause'); pause.setAttribute('aria-label', (PH.paused ? 'Play' : 'Pause') + ' slideshow'); };
    drawPause();
    const settingsBtn = h('button', { type: 'button', 'aria-label': 'Photo mode settings', onclick: () => {
      openSettings({ z: 40, opener: () => settingsBtn });
    } }, icon('settings'), ' Settings');
    PH.ctrl = h('div', { class: 'ph-ctrl', role: 'group', 'aria-label': 'Photo controls' },
      pause,
      h('button', { type: 'button', 'aria-label': 'Next photo', onclick: () => { armHide(); if (PH.mode === 'play') advance(); } }, icon('next'), ' Next'),
      settingsBtn,
      h('button', { type: 'button', 'aria-label': 'Back to deck', onclick: () => exit() }, icon('back'), ' Back to deck'));
    PH.el.append(PH.ctrl);
  }
  armHide();
  if (focus) PH.ctrl.querySelector('button').focus();
}

// Controls hide after 8s unless paused or a sheet is open.
function armHide() {
  clearTimeout(PH.ctrlT);
  PH.ctrlT = setTimeout(function hide() {
    if (!PH || !PH.ctrl) return;
    if (PH.paused || S.sheet) { PH.ctrlT = setTimeout(hide, 8000); return; }
    const hadFocus = PH.ctrl.contains(document.activeElement);
    PH.ctrl.remove(); PH.ctrl = null;
    if (hadFocus) PH.el.focus();
  }, 8000);
}

export function photoOnLayout() {
  if (!PH) return;
  if (PH.current) show(PH.current);
  placeClock();
  hint();
}

export function photoOnNet(online) {
  if (!PH) return;
  if (online) { hint(); say(`Reconnected to ${pcName()}`); refreshList().then(decide); }
  else say(`${pcName()} offline`);
  decide();
}
