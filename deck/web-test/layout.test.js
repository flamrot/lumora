import { test } from 'node:test';
import assert from 'node:assert/strict';
import { computeLayout, pack, dims, panels } from '../web/layout.js';

const NONE = { t: 0, r: 0, b: 0, l: 0 };

// SPEC.md section 2 fixtures. `big` holds the "Larger tiles" (opt.big) expectations.
const FIXTURES = [
  { name: 'iPhone 15 landscape', w: 852, h: 393, ins: { t: 0, r: 59, b: 21, l: 59 },
    mode: 'phone-landscape', cols: 5, rows: 4, tile: 72, big: { cols: 4, rows: 3, tile: 93 } },
  { name: 'iPhone 15 portrait', w: 393, h: 852, ins: { t: 59, r: 0, b: 34, l: 0 },
    mode: 'phone-portrait', cols: 4, rows: 7, tile: 80, big: { cols: 3, rows: 6, tile: 96 } },
  { name: 'iPad 11 landscape', w: 1194, h: 834, ins: { t: 24, r: 0, b: 20, l: 0 },
    mode: 'tablet-landscape', cols: 5, rows: 6, tile: 110, big: { cols: 4, rows: 5, tile: 132 } },
  { name: 'iPad 11 portrait', w: 834, h: 1194, ins: { t: 24, r: 0, b: 20, l: 0 },
    mode: 'tablet-portrait', cols: 7, rows: 6, tile: 100, big: { cols: 5, rows: 5, tile: 132 } },
  { name: 'iPad mini portrait', w: 744, h: 1133, ins: { t: 24, r: 0, b: 20, l: 0 },
    mode: 'tablet-portrait', cols: 6, rows: 6, tile: 104, big: { cols: 5, rows: 5, tile: 128 } },
  { name: 'Pixel 8 portrait', w: 412, h: 915, ins: { t: 32, r: 0, b: 24, l: 0 },
    mode: 'phone-portrait', cols: 4, rows: 9, tile: 72, big: { cols: 3, rows: 7, tile: 95 } },
  { name: 'Pixel 8 landscape', w: 915, h: 412, ins: { t: 0, r: 0, b: 24, l: 32 },
    mode: 'phone-landscape', cols: 6, rows: 4, tile: 73, big: { cols: 5, rows: 3, tile: 90 } },
  { name: 'Small phone portrait', w: 360, h: 800, ins: { t: 0, r: 0, b: 24, l: 0 },
    mode: 'phone-portrait', cols: 4, rows: 8, tile: 72, big: { cols: 3, rows: 6, tile: 96 } },
  { name: 'Small phone landscape', w: 800, h: 360, ins: { t: 0, r: 0, b: 24, l: 0 },
    mode: 'phone-landscape', cols: 5, rows: 3, tile: 80, big: { cols: 4, rows: 2, tile: 96 } },
  { name: 'Galaxy Tab S9 portrait', w: 800, h: 1280, ins: NONE,
    mode: 'tablet-portrait', cols: 7, rows: 7, tile: 96, big: { cols: 5, rows: 6, tile: 127 } },
  { name: 'Galaxy Tab S9 landscape', w: 1280, h: 800, ins: NONE,
    mode: 'tablet-landscape', cols: 6, rows: 6, tile: 98, big: { cols: 5, rows: 5, tile: 120 } },
];

// Checks that placed items stay inside the grid, are placed once each, and never overlap on a page.
function assertValidPacking(pages, items, cols, rows) {
  const seen = new Set();
  for (const page of pages) {
    const taken = Array.from({ length: rows }, () => Array(cols).fill(false));
    for (const p of page) {
      assert.ok(p.r >= 0 && p.c >= 0, 'placed inside the grid');
      assert.ok(p.r + p.h <= rows && p.c + p.w <= cols, 'span stays inside the grid');
      for (let y = p.r; y < p.r + p.h; y++)
        for (let x = p.c; x < p.c + p.w; x++) {
          assert.equal(taken[y][x], false, `cell ${y},${x} used twice`);
          taken[y][x] = true;
        }
      assert.equal(seen.has(p.t), false, 'item placed twice');
      seen.add(p.t);
    }
  }
  assert.equal(seen.size, items.length, 'every item placed');
  for (const it of items) assert.ok(seen.has(it), `item ${it.id} placed`);
}

