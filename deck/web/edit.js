// Edit sheet (SPEC §5) and Settings sheet. Every change builds a new config and sends saveConfig with the current rev.
// shortcut: no drag-to-reorder yet (Move earlier / Move later cover it), add pointer drag when users ask for it.
import { ICONS, ICON_NAMES } from './icons.js';
import { h, icon, say } from './dom.js';
import * as L from './logic.js';
import { S, P, net, saveLocal, render, toast, openCover, closeCover, focusTile, loadApps, appIcon, cachedIcon, letterEl, labelOf, pcName, forget } from './app.js';

const TYPES = [['app', 'App', 'app'], ['url', 'Website', 'globe'], ['hotkey', 'Hotkey', 'key'], ['media', 'Media', 'play'], ['text', 'Text', 'text'], ['folder', 'Folder', 'folder'], ['system', 'Lock', 'lock'], ['photo', 'Photo mode', 'image'], ['lumora', 'Lumora', 'sun'], ['widget', 'Volume', 'vup']];
const MEDIA = [['playpause', 'Play / pause'], ['next', 'Next'], ['prev', 'Previous'], ['mute', 'Mute'], ['volup', 'Volume up'], ['voldown', 'Volume down']];
const SIZES = [['1x1', 'Small'], ['2x1', 'Wide'], ['1x2', 'Tall'], ['2x2', 'Large']];
const MODS = ['ctrl', 'alt', 'shift', 'win'];

let D = null, cover = null, pendingFocus = null;

// Called by app.js on every config push.
export const onLumora = () => { if (D) redraw(); };
export function onConfig() {
  if (D?.need != null) redraw();
  if (pendingFocus) { focusTile(pendingFocus); pendingFocus = null; }
}

