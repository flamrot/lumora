// Volume widget tiles (DECK.md "Volume widget"): a mute ring at 1x1, a fader at 2x1 and 1x2, a big fader
// with a meter or a small mixer at 2x2. Look and feel follow the audiocn.dev Fader, Level Meter and Channel
// Toggle (MIT), redrawn in the deck's own style; no code was copied.
// `audio` pushes (about 8 a second) repaint the tiles in place through updateVol(); the deck is never
// rebuilt for them, and a rebuild asked for during a drag waits until the finger lifts.
import { h, icon, say } from './dom.js';
import * as L from './logic.js';
import { S, net, toast, pcName } from './app.js';

const ctls = new Map();   // `${buttonId}|${appId}` -> control state (survives deck rebuilds)
const meters = new Map(); // same key -> meter peak-hold state
const strips = new Map(); // mixer button id -> app ids shown, in order
let drags = 0, afterDrag = null;

export const volBusy = () => drags > 0;
export function volLater(fn) { afterDrag = fn; }

const now = () => performance.now();
const fresh = () => L.liveFresh(S.audio, now(), S.online);
const ctl = key => { let c = ctls.get(key); if (!c) ctls.set(key, c = { inflight: 0 }); return c; };
const put = (el, k, v) => { if (el.getAttribute(k) !== v) el.setAttribute(k, v); };
const text = (el, v) => { if (el.textContent !== v) el.textContent = v; };
const NS = 'http://www.w3.org/2000/svg';
const svg = (tag, attrs, ...kids) => { const e = document.createElementNS(NS, tag); for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v); e.append(...kids); return e; };

// The device or app a control drives and its reported values, or null when it is gone.
function reported(b, app) {
  if (app) return S.audio?.apps?.find(a => a.id === app) || null;
  return L.volStatus(L.volTarget(b.action), S.audio, fresh()).dev || null;
}
const shownOf = (key, rep) => L.volShown(ctls.get(key), rep, now());

// ---- sending: throttled while dragging, the last value always follows ----
function change(b, app, patch) {
  const key = b.id + '|' + (app || ''), c = ctl(key);
  Object.assign(c, patch);
  c.changed = now();
  c.want = { ...c.want, ...patch };
  const wait = c.dragging ? L.sendDelay(now(), c.sentAt) : 0;
  clearTimeout(c.timer);
  if (wait > 0) { c.queued = true; c.timer = setTimeout(() => flush(b, app), wait); } else flush(b, app);
  updateVol();
}
async function flush(b, app) {
  const key = b.id + '|' + (app || ''), c = ctl(key);
  clearTimeout(c.timer);
  c.queued = false;
  if (!c.want || !S.config) return;
  const msg = { t: 'set', id: b.id, rev: S.config.revision, ...(app && { app }), ...c.want };
  c.want = null; c.sentAt = now(); c.inflight++;
  const r = await net.request(msg, 4000);
  c.inflight--; c.acked = now();
  if (r.t === 'setResult' && r.ok) return;
  // Not done: let the PC's value show again, and say why once per few seconds, not once per step.
  c.changed = -Infinity;
  updateVol();
  if (r.t === 'stale' || now() - (c.told || -1e9) < 3000) return;
  c.told = now();
  toast('err', r.error?.message || (r.t === 'offline' ? `Lost connection to ${pcName()}.` : `${pcName()} didn't answer.`), null, 4000);
}

// ---- building ----
// el: the tile element app.js made (a button for 1x1 and in edit mode, else a div role=group).
// p: placement { w, h }; s: tile size in px; gap: grid gap in px; live: wire up controls (false in edit mode).
export function volTile(el, b, p, s, gap, live) {
  const target = L.volTarget(b.action), kind = L.volKind(target, p.w, p.h);
  el.classList.add('vol', 'v-' + kind);
  el.dataset.vol = kind;
  el.style.setProperty('--c', L.CAT.media);
  el.style.setProperty('--s', s + 'px');
  el.vol = { b, kind, live, width: p.w * s + (p.w - 1) * gap, sig: null };
  if (kind !== 'ring' && live) el.setAttribute('role', 'group');
  paint(el);
  return el;
}

