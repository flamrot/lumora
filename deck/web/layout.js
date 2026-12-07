// Pure layout math for the button deck. No DOM access, so it runs in Node for tests.
// Ported from the inline script in design/mockup.html. Numbers and rules are unchanged;
// see SPEC.md section 2 for the reasoning behind them.

// Grid tile footprint for a button: '1x1' default, or a saved size such as '2x1'.
// Clamped to the grid so a big tile on a small grid shrinks instead of being dropped.
export const dims = (t, cols, rows) => {
  const [w, h] = (t.size || '1x1').split('x').map(Number);
  return [Math.min(w, cols), Math.min(h, rows)];
};

// Places buttons in config order, row by row, into the first free cell where they fit.
// A later small button can fill a gap left before a big one. When nothing fits, a new page starts.
export function pack(all, cols, rows) {
  const pages = [];
  let occupied; // occupied[row][col] = 1 when a cell is taken on the current page
  let current;  // placed items on the current page

  const startPage = () => {
    occupied = Array.from({ length: rows }, () => Array(cols).fill(0));
    current = [];
    pages.push(current);
  };
  startPage();

  const fits = (row, col, w, h) => {
    if (row + h > rows || col + w > cols) return false;
    for (let y = row; y < row + h; y++)
      for (let x = col; x < col + w; x++)
        if (occupied[y][x]) return false;
    return true;
  };

  for (const t of all) {
    const [w, h] = dims(t, cols, rows);
    let at = null;
    for (let r = 0; r < rows && !at; r++)
      for (let c = 0; c < cols; c++)
        if (fits(r, c, w, h)) { at = [r, c]; break; }
    if (!at) { startPage(); at = [0, 0]; } // dims() clamps spans to the grid, so a fresh page always has room

    for (let y = at[0]; y < at[0] + h; y++)
      for (let x = at[1]; x < at[1] + w; x++)
        occupied[y][x] = 1;
    current.push({ t, r: at[0], c: at[1], w, h });
  }
  return pages;
}

// Works out the deck layout for a screen of w x h points with safe-area insets ins = { t, r, b, l }.
// Tile size depends only on device, orientation and the "Larger tiles" setting, never on the
// number of buttons, so tiles stay where people expect them.
// opt: { gridOnly, big, items }
export function computeLayout(w, h, ins, opt = {}) {
  const pad = 16;          // outer padding around the screen
  const dots = 14;         // reserved at the bottom of the deck for page dots
  const short = Math.min(w, h);
  const land = w > h;
  const tab = short >= 600; // tablet vs phone is decided by the short side, so rotation keeps the class
  const gap = tab ? 12 : 10;
  const deckPad = tab ? 12 : 4;
  const mode = (tab ? 'tablet' : 'phone') + '-' + (land ? 'landscape' : 'portrait');
  const minTile = tab ? 96 : 72;
  const maxTile = tab ? 132 : 96;

  // Screen minus safe areas and outer padding.
  const usable = {
    x: ins.l + pad,
    y: ins.t + pad,
    w: w - ins.l - ins.r - 2 * pad,
    h: h - ins.t - ins.b - 2 * pad,
  };

  let widgetBox = null;
  let gridBox = usable;
  if (!opt.gridOnly) {
    if (mode === 'phone-portrait') {
      // A thin 64pt clock strip on top, the grid takes the rest.
      widgetBox = { ...usable, h: 64 };
      gridBox = { x: usable.x, y: usable.y + 76, w: usable.w, h: usable.h - 76 };
    } else if (land) {
      // Widgets on the left: 40% of the width on phones, 45% on tablets.
      const widgetW = Math.round(usable.w * (tab ? 0.45 : 0.4));
      widgetBox = { ...usable, w: widgetW };
      gridBox = {
        x: usable.x + widgetW + gap,
        y: usable.y,
        w: usable.w - widgetW - gap,
        h: usable.h,
      };
    } else {
      // Widgets on top, 30% of the height.
      const widgetH = Math.round(usable.h * 0.3);
      widgetBox = { ...usable, h: widgetH };
      gridBox = {
        x: usable.x,
        y: usable.y + widgetH + gap,
        w: usable.w,
        h: usable.h - widgetH - gap,
      };
    }
  }

  // Space inside the deck, after its padding and the page-dot row.
  const innerW = gridBox.w - 2 * deckPad;
  const innerH = gridBox.h - 2 * deckPad - dots;

  // How many tiles of size t fit, counting gaps between them (not after the last one).
  const fit = (t) => [
    Math.max(0, Math.floor((innerW + gap) / (t + gap))),
    Math.max(0, Math.floor((innerH + gap) / (t + gap))),
  ];

  let [cols, rows] = fit(minTile);
  if (!cols || !rows) {
    // Too small with widgets: retry with the whole screen as grid.
    if (!opt.gridOnly) return computeLayout(w, h, ins, { ...opt, gridOnly: true });
    return { mode, tooSmall: true };
  }

  // "Larger tiles": use the bigger target only if it still gives at least one row and column.
  if (opt.big) {
    const larger = fit(tab ? 120 : 88);
    if (larger[0] && larger[1]) [cols, rows] = larger;
  }

  // Square tiles, as large as the grid allows, capped at maxTile.
  const tile = Math.floor(Math.min(
    (innerW - gap * (cols - 1)) / cols,
    (innerH - gap * (rows - 1)) / rows,
    maxTile,
  ));

  const perPage = cols * rows;
  const items = opt.items || 0;

  return {
    mode,
    cols,
    rows,
    tile,
    gap,
    perPage,
    pages: Math.max(1, Math.ceil(items / perPage)),
    widgetBox,
    gridBox,
    inner: { x: deckPad, y: deckPad, w: innerW, h: innerH },
  };
}

