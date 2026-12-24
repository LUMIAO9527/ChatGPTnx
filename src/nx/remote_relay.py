"""Outbound-only relay adapter. Each Link owns a single tunnel generation."""
import ipaddress
import socket
from urllib.parse import urlsplit
import json
import logging
import queue
import random
import secrets
import ssl
import threading
import time
from types import SimpleNamespace

from websockets.sync.client import ClientConnection, connect
from websockets.exceptions import ConnectionClosed
from cryptography.exceptions import InvalidTag

from .remote_relay_crypto import Slot, decode, encode
from .remote_routes import dispatch, resolve
from .remote_windows import require, unlocked


class _RelayConnection(ClientConnection):
    """Keep the TLS socket single-threaded until the Upgrade request is sent."""

    def __init__(self,*args,**kwargs):
        # websockets 16 starts its reader inside the base constructor, before
        # handshake(). Concurrent initial SSL_read / SSL_write can lose the
        # Upgrade request on Windows TLS 1.3. Only gate the first read.
        self._first_write = threading.Event()
        super().__init__(*args,**kwargs)

    def recv_events(self):
        self._first_write.wait()
        super().recv_events()

    def send_data(self):
        super().send_data()
        if not self._first_write.is_set():
            self._first_write.set()

    def close_socket(self):
        self._first_write.set()
        super().close_socket()

    def handshake(self,*args,**kwargs):
        try:
            super().handshake(*args,**kwargs)
        except Exception:
            raise  # connect() closes the socket and joins the reader.
        except BaseException:
            # Cancellation can also interrupt the first write.
            self.close_socket()
            self.recv_events_thread.join()
            raise


def issued_turn(origin,pair):
    # v1 issues one short-lived account per endpoint on the relay host.
    host = urlsplit(origin).hostname
    tcp = {f'turn:{host}:3478?transport=tcp',f'turns:{host}:5349?transport=tcp'}
    allowed = tcp | {f'turn:{host}:3478?transport=udp'}
    require(isinstance(pair,list) and len(pair)==2)
    for side in pair:
        require(isinstance(side,list) and len(side)==1 and isinstance(side[0],dict))
        entry = side[0]
        urls = entry.get('urls')
        require(isinstance(urls,list) and 1<=len(urls)<=3 and
                all(isinstance(u,str) and u in allowed for u in urls) and any(u in tcp for u in urls))
        user,key = entry.get('username'),entry.get('credential')
        require(isinstance(user,str) and len(user)<=128 and isinstance(key,str) and 0<len(key)<=128)
        expiry,_,nonce = user.partition(':')
        now = time.time()
        require(nonce and expiry.isascii() and expiry.isdigit() and now<int(expiry)<=now+630)
    require(pair[0][0]['username']!=pair[1][0]['username'])
    return pair


def public_socket(origin):
    parts = urlsplit(origin)
    port = parts.port or 443
    answers = resolve(parts.hostname,port)
    require(answers)
    for *_, addr in answers:
        ip = ipaddress.ip_address(addr[0])
        require(ip.is_global and not ip.is_multicast and not ip.is_reserved
                and not getattr(ip,'ipv4_mapped',None) and not getattr(ip,'sixtofour',None)
                and not getattr(ip,'teredo',None) and '%' not in addr[0])
    family, kind, proto, _, addr = answers[0]
    sock = socket.socket(family,kind,proto)
    try:
        sock.settimeout(4)
        sock.connect(addr)
        require(sock.getpeername()[:2]==addr[:2])
        return sock
    except Exception:
        sock.close()
        raise


def probe_relay(origin, row, active):
    steps = []
    failure = '检查公网地址、DNS 与端口'
    try:
        with public_socket(origin) as sock:
            steps.append('公网连接正常')
            failure = '检查证书与域名'
            with ssl.create_default_context().wrap_socket(sock,server_hostname=urlsplit(origin).hostname):
                steps.append('证书有效')
        failure = '检查 WSS 转发与子协议'
        with dial(origin,'host') as ws:
            steps.append('WSS 正常')
            if active or not row:
                steps.append(active or '电脑待登记')
            else:
                failure = '请核对电脑登记与服务器容量'
                ws.send(record('auth',row['host'],row['secret']))
                op, epoch = json.loads(ws.recv(timeout=4))
                require(op=='ready' and len(decode(epoch))==16)
                steps.append('已登记')
        return dict(steps=steps)
    except Exception:
        return dict(steps=steps,error=failure)


