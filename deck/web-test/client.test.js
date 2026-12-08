import { test } from 'node:test';
import assert from 'node:assert/strict';
import * as L from '../web/logic.js';
import fs from 'node:fs';
// The host's key vocabulary (deck/src/keys.rs reads the same file), so the two can never drift apart.
const { keys: AGENT_KEYS, modifiers: AGENT_MODS } = JSON.parse(fs.readFileSync(new URL('../keys.json', import.meta.url), 'utf8'));

const btn = (id, extra = {}) => ({ id, label: id, size: '1x1', action: { type: 'media', key: 'next' }, ...extra });
const folder = (id, children) => ({ id, label: id, size: '1x1', action: { type: 'folder', children } });
const cfg = () => ({ version: 1, revision: 3, buttons: [btn('b_a'), folder('b_f', [btn('b_k1'), btn('b_k2')]), btn('b_b')] });
const ids = list => list.map(b => b.id);

test('key vocabulary copy matches deck/keys.json', () => {
  assert.deepEqual(L.KEYS, AGENT_KEYS);
  assert.deepEqual(L.MODIFIERS, AGENT_MODS);
});

test('hotkey building, splitting and labels', () => {
  assert.equal(L.buildHotkey(['shift', 'ctrl'], 'M'), 'ctrl+shift+m');
  assert.equal(L.buildHotkey(['win'], ' F5 '), 'win+f5');
  assert.equal(L.buildHotkey([], 'Escape'), 'esc');
  assert.equal(L.buildHotkey([], ' '), 'space');
  assert.equal(L.buildHotkey(['ctrl'], 'nope'), null);
  assert.equal(L.buildHotkey(['ctrl'], ''), null);
  assert.deepEqual(L.splitHotkey('ctrl+shift+m'), { mods: ['ctrl', 'shift'], key: 'm' });
  assert.deepEqual(L.splitHotkey('super+d'), { mods: ['win'], key: 'd' });
  assert.equal(L.hotkeyLabel(['ctrl', 'shift'], 'm'), 'Ctrl + Shift + M');
  assert.equal(L.hotkeyLabel(['win'], 'pageup', 'linux'), 'Super + Page Up');
  assert.equal(L.hotkeyLabel(['win'], 'd', 'windows'), 'Win + D');
  assert.equal(L.hotkeyLabel(['ctrl', 'alt', 'win'], 'q', 'macos'), 'Ctrl + Option + Cmd + Q');
  assert.equal(L.hotkeyLabel(['alt'], ''), 'Alt + …');
});

test('upsert updates in place or appends to the right list', () => {
  const c = cfg();
  const changed = L.upsertButton(c, null, { ...btn('b_b'), label: 'B2' });
  assert.equal(changed.buttons[2].label, 'B2');
  assert.equal(c.buttons[2].label, 'b_b', 'input untouched');
  const inFolder = L.upsertButton(c, 'b_f', btn('b_new'));
  assert.deepEqual(ids(inFolder.buttons[1].action.children), ['b_k1', 'b_k2', 'b_new']);
  assert.equal(inFolder.buttons.length, 3);
  const editKid = L.upsertButton(c, null, { ...btn('b_k2'), label: 'K' });
  assert.equal(editKid.buttons[1].action.children[1].label, 'K');
  assert.equal(L.upsertButton(c, 'b_gone', btn('b_x')).buttons.at(-1).id, 'b_x');
});

test('remove and restore, root and folder', () => {
  const c = cfg();
  const r1 = L.removeButton(c, 'b_k1');
  assert.deepEqual(ids(r1.config.buttons[1].action.children), ['b_k2']);
  assert.deepEqual(r1.removed.parentId, 'b_f');
  const back = L.restoreButton(r1.config, r1.removed);
  assert.deepEqual(ids(back.buttons[1].action.children), ['b_k1', 'b_k2']);
  const r2 = L.removeButton(c, 'b_a');
  assert.deepEqual(ids(L.restoreButton(r2.config, r2.removed).buttons), ['b_a', 'b_f', 'b_b']);
  // folder deleted meanwhile: the button comes back at the end of the root
  const gone = L.removeButton(r1.config, 'b_f').config;
  assert.deepEqual(ids(L.restoreButton(gone, r1.removed).buttons), ['b_a', 'b_b', 'b_k1']);
  assert.equal(L.removeButton(c, 'b_none').removed, null);
  assert.equal(L.restoreButton(c, { button: btn('b_a'), parentId: null, index: 0 }).buttons.length, 3, 'no duplicate');
});