export function updateVol() {
  for (const el of document.querySelectorAll('.tile.vol')) paint(el);
}

// A tap on a 1x1 tile: mute or unmute, or say why it can't.
export function volTap(b) {
  const st = L.volStatus(L.volTarget(b.action), S.audio, fresh());
  if (!st.dev) return toast('err', st.reason, null, 5000);
  const v = shownOf(b.id + '|', st.dev);
  navigator.vibrate?.(10);
  change(b, '', { muted: !v.muted });
  say(`${L.volLabel(L.volTarget(b.action))} ${!v.muted ? 'muted' : 'unmuted'}`);
}

function paint(el) {
  const { b, kind, live } = el.vol, target = L.volTarget(b.action), st = L.volStatus(target, S.audio, fresh());
  const label = b.label || L.volLabel(target);
  let apps = [];
  if (kind === 'mix' && st.dev && S.audio.perApp) {
    const n = L.stripCount(el.vol.width) - 1, held = new Set([...ctls].filter(([k, c]) => k.startsWith(b.id + '|') && c.dragging).map(([k]) => k.split('|')[1]));
    // While a strip is held, the strip order is frozen.
    const ids = held.size ? strips.get(b.id) || [] : L.pickStrips(strips.get(b.id) || [], S.audio.apps || [], n, held);
    strips.set(b.id, ids);
    apps = ids.map(id => S.audio.apps.find(a => a.id === id)).filter(Boolean);
  }
  const sig = [kind, !!st.dev, st.reason, live, apps.map(a => a.id).join(), kind === 'mix' && S.audio?.perApp, Number.isFinite(st.dev?.peak)].join('|');
  if (el.vol.sig !== sig && !(drags && el.contains(document.querySelector('.vf.drag')))) {
    el.vol.sig = sig;
    build(el, b, kind, label, target, st, apps, live);
  }
  if (!st.dev) return;
  if (kind === 'ring') return paintRing(el, b, label, target, st.dev);
  for (const strip of el.querySelectorAll('[data-vk]')) {
    const app = strip.dataset.app || '', rep = app ? apps.find(a => a.id === app) : st.dev;
    if (rep) paintControl(strip, b.id + '|' + app, rep);
  }
}

function build(el, b, kind, label, target, st, apps, live) {
  el.classList.toggle('na', !st.dev);
  const kids = [];
  if (!st.dev) {
    // Unavailable: the icon and why, like other unavailable tiles (a 1x1 says why on tap).
    kids.push(icon(L.defaultIcon(b.action)));
    if (kind !== 'ring') kids.push(h('span', { class: 'v-why', text: st.reason }));
    else if (b.label) kids.push(h('span', { class: 'tl', text: label }));
    if (!S.edit) kids.push(h('span', { class: 'mb', 'aria-hidden': 'true' }, icon('alert')));
    if (kind === 'ring') el.setAttribute('aria-label', `${label}, not available`);
    else el.setAttribute('aria-label', `${label}, not available. ${st.reason}`);
  } else if (kind === 'ring') {
    const track = svg('path', { class: 'v-track', d: 'M21.7 78.3A40 40 0 1 1 78.3 78.3', pathLength: '100' });
    const arc = svg('path', { class: 'v-arc', d: 'M21.7 78.3A40 40 0 1 1 78.3 78.3', pathLength: '100' });
    kids.push(svg('svg', { class: 'v-dial', viewBox: '0 0 100 100', 'aria-hidden': 'true' }, track, arc),
      h('span', { class: 'v-ic', 'aria-hidden': 'true' }), h('span', { class: 'v-val', 'aria-hidden': 'true' }));
    if (b.label) kids.push(h('span', { class: 'tl', text: label }));
  } else if (kind === 'mix') {
    const row = h('div', { class: 'v-strips' }, strip(b, '', 'Master', st.dev, target, true, live));
    for (const a of apps) row.append(strip(b, a.id, a.name, a, target, false, live));
    kids.push(row);
    if (!S.audio.perApp && S.audio.note) kids.push(h('span', { class: 'v-note', text: S.audio.note }));
    else if (!apps.length) kids.push(h('span', { class: 'v-note', text: 'No apps are playing sound.' }));
    if (live) el.setAttribute('aria-label', label);
  } else {
    kids.push(control(b, '', label, st.dev, target, kind, live));
    if (live) el.setAttribute('aria-label', label);
  }
  if (S.edit) kids.push(h('span', { class: 'eb', 'aria-hidden': 'true' }, icon('pencil')));
  el.replaceChildren(...kids);
  if (!live && kind !== 'ring' && st.dev) el.setAttribute('aria-label', `${label}, volume widget`);
}