// Boxes for the widget panels inside lay.widgetBox (not the phone-portrait strip): { list: [[kind, rect], ...], bar }.
// kinds: clock, cal, wx, st. The stats panel ('st') exists only when withStats.
export function panels(lay, withStats) {
  const b = lay.widgetBox, G = lay.gap, m = lay.mode, bh = 44;
  const A = { x: b.x, y: b.y, w: b.w, h: b.h - bh - G }, bar = { x: b.x, y: b.y + b.h - bh, w: b.w, h: bh };
  let list;
  if (m === 'phone-landscape') {
    const h1 = Math.round((A.h - G) * 0.44), below = { x: A.x, y: A.y + h1 + G, w: A.w, h: A.h - h1 - G };
    if (withStats) {
      const w1 = Math.round((A.w - G) / 2);
      list = [['clock', { x: A.x, y: A.y, w: w1, h: h1 }], ['st', { x: A.x + w1 + G, y: A.y, w: A.w - w1 - G, h: h1 }], ['wx', below]];
    } else list = [['clock', { ...A, h: h1 }], ['wx', below]];
  } else if (m === 'tablet-landscape') {
    const w1 = Math.round((A.w - G) * 0.53), h1 = Math.round((A.h - G) * 0.38), x2 = A.x + w1 + G, w2 = A.w - w1 - G;
    const right = withStats ? (h2 => [['wx', { x: x2, y: A.y, w: w2, h: h2 }], ['st', { x: x2, y: A.y + h2 + G, w: w2, h: A.h - h2 - G }]])(Math.round((A.h - G) * 0.55)) : [['wx', { x: x2, y: A.y, w: w2, h: A.h }]];
    list = [['clock', { x: A.x, y: A.y, w: w1, h: h1 }], ['cal', { x: A.x, y: A.y + h1 + G, w: w1, h: A.h - h1 - G }], ...right];
  } else if (withStats) {
    const free = A.w - 3 * G, w1 = Math.round(free * 0.28), w2 = Math.round((free - w1) / 3), x2 = A.x + w1 + G, x3 = x2 + w2 + G, x4 = x3 + w2 + G;
    list = [['clock', { x: A.x, y: A.y, w: w1, h: A.h }], ['cal', { x: x2, y: A.y, w: w2, h: A.h }], ['wx', { x: x3, y: A.y, w: w2, h: A.h }], ['st', { x: x4, y: A.y, w: A.x + A.w - x4, h: A.h }]];
  } else {
    const w1 = Math.round((A.w - 2 * G) * 0.36), w2 = Math.round((A.w - 2 * G - w1) / 2);
    list = [['clock', { x: A.x, y: A.y, w: w1, h: A.h }], ['cal', { x: A.x + w1 + G, y: A.y, w: w2, h: A.h }], ['wx', { x: A.x + w1 + w2 + 2 * G, y: A.y, w: A.w - w1 - w2 - 2 * G, h: A.h }]];
  }
  return { list, bar };
}
