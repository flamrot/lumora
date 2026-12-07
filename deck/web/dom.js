// Tiny DOM helpers. Text always goes in through textContent (CSP and no injected HTML).
import { icon as svgIcon } from './icons.js';

// h('button', { class: 'bbtn', onclick: fn, 'aria-label': 'Edit' }, 'Edit', childEl)
export function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v == null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'text') el.textContent = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k in el && typeof v !== 'string') el[k] = v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const c of kids.flat()) if (c != null && c !== false) el.append(c);
  return el;
}

export function icon(name) {
  const s = svgIcon(name);
  s.setAttribute('aria-hidden', 'true');
  return s;
}

export function place(el, r, o = 0) {
  el.style.left = (r.x - o) + 'px';
  el.style.top = (r.y - o) + 'px';
  el.style.width = (r.w + 2 * o) + 'px';
  el.style.height = (r.h + 2 * o) + 'px';
  return el;
}

let sayT = 0;
export function say(text) {
  const live = document.getElementById('live');
  if (!live) return;
  live.textContent = '';
  clearTimeout(sayT);
  sayT = setTimeout(() => { live.textContent = text; }, 30);
}
