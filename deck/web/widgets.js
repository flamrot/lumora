// Clock, calendar and weather widgets (SPEC §6). Built with createElement; every agent string via textContent.
import { h, icon } from './dom.js';
import { clockText, wmoIcon, statRows, statsAria, stripReading, windText } from './logic.js';

const fmt = (d, o) => d.toLocaleDateString('en-GB', o);

export function clockEl(cfg) {
  const el = h('div', { class: 'ck' },
    h('span', { class: 'c-city', text: cfg?.clock?.city || '' }),
    h('div', { class: 'digits', role: 'img' }),
    h('span', { class: 'c-date' }));
  el.style.setProperty('--second-delay', `-${new Date().getSeconds()}s`); // set from script: the CSP blocks style attributes
  return el;
}

export function calendarEl() {
  const d = new Date(), y = d.getFullYear(), m = d.getMonth();
  const start = new Date(y, m, 1).getDay(), n = new Date(y, m + 1, 0).getDate();
  const cells = ['S', 'M', 'T', 'W', 'T', 'F', 'S'].map(x => h('span', { class: 'wd', text: x }));
  for (let i = 0; i < start; i++) cells.push(h('span'));
  for (let k = 1; k <= n; k++) {
    const wd = (start + k - 1) % 7;
    cells.push(h('span', { class: [Math.floor((start + k - 1) / 7) === Math.floor((start + d.getDate() - 1) / 7) ? 'week' : '', k === d.getDate() ? 'td' : wd === 0 || wd === 6 ? 'we' : ''].filter(Boolean).join(' '), text: String(k) }));
  }
  return h('div', { class: 'cal', role: 'img', 'aria-label': fmt(d, { weekday: 'long', day: 'numeric', month: 'long', year: 'numeric' }) },
    h('div', { class: 'date-big' },
      h('span', { text: fmt(d, { weekday: 'long' }) }),
      h('strong', { text: String(d.getDate()) }),
      h('span', { text: fmt(d, { month: 'long', year: 'numeric' }) })),
    h('div', { class: 'month', 'aria-hidden': 'true' },
      h('div', { class: 'm-title' }, h('span', { text: fmt(d, { month: 'long' }) }), h('span', { text: String(y) })),
      h('div', { class: 'cgrid' }, cells)));
}

const deg = v => Math.round(v) + '°';
const dayName = iso => { const [y, m, d] = iso.split('-').map(Number); return fmt(new Date(y, m - 1, d), { weekday: 'long' }); };

let lastTemperature = null;
function temperature(value) {
  const current = String(Math.round(value)), previous = lastTemperature;
  lastTemperature = current;
  const oldDigits = previous?.replace('-', '') || '', digits = current.replace('-', '');
  return h('div', { class: 'temp', role: 'img', 'aria-label': deg(value) },
    h('span', { 'aria-hidden': 'true' }, current.startsWith('-') ? '-' : '', [...digits].map((digit, i) => {
      const old = oldDigits[oldDigits.length - digits.length + i];
      return h('span', { class: 'roll-digit' }, old != null && old !== digit
        ? h('span', { class: 'roll-stack' }, h('span', { text: old }), h('span', { text: digit })) : digit);
    }), '°'));
}

function forecastLine(days) {
  const values = days.slice(0, 3).map(d => Number(d.high));
  if (values.length < 2 || values.some(v => !Number.isFinite(v))) return null;
  const low = Math.min(...values), range = Math.max(1, Math.max(...values) - low);
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 100 24');
  svg.setAttribute('preserveAspectRatio', 'none');
  svg.setAttribute('class', 'forecast-line');
  svg.setAttribute('aria-hidden', 'true');
  const line = document.createElementNS('http://www.w3.org/2000/svg', 'polyline');
  const pts = values.map((v, i) => [i * 100 / (values.length - 1), 20 - (v - low) * 16 / range]);
  line.setAttribute('points', pts.map(p => p.join(',')).join(' '));
  svg.append(line);
  // A dot travels the trace; its box matches the svg, so percentages land on the line.
  const dot = h('span', { class: 'forecast-dot', 'aria-hidden': 'true' }, h('i'));
  const frames = pts.map(([x, y]) => ({ transform: `translate(${x}%,${y * 100 / 24}%)` }));
  dot.style.transform = frames.at(-1).transform;
  if (!matchMedia('(prefers-reduced-motion:reduce)').matches) {
    const an = dot.animate?.(frames, { duration: 6000, iterations: Infinity, direction: 'alternate', easing: 'ease-in-out' });
    if (document.querySelector('.photo')) an?.pause(); // rendered while photo mode covers the deck
  }
  return [svg, dot];
}