for (const f of FIXTURES) {
  test(`${f.name}: standard tiles`, () => {
    const r = computeLayout(f.w, f.h, f.ins, {});
    assert.equal(r.mode, f.mode);
    assert.equal(r.cols, f.cols);
    assert.equal(r.rows, f.rows);
    assert.equal(r.tile, f.tile);
  });

  test(`${f.name}: larger tiles`, () => {
    const r = computeLayout(f.w, f.h, f.ins, { big: true });
    assert.equal(r.mode, f.mode);
    assert.equal(r.cols, f.big.cols);
    assert.equal(r.rows, f.big.rows);
    assert.equal(r.tile, f.big.tile);
  });

  test(`${f.name}: item count changes only pages`, () => {
    for (const opt of [{}, { big: true }]) {
      const base = computeLayout(f.w, f.h, f.ins, { ...opt, items: 0 });
      for (const items of [5, 23, 200]) {
        const r = computeLayout(f.w, f.h, f.ins, { ...opt, items });
        assert.equal(r.cols, base.cols);
        assert.equal(r.rows, base.rows);
        assert.equal(r.tile, base.tile);
        assert.equal(r.pages, Math.max(1, Math.ceil(items / base.perPage)));
      }
      assert.equal(computeLayout(f.w, f.h, f.ins, { ...opt, items: 0 }).pages, 1);
    }
  });
}

test('iPad 11 landscape grid-only: 10x6, tile 103', () => {
  const r = computeLayout(1194, 834, { t: 24, r: 0, b: 20, l: 0 }, { gridOnly: true });
  assert.equal(r.cols, 10);
  assert.equal(r.rows, 6);
  assert.equal(r.tile, 103);
  assert.equal(r.widgetBox, null);
});

test('tiny viewport returns tooSmall', () => {
  const r = computeLayout(100, 100, NONE, {});
  assert.equal(r.tooSmall, true);
  assert.equal(r.cols, undefined);
});

test('dims: default size is 1x1, clamped to the grid', () => {
  assert.deepEqual(dims({ id: 'a' }, 5, 4), [1, 1]);
  assert.deepEqual(dims({ id: 'a', size: '2x2' }, 5, 1), [2, 1]);
  assert.deepEqual(dims({ id: 'a', size: '1x2' }, 5, 4), [1, 2]);
});

test('pack: 1x1 items fill row by row, then new page', () => {
  const items = Array.from({ length: 7 }, (_, i) => ({ id: `s${i}` }));
  const pages = pack(items, 5, 1);
  assert.equal(pages.length, 2);
  assert.deepEqual(pages[0].map(p => [p.r, p.c]), [[0, 0], [0, 1], [0, 2], [0, 3], [0, 4]]);
  assert.deepEqual(pages[1].map(p => [p.r, p.c]), [[0, 0], [0, 1]]);
});

test('pack: a later 1x1 fills the gap left before a 2x2', () => {
  const a = { id: 'a' };
  const big = { id: 'big', size: '2x2' };
  const c = { id: 'c' };
  const d = { id: 'd' };
  const pages = pack([a, big, c, d], 3, 2);
  assert.equal(pages.length, 2);
  // a at (0,0); big at (0,1) spanning 2x2; c fills (1,0), the gap beside a
  const at = Object.fromEntries(pages[0].map(p => [p.t.id, [p.r, p.c, p.w, p.h]]));
  assert.deepEqual(at.a, [0, 0, 1, 1]);
  assert.deepEqual(at.big, [0, 1, 2, 2]);
  assert.deepEqual(at.c, [1, 0, 1, 1]);
  assert.deepEqual(pages[1].map(p => p.t.id), ['d']);
});

test('pack: a 2x2 on a one-row grid is clamped to 2x1', () => {
  const pages = pack([{ id: 'big', size: '2x2' }], 4, 1);
  assert.equal(pages.length, 1);
  const [p] = pages[0];
  assert.deepEqual([p.r, p.c, p.w, p.h], [0, 0, 2, 1]);
});