function svgEl(tag, attrs, kids = []) {
  const el = document.createElementNS('http://www.w3.org/2000/svg', tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
  el.append(...kids);
  return el;
}
const szIcon = z => {
  const [w, hh] = z.split('x').map(Number);
  return svgEl('svg', { class: 'sz', viewBox: '0 0 20 20', 'aria-hidden': 'true' }, [[0, 0], [1, 0], [0, 1], [1, 1]].map(([x, y]) =>
    svgEl('rect', { x: 1.5 + x * 9.5, y: 1.5 + y * 9.5, width: 7.5, height: 7.5, rx: 2, ...(x < w && y < hh ? { fill: 'currentColor', stroke: 'none' } : { fill: 'none', 'stroke-width': 1.5, opacity: 0.5 }) })));
};

const chip = (pressed, onclick, ...kids) => h('button', { type: 'button', 'aria-pressed': String(!!pressed), onclick }, ...kids);
const errNote = text => h('p', { class: 'note err', role: 'alert', text });

export function openEditor(b) {
  const a = b?.action;
  const hk = a?.type === 'hotkey' ? L.splitHotkey(a.keys) : { mods: [], key: '' };
  D = {
    id: b?.id || null, nid: L.newId(), label: b?.label || '', labelAuto: false,
    type: a?.type || 'app', size: b?.size || '1x1', icon: b?.icon || null,
    appId: a?.appId || '', url: a?.url || '', mods: hk.mods, key: hk.key,
    toggle: !!a?.toggle, onAir: !!a?.onAir, media: a?.key || 'playpause', text: a?.text || '',
    lcmd: a?.cmd || '', lscene: a?.scene || '', vtarget: L.volTarget(a) || 'output', children: a?.children || [], move: 0, rev: S.config.revision, folderId: S.folder, err: '', busy: false, appQuery: '',
  };
  if (!S.apps) loadApps(false).then(() => { if (D && D.type === 'app') fillApps(); });
  const id = D.id || '__add';
  cover = openCover(sheet(), { opener: () => document.querySelector(`.tile[data-id="${CSS.escape(id)}"]`) || document.querySelector('.tile.add'), onClose: () => { D = null; cover = null; } });
}

// Redraw the sheet, keeping focus on the control with the same data-f key.
function redraw(focusKey) {
  if (!cover) return;
  const scroll = cover.firstChild?.scrollTop || 0;
  const active = document.activeElement;
  const searching = active?.dataset.f === 'q';
  const start = searching ? active.selectionStart : null, end = searching ? active.selectionEnd : null;
  cover.replaceChildren(sheet());
  cover.firstChild.scrollTop = scroll;
  if (searching && !focusKey) { const input = cover.querySelector('[data-f="q"]'); input?.focus(); if (start != null) input?.setSelectionRange(start, end); }
  else if (focusKey) cover.querySelector(`[data-f="${CSS.escape(focusKey)}"]`)?.focus();
}

let appList = null;
const searchRow = (...kids) => h('div', { class: 'app-search-row' }, ...kids);
function fillApps() {
  if (!appList) return;
  const q = D.appQuery.trim().toLowerCase();
  if (!S.apps) return appList.replaceChildren(h('p', { class: 'note', text: 'Loading apps from your PC…' }));
  const list = S.apps.filter(x => !q || x.name.toLowerCase().includes(q));
  if (!list.length) return appList.replaceChildren(h('p', { class: 'note', text: S.apps.length ? 'No apps match your search.' : 'No apps found on your PC. Tap Refresh to look again.' }));
  // Fetch real icons only for rows that scroll into view; a PC can list hundreds of apps.
  const seen = new IntersectionObserver(entries => {
    for (const en of entries) {
      if (!en.isIntersecting) continue;
      seen.unobserve(en.target);
      const row = en.target;
      appIcon(row.dataset.app, url => row.querySelector('.letter')?.replaceWith(h('img', { src: url, alt: '' })));
    }
  }, { root: appList });
  appList.replaceChildren(...list.map(x => {
    const url = cachedIcon(x.appId); // cache read only: the observer starts the fetch
    const row = h('button', {
      type: 'button', 'aria-pressed': String(D.appId === x.appId), 'data-f': 'app:' + x.appId,
      onclick: () => {
        D.appId = x.appId;
        if (!D.label || D.labelAuto) { D.label = L.clip24(x.name); D.labelAuto = true; const li = cover.querySelector('#f-label'); if (li) li.value = D.label; }
        appList.querySelectorAll('button').forEach(btn => btn.setAttribute('aria-pressed', String(btn.dataset.f === 'app:' + x.appId)));
      },
    }, url ? h('img', { src: url, alt: '' }) : letterEl(x.name), h('span', { text: x.name }));
    row.dataset.app = x.appId;
    if (!url) seen.observe(row);
    return row;
  }));
}

function urlError(v) {
  if (!v.trim()) return 'Enter the website address.';
  const s = /^[a-z][a-z0-9+.-]*:/i.test(v.trim()) ? v.trim() : 'https://' + v.trim();
  try {
    const u = new URL(s);
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return 'Only http and https addresses can be opened.';
    if (!u.hostname.includes('.') && u.hostname !== 'localhost') return 'Enter a full address, for example https://example.com';
  } catch { return 'Enter a full address, for example https://example.com'; }
  return s.length > 2000 ? 'That address is too long.' : '';
}
const keyError = () => D.key && !L.normKey(D.key) ? `"${D.key}" isn't a key Lumora Deck knows. Try a letter, a number, F1 to F24, Space, Enter, Tab, Esc or an arrow.` : '';

function fields() {
  const t = D.type;
  if (t === 'app') {
    appList = h('div', { class: 'applist', role: 'group', 'aria-labelledby': 'al' });
    const out = [
      h('span', { class: 'lbl', id: 'al', text: 'Choose an app' }),
      searchRow(
        h('div', { class: 'app-search' + (D.appQuery ? ' has-value' : '') }, icon('search'), h('input', { type: 'search', 'data-f': 'q', placeholder: 'Search apps', 'aria-label': 'Search apps', value: D.appQuery, oninput: e => { D.appQuery = e.target.value; e.target.parentElement.classList.toggle('has-value', !!D.appQuery); fillApps(); } })),
        h('button', { type: 'button', class: 'bbtn', 'data-f': 'refresh', 'aria-label': 'Refresh the app list', onclick: async e => {
          const btn = e.currentTarget; btn.disabled = true;
          appList.replaceChildren(h('p', { class: 'note', text: 'Looking for apps on your PC…' }));
          const ok = await loadApps(true);
          btn.disabled = false;
          if (D) { fillApps(); if (!ok) appList.prepend(h('p', { class: 'note', text: `Couldn't refresh: ${pcName()} didn't answer.` })); }
        } }, icon('refresh'), 'Refresh')),
      appList,
    ];
    fillApps();
    return out;
  }
  if (t === 'url') {
    const note = h('p', { class: 'note' });
    const check = v => { const e = v.trim() ? urlError(v) : ''; note.className = e ? 'note err' : 'note'; note.textContent = e; };
    const inp = h('input', { id: 'f-url', 'data-f': 'url', type: 'url', inputmode: 'url', autocomplete: 'off', placeholder: 'https://', maxlength: '2000', value: D.url, oninput: e => { D.url = e.target.value; check(D.url); } });
    check(D.url);
    return [h('label', { for: 'f-url', text: 'Website address' }), inp, note, h('p', { class: 'note', text: 'Opens in the default browser on your PC.' })];
  }
  if (t === 'hotkey') {
    const plat = S.pc?.platform;
    const preview = h('span', { class: 'preview' });
    const kerr = h('p', { class: 'note' });
    const upd = () => { preview.textContent = L.hotkeyLabel(D.mods, D.key, plat); const e = keyError(); kerr.className = e ? 'note err' : 'note'; kerr.textContent = e; };
    upd();
    const out = [
      h('span', { class: 'lbl', id: 'ml', text: 'Keys' }),
      h('div', { class: 'chips', role: 'group', 'aria-labelledby': 'ml' }, MODS.map(m => chip(D.mods.includes(m), () => {
        D.mods = D.mods.includes(m) ? D.mods.filter(x => x !== m) : [...D.mods, m]; redraw('mod:' + m);
      }, L.modName(m, plat)))),
      h('label', { for: 'f-key', text: 'Key' }),
      h('input', { id: 'f-key', 'data-f': 'key', maxlength: '12', autocomplete: 'off', autocapitalize: 'off', spellcheck: 'false', placeholder: 'M, F5, Space…', value: D.key, oninput: e => { D.key = e.target.value.trim() || (e.target.value === ' ' ? ' ' : ''); upd(); } }),
      kerr,
      h('p', { class: 'note' }, 'Sends ', preview, ' to the window in front on your PC.'),
      h('label', { class: 'check' }, h('input', { type: 'checkbox', role: 'switch', 'data-f': 'tg', checked: D.toggle, onchange: e => { D.toggle = e.target.checked; if (D.toggle && !D.id && ['mic', 'cam'].includes(D.icon)) D.onAir = true; redraw('tg'); } }), 'Show on / off state'),
    ];
    // data-f keys for modifier chips so redraw can restore focus
    out[1].querySelectorAll('button').forEach((btn, i) => { btn.dataset.f = 'mod:' + MODS[i]; });
    if (D.toggle) {
      out.push(h('label', { class: 'check' }, h('input', { type: 'checkbox', role: 'switch', 'data-f': 'air', checked: D.onAir, onchange: e => { D.onAir = e.target.checked; } }), 'Show as live (red) when on, for a mic or camera'));
      out.push(h('p', { class: 'note', text: 'The state is assumed: it flips with each press, so it can drift if you toggle on the PC directly. Hold the tile in edit mode to reset it.' }));
    }
    const dc = h('div', { class: 'chips', role: 'group', 'aria-labelledby': 'dl' }, L.DISCORD.map(([name, key, ic, label, onAir]) => {
      const c = chip(D.key === key && !D.mods.length, () => {
        Object.assign(D, { mods: [], key, icon: ic, toggle: true, onAir });
        if (!D.label || D.labelAuto) { D.label = label; D.labelAuto = true; }
        redraw('dc:' + key);
      }, icon(ic), name);
      c.dataset.f = 'dc:' + key;
      return c;
    }));
    return [h('span', { class: 'lbl', id: 'dl', text: 'Discord' }), dc,
      h('p', { class: 'note', text: 'Sends F13 or F14, keys no game uses. Set it up once: save this button, then in Discord open Settings, Keybinds, add Toggle Mute or Toggle Deafen, choose Record Keybind and tap the button on your deck.' }),
      ...out];
  }
  if (t === 'media') {
    return [h('label', { for: 'f-media', text: 'Media key' }),
      h('select', { id: 'f-media', 'data-f': 'media', onchange: e => { D.media = e.target.value; } }, MEDIA.map(([v, n]) => h('option', { value: v, selected: D.media === v, text: n })))];
  }
  if (t === 'text') {
    const count = h('p', { class: 'note', text: `${D.text.length} / 500` });
    const ta = h('textarea', { id: 'f-text', 'data-f': 'text', rows: '3', maxlength: '500', oninput: e => { D.text = e.target.value; count.textContent = `${D.text.length} / 500`; } });
    ta.value = D.text;
    return [h('label', { for: 'f-text', text: 'Text to type' }), ta, count, h('p', { class: 'note', text: 'Types into the window in front on your PC.' })];
  }
  if (t === 'folder') return [h('p', { class: 'note', text: 'A folder opens its own page of buttons, with Back first. Open it in edit mode to add buttons inside.' })];
  if (t === 'lumora') {
    const have = S.lumora?.cmds || [], scenes = S.lumora?.scenes || [];
    const cmds = L.LUMORA.filter(([v]) => have.includes(v) || v === D.lcmd);
    const pick = (id, f, val, opts, onchange) => [h('label', { for: id, text: f }), h('select', { id, 'data-f': id, onchange }, opts.map(([v, n]) => h('option', { value: v, selected: val === v, text: n })))];
    const out = pick('f-lcmd', 'Lumora feature', D.lcmd, cmds.map(([v, n]) => [v, n]), e => {
      if (!D.label || D.labelAuto) { D.label = L.lumoraLabel(e.target.value, D.lscene); D.labelAuto = true; }
      D.lcmd = e.target.value; redraw('f-lcmd');
    });
    if (D.lcmd === 'scene') {
      const names = scenes.includes(D.lscene) || !D.lscene ? scenes : [...scenes, D.lscene];
      if (!names.length) out.push(h('p', { class: 'note', text: 'No scenes in Lumora yet.' }));
      else out.push(...pick('f-lscene', 'Scene', D.lscene, [['', 'Choose a scene'], ...names.map(n => [n, n])], e => {
        D.lscene = e.target.value;
        if (!D.label || D.labelAuto) { D.label = L.lumoraLabel('scene', D.lscene); D.labelAuto = true; const li = cover.querySelector('#f-label'); if (li) li.value = D.label; }
      }));
    }
    return out;
  }
  if (t === 'photo') return [h('p', { class: 'note', text: 'Shows the photos from your photo folder on your PC. Tap anywhere to come back to the deck.' })];
  if (t === 'widget') {
    return [h('label', { for: 'f-vol', text: 'Controls' }),
      h('select', { id: 'f-vol', 'data-f': 'f-vol', onchange: e => { D.vtarget = e.target.value; } }, L.VOL_TARGETS.map(([v, n]) => h('option', { value: v, selected: D.vtarget === v, text: n }))),
      h('p', { class: 'note', text: 'Small: tap to mute. Wide or Tall: a slider and a mute button. Large: a big slider with a level meter, or for Mixer the apps playing sound, each with its own slider.' })];
  }
  return [h('p', { class: 'note', text: 'Locks your PC. To prevent accidents, you hold this tile for a moment to use it.' })];
}

function iconPicker() {
  const def = L.defaultIcon({ type: D.type, key: D.media, cmd: D.lcmd });
  return [
    h('span', { class: 'lbl', id: 'il', text: 'Icon' }),
    h('div', { class: 'chips', role: 'group', 'aria-labelledby': 'il' },
      h('button', { type: 'button', 'aria-pressed': String(!D.icon), 'data-f': 'icon:', onclick: () => { D.icon = null; redraw('icon:'); } }, icon(def), 'Default'),
      ICON_NAMES.filter(n => n !== 'back' && n !== 'plus').map(n => {
        const c = chip(D.icon === n, () => { D.icon = n; redraw('icon:' + n); }, icon(n));
        c.setAttribute('aria-label', n);
        c.dataset.f = 'icon:' + n;
        return c;
      })),
  ];
}

function sheet() {
  const types = TYPES.filter(([v]) => (v !== 'folder' || !D.folderId || D.type === 'folder') && (v !== 'lumora' || S.lumora?.cmds.length || D.type === 'lumora'));
  const at = D.id && L.locate(S.config, D.id, P.deck);
  const form = h('form', { class: 'sheet', role: 'dialog', 'aria-modal': 'true', 'aria-labelledby': 'sh-t', novalidate: true },
    h('h2', { id: 'sh-t', text: D.id ? 'Edit button' : 'Add a button' }),
    h('span', { class: 'lbl', id: 'tl', text: 'What should it do?' }),
    h('div', { class: 'chips', role: 'group', 'aria-labelledby': 'tl' }, types.map(([v, n, ic]) => {
      const c = chip(D.type === v, () => {
        D.type = v;
        if (!D.label && v === 'system') D.label = 'Lock PC';
        if (!D.label && v === 'photo') D.label = 'Photo mode';
        if (v === 'widget' && !D.id && D.size === '1x1') D.size = '2x1';
        if (v === 'lumora' && !D.lcmd) { D.lcmd = L.LUMORA.find(([c]) => S.lumora?.cmds.includes(c))?.[0] || ''; if (!D.label) { D.label = L.lumoraLabel(D.lcmd); D.labelAuto = true; } }
        D.err = '';
        redraw('type:' + v);
      }, icon(ic), n);
      c.dataset.f = 'type:' + v;
      return c;
    })),
    fields(),
    D.type !== 'app' && D.type !== 'widget' ? iconPicker() : null,
    h('span', { class: 'lbl', id: 'szl', text: 'Size' }),
    h('div', { class: 'chips', role: 'group', 'aria-labelledby': 'szl' }, SIZES.map(([z, n]) => {
      const c = chip(D.size === z, () => { D.size = z; redraw('size:' + z); }, szIcon(z), n);
      c.dataset.f = 'size:' + z;
      return c;
    })),
    h('label', { for: 'f-label', text: 'Label' }),
    h('input', { id: 'f-label', 'data-f': 'label', maxlength: '24', placeholder: 'Shown under the icon', value: D.label, oninput: e => { D.label = e.target.value; D.labelAuto = false; } }),
    at ? h('div', { class: 'acts' },
      h('button', { type: 'button', class: 'cancel', 'data-f': 'up', disabled: at.index + D.move <= 0, onclick: () => { D.move--; redraw('up'); } }, icon('up-arrow'), 'Move earlier'),
      h('button', { type: 'button', class: 'cancel', 'data-f': 'down', disabled: at.index + D.move >= at.list.length - 1, onclick: () => { D.move++; redraw('down'); } }, icon('down-arrow'), 'Move later'),
      h('span', { class: 'note', text: `Position ${at.index + D.move + 1} of ${at.list.length}` })) : null,
    D.err ? errNote(D.err) : null,
    h('div', { class: 'acts' },
      D.id ? h('button', { type: 'button', class: 'del', disabled: D.busy || L.waitingForRev(D.need, S.config.revision), onclick: del, text: 'Delete' }) : null,
      h('button', { type: 'button', class: 'cancel', onclick: () => closeCover(), text: 'Cancel' }),
      h('button', { type: 'submit', class: 'save', disabled: D.busy || L.waitingForRev(D.need, S.config.revision), text: D.busy ? 'Saving…' : 'Save' })));
  form.addEventListener('submit', e => { e.preventDefault(); save(); });
  return form;
}

function validate() {
  const t = D.type;
  const blocked = L.folderBlock(L.locate(S.config, D.id || D.nid, P.deck)?.button, t);
  if (blocked) return blocked;
  if (t === 'app' && !D.appId) return 'Choose an app from the list.';
  if (t === 'url') return urlError(D.url);
  if (t === 'hotkey') return !D.key ? 'Pick a key to send, for example M or F5.' : keyError();
  if (t === 'text' && !D.text) return 'Enter the text to type.';
  if (t === 'lumora') return L.lumoraError({ cmd: D.lcmd, ...(D.lcmd === 'scene' && { scene: D.lscene }) });
  return '';
}

function build() {
  const t = D.type;
  let action;
  if (t === 'app') action = { type: 'app', appId: D.appId };
  else if (t === 'url') { const v = D.url.trim(); action = { type: 'url', url: /^[a-z][a-z0-9+.-]*:/i.test(v) ? v : 'https://' + v }; }
  else if (t === 'hotkey') action = { type: 'hotkey', keys: L.buildHotkey(D.mods, D.key), toggle: D.toggle, onAir: D.toggle && D.onAir };
  else if (t === 'media') action = { type: 'media', key: D.media };
  else if (t === 'text') action = { type: 'text', text: D.text };
  else if (t === 'folder') action = { type: 'folder', children: L.folderChildren(S.config, D.id || D.nid, P.deck) };
  else if (t === 'photo') action = { type: 'photo' };
  else if (t === 'lumora') action = { type: 'lumora', cmd: D.lcmd, ...(D.lcmd === 'scene' && { scene: D.lscene }) };
  else if (t === 'widget') action = { type: 'widget', widget: 'volume', target: L.VOL_TARGETS.some(([v]) => v === D.vtarget) ? D.vtarget : 'output' };
  else action = { type: 'system', cmd: 'lock' };
  const b = { id: D.id || D.nid, label: L.clip24(D.label.trim()), size: D.size, action };
  if (t !== 'app' && t !== 'widget' && D.icon && ICONS[D.icon]) b.icon = D.icon;
  return b;
}

const setErr = (msg, focusKey) => { if (!D) return; D.err = msg; D.busy = false; redraw(focusKey); cover?.querySelector('.note.err[role=alert]')?.scrollIntoView({ block: 'nearest' }); };

// Sends a whole config. -> 'saved' | an error sentence for the user.
// base.rev is the revision the sheet was opened at, so an edit never overwrites a newer deck.
export async function sendConfig(config, base = { rev: S.config.revision }) {
  if (!S.online) return `Not connected to ${pcName()}. Your change is kept here: tap Save again when it's back.`;
  const r = await net.request({ t: 'saveConfig', rev: base.rev, config });
  if (r.t === 'saved') return 'saved';
  if (r.t === 'stale') { base.rev = base.need = r.rev; return 'The deck was changed on another device. The new version is loaded and your edit is kept: check it and tap Save again.'; }
  if (r.t === 'error') return r.message || 'Something went wrong on the PC.';
  if (r.t === 'timeout') return `${pcName()} didn't answer. Your change is kept: try Save again.`;
  return `Lost connection to ${pcName()}. Your change is kept: tap Save again when it's back.`;
}

async function save() {
  if (D.busy || L.waitingForRev(D.need, S.config.revision)) return;
  const e = validate();
  if (e) return setErr(e, 'label');
  const b = build();
  let cfg = L.upsertButton(S.config, D.folderId, b, P.deck);
  if (D.move) cfg = L.moveButton(cfg, b.id, D.move, P.deck);
  const d = D;
  D.busy = true; D.err = ''; redraw();
  const r = await sendConfig(cfg, d);
  if (D !== d) return; // the sheet was dismissed (maybe another opened) while saving
  if (r !== 'saved') return setErr(r);
  pendingFocus = b.id;
  closeCover(true);
  setTimeout(() => { if (pendingFocus) { focusTile(pendingFocus); pendingFocus = null; } }, 600);
  toast('ok', `“${labelOf(b)}” saved`);
}

async function del() {
  if (L.waitingForRev(D.need, S.config.revision)) return;
  const at = L.locate(S.config, D.id, P.deck);
  if (!at) return closeCover();
  const label = labelOf(at.button);
  const { config, removed } = L.removeButton(S.config, D.id, P.deck);
  const d = D;
  D.busy = true; redraw();
  const r = await sendConfig(config, d);
  if (D !== d) return;
  if (r !== 'saved') return setErr(r);
  closeCover(true);
  focusTile('__add');
  toast('info', `“${label}” deleted`, { label: 'Undo', undo: true, fn: () => undoDelete(removed, label) }, 5000);
}

async function undoDelete(removed, label) {
  const r = await sendConfig(L.restoreButton(S.config, removed, P.deck));
  if (r === 'saved') { pendingFocus = removed.button.id; toast('ok', `“${label}” is back`); }
  else toast('err', r, null, 6000);
}

// ---- settings ----
export function openSettings({ opener, z } = {}) {
  const c = S.config;
  const d = { clock: { ...c.clock }, weather: { ...c.weather }, photos: { ...c.photos, night: { ...c.photos.night } } };
  let confirmForget = false, err = '', busy = false, deckUI = '', nameVal = '';
  const base = { rev: c.revision };

  const row = (id, label, control) => h('div', { class: 'row' }, h('label', { for: id, text: label }), control);
  const check = (id, val, fn) => h('input', { id, type: 'checkbox', role: 'switch', checked: val, onchange: e => fn(e.target.checked) });
  const local = (fn) => v => { fn(v); saveLocal(); render(); };
  const select = (id, val, opts, fn) => h('select', { id, onchange: e => fn(Number(e.target.value)) }, opts.map(([v, n]) => h('option', { value: String(v), selected: val === v, text: n })));
  const twoChips = (label, a, b, isA, fn) => h('div', { class: 'row' }, h('span', { class: 'lbl', text: label }),
    h('div', { class: 'chips', role: 'group', 'aria-label': label },
      Object.assign(chip(isA, () => { fn(true); draw(label + 'a'); }, a), { id: 'c-' + label + 'a' }),
      Object.assign(chip(!isA, () => { fn(false); draw(label + 'b'); }, b), { id: 'c-' + label + 'b' })));

  // New deck / rename / delete: one config save with the current revision, then this device follows the result.
  async function deckSave(cfg, apply, msg) {
    busy = true; err = ''; draw();
    const r = await sendConfig(cfg, { rev: S.config.revision });
    busy = false;
    if (S.sheet?.c !== sc) return;
    if (r !== 'saved') { err = r; return draw(); }
    apply(); saveLocal(); closeCover(); render(); // closes the sheet: the shared-settings edits above were made on the old revision
    toast('ok', msg);
  }
  function deckGo() {
    const name = nameVal.trim();
    if (!name) { err = 'Enter a name for the deck.'; return draw('dname'); }
    if (deckUI === 'rename') return deckSave(L.renameDeck(S.config, P.deck, name), () => {}, `Deck renamed to “${L.clip24(name)}”`);
    const id = L.newId(undefined, 'd_'), cfg = L.addDeck(S.config, name, id);
    if (cfg === S.config) { err = `A PC holds at most ${L.MAX_DECKS} extra decks.`; return draw('dname'); }
    deckSave(cfg, () => { P.deck = id; S.folder = null; S.page = 0; }, `Deck “${L.clip24(name)}” created`);
  }
  const deckBtn = (cls, key, text, fn) => h('button', { type: 'button', class: cls, 'data-f': key, disabled: busy, onclick: fn, text });
  function deckControls() {
    const cur = S.config.decks?.find(x => x.id === P.deck);
    if (!cur && deckUI && deckUI !== 'new') deckUI = ''; // the deck vanished while this sheet was open
    if (deckUI === 'delete') {
      const n = L.countButtons(cur.buttons);
      return h('div', null, h('p', { class: 'note err', role: 'alert', text: `Delete the deck “${cur.name}”${n ? ` and its ${n === 1 ? 'button' : n + ' buttons'}` : ''}? This can't be undone, and other devices showing it go back to Main.` }),
        h('div', { class: 'acts' }, deckBtn('del', 'ddel-yes', busy ? 'Deleting…' : 'Delete deck', () => deckSave(L.removeDeck(S.config, P.deck), () => { P.deck = ''; S.folder = null; S.page = 0; }, `Deck “${cur.name}” deleted`)),
          deckBtn('cancel', 'ddel-no', 'Keep', () => { deckUI = ''; draw('ddel'); })));
    }
    if (deckUI) return h('div', null, h('label', { for: 's-dname', text: deckUI === 'new' ? 'Name for the new deck' : 'New name for this deck' }),
      h('input', { id: 's-dname', 'data-f': 'dname', maxlength: '24', autocomplete: 'off', value: nameVal, oninput: e => { nameVal = e.target.value; }, onkeydown: e => { if (e.key === 'Enter') { e.preventDefault(); deckGo(); } } }),
      h('div', { class: 'acts' }, deckBtn('cancel', 'dcancel', 'Cancel', () => { const k = deckUI === 'new' ? 'dnew' : 'dren'; deckUI = ''; err = ''; draw(k); }),
        deckBtn('save', 'dgo', deckUI === 'new' ? 'Create' : 'Rename', deckGo)));
    return h('div', { class: 'acts' },
      deckBtn('cancel', 'dnew', 'New deck', () => { deckUI = 'new'; nameVal = ''; err = ''; draw('dname'); }),
      cur ? deckBtn('cancel', 'dren', 'Rename', () => { deckUI = 'rename'; nameVal = cur.name; err = ''; draw('dname'); }) : null,
      cur ? deckBtn('del', 'ddel', 'Delete this deck', () => { deckUI = 'delete'; err = ''; draw('ddel-no'); }) : null);
  }

  function body() {
    const form = h('form', { class: 'sheet', role: 'dialog', 'aria-modal': 'true', 'aria-labelledby': 'st-t', novalidate: true },
      h('h2', { id: 'st-t', text: 'Settings' }),
      h('span', { class: 'lbl', text: 'On this device' }),
      row('s-big', 'Larger tiles', check('s-big', P.bigTiles, local(v => { P.bigTiles = v; S.page = 0; }))),
      row('s-wid', 'Widgets (clock, calendar, weather)', check('s-wid', !P.gridOnly, local(v => { P.gridOnly = !v; S.page = 0; }))),
      row('s-stats', 'PC stats (CPU, GPU, memory, FPS)', check('s-stats', P.stats, local(v => { P.stats = v; }))),
      row('s-deck', 'Deck on this device', h('select', { id: 's-deck', 'data-f': 's-deck', onchange: e => { P.deck = e.target.value; S.folder = null; S.page = 0; deckUI = ''; saveLocal(); render(); draw('s-deck'); } },
        L.deckChoices(S.config).map(([v, n]) => h('option', { value: v, selected: P.deck === v, text: n })))),
      deckControls(),
      row('s-idle', 'Start photo mode after idle', select('s-idle', P.photoIdleMin, [[0, 'Off'], [5, '5 minutes'], [10, '10 minutes'], [15, '15 minutes']], local(v => { P.photoIdleMin = v; }))),
      h('div', { class: 'row' }, h('span', { text: 'Device name' }), h('span', { class: 'note', text: S.device?.name || P.deviceName || '' })),
      h('span', { class: 'lbl', text: `Shared by every device on ${pcName()}` }),
      row('s-ccity', 'Clock city', h('input', { id: 's-ccity', maxlength: '80', value: d.clock.city || '', oninput: e => { d.clock.city = e.target.value; } })),
      twoChips('Clock', '24-hour', '12-hour', d.clock.h24 !== false, v => { d.clock.h24 = v; }),
      row('s-wcity', 'Weather city', h('input', { id: 's-wcity', maxlength: '80', value: d.weather.city || '', oninput: e => { d.weather.city = e.target.value; } })),
      twoChips('Units', '°C', '°F', d.weather.units !== 'F', v => { d.weather.units = v ? 'C' : 'F'; }),
      row('s-int', 'Photo interval', select('s-int', d.photos.intervalSec, [[10, '10 seconds'], [20, '20 seconds'], [30, '30 seconds'], [60, '1 minute']], v => { d.photos.intervalSec = v; })),
      row('s-shuf', 'Shuffle photos', check('s-shuf', d.photos.shuffle, v => { d.photos.shuffle = v; })),
      row('s-pclk', 'Clock over photos', check('s-pclk', d.photos.showClock, v => { d.photos.showClock = v; })),
      row('s-night', 'Night: clock only', check('s-night', d.photos.night.enabled, v => { d.photos.night.enabled = v; })),
      h('div', { class: 'row' }, h('span', { text: 'Night hours' }),
        h('span', null,
          h('input', { type: 'time', 'aria-label': 'Night starts', value: d.photos.night.from, onchange: e => { d.photos.night.from = e.target.value || d.photos.night.from; } }),
          ' to ',
          h('input', { type: 'time', 'aria-label': 'Night ends', value: d.photos.night.to, onchange: e => { d.photos.night.to = e.target.value || d.photos.night.to; } }))),
      S.photosDir ? h('p', { class: 'note', text: `Photos come from ${S.photosDir} on ${pcName()}.` }) : null,
      h('p', { class: 'note', text: 'Weather data by Open-Meteo.com.' }),
      err ? errNote(err) : null,
      confirmForget
        ? h('div', null, h('p', { class: 'note err', role: 'alert', text: `Forget ${pcName()}? This device stops controlling it until you pair again with a new code.` }),
          h('div', { class: 'acts' },
            h('button', { type: 'button', class: 'del', 'data-f': 'forget-yes', onclick: () => forget(), text: 'Forget' }),
            h('button', { type: 'button', class: 'cancel', 'data-f': 'forget-no', onclick: () => { confirmForget = false; draw('forget'); }, text: 'Keep' })))
        : h('div', { class: 'acts' },
          h('button', { type: 'button', class: 'del', 'data-f': 'forget', onclick: () => { confirmForget = true; draw('forget-no'); }, text: 'Forget this PC' }),
          h('button', { type: 'button', class: 'cancel', onclick: () => closeCover(), text: 'Close' }),
          h('button', { type: 'submit', class: 'save', disabled: busy, text: busy ? 'Saving…' : 'Save' })));
    form.addEventListener('submit', async e => {
      e.preventDefault();
      const changed = JSON.stringify([d.clock, d.weather, d.photos]) !== JSON.stringify([S.config.clock, S.config.weather, S.config.photos]);
      if (!changed) return closeCover();
      busy = true; err = ''; draw();
      const r = await sendConfig({ ...S.config, clock: d.clock, weather: d.weather, photos: d.photos }, base);
      busy = false;
      if (S.sheet?.c !== sc) return;
      if (r !== 'saved') { err = r; return draw(); }
      closeCover();
      toast('ok', 'Settings saved');
    });
    return form;
  }
  function draw(focusKey) {
    const scroll = sc.firstChild?.scrollTop || 0;
    const active = document.activeElement?.id;
    sc.replaceChildren(body());
    sc.firstChild.scrollTop = scroll;
    const target = (focusKey && (sc.querySelector(`[data-f="${focusKey}"]`) || sc.querySelector('#c-' + CSS.escape(focusKey)))) || (active ? sc.querySelector('#' + CSS.escape(active)) : null);
    target?.focus();
  }
  const sc = openCover(body(), { opener: opener || (() => document.querySelector('.bbtn[aria-label="Settings"]')), z });
  say('Settings');
}
