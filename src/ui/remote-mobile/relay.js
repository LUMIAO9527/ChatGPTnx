// The scan delivers the slot key once. It is kept on this device so reopening
// the same address reconnects without a new code, even after the PC restarts.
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
const store = {
  get(k) {
    try {
      return localStorage.getItem(k);
    } catch {
      return null;
    }
  },
  remove(k) {
    try {
      localStorage.removeItem(k);
    } catch {
      /* storage may be unavailable */
    }
  },
  set(k, v) {
    try {
      localStorage.setItem(k, v);
    } catch {
      /* private mode keeps working for this page only */
    }
  },
};
const keyName = 'nx-key:' + base;
const lastSlot = 'nx-last-slot';
const key = new URLSearchParams(location.hash.slice(1)).get('k') || store.get(keyName);
let revoked = false;
const master = relay && key && crypto.subtle.importKey('raw', unpack(key), 'HKDF', false, ['deriveKey']);
// Request numbers must never repeat, across reloads and PC restarts alike.
const floor = Number(store.get('nx-seq:' + base)) || 0;
let count = Math.max(floor, Math.floor(Date.now() / 1000) * 1000);
// 64-bit big-endian, matching the desktop's raw[:8] field and AES-GCM nonce.
const bigEndian = (view, at, value) => {
  if (view.setBigUint64) return view.setBigUint64(at, BigInt(value));
  view.setUint32(at, Math.floor(value / 4294967296));
  view.setUint32(at + 4, value >>> 0);
};
async function crypt(purpose, seq, data, op, salt) {
  const fields = ['nx1', base, purpose, seq];
  if (salt) fields.push(salt);
  const additionalData = utf.encode(fields.join('|'));
  const k = await crypto.subtle.deriveKey(
    { name: 'HKDF', hash: 'SHA-256', salt: unpack(route[2]), info: additionalData },
    await master,
    { name: 'AES-GCM', length: 256 },
    false,
    [op],
  );
  const iv = new Uint8Array(12);
  if (salt) iv.set(unpack(salt));
  // Same 96-bit big-endian nonce the desktop builds from `seq`; a 32-bit
  // write would truncate the monotonic request number.
  else bigEndian(new DataView(iv.buffer), 4, seq);
  return crypto.subtle[op]({ name: 'AES-GCM', iv, additionalData }, k, data);
}
export async function request(path, data, csrf, challenge) {
  if (!master || revoked) throw Object.assign(Error('请重新扫码连接'), { terminal: true });
  const seq = ++count;
  store.set('nx-seq:' + base, String(seq));
  const head = crypto.getRandomValues(new Uint8Array(24));
  bigEndian(new DataView(head.buffer), 0, seq);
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
    if (r.status === 403) {
      if (path === 'session') revoked = true;
      if (path === 'session' && store.get(keyName) === key) {
        store.remove(keyName);
        if (store.get(lastSlot) === location.pathname) store.remove(lastSlot);
      }
      throw Object.assign(Error('连接已失效，请重新扫码'), { terminal: path === 'session' || path === 'pair' });
    }
    // Every answer carries its own random 96-bit nonce (and the key is bound
    // to it), so no response can ever reuse a previous key/IV pair.
    const reply = new Uint8Array(await r.arrayBuffer());
    const salt = pack(reply.slice(0, 12));
    const raw = await crypt(
      'res|' + r.status + '|' + purpose,
      seq,
      reply.slice(12),
      'decrypt',
      salt,
    );
    if (!r.ok) throw Error(r.status === 409 ? '状态已变化，请刷新' : '请求未完成');
    const value = JSON.parse(text.decode(raw));
    // Save after approval sets the session cookie, before the next request.
    if (!revoked && (path === 'session' || (path === 'pair' && value.ok === true))) {
      store.set(keyName, key);
      store.set(lastSlot, location.pathname);
    }
    return value;
  } finally {
    clearTimeout(timer);
  }
}
// Direct video uses the existing cloud pairing. The authenticated control
// channel retains input and the final release of each encrypted frame.
const blocks=new Map();
let currentPeer,activeLane='',viewers=0,backoffUntil=0,resumeLane='wifi';
function directVideo(send){
  let peer,heartbeat,timer,closed=false,lane;
  function stop(){
    clearTimeout(timer);clearInterval(heartbeat);
    const old=peer;peer=null;old?.close();
    if(currentPeer===api){activeLane='';blocks.clear()}
  }
  function retry(){
    if(closed||!peer)return;
    stop();send(JSON.stringify({type:'direct-stop'}));
    timer=setTimeout(()=>start(lane==='wifi'?'private':'wifi'),lane==='wifi'?350:20000);
  }
  async function start(next){
    if(closed||peer||!viewers||!window.RTCPeerConnection)return;
    if(performance.now()<backoffUntil){
      clearTimeout(timer);
      timer=setTimeout(()=>start(resumeLane),backoffUntil-performance.now()+10);
      return;
    }
    lane=next;
    let pc;
    try{
      pc=peer=new RTCPeerConnection({iceServers:[]});
      const dc=pc.createDataChannel('nx-video');
      dc.binaryType='arraybuffer';
      dc.onopen=()=>{
        if(peer!==pc)return;
        clearTimeout(timer);
        const beat=()=>{if(dc.readyState==='open')dc.send('alive')};
        beat();heartbeat=setInterval(beat,900);
      };
      dc.onclose=dc.onerror=()=>{if(peer===pc)retry()};
      pc.onconnectionstatechange=()=>{if(peer===pc&&['failed','disconnected'].includes(pc.connectionState))retry()};
      dc.onmessage=e=>{
        if(peer!==pc||currentPeer!==api)return;
        const [scope,seq,index,count,body]=text.decode(e.data).split(' ');
        if(!body||!(+count>=1&&+count<=28&&+index>=0&&+index<+count))return;
        const key=scope+' '+seq;
        if(!blocks.has(key)){
          if(blocks.size>=8)blocks.delete(blocks.keys().next().value);
          blocks.set(key,[]);
        }
        const parts=blocks.get(key);
        if(parts.length!==+index)return;
        parts.push(body);
        if(parts.length===+count)blocks.set(key,parts.join(''));
      };
      const offer=await pc.createOffer();
      await pc.setLocalDescription(offer);
      if(peer!==pc)return;
      send(JSON.stringify({type:'direct-offer',lane,sdp:offer.sdp}));
      timer=setTimeout(retry,5000);
    }catch{if(peer===pc)retry()}
  }
  const api={start, retry,
    idle(){if(peer&&!closed)send(JSON.stringify({type:'direct-stop'}));stop()}, get lane(){return lane},
    answer(m){
      if(!peer||m.lane!==lane)return;
      if(!m.sdp)return retry();
      const pc=peer;
      pc.setRemoteDescription({type:'answer',sdp:m.sdp}).catch(()=>{if(pc===peer)retry()});
    },
    close(){closed=true;stop()}
  };
  return api;
}
async function rebuild(context,seq,bytes){
  if(bytes.byteLength!==52||text.decode(bytes.slice(0,4))!=='NXV1'){activeLane='';return bytes}
  const key=context+' '+seq,deadline=performance.now()+600;
  while(performance.now()<deadline){
    const part=blocks.get(key);
    if(typeof part==='string'){
      blocks.delete(key);
      const edges=text.decode(bytes);
      activeLane=currentPeer?.lane||'';
      return unpack(edges.slice(4,28)+part+edges.slice(28));
    }
    await new Promise(resolve=>setTimeout(resolve,6));
  }
  backoffUntil=performance.now()+30000;
  resumeLane=currentPeer?.lane==='wifi'?'private':'wifi';
  currentPeer?.retry();
  throw Error('直连超时');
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
  let direct,viewing=false;
  const client = {
    readyState: 0,
    close() {
      direct?.close();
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
    if(viewing&&!--viewers)currentPeer?.idle();
    direct?.close();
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
          if(path==='frames'){
            viewing=true;
            if(++viewers===1)currentPeer?.start('wifi');
          }
          client.onopen?.();
          return;
        }
        const data=path==='frames'?await rebuild(context,rx,e.data):e.data;
        const b = await crypt('down|' + context, rx++, data, 'decrypt');
        if(client.readyState!==1)return;
        if(path==='control'){
          const m=JSON.parse(text.decode(b));
          if(m.type==='direct-answer'){direct?.answer(m);return}
          if(m.directVideo===false&&direct){direct.close();direct=null;currentPeer=null}
          if(m.directVideo&&!direct){
            direct=currentPeer=directVideo(client.send);
            direct.start('wifi');
          }
        }else{
          const label=document.querySelector('#link.live span:last-child');
          const name=activeLane==='wifi'?'局域网直连':activeLane==='private'?'私网直连':'云中继';
          if(label&&label.textContent!==name)label.textContent=name;
        }
        if (client.readyState === 1)
          client.onmessage?.({ data: path === 'frames' ? b : text.decode(b) });
      })
      .catch(fail);
  };
  return client;
}