test('move earlier and later, clamped, inside folders', () => {
  const c = cfg();
  assert.deepEqual(ids(L.moveButton(c, 'b_b', -1).buttons), ['b_a', 'b_b', 'b_f']);
  assert.deepEqual(ids(L.moveButton(c, 'b_a', -5).buttons), ['b_a', 'b_f', 'b_b']);
  assert.deepEqual(ids(L.moveButton(c, 'b_a', 9).buttons), ['b_f', 'b_b', 'b_a']);
  assert.deepEqual(ids(L.moveButton(c, 'b_k1', 1).buttons[1].action.children), ['b_k2', 'b_k1']);
});

test('new ids match the agent pattern', () => {
  const id = L.newId();
  assert.match(id, /^b_[0-9a-z]{10}$/);
  assert.equal(L.newId(n => new Uint8Array(n).fill(35)), 'b_zzzzzzzzzz');
});

test('deck items: Back first in a folder, Add last in edit mode', () => {
  const c = cfg();
  assert.deepEqual(L.deckItems(c, null, false).map(i => i.id), ['b_a', 'b_f', 'b_b']);
  const f = L.deckItems(c, 'b_f', true);
  assert.deepEqual(f.map(i => i.kind), ['back', 'btn', 'btn', 'add']);
  assert.equal(f[0].label, 'b_f');
});

test('discord presets are valid toggle tiles', async () => {
  const { ICONS } = await import('../web/icons.js');
  for (const [, key, ic, label] of L.DISCORD) {
    assert.equal(L.buildHotkey([], key), key);
    assert.ok(label.length <= 24);
    assert.ok(ICONS[ic] && ICONS[ic + 'off'], ic);
  }
});

test('toggle labels and states', () => {
  const mic = { id: 'b_m', label: 'Mic', icon: 'mic', action: { type: 'hotkey', keys: 'ctrl+m', toggle: true, onAir: true } };
  const names = ['mic', 'micoff', 'cam', 'camoff', 'key'];
  assert.deepEqual(L.toggleView(mic, true, names), { icon: 'mic', label: 'Mic', cls: 'air', live: true, word: 'live', aria: 'Mic, live' });
  assert.deepEqual(L.toggleView(mic, false, names), { icon: 'micoff', label: 'Mic muted', cls: 'muted', live: false, word: 'muted', aria: 'Mic, muted' });
  const cam = { ...mic, label: 'Camera', icon: 'cam', action: { ...mic.action, onAir: false } };
  assert.equal(L.toggleView(cam, true, names).label, 'Camera on');
  assert.equal(L.toggleView(cam, true, names).cls, '');
  assert.equal(L.toggleView({ ...cam, icon: undefined }, false, names).icon, 'key');
});

test('night schedule, same-day and overnight', () => {
  const at = (hh, mm) => new Date(2026, 11, 5, hh, mm);
  assert.equal(L.nightActive(at(23, 30), '23:00', '07:00'), true);
  assert.equal(L.nightActive(at(3, 0), '23:00', '07:00'), true);
  assert.equal(L.nightActive(at(7, 0), '23:00', '07:00'), false);
  assert.equal(L.nightActive(at(12, 0), '23:00', '07:00'), false);
  assert.equal(L.nightActive(at(13, 0), '12:30', '14:00'), true);
  assert.equal(L.nightActive(at(14, 0), '12:30', '14:00'), false);
  assert.equal(L.nightActive(at(14, 0), '10:00', '10:00'), false);
});