// One fader with its mute button and readout. kind: 'h' | 'v' | 'big'.
function control(b, app, name, dev, target, kind, live) {
  const vertical = kind !== 'h', meter = kind === 'big' && Number.isFinite(dev.peak);
  const box = h('div', { class: 'v-ctl', 'data-vk': b.id + '|' + app },
    h('span', { class: 'v-name', text: kind === 'big' ? dev.name || name : name }),
    h('span', { class: 'v-val' }),
    fader(b, app, name, vertical, meter, live),
    muteBtn(b, app, name, target, live));
  return box;
}

// A mixer strip: value, fader with meter, mute, name.
function strip(b, app, name, rep, target, master, live) {
  const box = h('div', { class: 'v-strip' + (master ? ' master' : ''), 'data-vk': b.id + '|' + app },
    h('span', { class: 'v-val' }),
    fader(b, app, name, true, Number.isFinite(rep.peak), live),
    muteBtn(b, app, name, target, live),
    h('span', { class: 'v-name', text: name }));
  if (app) box.dataset.app = app;
  return box;
}

function muteBtn(b, app, name, target, live) {
  const btn = h('button', { type: 'button', class: 'v-mute', 'aria-label': `Mute ${name}`, tabindex: live ? null : '-1' }, h('span', { class: 'v-ic' }));
  if (!live) { btn.setAttribute('aria-hidden', 'true'); return btn; }
  btn.addEventListener('click', e => {
    e.stopPropagation();
    const rep = reported(b, app);
    if (!rep) return;
    const v = shownOf(b.id + '|' + app, rep);
    navigator.vibrate?.(10);
    change(b, app, { muted: !v.muted });
    say(`${name} ${!v.muted ? 'muted' : 'unmuted'}`);
  });
  return btn;
}