// Where one day's low-to-high sits inside the range of all the days shown.
function rangeBar(f, days) {
  const lo = Math.min(...days.map(d => d.low)), span = Math.max(1, Math.max(...days.map(d => d.high)) - lo);
  if (!Number.isFinite(lo + span)) return null;
  const fill = h('b');
  fill.style.left = (f.low - lo) * 100 / span + '%';
  fill.style.width = Math.max(4, (f.high - f.low) * 100 / span) + '%';
  return h('b', { class: 'w-range', 'aria-hidden': 'true' }, fill);
}

export function weatherEl(w) {
  if (!w) return h('div', { class: 'wx' }, h('div', { class: 'w-place', text: 'Weather unavailable' }),
    h('div', { class: 'w-sub', text: 'Set a city in Settings, or check the PC is online.' }));
  return h('div', { class: 'wx' },
    h('div', { class: 'w-top' },
      h('div', null,
        h('div', { class: 'w-place', text: w.place + (w.stale ? ' · stale' : '') }),
        temperature(w.temp)),
      icon(wmoIcon(w.code))),
    h('div', { class: 'w-sub', text: `${w.text} · H ${deg(w.high)} L ${deg(w.low)}` }),
    h('div', { class: 'w-meta' },
      h('span', { 'aria-label': 'Sunrise ' + w.sunrise }, icon('up'), w.sunrise),
      h('span', { 'aria-label': 'Sunset ' + w.sunset }, icon('down'), w.sunset),
      h('span', null, icon('wind'), windText(w))),
    h('div', { class: 'fc' }, (w.days || []).slice(0, 3).map((f, _, days) =>
      h('div', { 'aria-label': `${dayName(f.date)}: ${f.text}, high ${deg(f.high)}, low ${deg(f.low)}` },
        h('span', { text: dayName(f.date) }), icon(wmoIcon(f.code)), rangeBar(f, days),
        h('span', null, deg(f.high) + ' ', h('i', { text: deg(f.low) })))), forecastLine(w.days || [])));
}

export function stripWeather(w) {
  if (!w) return null;
  return h('span', { class: 's-wx', 'aria-label': `${w.place}: ${deg(w.temp)}, ${w.text}` }, icon(wmoIcon(w.code)), deg(w.temp));
}

// PC stats panel. updateStats repaints it in place once a second; only a change of which rows exist rebuilds its children.
const paint = (el, live, stale) => {
  const rows = statRows(live), fps = Number.isFinite(live.fps), sig = rows.map(r => r.k + (r.t != null)).join() + fps;
  if (el.sig !== sig) {
    el.sig = sig;
    el.replaceChildren(...rows.map(r => h('div', { class: 'st-row', 'data-k': r.k },
      h('span', { class: 'st-k', text: r.k.toUpperCase() }), h('span', { class: 'st-v' }), r.t != null ? h('span', { class: 'st-t' }) : null, h('span', { class: 'st-bar' }, h('i')))),
      ...(fps ? [h('div', { class: 'st-fps' }, h('strong'), h('span', { text: 'FPS' }))] : [])); // replaceChildren would print a null
  }
  const put = (n, v) => { if (n.textContent !== v) n.textContent = v; }; // unchanged values are not rewritten
  for (const r of rows) {
    const row = el.querySelector(`[data-k="${r.k}"]`), bar = row.querySelector('i').style, scale = `scaleX(${Math.min(100, Math.max(0, Math.round(r.v))) / 100})`;
    if (row.dataset.level !== r.level) row.dataset.level = r.level;
    put(row.querySelector('.st-v'), Math.round(r.v) + '%');
    if (r.t != null) put(row.querySelector('.st-t'), deg(r.t));
    if (bar.transform !== scale) bar.transform = scale;
  }
  if (fps) put(el.querySelector('.st-fps strong'), String(Math.round(live.fps)));
  el.classList.toggle('stale', stale);
  const label = statsAria(live, stale);
  if (el.getAttribute('aria-label') !== label) el.setAttribute('aria-label', label);
};
export function statsEl(live, stale) { const el = h('div', { class: 'st', role: 'img' }); paint(el, live, stale); return el; }
export function updateStats(live, stale) {
  for (const e of document.querySelectorAll('.st')) paint(e, live, stale);
  for (const e of document.querySelectorAll('.s-st')) e.textContent = stripReading(live);
}

// Redraws every .digits; only digits that changed get .flip (CSS drops the animation under reduced motion).
let last = '';
export function tick(cfg, force) {
  const d = new Date(), t = clockText(d, cfg?.clock?.h24 !== false);
  if (t === last && !force) return;
  const prev = force ? '' : last;
  last = t;
  for (const e of document.querySelectorAll('.digits')) {
    e.replaceChildren(...[...t].map((x, i) => x === ':' ? h('span', { class: 'colon', text: ':' })
      : h('span', { class: prev.length === t.length && prev[i] !== x ? 'dg flip' : 'dg', text: x })));
    e.setAttribute('aria-label', t);
  }
  for (const e of document.querySelectorAll('.c-date')) e.textContent = fmt(d, { weekday: 'short', day: 'numeric', month: 'short' });
}