def dial(origin, channel):
    logger = logging.Logger('relay')
    logger.disabled = True
    ws = connect('wss'+origin[5:]+'/_relay/'+channel, subprotocols=['nx.relay.v1'],
                 sock=public_socket(origin), create_connection=_RelayConnection, proxy=None, compression=None,
                 open_timeout=5, close_timeout=1,
                 ping_interval=2, ping_timeout=4, max_size=131072, max_queue=8, logger=logger)
    if ws.subprotocol!='nx.relay.v1':
        ws.close()
        raise PermissionError
    return ws


def record(*fields):
    return json.dumps(fields,separators=(',',':')).encode()


def background(target,*args):
    threading.Thread(target=target,args=args,daemon=True).start()


class RelayRoute:
    mode = 'relay'

    def __init__(self, owner):
        self.owner = owner
        self.origin = owner.relay_url
        self.identity = owner.relay_identity
        self.enabled = True
        self.reason = 'relay_connecting'
        self.link = None
        self.alive = False
        self.wake = threading.Event()
        self.workers = threading.BoundedSemaphore(16)
        self.drain_until = 0

    def issue(self):
        slot = Slot(self.origin,self.identity['host'])
        url = self.owner.auth.issue(self.mode,self.origin).replace(self.origin+'/',slot.base)
        ticket = self.owner.auth.ticket
        ticket['slot'] = slot
        slot.card = dict(mode=self.mode,url=url+'&k='+encode(slot.key),expiresAt=ticket['expiresAt'])
        self.owner.pair_card = None

    def close(self):
        self.enabled = False
        self.wake.set()
        if self.link:
            self.link.dead.set()

    def retry(self):
        if self.reason == 'relay_offline':
            self.reason = 'relay_connecting'
            if self.link is None:
                self.wake.set()

    def lost(self, link, reason):
        owner = self.owner
        with owner.lock:
            if self.link is not link:
                return
            self.link = None
            self.reason = reason
            if not self.enabled:
                return
            if owner.auth.ticket and owner.auth.ticket['mode']==self.mode:
                owner.auth.cancel()
                owner.pair_card = None
            for session in owner.auth.sessions.values():
                if session['mode']==self.mode:
                    session['channels'].clear()
                    session['slot'].challenge = None
                    if owner.grant and owner.grant.session is session:
                        owner.stop_window()

    def run(self):
        delay = 1
        self.alive = True
        try:
            self.retry_forever(delay)
        finally:
            self.alive = False

    def retry_forever(self, delay):
        while self.enabled:
            link = Link(self)
            with self.owner.lock:
                if not self.enabled:
                    return
                self.wake.clear()
                self.link = link
            start = time.monotonic()
            reason = 'relay_offline'
            try:
                link.run()
            except ssl.SSLCertVerificationError:
                reason = 'relay_certificate'
            except ConnectionClosed as exc:
                if exc.rcvd and exc.rcvd.code==1008:
                    reason = 'relay_denied'
            except Exception:
                pass
            finally:
                link.dead.set()
                self.lost(link,reason)
                link.shutdown()
            if reason!='relay_offline':
                return
            if time.monotonic()-start>60:
                delay = 1
            if self.wake.wait(random.uniform(.8,1)*delay):
                delay = 1
            else:
                delay = min(30,delay*2)


