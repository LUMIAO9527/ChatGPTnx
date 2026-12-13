// Relay keys are per scan. A reload cannot reconstruct the key from cookies.
const route = /^\/h\/([\w-]{22})\/([\w-]{22})\/$/.exec(location.pathname);
export const relay = Boolean(route);
const utf = new TextEncoder(),
  text = new TextDecoder();
const unpack = (s) =>
  Uint8Array.from(
    atob(s.replaceAll('-', '+').replaceAll('_', '/') + '='.repeat((4 - (s.length % 4)) % 4)),
    (c) => c.charCodeAt(0),
  );
const pack = (b) =>
  btoa(String.fromCharCode(...b))
    .replaceAll('+', '-')
    .replaceAll('/', '_')
    .replaceAll('=', '');
const base = location.origin + location.pathname;
const key = new URLSearchParams(location.hash.slice(1)).get('k');
const master = relay && key && crypto.subtle.importKey('raw', unpack(key), 'HKDF', false, ['deriveKey']);
let count = 0;
async function crypt(purpose, seq, data, op) {
  const additionalData = utf.encode(['nx1', base, purpose, seq].join('|'));
  const k = await crypto.subtle.deriveKey(
    { name: 'HKDF', hash: 'SHA-256', salt: unpack(route[2]), info: additionalData },
    await master,
    { name: 'AES-GCM', length: 256 },
    false,
    [op],
  );
  const iv = new Uint8Array(12);
  new DataView(iv.buffer).setUint32(8, seq);
  return crypto.subtle[op]({ name: 'AES-GCM', iv, additionalData }, k, data);
}
export async function request(path, data, csrf, challenge) {
  if (!master) throw Object.assign(Error('请重新扫码连接'), { terminal: true });
  const seq = ++count;
  const head = crypto.getRandomValues(new Uint8Array(24));
  head.fill(0, 0, 4);
  new DataView(head.buffer).setUint32(4, seq);
  const purpose = '/v2/' + path + '|' + pack(head.slice(8));
  const box = new Uint8Array(
    await crypt(
      'req|' + purpose,
      seq,
      utf.encode(JSON.stringify([data || {}, csrf, challenge])),
      'encrypt',
    ),
  );
  const body = new Uint8Array([...head, ...box]);
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 13000);
  try {
    const r = await fetch(base + 'v2/' + path, {
      cache: 'no-store',
      redirect: 'error',
      signal: controller.signal,
      method: data ? 'POST' : 'GET',
      headers: data ? { 'Content-Type': 'application/octet-stream' } : { 'X-NX-Box': pack(body) },
      body: data ? body : undefined,
    });
    if (r.status === 503) throw Error('电脑暂时离线');
    if (r.status === 403) throw Object.assign(Error('连接已失效，请重新扫码'), { terminal: true });
    const raw = await crypt('res|' + r.status + '|' + purpose, seq, await r.arrayBuffer(), 'decrypt');
    if (!r.ok) throw Error(r.status === 409 ? '状态已变化，请刷新' : '请求未完成');
    return JSON.parse(text.decode(raw));
  } finally {
    clearTimeout(timer);
  }
}
export function channel(path) {
  const ws = new WebSocket(base.replace(/^https:/, 'wss:') + 'v2/' + path);
  ws.binaryType = 'arraybuffer';
  let context,
    tx = 0,
    rx = 0,
    out = Promise.resolve(),
    incoming = Promise.resolve(),
    pending = 0,
    waiting = 0;
  const fail = () => {
    client.close();
    client.onerror?.();
  };
  const client = {
    readyState: 0,
    close() {
      client.readyState = 3;
      ws.close();
    },
    send(value) {
      if (++pending > 8) return fail();
      const at = Date.now();
      out = out
        .then(async () => {
          const b = await crypt('up|' + context, tx++, utf.encode(value), 'encrypt');
          pending--;
          if (client.readyState !== 1) return;
          if (Date.now() - at > 1500 || ws.bufferedAmount > 65536) return fail();
          ws.send(b);
        })
        .catch(fail);
    },
  };
  ws.onclose = () => {
    client.readyState = 3;
    client.onclose?.();
  };
  ws.onerror = fail;
  ws.onmessage = (e) => {
    if (++waiting > 8) return fail();
    incoming = incoming
      .then(async () => {
        waiting--;
        if (client.readyState === 3) return;
        if (!context) {
          if (e.data.byteLength !== 16) return fail();
          context = '/v2/' + path + '|' + pack(new Uint8Array(e.data));
          client.readyState = 1;
          client.onopen?.();
          return;
        }
        const b = await crypt('down|' + context, rx++, e.data, 'decrypt');
        if (client.readyState === 1)
          client.onmessage?.({ data: path === 'frames' ? b : text.decode(b) });
      })
      .catch(fail);
  };
  return client;
}
