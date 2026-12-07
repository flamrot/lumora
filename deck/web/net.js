// WebSocket with reconnect, heartbeat and request/reply matching; authenticated fetch for icons and photos.
import { backoff } from './logic.js';

const PING_MS = 15000;
const REPLY_MS = 6000;

// onOpen(): socket is open (send hello or pair). onMessage(msg): every frame that is not a matched reply.
// onDown(code): socket closed or dropped.
export function createNet({ onOpen, onMessage, onDown }) {
  let ws = null, wanted = false, attempt = 0, retryT = 0, pingT = 0, missed = 0, reqN = 0;
  const pending = new Map(); // req -> { resolve, timer }

  function failPending() {
    for (const [req, p] of pending) { clearTimeout(p.timer); p.resolve({ t: 'offline' }); pending.delete(req); }
  }

  function connect() {
    clearTimeout(retryT);
    if (ws && ws.readyState <= 1) return;
    let sock;
    try { sock = new WebSocket(`ws://${location.host}/ws`); } catch { return schedule(); }
    ws = sock;
    sock.onopen = () => {
      if (ws !== sock) return;
      missed = 0;
      clearInterval(pingT);
      pingT = setInterval(() => {
        // Two pings without a pong: the socket is dead even if the browser hasn't noticed.
        if (missed >= 2) return drop();
        missed++;
        send({ t: 'ping' });
      }, PING_MS);
      onOpen();
    };
    sock.onmessage = e => {
      if (ws !== sock) return;
      let msg;
      try { msg = JSON.parse(e.data); } catch { return; }
      if (!msg || typeof msg.t !== 'string') return;
      if (msg.t === 'pong') { missed = 0; return; }
      if (typeof msg.req === 'number' && pending.has(msg.req)) {
        const p = pending.get(msg.req);
        pending.delete(msg.req);
        clearTimeout(p.timer);
        p.resolve(msg);
        if (msg.t !== 'stale') return; // the config that follows a stale reply still arrives as a push
      }
      onMessage(msg);
    };
    sock.onclose = e => {
      if (ws !== sock) return;
      ws = null;
      clearInterval(pingT);
      failPending();
      onDown(e.code);
      schedule();
    };
  }

  function schedule() {
    if (!wanted) return;
    clearTimeout(retryT);
    retryT = setTimeout(connect, backoff(attempt++));
  }

  function drop() {
    const s = ws;
    if (!s) return;
    ws = null;
    clearInterval(pingT);
    try { s.close(); } catch { /* already closing */ }
    failPending();
    onDown(0);
    schedule();
  }

  function send(msg) {
    if (!ws || ws.readyState !== 1) return false;
    ws.send(JSON.stringify(msg));
    return true;
  }

  return {
    start() { wanted = true; connect(); },
    stop() { wanted = false; clearTimeout(retryT); const s = ws; ws = null; clearInterval(pingT); failPending(); try { s?.close(); } catch { /* ignore */ } },
    resetBackoff() { attempt = 0; },
    retryNow() { attempt = 0; wanted = true; connect(); },
    get open() { return !!ws && ws.readyState === 1; },
    send,
    // Resolves with the agent's reply, { t:'timeout' } after 6s, or { t:'offline' }. Never rejects.
    request(msg, ms = REPLY_MS) {
      const req = ++reqN;
      return new Promise(resolve => {
        if (!send({ ...msg, req })) return resolve({ t: 'offline' });
        const timer = setTimeout(() => { pending.delete(req); resolve({ t: 'timeout' }); }, ms);
        pending.set(req, { resolve, timer });
      });
    },
    // After returning to the foreground: reconnect if closed, otherwise prove the socket is alive.
    check() {
      if (!ws || ws.readyState > 1) { attempt = 0; if (wanted) connect(); return; }
      if (ws.readyState !== 1) return;
      const s = ws, before = missed;
      missed++;
      send({ t: 'ping' });
      setTimeout(() => { if (ws === s && missed > before) drop(); }, 3000);
    },
  };
}

export async function authBlob(url, token) {
  const r = await fetch(url, { headers: { Authorization: 'Bearer ' + token }, cache: 'default' });
  if (!r.ok) throw new Error('HTTP ' + r.status);
  return URL.createObjectURL(await r.blob());
}