test('pack: an item that does not fit starts a new page', () => {
  // cols 2, rows 1: a 1x1 takes one cell, so a 2x1 cannot fit beside it
  const pages = pack([{ id: 'a' }, { id: 'wide', size: '2x1' }], 2, 1);
  assert.equal(pages.length, 2);
  assert.deepEqual(pages[0].map(p => p.t.id), ['a']);
  assert.deepEqual([pages[1][0].r, pages[1][0].c], [0, 0]);
});

test('pack: every item placed once, no overlaps, mixed sizes on 5x4', () => {
  const sizes = ['1x1', '2x1', '1x2', '2x2'];
  const items = Array.from({ length: 30 }, (_, i) => ({ id: `i${i}`, size: sizes[(i * 7) % 4] }));
  const pages = pack(items, 5, 4);
  assertValidPacking(pages, items, 5, 4);
  assert.ok(pages.length >= 2);
});

const inside = (r, b) => r.x >= b.x && r.y >= b.y && r.x + r.w <= b.x + b.w && r.y + r.h <= b.y + b.h;
const apart = (a, b) => a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y;
// Gap between two rects that touch along one axis and overlap on the other, or null.
const gapOf = (a, b) => {
  const ox = a.x < b.x + b.w && b.x < a.x + a.w, oy = a.y < b.y + b.h && b.y < a.y + a.h;
  if (oy) return Math.max(b.x - (a.x + a.w), a.x - (b.x + b.w));
  if (ox) return Math.max(b.y - (a.y + a.h), a.y - (b.y + b.h));
  return null;
};

test('panels: inside the widget box, no overlap, gaps equal lay.gap, for both withStats values', () => {
  for (const [w, h, ins] of [[852, 393, NONE], [1194, 834, NONE], [834, 1194, NONE], [915, 412, { t: 0, r: 0, b: 24, l: 32 }], [800, 1280, NONE], [744, 1133, { t: 24, r: 0, b: 20, l: 0 }]]) {
    const lay = computeLayout(w, h, ins, {});
    if (lay.mode === 'phone-portrait') continue; // the strip has no panels
    for (const withStats of [false, true]) {
      const { list, bar } = panels(lay, withStats);
      assert.equal(list.some(p => p[0] === 'st'), withStats);
      const all = [...list.map(p => p[1]), bar];
      for (const r of all) { assert.ok(inside(r, lay.widgetBox), `${lay.mode} ${JSON.stringify(r)}`); assert.ok(r.w > 0 && r.h > 0); }
      for (let i = 0; i < all.length; i++) for (let j = i + 1; j < all.length; j++) {
        assert.ok(apart(all[i], all[j]), `${lay.mode} overlap ${i} ${j}`);
        const g = gapOf(all[i], all[j]);
        if (g !== null && g < lay.gap + 1 && g >= 0) assert.equal(g, lay.gap);
      }
      assert.equal(bar.y + bar.h, lay.widgetBox.y + lay.widgetBox.h);
    }
  }
});

test('panels without stats keep the numbers the deck always had', () => {
  const at = (w, h) => panels(computeLayout(w, h, NONE, {}), false);
  assert.deepEqual(at(852, 393), { list: [['clock', { x: 16, y: 16, w: 328, h: 131 }], ['wx', { x: 16, y: 157, w: 328, h: 166 }]], bar: { x: 16, y: 333, w: 328, h: 44 } });
  assert.deepEqual(at(1194, 834), { list: [['clock', { x: 16, y: 16, w: 271, h: 279 }], ['cal', { x: 16, y: 307, w: 271, h: 455 }], ['wx', { x: 299, y: 16, w: 240, h: 746 }]], bar: { x: 16, y: 774, w: 523, h: 44 } });
  assert.deepEqual(at(834, 1194), { list: [['clock', { x: 16, y: 16, w: 280, h: 293 }], ['cal', { x: 308, y: 16, w: 249, h: 293 }], ['wx', { x: 569, y: 16, w: 249, h: 293 }]], bar: { x: 16, y: 321, w: 802, h: 44 } });
});