test('photo queue shows every photo once before repeating', () => {
  const list = ['a', 'b', 'c', 'd'];
  let seed = 1;
  const rand = () => ((seed = (seed * 16807) % 2147483647) / 2147483647);
  const q = L.createQueue(list, true, rand);
  const first = [q.next(), q.next(), q.next(), q.next()];
  assert.deepEqual([...first].sort(), list);
  const fifth = q.next();
  assert.notEqual(fifth, first[3], 'no immediate repeat across rounds');
  const ordered = L.createQueue(list, false);
  assert.deepEqual([ordered.next(), ordered.next(), ordered.peek(), ordered.next()], ['a', 'b', 'c', 'c']);
  ordered.setIds(['a']);
  assert.equal(ordered.next(), 'a');
  assert.equal(L.createQueue([], true).next(), null);
});

test('photo fit and pairing', () => {
  assert.equal(L.fitMode(1600, 1000, 1194, 834), 'cover');
  assert.equal(L.fitMode(1000, 1500, 1194, 834), 'contain');
  assert.equal(L.fitMode(1000, 1500, 597, 834), 'cover');
  const portrait = { w: 3, h: 4 }, land = { w: 4, h: 3 };
  assert.equal(L.shouldPair(true, portrait, portrait), true);
  assert.equal(L.shouldPair(false, portrait, portrait), false);
  assert.equal(L.shouldPair(true, portrait, land), false);
  assert.equal(L.shouldPair(true, portrait, null), false);
});

test('local settings tolerate junk', () => {
  assert.deepEqual(L.normLocal(null), { token: null, deviceName: '', bigTiles: false, gridOnly: false, stats: true, hintDone: false, deck: '', toggles: {}, photoIdleMin: 0 });
  const n = L.normLocal({ token: 'abc', bigTiles: true, toggles: { b_x: false, b_y: 'yes' }, photoIdleMin: 7 });
  assert.equal(n.token, 'abc');
  assert.equal(n.bigTiles, true);
  assert.deepEqual(n.toggles, { b_x: false });
  assert.equal(n.photoIdleMin, 0);
  assert.equal(L.normLocal({ stats: false }).stats, false);
  assert.equal(L.normLocal([1]).token, null);
});

test('misc helpers', () => {
  assert.equal(L.clockText(new Date(2026, 0, 1, 9, 5), true), '09:05');
  assert.equal(L.clockText(new Date(2026, 0, 1, 0, 5), false), '12:05');
  assert.equal(L.clockText(new Date(2026, 0, 1, 15, 30), false), '3:30');
  assert.deepEqual([0, 1, 2, 3, 9].map(L.backoff), [1000, 2000, 5000, 10000, 10000]);
  assert.equal(L.wmoIcon(0), 'sun');
  assert.equal(L.wmoIcon(61), 'partly');
  assert.equal(L.defaultIcon({ type: 'media', key: 'volup' }), 'vup');
  assert.equal(L.defaultIcon({ type: 'url' }), 'globe');
  assert.ok(L.LETTERS.includes(L.letterColor('Music')));
  assert.equal(L.letterColor('Music'), L.letterColor('Music'));
  assert.equal(L.guessDeviceName('Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)'), 'iPhone');
  assert.equal(L.guessDeviceName('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', 5), 'iPad');
  assert.equal(L.guessDeviceName('Mozilla/5.0 (Linux; Android 14; Pixel 8) Mobile Safari'), 'Android phone');
  assert.equal(L.guessDeviceName('Mozilla/5.0 (Linux; Android 14; SM-X710) Safari'), 'Android tablet');
});

test("photo queue counts refills so a wrap can be detected", () => {
  const q = L.createQueue(['a', 'b'], false);
  assert.equal(q.cycle, 0);
  q.next(); q.next();
  assert.equal(q.cycle, 1);
  q.next();
  assert.equal(q.cycle, 2);
});

test('lumora action validation: known cmd, scene only with cmd scene', () => {
  for (const [cmd] of L.LUMORA) if (cmd !== 'scene') assert.equal(L.lumoraError({ type: 'lumora', cmd }), '');
  assert.equal(L.lumoraError({ cmd: 'scene', scene: 'Movie' }), '');
  assert.equal(L.lumoraError({ cmd: 'scene', scene: 'x'.repeat(40) }), '');
  for (const a of [undefined, {}, { cmd: 'reboot' }, { cmd: 'scene' }, { cmd: 'scene', scene: '' }, { cmd: 'scene', scene: 'x'.repeat(41) }, { cmd: 'scene', scene: 5 }, { cmd: 'toggle-mic', scene: 'Movie' }])
    assert.notEqual(L.lumoraError(a), '', JSON.stringify(a));
});

