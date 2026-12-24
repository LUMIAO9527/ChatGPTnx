// Single-process relay. Only the operator's allowlist and fixed mobile assets are read.
import { createServer } from 'node:http';
import { existsSync, readFileSync } from 'node:fs';
import { randomBytes, createHash, createHmac, timingSafeEqual } from 'node:crypto';
import { isIP } from 'node:net';
import { dirname, join } from 'node:path';
import { WebSocketServer } from 'ws';

const {
  NX_ORIGIN: origin,
  NX_HOSTS = 'hosts.json',
  NX_PUBLIC = 'public',
  NX_PORT = 18767,
  NX_BIND = '127.0.0.1',
} = process.env;
if (new URL(origin).origin !== origin || !origin.startsWith('https://')) throw Error('Invalid origin');
function loadAssets(folder, reviewed, pin) {
  const assets = new Map(
    [
      'index.html',
      'app.js',
      'relay.js',
      'tokens.css',
      'control.js',
      'keyboard.js',
      'icons.js',
      'shortcuts.js',
      'files.js',
      'notifications.js',
      'window.js',
      'media.js',
      'rtc.js',
      'viewport.js',
      'surface.js',
      'mobile.css',
    ].map((n) => {
      try { return [n, readFileSync(join(folder,n))]; }
      catch { return [n, Buffer.alloc(0)]; }
    }),
  );
  if (!reviewed) {
    for (const name of ['media.js', 'icons.js', 'shortcuts.js', 'files.js']) {
      if (!existsSync(join(folder, name))) assets.delete(name);
    }
  }
  // Match the reviewed source pin in src/nx/remote_assets.py, before
  // generating versioned URLs or SRI from the local copy.
  const source = createHash('sha256');
  for (const name of [...assets.keys()].sort()) {
    const bytes = assets.get(name).toString('latin1').replaceAll('\r\n', '\n');
    source.update(name + '\0').update(bytes, 'latin1').update('\0');
  }
  const complete = reviewed ? source.digest('hex') === 'd3c6afa06209d897511cc5bfdb491fdd6c4c34422d516fadcfa0f78bd5c433db' : source.digest('hex') === pin;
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
    index = index.replace('"./' + name + '?', '"/assets/' + version + '/' + name + '?');
  }
  assets.set('index.html', Buffer.from(index));
  return { assets, complete, version, index };
}
const { assets, complete, version, index } = loadAssets(NX_PUBLIC, true);
let previous;
try {
  const folder = dirname(NX_PUBLIC);
  const pin = readFileSync(join(folder,'previous-source.sha256'),'utf8').trim();
  if (/^[a-f0-9]{64}$/.test(pin)) previous = loadAssets(join(folder,'previous-public'),false,pin);
} catch { /* the first release has no preceding generation */ }
function generationFor(build) {
  if (complete && build === version) return assets;
  if (previous?.complete && previous.version === build) return previous.assets;
}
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
const slotEntry = /^\/h\/[\w-]{22}\/[\w-]{22}\/$/;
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
  const [url, query, extra] = req.url.split('?');
  if (!upgrade && req.method === 'GET' &&
      (url === '/' || (h['sec-fetch-dest'] === 'document' &&
        /^\/(?!_relay(?:\/|$))[\w/-]+$/.test(url) && !/^\/h\/[\w-]{22}\/[\w-]{22}\//.test(url))))
    return { landing: true };
  // A version query belongs to static page assets only: never to the API, and
  // never with a second '?' that would make the two sides read different paths.
  // The standalone retry form submits an empty query at the document URL.
  const retry = !upgrade && req.method === 'GET' && query === '' && extra === undefined && slotEntry.test(url);
  const asset = retry ? undefined : query;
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
  const replacement = h['x-nx-replacement-slot'];
  let authorization = revoked ? 'revoked' : null;
  if (!revoked && !(hst?.slots.get(p) > Date.now())) {
    if (upgrade || req.method !== 'GET' || path !== 'v2/session' ||
        !(hst?.slots.get(replacement) > Date.now())) return null;
    authorization = 'expired';
  }
  const name = '__Host-nx_' + id;
  const cookies = (h.cookie || '')
    .split(';')
    .map((x) => x.trim())
    .filter((x) => x.startsWith(name + '='));
  check(cookies.length <= 1);
  const value = cookies[0]?.slice(name.length + 1) || '';
  const dot = value.indexOf('.');
  const cookie = dot === -1 ? value : value.slice(0, dot) === p ? value.slice(dot + 1) : '';
  if (cookie) bytes(cookie, 71);
  if (path === 'v2/pair') rate('pair' + key, 4, 8);
  if (upgrade || path.startsWith('v2/')) rate('host' + id, 12, 24);
  return { hst, p, path, cookie, name, asset, authorization };
}
function sessionCookie(name, value, maxAge) {
  return name + '=' + value + '; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=' + maxAge;
}
const offline = '暂时无法连接，请检查电脑上的远程连接。';
function scriptPolicy(body) {
  const script = /<script id="nx-bootstrap">([\s\S]*?)<\/script>/.exec(String(body))?.[1];
  return script ? "script-src 'self' 'sha256-" +
    createHash('sha256').update(script.replaceAll('\r\n','\n')).digest('base64') + "'; " : '';
}
function startup(state) {
  const shell = complete && index.split('<!-- nx-startup -->')[1]?.split('<!-- /nx-startup -->')[0];
  if (shell) return index.split('<body>')[0] + '<body>' +
    shell.replace('data-state="boot"', 'data-state="' + state + '"') + '</body></html>';
  return '<!doctype html><html lang="zh-CN"><meta charset="utf-8">' +
    '<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">' +
    '<title>ChatGPTnx</title><style>body{color-scheme:light dark;background:Canvas;color:CanvasText;' +
    'font:16px system-ui,sans-serif;padding:24px}button{min-height:44px}</style><main>' +
    '<strong>ChatGPTnx</strong><h1>资源更新中</h1><p>页面资源未能加载，请重试。</p>' +
    '<form method="get"><button>重试</button></form></main></html>';
}
const immutable = { 'Cache-Control':'public, max-age=31536000, immutable' };
function reply(res, status = 503, data = offline, type = 'text/plain', extra = {}) {
  if (res.destroyed || res.writableEnded) return;
  res.writeHead(status, {
    'Content-Type': type + '; charset=utf-8',
    ...(extra['Cache-Control'] ? {} : {
      'Cache-Control': 'no-store, no-cache, must-revalidate', Pragma: 'no-cache', Expires: '0',
    }),
    'Referrer-Policy': 'no-referrer',
    'X-Content-Type-Options': 'nosniff',
    'X-NX': '2',
    'Content-Security-Policy':
      "default-src 'self'; " + (type === 'text/html' ? scriptPolicy(data) : '') + "style-src 'self' 'unsafe-inline'; connect-src 'self' " +
      origin.replace('https:', 'wss:') +
      "; object-src 'none'; worker-src 'none'; frame-ancestors 'none'; form-action 'self'; base-uri 'none'",
    ...extra,
  });
  res.end(data);
}
// One full media unit plus framing. The separate control socket keeps its own budget.
const mediaQueueBytes = 1536 * 1024 + 4096;
function send(ws, body, media = false) {
  if (ws.readyState !== 1) {
    ws.terminate();
    return;
  }
  if (ws.bufferedAmount + body.length + 10 > (media ? mediaQueueBytes : 262144 + 10)) {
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
    const published = /^\/assets\/([a-f0-9]{12})\/([\w.-]+)(?:\?v=([a-f0-9]{12}))?$/.exec(req.url);
    if (req.method === 'GET' && published && published[2] !== 'index.html' && assets.has(published[2])) {
      const [, generation, file, query] = published;
      const files = generationFor(generation);
      if (!files) return reply(res, complete ? 409 : 503, '');
      if (query && query !== generation) return reply(res, 409, '');
      return reply(res, 200, files.get(file), file.endsWith('.js') ? 'text/javascript' : 'text/css', immutable);
    }
    const info = verify(req);
    if (info?.landing) return reply(res, 200, startup(complete ? 'missing' : 'assets'), 'text/html');
    if (!info) return req.method === 'GET' && slotEntry.test(req.url.replace(/\?$/, ''))
      ? reply(res, 503, complete ? assets.get('index.html') : startup('assets'), 'text/html') : reply(res);
    const { hst, p, path, cookie } = info;
    const file = path || 'index.html';
    if (assets.has(file) && req.method === 'GET') {
      if (!complete) return reply(res, 503, file === 'index.html' ? startup('assets') : '', 'text/html');
      const files = file === 'index.html' && info.asset === undefined ? assets : generationFor(info.asset?.slice(2));
      if (!files) return reply(res, 409, '');
      return reply(
        res,
        200,
        files.get(file),
        file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : 'text/html',
      );
    }
    if (info.authorization) {
      const headers = { 'X-NX-Authorization': info.authorization };
      const box = req.headers['x-nx-box'];
      if (path === 'v2/session' && req.method === 'GET' && cookie && box && bytes(box).length >= 40)
        headers['Set-Cookie'] = sessionCookie(info.name, '', 0);
      return reply(res, 403, '', 'text/plain', headers);
    }
    const post = req.method === 'POST';
    check(
      post
        ? ['v2/pair', 'v2/accounts/switch', 'v2/resume/toggle', 'v2/providers/refresh', 'v2/files/upload'].includes(path)
        : req.method === 'GET' && ['v2/session', 'v2/status'].includes(path),
    );
    let box = req.headers['x-nx-box'];
    if (post) {
      const limit = path === 'v2/files/upload' ? 34 * 1024 : 12288;
      if (Number(req.headers['content-length']) > limit) return reply(res, 413, '');
      check(req.headers['content-type'] === 'application/octet-stream');
      let n = 0;
      const chunks = [];
      for await (const chunk of req) {
        n += chunk.length;
        if (n > limit) return reply(res, 413, '');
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
    if (cookie === '' && s.path === 'v2/session' && value === 403) {
      headers['Set-Cookie'] = sessionCookie(s.name, '', 0);
    } else if (cookie || cookie === '') {
      check(s.path === 'v2/pair' && value === 200);
      bytes(cookie, 71);
      headers['Set-Cookie'] = sessionCookie(s.name, s.p + '.' + cookie, 34560000);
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
  send(s.phone, b, Boolean(s.token));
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