class Link:
    def __init__(self, route):
        self.route = route
        self.owner = route.owner
        self.ws = None
        self.dead = threading.Event()
        self.out = queue.Queue(32)
        self.active = {}
        self.bound = {}
        self.sent = {}
        self.waiting = {}
        self.seq = 0
        self.ice_requests = {}

    def turn(self,slot):
        if not self.current() or self.bound.get(slot.name) is not slot:
            return [],[]
        nonce = secrets.token_urlsafe(16)
        result = self.ice_requests[nonce] = queue.Queue(1)
        try:
            self.send('turn',nonce,slot.name,int(time.time()))
            pair = result.get(timeout=1.5)
            return issued_turn(self.route.origin,pair)
        except (queue.Empty,PermissionError):
            return [],[]
        finally:
            self.ice_requests.pop(nonce,None)

    def shutdown(self):
        for task in list(self.active.values()):
            task.cancel()
        if self.ws:
            self.ws.close()

    def current(self):
        return self.route.enabled and self.route.link is self and not self.dead.is_set()

    def send(self,*fields):
        if self.current():
            try:
                self.out.put_nowait(record(*fields))
            except queue.Full:
                self.dead.set()

    def write(self):
        # Flush queued control traffic immediately instead of waiting for
        # the receive loop's timeout. Only this thread writes to the websocket;
        # the reader thread only receives.
        while self.current():
            try:
                row = self.out.get(timeout=.1)
            except queue.Empty:
                continue
            try:
                self.ws.send(row)
            except Exception:
                self.dead.set()
                return

    def sync(self):
        with self.owner.lock:
            if not self.current():
                return
            auth = self.owner.auth
            auth.expire()
            now = time.time()
            # The relay caps one binding at eight hours; a long-lived paired
            # session is re-bound shortly before the server-side slot expires.
            live = {s['slot']:min(s['end'],now+28800) for s in auth.sessions.values()
                    if s['mode']=='relay'}
            if auth.ticket and auth.ticket['mode']=='relay':
                live[auth.ticket['slot']] = min(auth.ticket['expiresAt'],now+28800)
            for slot in set(self.sent)-live.keys():
                self.send('unbind',slot.name)
                del self.sent[slot]
                self.bound.pop(slot.name,None)
                self.waiting.pop(slot.name,None)
            for slot,end in live.items():
                # Re-bind shortly before the server-side slot lapses. A short
                # pairing ticket re-binds on its own scale, so the guard is
                # derived from the remaining lifetime, never a fixed flood.
                if self.sent.get(slot,0)-now > min(600,(end-now)/2):
                    continue
                self.sent[slot] = end
                self.waiting[slot.name] = time.monotonic()+5
                self.send('bind',slot.name,max(1,int(end-now+.99)))

    def publish(self,name):
        from .remote import qr_image
        slot = next((s for s in self.sent if s.name==name),None)
        if not slot:
            return
        self.bound[name] = slot
        self.waiting.pop(name,None)
        if slot.card:
            card = slot.card
            try:
                qr = qr_image(card['url'])
            except Exception:
                qr = ''
            with self.owner.lock:
                ticket = self.owner.auth.ticket
                if self.current() and ticket and ticket.get('slot') is slot and time.time()<ticket['expiresAt']:
                    self.owner.pair_card = dict(card,qr=qr)
                    slot.card = None

    def run(self):
        self.ws = dial(self.route.origin,'host')
        require(self.current())
        row = self.route.identity
        self.ws.send(record('auth',row['host'],row['secret']))
        op,epoch = json.loads(self.ws.recv(timeout=4))
        require(op=='ready' and len(decode(epoch))==16)
        self.route.reason = 'ready'
        threading.Thread(target=self.write,daemon=True).start()
        while self.current():
            self.sync()
            require(all(end>time.monotonic() for end in self.waiting.values()))
            try:
                packet = self.ws.recv(timeout=.04)
            except TimeoutError:
                continue
            op,ident,*fields = json.loads(packet)
            if op=='turn':
                pending = self.ice_requests.pop(ident,None)
                if pending:
                    pending.put_nowait(fields[0])
            elif op=='bound':
                self.publish(ident)
            elif op in ('http','open'):
                require(isinstance(ident,int) and ident>self.seq)
                self.seq = ident
                slot = self.bound.get(fields[0])
                if not slot or not self.route.workers.acquire(False):
                    self.send('close',ident)
                    continue
                task = Task(self,ident,slot,'/'+fields[1],fields[2])
                self.active[ident] = task
                background(task.run,op,*fields[3:])
            elif task:=self.active.get(ident):
                if op=='data':
                    task.feed(decode(fields[0]))
                elif op=='close':
                    task.cancel()