test('lumora defaults: every command has a label and an icon that exists', () => {
  const icons = fs.readFileSync(new URL('../web/icons.js', import.meta.url), 'utf8');
  for (const [cmd, , , ic] of L.LUMORA) { assert.equal(L.defaultIcon({ type: 'lumora', cmd }), ic); assert.ok(icons.includes(ic + ':'), ic); assert.ok(L.lumoraLabel(cmd)); }
  assert.equal(L.lumoraLabel('scene', 'Movie night'), 'Movie night');
  assert.equal(L.lumoraLabel('scene', 'x'.repeat(40)).length, 24);
  assert.equal(L.defaultIcon({ type: 'lumora', cmd: 'nope' }), 'key');
});

test('lumora error accepts the new commands, rejects a scene on them', () => {
  for (const cmd of ['toggle-replay', 'brightness-up', 'brightness-down', 'next-effect']) {
    assert.equal(L.lumoraError({ type: 'lumora', cmd }), '');
    assert.notEqual(L.lumoraError({ type: 'lumora', cmd, scene: 'Movie' }), '');
  }
});

test('lumoraState: each tile kind, stale or missing live gives nothing', () => {
  const st = (cmd, live, scene) => L.lumoraState({ type: 'lumora', cmd, scene }, live);
  const on = { recording: true, replay: true, micMuted: true, overlay: true, power: 'balanced', scene: 'Movie' }, off = { recording: false, replay: false, micMuted: false, overlay: false, power: 'saver', scene: 'Calm' };
  assert.deepEqual(['toggle-record', 'toggle-mic', 'toggle-overlay', 'toggle-replay', 'power-balanced', 'power-saver'].map(c => st(c, on)), ['air', 'muted', 'on', 'on', 'on', '']);
  assert.equal(st('scene', on, 'Movie'), 'on');
  assert.equal(st('scene', on, 'Calm'), '');
  assert.deepEqual(['toggle-record', 'toggle-mic', 'toggle-overlay', 'toggle-replay', 'power-balanced'].map(c => st(c, off)), ['', '', '', '', '']); // known and off
  assert.equal(st('power-saver', off), 'on');
  // null = no state to show: untracked tile, no live, or the PC cannot tell
  assert.equal(st('toggle-mic', { micMuted: null }), null);
  assert.equal(st('toggle-record', {}), null);
  assert.equal(st('power-saver', { power: null }), null);
  assert.equal(st('scene', { scene: null }, 'Movie'), null);
  for (const c of ['save-replay', 'brightness-up', 'next-effect']) assert.equal(st(c, on), null);
  for (const c of ['toggle-record', 'toggle-mic', 'power-saver', 'scene']) { assert.equal(st(c, null, 'Movie'), null); assert.equal(st(c, undefined), null); }
});

test('strip reading: fps, else GPU temperature, else CPU load', () => {
  assert.equal(L.stripReading({ fps: 143.6, gpuTemp: 70, cpu: 23 }), '144 FPS');
  assert.equal(L.stripReading({ fps: null, gpuTemp: 70.2, cpu: 23 }), 'GPU 70°');
  assert.equal(L.stripReading({ fps: null, gpuTemp: null, cpu: 22.6 }), 'CPU 23%');
  assert.equal(L.stripReading({ cpu: null }), '');
  assert.equal(L.stripReading(null), '');
});

test('stat levels: temperature for cpu and gpu, load for ram', () => {
  assert.deepEqual([null, 69, 70, 84, 85].map(t => L.statLevel('cpu', t)), ['ok', 'ok', 'warm', 'warm', 'hot']);
  assert.deepEqual([79, 80, 91, 92].map(v => L.statLevel('ram', v)), ['ok', 'warm', 'warm', 'hot']);
  const rows = L.statRows({ cpu: 99, cpuTemp: 61, gpu: 10, gpuTemp: 88, ram: 81, fps: null });
  assert.deepEqual(rows.map(r => [r.k, r.level, r.t]), [['cpu', 'ok', 61], ['gpu', 'hot', 88], ['ram', 'warm', null]]);
  assert.deepEqual(L.statRows({ cpu: 5, cpuTemp: null, gpu: null, ram: null }).map(r => [r.k, r.level, r.t]), [['cpu', 'ok', null]]);
  assert.equal(L.statsAria({ cpu: 23, cpuTemp: 61, gpu: 40, gpuTemp: null, ram: 55, fps: 144 }), 'CPU 23 percent, 61 degrees. GPU 40 percent. RAM 55 percent. 144 FPS.');
});