function fader(b, app, name, vertical, meter, live) {
  const key = b.id + '|' + app;
  const f = h('div', { class: 'vf' + (vertical ? ' vert' : '') },
    h('div', { class: 'vf-track' }, h('i', { class: 'vf-fill' }), h('i', { class: 'vf-cap' })),
    meter ? h('div', { class: 'vm' }, h('i', { class: 'vm-lvl' }), h('i', { class: 'vm-hold' })) : null);
  if (!live) { f.setAttribute('aria-hidden', 'true'); return f; }
  Object.entries({ role: 'slider', tabindex: '0', 'aria-label': `${name} volume`, 'aria-orientation': vertical ? 'vertical' : 'horizontal', 'aria-valuemin': '0', 'aria-valuemax': '100' })
    .forEach(([k, v]) => f.setAttribute(k, v));
  let d = null;
  const along = e => vertical ? d.y - e.clientY : e.clientX - d.x;
  const across = e => vertical ? e.clientX - d.x : e.clientY - d.y;
  f.addEventListener('pointerdown', e => {
    if (e.button > 0 || S.edit) return;
    const rep = reported(b, app);
    if (!rep) return;
    const track = f.querySelector('.vf-track').getBoundingClientRect(), cap = f.querySelector('.vf-cap').getBoundingClientRect();
    d = { x: e.clientX, y: e.clientY, start: shownOf(key, rep).level, len: vertical ? track.height - cap.height : track.width - cap.width, state: 'wait', from: 0 };
    f.setPointerCapture(e.pointerId);
  });
  f.addEventListener('pointermove', e => {
    if (!d) return;
    if (d.state === 'wait') {
      d.state = L.dragIntent(along(e), across(e));
      if (d.state === 'pass') { d = null; if (f.hasPointerCapture(e.pointerId)) f.releasePointerCapture(e.pointerId); return; }
      if (d.state !== 'drag') return;
      // Ours now: no tap, hold or page swipe on the deck below.
      if (S.down) { S.down.moved = true; S.down.deck = false; }
      d.from = along(e);
      drags++;
      f.classList.add('drag');
      ctl(key).dragging = true;
    }
    change(b, app, { level: L.dragLevel(d.start, along(e) - d.from, d.len) });
  });
  const end = () => {
    if (!d) return;
    const dragged = d.state === 'drag';
    d = null;
    if (!dragged) return;
    f.classList.remove('drag');
    const c = ctl(key);
    c.dragging = false;
    c.changed = now();
    flush(b, app);
    if (--drags === 0 && afterDrag) { const fn = afterDrag; afterDrag = null; fn(); }
  };
  f.addEventListener('pointerup', end);
  f.addEventListener('pointercancel', end);
  f.addEventListener('lostpointercapture', end);
  f.addEventListener('keydown', e => {
    const rep = reported(b, app);
    const next = rep && L.keyLevel(e.key, shownOf(key, rep).level);
    if (next == null) return;
    e.preventDefault();
    // Held keys repeat fast: sent like a drag, the last value follows.
    const c = ctl(key);
    c.dragging = true;
    change(b, app, { level: next });
    c.dragging = false;
  });
  return f;
}

// ---- painting values ----
const pctText = v => `${v}%`;

function paintControl(box, key, rep) {
  const v = shownOf(key, rep), f = box.querySelector('.vf');
  box.classList.toggle('muted', !!v.muted);
  box.style.setProperty('--v', v.level / 100);
  text(box.querySelector('.v-val'), String(v.level));
  const mute = box.querySelector('.v-mute');
  put(mute, 'aria-pressed', String(!!v.muted));
  const ic = mute.querySelector('.v-ic'), want = iconFor(box, v.muted);
  if (ic.dataset.i !== want) { ic.dataset.i = want; ic.replaceChildren(icon(want)); }
  if (f.getAttribute('role') === 'slider') {
    put(f, 'aria-valuenow', String(v.level));
    put(f, 'aria-valuetext', pctText(v.level) + (v.muted ? ', muted' : ''));
  }
  const m = box.querySelector('.vm');
  if (m && Number.isFinite(rep.peak)) {
    const st = L.meterStep(meters.get(key), v.muted ? 0 : rep.peak, now());
    meters.set(key, st);
    m.style.setProperty('--m', st.pos.toFixed(3));
    m.style.setProperty('--mh', st.hold.toFixed(3));
    put(m, 'data-zone', L.meterZone(st.hold));
  }
}

function iconFor(box, muted) {
  const mic = box.closest('.tile')?.vol && L.volTarget(box.closest('.tile').vol.b.action) === 'mic';
  return mic ? (muted ? 'micoff' : 'mic') : muted ? 'mute' : 'vup';
}

function paintRing(el, b, label, target, dev) {
  const v = shownOf(b.id + '|', dev);
  el.classList.toggle('muted', !!v.muted);
  el.querySelector('.v-arc')?.setAttribute('stroke-dasharray', `${v.level} 100`);
  const ic = el.querySelector('.v-ic'), want = target === 'mic' ? (v.muted ? 'micoff' : 'mic') : v.muted ? 'mute' : 'vup';
  if (ic && ic.dataset.i !== want) { ic.dataset.i = want; ic.replaceChildren(icon(want)); }
  const val = el.querySelector('.v-val');
  if (val) text(val, String(v.level));
  if (el.vol.live) {
    put(el, 'aria-pressed', String(!!v.muted));
    put(el, 'aria-label', `${label}, ${pctText(v.level)}${v.muted ? ', muted' : ''}. Tap to ${v.muted ? 'unmute' : 'mute'}.`);
  }
}