class Task:
    def __init__(self,link,ident,slot,path,cookie):
        self.link,self.id,self.slot = link,ident,slot
        self.owner = link.owner
        self.request = SimpleNamespace(path=path)
        self.cookie = cookie
        self.inbox = queue.Queue(8)
        self.closed = threading.Event()
        self.frame = None
        self.rx = self.tx = 0
        self.expires = float('inf')

    def current(self):
        return self.link.current() and not self.closed.is_set() and time.monotonic()<self.expires

    def cancel(self):
        self.closed.set()
        frame,self.frame = self.frame,None
        if frame:
            background(frame.close)
        if self.inbox.empty():
            self.feed(None)

    def feed(self,data):
        try:
            self.inbox.put_nowait(data)
        except queue.Full:
            self.closed.set()

    def run(self,op,*args):
        try:
            if op=='http':
                self.http(*args)
            else:
                self.channel(*args)
        except Exception:
            pass
        finally:
            self.link.send('close',self.id)
            self.cancel()
            self.link.active.pop(self.id,None)
            self.link.route.workers.release()

    def dispatch(self,data=None,csrf=None,ua=''):
        path = self.request.path
        require(path in ('/v2/pair','/v2/session','/v2/status','/v2/resume/toggle',
                         '/v2/accounts/switch','/v2/control','/v2/frames'))
        post = path in ('/v2/pair','/v2/accounts/switch','/v2/resume/toggle')
        secret = None
        if path!='/v2/pair' and self.cookie:
            try:
                secret = self.slot.unseal(self.cookie)
            except (InvalidTag, PermissionError, ValueError):
                if path!='/v2/session':
                    raise
        # Pairing proof is scoped to the authenticated slot, not a carrier IP.
        return dispatch(self.owner,'relay',self.link.route.origin,path,post,data,secret,csrf,
                        self.slot.name,ua,slot=self.slot,current=self.current)

    def http(self,box,ua):
        raw = decode(box)
        require(len(raw)>=40)
        seq = int.from_bytes(raw[:8],'big')
        path = self.request.path
        purpose = path+'|'+encode(raw[8:24])
        slot = self.slot
        plain = slot.crypt('req|'+purpose,seq,raw[24:],True)
        require(len(plain)<=8192)
        data,csrf,challenge = json.loads(plain)
        require(isinstance(data,dict))
        with self.owner.lock:
            require(self.current() and slot.counter<seq<2**53)
            slot.counter = seq
            # Durable before dispatch: after any restart this request number is
            # below the restored floor, so a recorded request cannot be replayed.
            self.owner.persist()
        desktop_ready = False
        try:
            unlocked()
            with self.owner.lock:
                require(not self.owner.changes)
                desktop_ready = True
                if path in ('/v2/accounts/switch','/v2/resume/toggle'):
                    expected,end,link = slot.challenge
                    slot.challenge = None
                    self.expires = end
                    require(expected==challenge and time.monotonic()<end and self.link is link)
            code,body,secret = self.dispatch(data,csrf,ua)
            if path=='/v2/session':
                with self.owner.lock:
                    body['challenge'] = secrets.token_urlsafe(16)
                    slot.challenge = body['challenge'],time.monotonic()+10,self.link
        except Exception:
            code = 503 if path=='/v2/session' and not desktop_ready else 403
            body,secret = {},None
        payload = json.dumps(body,ensure_ascii=False,allow_nan=False).encode()
        if len(payload)>32720:
            code,payload = 413,b'{}'
        answer = slot.answer(f'res|{code}|'+purpose,seq,payload)
        self.link.send('result',self.id,code,encode(answer),slot.cookie(secret) if secret else secret)

    def channel(self,attach):
        path = self.request.path
        require(path in ('/v2/control','/v2/frames'))
        self.session = self.dispatch()
        if path=='/v2/frames':
            with self.owner.lock:
                require('/v2/control' in self.session['channels'] and self.session['write']
                        and self.session.get('choices') and not self.session.get('windowsStopped')
                        and not self.owner.grant)
            self.frame = dial(self.link.route.origin,'frames')
            require(self.current())
            self.frame.send(record('attach',attach))
        challenge = secrets.token_bytes(16)
        self.context = path+'|'+encode(challenge)
        self.transmit(challenge)
        self.owner.stream(self)

    def transmit(self,raw):
        require(self.current())
        if self.request.path=='/v2/frames':
            self.frame.send(raw)
        else:
            require(len(raw)<=32768)
            self.link.send('data',self.id,encode(raw))

    def send(self,data):
        self.transmit(self.slot.crypt('down|'+self.context,self.tx,
                                      data.encode() if isinstance(data,str) else data))
        self.tx += 1

    def recv(self,timeout):
        raw = self.frame.recv(timeout=timeout) if self.frame else self.inbox.get(timeout=timeout)
        require(self.current() and isinstance(raw,bytes) and len(raw)<=8208)
        plain = self.slot.crypt('up|'+self.context,self.rx,raw,True)
        self.rx += 1
        return plain.decode()