test('liveFresh: monotonic age under 5 s and a live socket', () => {
  const live = { at: 1000 };
  assert.equal(L.liveFresh(live, 1000, true), true);
  assert.equal(L.liveFresh(live, 5999, true), true);
  assert.equal(L.liveFresh(live, 6000, true), false); // exactly at the limit is stale
  assert.equal(L.liveFresh(live, 9000, true), false);
  assert.equal(L.liveFresh(live, 2000, false), false);
  assert.equal(L.liveFresh(null, 2000, true), false);
});

test('stale panel says so in its accessible name', () => {
  const live = { cpu: 23, cpuTemp: null, gpu: null, ram: null };
  assert.equal(L.statsAria(live, false), 'CPU 23 percent.');
  assert.equal(L.statsAria(live, true), 'Readings are out of date. CPU 23 percent.');
});

test('upsertButton with an existing id updates in place instead of duplicating; wind follows units', () => {
  const c = L.upsertButton(cfg(), null, btn('b_new'));
  const again = L.upsertButton(c, null, { ...btn('b_new'), label: 'X' });
  assert.equal(again.buttons.filter(b => b.id === 'b_new').length, 1);
  assert.equal(again.buttons.at(-1).label, 'X');
  assert.equal(L.windText({ units: 'C', windKmh: 16 }), '16 km/h');
  assert.equal(L.windText({ units: 'F', windKmh: 16 }), '10 mph');
});

test('folderBlock stops every type change that would drop a folder\'s buttons', () => {
  const f = folder('b_f', [btn('b_k1'), btn('b_k2')]);
  for (const t of ['app', 'url', 'hotkey', 'media', 'text', 'photo', 'lumora', 'system']) assert.match(L.folderBlock(f, t), /2 buttons/);
  assert.equal(L.folderBlock(f, 'folder'), '');
  assert.equal(L.folderBlock(folder('b_e', []), 'url'), '');
  assert.equal(L.folderBlock(btn('b_a'), 'url'), '');
  assert.equal(L.folderBlock(undefined, 'url'), '');
});

test('clip24 cuts on code points within 24 UTF-16 units', () => {
  assert.equal(L.clip24('abc'), 'abc');
  assert.equal(L.clip24('x'.repeat(30)), 'x'.repeat(24));
  const cut = L.clip24('x'.repeat(23) + '😀y');
  assert.equal(cut, 'x'.repeat(23));
  assert.equal(L.clip24('x'.repeat(22) + '😀y'), 'x'.repeat(22) + '😀');
  assert.ok(!/[\ud800-\udbff](?![\udc00-\udfff])/.test(cut));
});

test('waitingForRev holds Save until the config the stale reply named has been shown', () => {
  assert.equal(L.waitingForRev(undefined, 3), false);
  assert.equal(L.waitingForRev(null, 3), false);
  assert.equal(L.waitingForRev(5, 4), true);
  assert.equal(L.waitingForRev(5, 5), false);
  assert.equal(L.waitingForRev(5, 6), false);
});

test('folderChildren finds a new folder by its provisional id, so a retry keeps buttons another phone added', () => {
  const c = L.upsertButton(cfg(), null, folder('b_new', [btn('b_theirs')]));
  assert.deepEqual(ids(L.folderChildren(c, 'b_new')), ['b_theirs']);
  assert.deepEqual(L.folderChildren(c, 'b_missing'), []);
  assert.deepEqual(L.folderChildren(c, null), []);
});

const withDecks = () => ({ ...cfg(), decks: [{ id: 'd_one', name: 'Stream', buttons: [btn('b_s1'), folder('b_sf', [btn('b_s2')])] }, { id: 'd_two', name: 'Work', buttons: [] }] });

