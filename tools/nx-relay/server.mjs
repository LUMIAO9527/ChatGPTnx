// Single-process relay. Only the operator's allowlist and fixed mobile assets are read.
import { createServer } from 'node:http';
import { readFileSync } from 'node:fs';
import { randomBytes, createHash, createHmac, timingSafeEqual } from 'node:crypto';
import { isIP } from 'node:net';
import { WebSocketServer } from 'ws';

const {
  NX_ORIGIN: origin,
  NX_HOSTS = 'hosts.json',
  NX_PUBLIC = 'public',
  NX_PORT = 18767,
  NX_BIND = '127.0.0.1',
} = process.env;
if (new URL(origin).origin !== origin || !origin.startsWith('https://')) throw Error('Invalid origin');
const assets = new Map(
  [
    'index.html',
    'app.js',
    'relay.js',
    'tokens.css',
    'control.js',
    'keyboard.js',
    'notifications.js',
    'window.js',
    'rtc.js',
    'viewport.js',
    'surface.js',
    'mobile.css',
  ].map((n) => {
    try { return [n, readFileSync(NX_PUBLIC + '/' + n)]; }
    catch { return [n, Buffer.alloc(0)]; }
  }),
);
// Match the reviewed source pin in src/nx/remote_assets.py, before
// generating versioned URLs or SRI from the local copy.
const source = createHash('sha256');
for (const name of [...assets.keys()].sort()) {
  const bytes = assets.get(name).toString('latin1').replaceAll('\r\n', '\n');
  source.update(name + '\0').update(bytes, 'latin1').update('\0');
}
const complete = source.digest('hex') === '944fd866ed191ff5356676261b8565e28ceef214e4e2e9003741fb8fcbbd6b24';
// One digest per asset generation. The page asks for `?v=` and gets its own
// build injected here, so a phone cannot keep executing stale modules.
const version = createHash('sha256')
  .update(Buffer.concat([...assets.keys()].sort().map((n) => assets.get(n))))
  .digest('hex')
  .slice(0, 12);
for (const [name, body] of assets) {
  const text = body.toString('latin1').replaceAll('__NXV__', version);
  assets.set(name, Buffer.from(text, 'latin1'));
}
// Match the desktop route. Hash the exact bytes after version injection.
let index = assets.get('index.html').toString('utf8');
for (const name of ['app.js', 'tokens.css', 'mobile.css']) {
  const hash = createHash('sha256').update(assets.get(name)).digest('base64');
  index = index.replaceAll('__SRI_' + name + '__', hash);
}
assets.set('index.html', Buffer.from(index));
const hosts = new Map(),
  attachments = new Map(),
  rates = new Map(),
  peers = new Set();
let pending = 0,
  requests = 0,
  videos = 0,
  controls = 0;