test('rootOf picks the deck, falls back to Main for Main, unknown ids and a config without decks', () => {
  const c = withDecks();
  assert.equal(L.rootOf(c, 'd_one'), c.decks[0].buttons);
  for (const d of ['', undefined, 'd_gone']) assert.equal(L.rootOf(c, d), c.buttons);
  const plain = cfg();
  assert.equal(L.rootOf(plain, 'd_one'), plain.buttons);
  assert.deepEqual(ids(L.listOf(c, null, 'd_gone')), ['b_a', 'b_f', 'b_b']);
  assert.deepEqual(ids(L.listOf(c, 'b_sf', 'd_one')), ['b_s2']);
  assert.equal(L.listOf(c, 'b_f', 'd_one'), null, 'a Main folder is not in the deck');
  assert.deepEqual(L.deckItems(c, null, true, 'd_one').map(i => i.id), ['b_s1', 'b_sf', '__add']);
  assert.deepEqual(ids(L.folderChildren(c, 'b_sf', 'd_one')), ['b_s2']);
});

test('locate, upsert, remove, restore and move work inside a deck and leave the rest alone', () => {
  const c = withDecks(), before = JSON.stringify(c);
  assert.equal(L.locate(c, 'b_s2', 'd_one').parentId, 'b_sf');
  assert.equal(L.locate(c, 'b_a', 'd_one'), null);
  const up = L.upsertButton(c, null, btn('b_new'), 'd_one');
  assert.deepEqual(ids(up.decks[0].buttons), ['b_s1', 'b_sf', 'b_new']);
  assert.deepEqual(up.buttons, c.buttons);
  assert.deepEqual(up.decks[1], c.decks[1]);
  assert.equal(L.upsertButton(up, null, btn('b_s1', { label: 'X' }), 'd_one').decks[0].buttons[0].label, 'X');
  assert.equal(L.upsertButton(up, null, btn('b_s1', { label: 'X' }), 'd_one').decks[0].buttons.length, 3, 'updates in place');
  assert.deepEqual(ids(L.upsertButton(c, 'b_sf', btn('b_in'), 'd_one').decks[0].buttons[1].action.children), ['b_s2', 'b_in']);
  const rm = L.removeButton(c, 'b_s1', 'd_one');
  assert.deepEqual(ids(rm.config.decks[0].buttons), ['b_sf']);
  assert.deepEqual(rm.config.buttons, c.buttons);
  assert.deepEqual(ids(L.restoreButton(rm.config, rm.removed, 'd_one').decks[0].buttons), ['b_s1', 'b_sf']);
  assert.deepEqual(ids(L.moveButton(c, 'b_s1', 1, 'd_one').decks[0].buttons), ['b_sf', 'b_s1']);
  assert.deepEqual(L.moveButton(c, 'b_s1', 1, 'd_one').buttons, c.buttons);
  assert.equal(JSON.stringify(c), before, 'input untouched');
});

test('addDeck trims and clips the name, refuses a 9th deck and an empty name', () => {
  const c = L.addDeck(cfg(), '  ' + 'x'.repeat(30) + '  ', 'd_a');
  assert.deepEqual(c.decks, [{ id: 'd_a', name: 'x'.repeat(24), buttons: [] }]);
  assert.equal(L.addDeck(cfg(), 'A', 'd_a').decks.length, 1);
  assert.match(L.addDeck(cfg(), 'Y').decks[0].id, /^d_[0-9a-z]{10}$/);
  let m = cfg();
  for (let i = 0; i < 8; i++) m = L.addDeck(m, 'D' + i, 'd_' + i);
  assert.equal(m.decks.length, 8);
  assert.equal(L.addDeck(m, 'Ninth', 'd_9'), m);
  assert.equal(L.addDeck(cfg(), '   ', 'd_a').decks, undefined);
  assert.deepEqual(L.deckChoices(m).slice(0, 2), [['', 'Main'], ['d_0', 'D0']]);
  assert.deepEqual(L.deckChoices(cfg()), [['', 'Main']]);
});

test('renameDeck and removeDeck; Main cannot be removed; countButtons counts folder children', () => {
  const c = withDecks();
  assert.equal(L.renameDeck(c, 'd_two', ' Office ').decks[1].name, 'Office');
  assert.equal(L.renameDeck(c, 'd_gone', 'Z'), c);
  assert.equal(L.renameDeck(c, 'd_two', ' '), c);
  const r = L.removeDeck(c, 'd_one');
  assert.deepEqual(r.decks.map(d => d.id), ['d_two']);
  assert.deepEqual(r.buttons, c.buttons);
  assert.equal(L.removeDeck(c, ''), c);
  assert.equal(L.removeDeck(c, 'd_gone'), c);
  assert.equal(L.countButtons(c.decks[0].buttons), 3);
});

test('normLocal keeps a deck id string and drops junk', () => {
  assert.equal(L.normLocal({ deck: 'd_abc12345' }).deck, 'd_abc12345');
  for (const junk of [5, null, {}, ['d_a'], 'b_abc', '', 'd_', 'x'.repeat(50)]) assert.equal(L.normLocal({ deck: junk }).deck, '');
});

test('volume widget: target, label, kind by size and the default icon', () => {
  const a = target => ({ type: 'widget', widget: 'volume', target });
  assert.equal(L.volTarget(a('mic')), 'mic');
  assert.equal(L.volTarget({ type: 'widget', widget: 'clock' }), null);
  assert.equal(L.volTarget({ type: 'media', key: 'mute' }), null);
  assert.equal(L.volLabel('mixer'), 'Mixer');
  assert.equal(L.volLabel('nope'), 'Volume');
  assert.deepEqual([[1, 1], [2, 1], [1, 2], [2, 2]].map(([w, h]) => L.volKind('output', w, h)), ['ring', 'h', 'v', 'big']);
  assert.equal(L.volKind('mixer', 2, 2), 'mix');
  assert.equal(L.volKind('mixer', 2, 1), 'h');
  assert.equal(L.defaultIcon(a('mic')), 'mic');
  assert.equal(L.defaultIcon(a('output')), 'vup');
});

test('volume fader: relative drag, axis lock, keys and the send throttle', () => {
  assert.equal(L.dragLevel(50, 100, 200), 100);
  assert.equal(L.dragLevel(50, -30, 200), 35);
  assert.equal(L.dragLevel(90, 400, 200), 100);
  assert.equal(L.dragLevel(40, 10, 0), 40, 'no length: no jump');
  assert.equal(L.dragIntent(3, 2), 'wait');
  assert.equal(L.dragIntent(9, 4), 'drag');
  assert.equal(L.dragIntent(2, 13), 'pass', 'a page swipe across the fader is not a change');
  assert.equal(L.dragIntent(-9, 0), 'drag');
  assert.equal(L.keyLevel('ArrowUp', 99), 100);
  assert.equal(L.keyLevel('PageDown', 5), 0);
  assert.equal(L.keyLevel('End', 3), 100);
  assert.equal(L.keyLevel('Enter', 3), null);
  assert.equal(L.sendDelay(1000, null), 0);
  assert.equal(L.sendDelay(1030, 1000), 70);
  assert.equal(L.sendDelay(1200, 1000), 0);
  assert.equal(L.clampLevel('x'), 0);
  assert.equal(L.clampLevel(100.6), 100);
});

test('volume shows the phone value through a drag and its answer, then the PC value', () => {
  const rep = { level: 30, muted: false };
  assert.deepEqual(L.volShown(undefined, rep, 0), rep);
  const c = { level: 70, dragging: true, changed: 0, inflight: 0 };
  assert.equal(L.volShown(c, rep, 10_000).level, 70, 'held while the finger is down, however long');
  Object.assign(c, { dragging: false, changed: 1000, inflight: 1 });
  assert.equal(L.volShown(c, rep, 1100).level, 70, 'held while the last change is unanswered');
  Object.assign(c, { inflight: 0, acked: 1200 });
  assert.equal(L.volShown(c, rep, 1500).level, 70, 'held just after the answer, before the PC reports it');
  assert.equal(L.volShown(c, rep, 2000).level, 30, 'the PC value wins after the grace time');
  assert.equal(L.volShown(c, { level: 70 }, 1300).level, 70);
  Object.assign(c, { queued: true });
  assert.equal(L.volShown(c, rep, 5100).level, 30, 'never longer than 4 s after the last change');
  assert.equal(L.volShown({ muted: true, changed: 0, inflight: 1 }, rep, 100).muted, true);
});