const random = (n) => randomBytes(n).toString('base64url');
function check(ok) {
  if (!ok) throw Error('invalid');
}
function bytes(s, n) {
  check(typeof s === 'string');
  const b = Buffer.from(s, 'base64url');
  check(b.toString('base64url') === s && (!n || b.length === n));
  return b;
}
function registry() {
  const rows = new Map(Object.entries(JSON.parse(readFileSync(NX_HOSTS, 'utf8'))));
  for (const [id, sum] of rows) {
    bytes(id, 16);
    bytes(sum, 32);
  }
  return rows;
}
let allowed = registry();
process.on('SIGHUP', () => {
  try {
    const next = registry();
    for (const [id, h] of hosts) if (next.get(id) !== allowed.get(id)) h.ws.terminate();
    allowed = next;
  } catch {
    /* keep last valid registry */
  }
});
const revokedSlots = new Map();
class RateLimit extends Error {}
function rate(key, limit, burst = limit) {
  const now = Date.now();
  let r = rates.get(key);
  if (!r) {
    if (rates.size >= 4096) throw new RateLimit();
    r = { time: now, left: burst };
    rates.set(key, r);
  }
  r.left = Math.min(burst, r.left + ((now - r.time) * limit) / 1000);
  r.time = now;
  if (r.left < 1) throw new RateLimit();
  r.left--;
}
function verify(req, upgrade = false) {
  const h = req.headers;
  for (const key of ['host', 'origin', 'cookie', 'x-nx-client-ip', 'sec-fetch-site', 'x-nx-box'])
    check((req.headersDistinct[key]?.length || 0) <= 1);
  check(h.host === new URL(origin).host);
  const ip = h['x-nx-client-ip'] || req.socket.remoteAddress;
  check(isIP(ip));
  let key = ip;
  if (isIP(ip) === 6) {
    const [left, right] = new URL('http://[' + ip + ']/').hostname.slice(1, -1).split('::');
    const a = left ? left.split(':') : [],
      b = right ? right.split(':') : [];
    key = [...a, ...Array(8 - a.length - b.length).fill('0'), ...b].slice(0, 4).join(':');
  }
  rate('all', 300);
  rate('ip' + key, 60);
  if (upgrade && ['/_relay/host', '/_relay/frames'].includes(req.url)) {
    check(
      !('origin' in h) &&
        !('cookie' in h) &&
        h['sec-websocket-protocol'] === 'nx.relay.v1' &&
        pending < 16,
    );
    if (req.url.endsWith('host')) rate('login' + key, 5 / 60, 5);
    return { internal: true, key };
  }
  check(['none', 'same-origin'].includes(h['sec-fetch-site'] ?? 'none'));
  check(h.origin === origin || (!upgrade && req.method === 'GET' && h.origin === undefined));
  const [url, asset, extra] = req.url.split('?');
  if (!upgrade && req.method === 'GET' &&
      (url === '/' || (h['sec-fetch-dest'] === 'document' &&
        /^\/(?!_relay(?:\/|$))[\w/-]+$/.test(url) && !/^\/h\/[\w-]{22}\/[\w-]{22}\//.test(url))))
    return { landing: true };
  // A version query belongs to static page assets only: never to the API, and
  // never with a second '?' that would make the two sides read different paths.
  if (asset !== undefined) {
    if (extra !== undefined || !/^v=[\w.-]{1,32}$/.test(asset)) throw Error('invalid');
    if (!/^\/h\/[\w-]{22}\/[\w-]{22}\/[\w.-]+$/.test(url) || url.endsWith('/v2') ||
        url.includes('/v2/')) throw Error('invalid');
  }
  const m = /^\/h\/([\w-]{22})\/([\w-]{22})\/(.*)$/.exec(url);
  check(m);
  const [, id, p, path] = m;
  bytes(id, 16);
  bytes(p, 16);
  const hst = hosts.get(id);
  check(!/[?#%]/.test(path) && !path.includes('..') && !path.includes('//'));
  const revoked = revokedSlots.get(id + p) > Date.now();
  if (revoked && upgrade) throw Error('invalid');
  if (!revoked && !(hst?.slots.get(p) > Date.now())) return null;
  const name = '__Host-nx_' + id;
  const cookies = (h.cookie || '')
    .split(';')
    .map((x) => x.trim())
    .filter((x) => x.startsWith(name + '='));
  check(cookies.length <= 1);
  const cookie = cookies[0]?.slice(name.length + 1) || '';
  if (cookie) bytes(cookie, 71);
  if (path === 'v2/pair') rate('pair' + key, 4, 8);
  if (upgrade || path.startsWith('v2/')) rate('host' + id, 12, 24);
  return { hst, p, path, cookie, name, asset, revoked };
}
const offline = '暂时无法连接，请检查电脑上的远程连接。';
// Only resume saved routes on this origin. A scan fragment always takes priority.
function reconnect() {
  const mode = document.body.dataset.mode;
  const slot = /^\/h\/[\w-]{22}\/[\w-]{22}\/$/;
  let known = false;
  if (!location.hash && mode !== 'assets') {
    try {
      const saved = localStorage.getItem('nx-last-slot');
      const paired = path => /^[\w-]{43}$/.test(localStorage.getItem('nx-key:' + location.origin + path));
      known = slot.test(location.pathname) && paired(location.pathname);
      if (slot.test(saved) && saved !== location.pathname && !known && paired(saved))
        return location.replace(saved);
    } catch {}
  }
  if (mode === 'landing') return;
  const retry = document.querySelector('button');
  const title = document.querySelector('h1');
  const message = document.querySelector('#message');
  const status = document.querySelector('#status');
  if (mode === 'assets') {
    retry.onclick = () => location.reload();
    return;
  }
  if (known) {
    document.querySelector('ol').hidden = true;
    message.textContent = '已保存配对。电脑上线后会自动连接。';
  }
  let timer, busy = false, left = 4;
  function schedule() {
    clearTimeout(timer);
    if ((known || left) && !document.hidden) timer = setTimeout(check, left ? 3000 : 15000);
  }
  async function check() {
    if (busy || document.hidden) return;
    clearTimeout(timer);
    busy = retry.disabled = true;
    retry.textContent = '正在检查…';
    const controller = new AbortController();
    const deadline = setTimeout(() => controller.abort(), 4500);
    let network = false;
    try {
      const response = await fetch(location.pathname, {
        cache: 'no-store', redirect: 'error', signal: controller.signal,
      });
      await response.body?.cancel();
      if (response.ok && response.headers.get('X-NX') === '2') return location.reload();
      if (response.status === 403) known = false;
      if (response.status !== 503) left = 1;
    } catch { network = true; }
    finally { clearTimeout(deadline); }
    busy = retry.disabled = false;
    retry.textContent = '重新连接';
    if (--left > 0) return schedule();
    left = 0;
    if (known) {
      title.textContent = network ? '正在等待网络恢复' : '正在等待电脑上线';
      message.textContent = '配对已保存。请确认电脑已启动 ChatGPTnx 并开启云中继。';
      return schedule();
    }
    document.querySelector('ol').hidden = false;
    title.textContent = network ? '网络连接中断' : '暂时无法恢复连接';
    message.textContent = network ? '请检查手机网络，再试一次。' : '请确认云中继已开启。如果配对已失效，请扫描新的二维码。';
    status.textContent = network ? '网络异常' : '未连接';
    document.body.dataset.mode = 'paused';
  }
  retry.onclick = () => { left = 1; check(); };
  document.addEventListener('visibilitychange', schedule);
  window.addEventListener('online', () => { if (known || left) check(); });
  schedule();
}
const resume = '(' + reconnect.toString().replaceAll('\r\n', '\n') + ')()';
const resumePolicy = "script-src 'sha256-" + createHash('sha256').update(resume).digest('base64') + "'; ";
function connectionPage(mode, status, title, message, action) {
  return `<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<title>ChatGPTnx · 远程连接</title>
<style>
:root{color-scheme:light dark;--bg:#f5f6f7;--paper:#fff;--ink:#191a1c;--sub:#60646b;--line:#e2e4e7}
@media(prefers-color-scheme:dark){:root{--bg:#111214;--paper:#1e2023;--ink:#f5f6f7;--sub:#b6bac0;--line:#34363a}}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--ink);font:15px/1.6 system-ui,sans-serif;min-height:100vh;min-height:100svh;display:flex;flex-direction:column;padding:calc(16px + env(safe-area-inset-top)) 20px calc(24px + env(safe-area-inset-bottom))}
header,main{width:min(100%,400px);margin-inline:auto}
header,span,li{display:flex;align-items:center;gap:10px}
header{font-weight:650;font-size:17px;letter-spacing:-.4px}
#status{margin-left:auto;color:var(--sub);font-size:13px;font-weight:500;gap:6px}
#status:before{content:"";width:7px;height:7px;border-radius:50%;background:currentColor}
[data-mode=waiting] #status:before{background:#da921c}
main{margin-block:auto;text-align:center;padding:36px 0}
.hero{display:block;margin:auto;width:146px;color:var(--ink)}
h1{font-size:23px;line-height:1.35;margin:20px 0 8px;letter-spacing:-.5px}
p{margin:0 auto;max-width:21em;color:var(--sub);text-wrap:balance}
ol{margin:26px 0 16px;background:var(--paper);border:1px solid var(--line);border-radius:20px;padding:3px 16px;counter-reset:step;text-align:left}
li{min-height:56px;padding:12px 0;counter-increment:step;font-size:14px}
li+li{border-top:1px solid var(--line)}
li:before{content:counter(step);display:grid;place-items:center;flex:none;border-radius:50%;width:24px;height:24px;background:var(--bg);font-size:13px;font-weight:600}
button{display:block;width:100%;border:0;border-radius:16px;background:var(--ink);color:var(--bg);font:600 16px/1.4 system-ui;padding:14px;margin-top:16px;cursor:pointer}
button:active,button:disabled{opacity:.72}
[data-mode=waiting] circle{animation:pulse 1.5s ease-in-out infinite alternate}
circle:nth-of-type(2){animation-delay:.25s}circle:nth-of-type(3){animation-delay:.5s}
@keyframes pulse{from{opacity:.2}to{opacity:1}}
@media(prefers-reduced-motion:reduce){circle{animation:none!important}}
@media(max-height:550px){main{padding:18px 0}.hero{width:96px}h1{margin-top:10px}ol{margin-top:16px}}
</style></head>
<body data-mode="${mode}">
<header><svg width="36" height="36" viewBox="0 0 32 32" aria-hidden="true"><rect width="32" height="32" rx="10" fill="#171717"/><path d="M6.5 22V14.2a4.8 4.8 0 0 1 9.6 0V22M20 13.6l6.4 6.4m0-6.4L20 20" fill="none" stroke="white" stroke-width="2.8" stroke-linecap="round"/></svg>ChatGPTnx<span id="status">${status}</span></header>
<main id="startup">
<svg class="hero" viewBox="0 0 146 76" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round">
<rect x="4" y="16" width="62" height="42" rx="6"/><path d="M35 58v9m-13 0h26M5 49h60"/>
<rect x="109" y="9" width="33" height="58" rx="7"/><path d="M121 60h9"/>
<g fill="currentColor" stroke="none"><circle cx="77" cy="37" r="2.5"/><circle cx="87" cy="37" r="2.5"/><circle cx="97" cy="37" r="2.5"/></g></svg>
<div aria-live="polite"><h1>${title}</h1><p id="message">${message}</p></div>
${mode === 'assets' ? '' : '<ol><li>在电脑端打开「远程连接」</li><li>选择「云中继」并刷新二维码</li><li>用手机扫码，在电脑上确认配对</li></ol>'}
${action ? '<button type="button">' + action + '</button>' : ''}</main><script>${resume}</script></body></html>`;
}
const landing = connectionPage('landing', '未配对', '请重新扫码连接', '使用这台手机扫描电脑上的二维码。');
const waiting = connectionPage('waiting', '正在重连', '正在恢复连接', '正在检查原连接，稍后会自动重试。', '立即重试');
const assetError = connectionPage('assets', '加载失败', '页面未能加载', '远程连接组件暂时不可用，请稍后重试。', '重新加载');
function reply(res, status = 503, data = offline, type = 'text/plain', extra = {}, scripts = '') {
  if (res.destroyed || res.writableEnded) return;
  res.writeHead(status, {
    'Content-Type': type + '; charset=utf-8',
    'Cache-Control': 'no-store, no-cache, must-revalidate',
    Pragma: 'no-cache',
    Expires: '0',
    'Referrer-Policy': 'no-referrer',
    'X-Content-Type-Options': 'nosniff',
    'X-NX': '2',
    'Content-Security-Policy':
      "default-src 'self'; " + scripts + "style-src 'self' 'unsafe-inline'; connect-src 'self' " +
      origin.replace('https:', 'wss:') +
      "; object-src 'none'; worker-src 'none'; frame-ancestors 'none'; form-action 'none'; base-uri 'none'",
    ...extra,
  });
  res.end(data);
}
function send(ws, body) {
  if (ws.readyState !== 1 || ws.bufferedAmount + body.length > 262144) {
    ws.terminate();
    return;
  }
  const timer = setTimeout(() => ws.terminate(), 10000);
  ws.send(body, { binary: true }, (e) => {
    clearTimeout(timer);
    if (e) ws.terminate();
  });
}
const record = (ws, ...a) => send(ws, Buffer.from(JSON.stringify(a)));
function finish(s, notify = true) {
  if (!s.hst.streams.delete(s.id)) return;
  clearTimeout(s.timer);
  if (s.res) {
    requests--;
    s.hst.http--;
    reply(s.res);
  } else {
    if (s.token) {
      attachments.delete(s.token);
      videos--;
      s.hst.video = false;
      s.frame?.terminate();
    } else controls--;
    s.phone.close(1013);
  }
  if (notify && s.hst.ws.readyState === 1) record(s.hst.ws, 'close', s.id);
}
function stream(info, values, timeout) {
  const { hst } = info;
  check(hst.ws.readyState === 1 && hst.seq < 0xffffffff);
  const s = { ...info, ...values, id: ++hst.seq };
  hst.streams.set(s.id, s);
  s.timer = setTimeout(() => finish(s), timeout);
  return s;
}
async function request(req, res) {
  res.setTimeout(15000, () => res.destroy());
  try {
    if (req.url === '/healthz' && req.method === 'GET') return complete ? reply(res, 200, 'ok') : reply(res, 503, 'invalid assets');
    const info = verify(req);
    if (info?.landing) return reply(res, 200, landing, 'text/html', {}, resumePolicy);
    if (!info) return req.method === 'GET' && /^\/h\/[\w-]{22}\/[\w-]{22}\/$/.test(req.url)
      ? reply(res, 503, waiting, 'text/html', {}, resumePolicy) : reply(res);
    const { hst, p, path, cookie } = info;
    const file = path || 'index.html';
    if (assets.has(file) && req.method === 'GET') {
      if (!complete) return reply(res, 503, file === 'index.html' ? assetError : '', 'text/html', {}, resumePolicy);
      if ((info.asset !== undefined || file !== 'index.html') && info.asset !== 'v=' + version)
        return reply(res, 409, '');
      return reply(
        res,
        200,
        assets.get(file),
        file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : 'text/html',
      );
    }
    if (info.revoked) return reply(res, 403, '');
    const post = req.method === 'POST';
    check(
      post
        ? ['v2/pair', 'v2/accounts/switch', 'v2/resume/toggle', 'v2/providers/refresh'].includes(path)
        : req.method === 'GET' && ['v2/session', 'v2/status'].includes(path),
    );
    let box = req.headers['x-nx-box'];
    if (post) {
      if (Number(req.headers['content-length']) > 12288) return reply(res, 413, '');
      check(req.headers['content-type'] === 'application/octet-stream');
      let n = 0;
      const chunks = [];
      for await (const chunk of req) {
        n += chunk.length;
        if (n > 12288) return reply(res, 413, '');
        chunks.push(chunk);
      }
      box = Buffer.concat(chunks).toString('base64url');
    }
    check(bytes(box).length >= 40);
    if (hst.http >= 8 || requests >= 128) return reply(res);
    const s = stream(info, { res }, 12000);
    hst.http++;
    requests++;
    res.once('close', () => finish(s));
    // Android compatibility tokens can precede the platform marker by hundreds of bytes.
    const ua = req.headers['user-agent'] || '';
    const platform = /harmony|arkweb/i.test(ua) ? 'HarmonyOS' : /huawei/i.test(ua) ? 'Huawei' : ua.slice(0, 96);
    record(hst.ws, 'http', s.id, p, path, cookie, box, platform);
  } catch (error) {
    if (error instanceof RateLimit) return reply(res);
    reply(res, 403, '');
  }
}
function issueTurn() {
  const host = new URL(origin).hostname;
  let secret = process.env.NX_TURN_SECRET;
  if (!secret) {
    try { secret = readFileSync('/etc/turnserver/secret', 'utf8').trim(); }
    catch { return []; }
  }
  if (!secret) return [];
  const username = Math.floor(Date.now()/1000) + 600 + ':' + random(16);
  const credential = createHmac('sha1', secret).update(username).digest('base64');
  const urls = ['turn:'+host+':3478?transport=udp', 'turn:'+host+':3478?transport=tcp'];
  if (process.env.NX_TURN_TLS === '1') urls.push('turns:'+host+':5349?transport=tcp');
  return [{urls, username, credential}];
}

function hostMessage(h, b) {
  const [op, id, value, data, cookie] = JSON.parse(b);
  if (op === 'turn') {
    try {
      bytes(id, 16);
      rate('turn:'+h.id, 12/60, 6);
      check(h.slots.get(value) > Date.now() && Number.isInteger(data) &&
            Math.abs(data-Date.now()/1000)<30 && !h.nonces.has(id));
      for (const [nonce,until] of h.nonces) if (until<Date.now()) h.nonces.delete(nonce);
      h.nonces.set(id, Date.now()+61000);
      record(h.ws, 'turn', id, [issueTurn(), issueTurn()]);
    } catch { record(h.ws, 'turn', id, [[], []]); }
    return;
  }
  if (op === 'bind') {
    bytes(id, 16);
    check(
      Number.isInteger(value) && value > 0 && value <= 28800 && (h.slots.has(id) || h.slots.size < 10),
    );
    revokedSlots.delete(h.id + id);
    h.slots.set(id, Date.now() + value * 1000);
    record(h.ws, 'bound', id);
    return;
  }
  if (op === 'unbind') {
    if (h.slots.has(id)) {
      // Preserve the distinction from an offline desktop after the host closes.
      if (revokedSlots.size >= 1024) revokedSlots.delete(revokedSlots.keys().next().value);
      revokedSlots.set(h.id + id, Date.now() + 86400000);
    }
    unbind(h, id);
    return;
  }
  const s = h.streams.get(id);
  if (!s) return;
  if (op === 'close') return finish(s, false);
  if (s.res) {
    check(
      op === 'result' &&
        [200, 202, 400, 403, 404, 409, 413, 503].includes(value) &&
        bytes(data).length <= 32768,
    );
    const headers = {};
    if (cookie) {
      check(s.path === 'v2/pair' && value === 200);
      bytes(cookie, 71);
      headers['Set-Cookie'] =
        s.name + '=' + cookie + '; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=34560000';
    }
    reply(s.res, value, bytes(data), 'application/octet-stream', headers);
    finish(s, false);
  } else {
    check(!s.token && op === 'data');
    forward(s, bytes(value));
  }
}
function unbind(h, p) {
  h.slots.delete(p);
  for (const s of h.streams.values()) if (s.p === p) finish(s);
}
function forward(s, b) {
  if (!s.ready) {
    check(b.length === 16);
    clearTimeout(s.timer);
    s.ready = true;
  } else check(b.length <= (s.token ? 262144 : 32768));
  send(s.phone, b);
}
function authenticate(ws, req, key) {
  pending++;
  const timer = setTimeout(() => ws.terminate(), 3000);
  let active = true;
  function done() {
    if (active) {
      clearTimeout(timer);
      pending--;
      active = false;
    }
  }
  ws.once('close', done);
  ws.once('message', (b, binary) => {
    done();
    try {
      check(binary && b.length < 256);
      const [op, id, secret] = JSON.parse(b);
      if (req.url === '/_relay/frames') {
        const s = attachments.get(id);
        check(op === 'attach' && s && s.hst.streams.has(s.id));
        attachments.delete(id);
        s.frame = ws;
        ws.on('message', (b, bin) => {
          try {
            check(bin);
            forward(s, b);
          } catch {
            finish(s);
          }
        });
        ws.once('close', () => finish(s));
        return;
      }
      check(op === 'auth');
      bytes(id, 16);
      const hash = createHash('sha256').update(bytes(secret, 32)).digest();
      const sum = allowed.get(id);
      check(timingSafeEqual(hash, sum ? bytes(sum) : Buffer.alloc(32)) && sum);
      const bucket = rates.get('login' + key);
      if (bucket) bucket.left = Math.min(5, bucket.left + 1);
      if (hosts.has(id) || hosts.size >= 16) return ws.close(1013);
      const h = { ws, id, nonces: new Map(), slots: new Map(), streams: new Map(), seq: 0, http: 0 };
      hosts.set(id, h);
      ws.on('message', (b, bin) => {
        try {
          check(bin);
          hostMessage(h, b);
        } catch {
          ws.terminate();
        }
      });
      ws.once('close', () => {
        if (hosts.get(id) === h) hosts.delete(id);
        for (const s of h.streams.values()) finish(s, false);
      });
      record(ws, 'ready', random(16));
    } catch {
      ws.close(1008);
    }
  });
}
function mobile(ws, info) {
  const { hst, p, path, cookie } = info;
  const frames = path === 'v2/frames';
  const same = [...hst.streams.values()].filter((s) => s.p === p && s.phone);
  check(cookie && !same.some((s) => s.path === path));
  check(
    frames
      ? !hst.video && videos < 4 && same.some((s) => !s.token && s.ready)
      : controls < 32 && [...hst.streams.values()].filter((s) => s.phone && !s.token).length < 4,
  );
  const token = frames ? random(32) : null;
  const s = stream(info, { phone: ws, token }, frames ? 15000 : 5000);
  if (frames) {
    videos++;
    hst.video = true;
    attachments.set(token, s);
  } else controls++;
  ws.once('close', () => finish(s));
  ws.on('message', (b, bin) => {
    try {
      check(bin && s.ready && hst.streams.has(s.id));
      rate('control' + s.id + ':' + p, 60, 120);
      if (frames) send(s.frame, b);
      else record(hst.ws, 'data', s.id, b.toString('base64url'));
    } catch {
      finish(s);
    }
  });
  record(hst.ws, 'open', s.id, p, path, cookie, token);
}
const server = createServer(
  { maxHeaderSize: 8192, headersTimeout: 5000, requestTimeout: 5000, connectionsCheckingInterval: 1000 },
  request,
);
server.maxConnections = 256;
server.setTimeout(16000);
const sockets = [12288, 131072, 262144].map(
  (maxPayload) => new WebSocketServer({ noServer: true, perMessageDeflate: false, maxPayload }),
);
server.on('upgrade', (req, socket, head) => {
  try {
    const info = verify(req, true);
    check(info && (info.internal || ['v2/control', 'v2/frames'].includes(info.path)));
    sockets[info.internal ? (req.url.endsWith('host') ? 1 : 2) : 0].handleUpgrade(
      req,
      socket,
      head,
      (ws) => {
        peers.add(ws);
        ws.on('error', () => ws.terminate());
        ws.once('close', () => peers.delete(ws));
        ws.alive = Date.now();
        ws.on('pong', () => (ws.alive = Date.now()));
        try {
          if (info.internal) authenticate(ws, req, info.key);
          else mobile(ws, info);
        } catch {
          ws.terminate();
        }
      },
    );
  } catch {
    socket.destroy();
  }
});
setInterval(() => {
  const now = Date.now();
  for (const [key, r] of rates) if (now - r.time > 60000) rates.delete(key);
  for (const h of hosts.values()) for (const [p, end] of h.slots) if (now >= end) unbind(h, p);
  for (const ws of peers)
    if (now - ws.alive > 5500) ws.terminate();
    else if (ws.readyState === 1) ws.ping();
}, 2000).unref();
server.listen(Number(NX_PORT), NX_BIND, () => {
  const { address, port } = server.address();
  console.log(`Node relay listening on ${address} port ${port}`);
});