test('volume meter: dB scale, zones and peak hold', () => {
  assert.equal(L.meterPos(0), 0);
  assert.equal(L.meterPos(100), 1);
  assert.equal(L.meterZone(L.meterPos(5)), 'ok');    // -26 dBFS
  assert.equal(L.meterZone(L.meterPos(20)), 'warn'); // -14 dBFS
  assert.equal(L.meterZone(L.meterPos(50)), 'clip'); // -6 dBFS
  const a = L.meterStep(null, 50, 0);
  assert.equal(a.hold, a.pos);
  const b = L.meterStep(a, 1, 1000);
  assert.ok(b.pos < a.pos && b.hold === a.pos, 'the peak is held for 1.2 s');
  const c = L.meterStep(b, 1, 1700);
  assert.ok(Math.abs(c.hold - (a.pos - 0.5)) < 1e-9, 'then falls at full scale per second');
  assert.equal(L.meterStep(c, 100, 1800).hold, 1, 'a new peak takes over at once');
});

test('mixer strips stay put while their apps play; free places go to the busiest', () => {
  const app = (id, active = true) => ({ id, name: id, level: 50, muted: false, active });
  assert.deepEqual(L.pickStrips([], [app('a'), app('b'), app('c')], 2), ['a', 'b']);
  assert.deepEqual(L.pickStrips(['b', 'a'], [app('a'), app('b'), app('c')], 2), ['b', 'a'], 'no reshuffle when the order of busyness changes');
  assert.deepEqual(L.pickStrips(['b', 'a'], [app('c'), app('a'), app('b', false)], 2), ['a', 'c'], 'a quiet app gives its place up');
  assert.deepEqual(L.pickStrips(['b'], [app('c'), app('b', false)], 1, new Set(['b'])), ['b'], 'not while it is being touched');
  assert.deepEqual(L.pickStrips(['gone'], [app('a')], 3), ['a']);
  assert.equal(L.stripCount(186), 3);
  assert.equal(L.stripCount(40), 1);
  assert.equal(L.stripCount(9999), 5);
});

test('a page opened by IP moves to the .local name only when it leads to the same PC', () => {
  const here = { id: 'a1b2c3d4e5f60718', name: 'gaming-pc.local:7777' };
  assert.equal(L.nameTarget('192.168.1.20', here, { id: here.id }), 'http://gaming-pc.local:7777/');
  assert.equal(L.nameTarget('192.168.1.20', here, { id: 'other' }), null, 'another PC with that name');
  assert.equal(L.nameTarget('192.168.1.20', here, null), null, 'name not reachable');
  assert.equal(L.nameTarget('gaming-pc.local', here, { id: here.id }), null, 'already on the name');
  assert.equal(L.nameTarget('192.168.1.20', { id: here.id, name: null }, { id: here.id }), null, 'PC has no name');
  assert.equal(L.nameTarget('192.168.1.20', { id: here.id, name: 'evil.example:80' }, { id: here.id }), null, 'only .local names');
  assert.equal(L.nameTarget('192.168.1.20', { id: '', name: here.name }, { id: '' }), null);
});

test('volume status says why a widget cannot be used', () => {
  const audio = { output: { name: 'Speakers', level: 40, muted: false }, mic: null, apps: [], perApp: false, note: '' };
  assert.equal(L.volStatus('output', audio, true).dev.name, 'Speakers');
  assert.equal(L.volStatus('mixer', audio, true).dev.name, 'Speakers');
  assert.match(L.volStatus('output', audio, false).reason, /No sound data/);
  assert.match(L.volStatus('output', null, true).reason, /No sound data/);
  assert.match(L.volStatus('mic', audio, true).reason, /No microphone/);
  assert.match(L.volStatus('output', { output: null, note: 'Sound control is off.' }, true).reason, /Sound control is off/);
});
