import ipaddress
import json
import logging
import hashlib
import base64
import re
import socket
import threading
from http import HTTPStatus
from websockets.sync.server import serve, ServerConnection
from websockets.http11 import Request, Response, parse_headers, parse_line
from websockets.datastructures import Headers
from websockets.protocol import Protocol
from .remote_assets import FILES, SOURCE_SHA256, source_digest
from .remote_auth import COOKIE_MAX_AGE, PairEnded

WIFI_PORT = 8767
# The page and its modules carry this token; every server replaces it with a
# digest of the assets it is actually serving, so a phone cannot keep running
# a cached script from an older build.
VERSION_TOKEN = b'__NXV__'
ASSET_ERROR = '''<!doctype html><html lang="zh-CN"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>ChatGPTnx</title><style>body{color-scheme:light dark;background:Canvas;color:CanvasText;
font:16px system-ui,sans-serif;padding:24px}button{min-height:44px}</style>
<main id="startup"><strong>ChatGPTnx</strong><h1>资源更新中</h1><p>页面资源未能加载，请重试。</p>
<form method="get"><button>重试</button></form></main></html>'''.encode()
ASSET_QUERY = re.compile(r'v=[\w.-]{1,32}')


def _ip_table():
    import ctypes
    import struct
    helper = ctypes.WinDLL('iphlpapi')
    def table(api, layout):
        size = ctypes.c_uint32()
        result = api(None, ctypes.byref(size), False)
        if result != 122:
            return []
        buffer = ctypes.create_string_buffer(size.value)
        if api(buffer, ctypes.byref(size), False):
            return []
        count, = struct.unpack_from('<I',buffer)
        row_size = struct.calcsize(layout)
        return [struct.unpack_from(layout,buffer,4 + i * row_size) for i in range(count)]

    return helper, table


PRIVATE = tuple(map(ipaddress.IPv4Network, ('10.0.0.0/8','172.16.0.0/12','192.168.0.0/16','100.64.0.0/10')))


def adapters():
    import ctypes
    import struct
    helper, table = _ip_table()
    result = []
    for addr,index,mask,*_ in table(helper.GetIpAddrTable, '<5I2H'):
        ip, netmask = (ipaddress.IPv4Address(n.to_bytes(4,'little')) for n in (addr,mask))
        if not any(ip in net for net in PRIVATE):
            continue
        row = ctypes.create_string_buffer(2048)
        struct.pack_into('<I',row,8,index)
        if helper.GetIfEntry2(row) or struct.unpack_from('<I',row,1156)[0]!=1:
            continue
        try:
            network = ipaddress.IPv4Network(f'{ip}/{netmask}',strict=False)
            with socket.socket() as probe:
                probe.bind((str(ip),0))
        except (OSError,ValueError):
            continue
        name = row[28:542].decode('utf-16-le').split(chr(0))[0]
        result.append(dict(id=row[12:28].hex()+row[1168:1184].hex()+str(ip)+'/'+str(network.prefixlen),
                           name=name, ip=str(ip), network=str(network)))
    return result


_dns_slots = threading.BoundedSemaphore(4)


def resolve(host,port):
    # Bound outstanding lookups even when system DNS outlives the request.
    import queue
    if not _dns_slots.acquire(False):
        raise OSError
    result = queue.Queue()
    def lookup():
        try:
            result.put(socket.getaddrinfo(host,port,type=socket.SOCK_STREAM))
        except OSError:
            result.put(None)
        finally:
            _dns_slots.release()
    threading.Thread(target=lookup,daemon=True).start()
    try:
        answers = result.get(timeout=4)
    except queue.Empty:
        raise TimeoutError from None
    if not answers:
        raise OSError
    return answers


def private_config(data, current=None, check=True):
    rows = [row for row in adapters() if row['id']==data.get('id')]
    if len(rows)!=1:
        raise ValueError('请重新选择已连接的私网网卡')
    row = rows[0]
    ip = row['ip']
    port = str(data.get('port',8767))
    if not re.fullmatch('[1-9][0-9]{0,4}',port) or not 1<=int(port)<=65535:
        raise ValueError('端口应为 1–65535')
    host = data.get('host','').strip().lower() or ip
    if host!=ip:
        if len(host)>253 or not all(re.fullmatch('[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?',s)
                                    for s in host.split('.')) or host.split('.')[-1].isdigit():
            raise ValueError('请输入私网 DNS 名或所选 IP')
        if {a[4][0] for a in resolve(host,None)}!={ip}:
            raise ValueError('公布地址须解析到所选 IP')
    cidr = data.get('cidr','').strip()
    try:
        net = ipaddress.IPv4Network(cidr or row['network'])
        if (not cidr and net.prefixlen>=31) or net.prefixlen<16 or not any(net.subnet_of(n) for n in PRIVATE):
            raise ValueError
    except ValueError:
        raise ValueError('请指定受限私网 CIDR（/16 至 /32）') from None
    if check and (ip,int(port))!=current:
        with Listener(ip,int(port),net):
            pass
    return dict(id=row['id'],ip=ip,port=int(port),host=host,cidr=str(net))


def wifi_interface():
    import ctypes
    import struct
    helper, table = _ip_table()
    routes = table(helper.GetIpForwardTable, '<14I')
    addresses = table(helper.GetIpAddrTable, '<5I2H')
    entry = _select_wifi_interface(routes, addresses)
    if not entry:
        return None
    # MIB_IF_ROW2, netioapi.h. Require physical Ethernet or Wi-Fi and
    # retain both interface and network GUIDs to detect same-IP roaming.
    for addr,index,*_ in addresses:
        if addr.to_bytes(4,'little') != entry.ip.packed:
            continue
        row = ctypes.create_string_buffer(2048)
        struct.pack_into('<I',row,8,index)
        if helper.GetIfEntry2(row):
            return None
        kind, = struct.unpack_from('<I',row,1128)
        flags,oper = struct.unpack_from('<B3xI',row,1152)
        if kind in (6,71) and flags&1 and not flags&0x1a and oper==1:
            return entry, row[12:28], row[1168:1184]
    return None


def _select_wifi_interface(routes, addresses):
    def decode(number):
        return ipaddress.IPv4Address(number.to_bytes(4,'little'))

    entries = []
    for address, interface, netmask, *_ in addresses:
        entry = ipaddress.IPv4Interface(f'{decode(address)}/{decode(netmask)}')
        if (8 <= entry.network.prefixlen <= 30 and not entry.ip.is_loopback
                and not entry.ip.is_reserved and entry.ip.packed[0] != 0
                and entry.ip not in (entry.network.network_address, entry.network.broadcast_address)
                and not entry.ip.is_multicast and not entry.ip.is_link_local
                and not any(entry.ip in ipaddress.IPv4Network(network)
                            for network in ('100.64.0.0/10', '198.18.0.0/15'))):
            entries.append((interface, entry))

    candidates = {}
    for dest, mask, _, hop, index, _, _, _, _, metric, *_ in routes:
        if dest or mask or not hop:
            continue
        gateway = decode(hop)
        for interface, entry in entries:
            if interface == index and gateway in entry.network:
                candidates[entry] = min(metric,candidates.get(entry,metric))
    if not candidates:
        return None
    lowest = min(candidates.values())
    preferred = [entry for entry in candidates if candidates[entry] == lowest]
    return preferred[0] if len(preferred) == 1 else None



def parse_request(protocol):
    # websockets 16 Request.parse rejects POST before process_request.
    # Replace only that first coroutine, sharing the original stream reader.
    reader = protocol.reader
    try:
        line = yield from parse_line(reader.read_line)
        method, path, version = line.decode('ascii').split(' ')
        headers = yield from parse_headers(reader.read_line)
        request = Request(path, headers)
        request.method, request.body, request.error = method, b'', None
        if version != 'HTTP/1.1' or 'Transfer-Encoding' in headers:
            request.error = 400
        elif method == 'POST':
            length = headers.get('Content-Length','')
            if not length.isascii() or not length.isdigit() or 'Upgrade' in headers:
                request.error = 400
            elif int(length)>8192:
                request.error = 413
            elif headers.get('Content-Type','').split(';')[0] != 'application/json':
                request.error = 415
            else:
                request.body = yield from reader.read_exact(int(length))
        elif method != 'GET' or headers.get('Content-Length','0') != '0':
            request.error = 405
    except Exception:
        protocol.send_eof()
        yield from protocol.discard()
        return
    protocol.events.append(request)
    if request.error or 'Upgrade' not in request.headers:
        # send_response installs discard() after writing an HTTP response.
        while not reader.eof:
            reader.discard()
            yield
        if not protocol.eof_sent:
            protocol.send_eof()
        yield from protocol.discard()
    else:
        yield from Protocol.parse(protocol)


def connection(sock, protocol, **kwargs):
    protocol.parser = parse_request(protocol)
    next(protocol.parser)
    return ServerConnection(sock, protocol, **kwargs)


class Listener(socket.socket):
    def __init__(self, ip, port, network):
        super().__init__()
        self.network = network
        self.slots = threading.BoundedSemaphore(24)
        try:
            self.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
            self.bind((ip,port))
            self.listen(24)
        except Exception:
            self.close()
            raise

    def accept(self):
        while True:
            sock, addr = super().accept()
            if ipaddress.ip_address(addr[0]) in self.network and self.slots.acquire(False):
                return sock, addr
            sock.close()


class Route:
    def __init__(self, owner, mode, sock, origin):
        self.owner, self.mode, self.origin = owner, mode, origin
        self.enabled = False
        self.direct = origin.startswith('http://')
        self.name = 'nx_lan' if mode=='wifi' else ('nx_private' if self.direct else '__Secure-nx_tail')
        self.assets = None
        logger = logging.Logger('nx-private')
        logger.disabled = True
        self.server = serve(owner.stream, sock=sock, create_connection=connection,
                            process_request=self.request, max_queue=4, max_size=8192, compression=None,
                            ping_interval=2, ping_timeout=4, close_timeout=1, open_timeout=5,
                            logger=logger, server_header=None)
        handler = self.server.handler

        def limited(client, addr):
            try:
                handler(client, addr)
            finally:
                sock.slots.release()
        self.server.handler = limited
        threading.Thread(target=self.server.serve_forever,daemon=True).start()

    def close(self):
        self.enabled = False
        self.server.shutdown()

    def static(self):
        """Serve one asset generation with a digest inside every reference."""
        if self.assets is None:
            folder = self.owner.paths.resources/'remote-mobile'
            files = {name:(folder/name).read_bytes() for name in FILES}
            if source_digest(files) != SOURCE_SHA256:
                return None
            revision = hashlib.sha256(b''.join(files[name] for name in sorted(files))).hexdigest()[:12]
            assets = {name:data.replace(VERSION_TOKEN,revision.encode()) for name,data in files.items()}
            # Pin the entry module and styles even if a cache or older server ignores ?v.
            for name in ('app.js','tokens.css','mobile.css'):
                digest = base64.b64encode(hashlib.sha256(assets[name]).digest())
                assets['index.html'] = assets['index.html'].replace(('__SRI_'+name+'__').encode(),digest)
            self.assets = ('v='+revision, assets)
        return self.assets

    def reply(self, code, data=None, mime='application/json', secret=None):
        body = data if isinstance(data,bytes) else json.dumps(data or {},allow_nan=False).encode()
        ws = self.origin.replace('http','ws',1)
        script = re.search(rb'<script id="nx-bootstrap">(.*?)</script>', body, re.S) if mime=='text/html' else None
        policy = ''
        if script:
            digest = base64.b64encode(hashlib.sha256(script[1].replace(b'\r\n', b'\n')).digest()).decode()
            policy = f"script-src 'self' 'sha256-{digest}'; "
        headers = Headers({'Content-Type':mime+'; charset=utf-8', 'Content-Length':str(len(body)),
                           'Connection':'close','Cache-Control':'no-store, no-cache, must-revalidate',
                           'Pragma':'no-cache','Expires':'0','X-NX':'2',
                           'Referrer-Policy':'no-referrer','X-Content-Type-Options':'nosniff',
                           'Content-Security-Policy':"default-src 'self'; "+policy+"style-src 'self' 'unsafe-inline'; "
                           "frame-ancestors 'none'; form-action 'self'; base-uri 'none'; connect-src 'self' "+ws})
        if secret is not None:
            headers['Set-Cookie'] = (self.name+'='+secret+'; Path=/v2; Max-Age='+str(COOKIE_MAX_AGE if secret else 0)
                                     +'; HttpOnly; SameSite=Strict'
                                     + ('; Secure' if not self.direct else ''))
        return Response(code, HTTPStatus(code).phrase, headers, body)

    def request(self, ws, req):
        try:
            if req.error:
                return self.reply(req.error)
            h, requested = req.headers, req.path
            path, separator, query = requested.partition('?')
            post = req.method == 'POST'
            channel = path in ('/v2/control','/v2/frames')
            retry = req.method == 'GET' and path == '/' and not query
            if separator and not retry and (post or path.startswith('/v2/') or not ASSET_QUERY.fullmatch(query)):
                raise PermissionError
            if not self.enabled or h['Host'] != self.origin.split('//')[1]:
                raise PermissionError
            if self.direct and any(k.lower()!='x-nx-csrf' and k.lower().startswith(('forwarded','x-forwarded','tailscale-','x-real-ip','x-nx-')) for k in h):
                raise PermissionError
            if not self.direct and not h.get('Tailscale-User-Login'):
                # Serve supplies authenticated tailnet identity headers.
                raise PermissionError
            if h.get('Origin', None if post or channel else self.origin) != self.origin:
                raise PermissionError
            if h.get('Sec-Fetch-Site','none') not in ('none','same-origin'):
                raise PermissionError
            if channel != ('Upgrade' in h):
                raise PermissionError
            name = 'index.html' if path=='/' else path[1:]
            if not post and path.startswith('/') and name in FILES:
                mime = {'html':'text/html','js':'text/javascript','css':'text/css'}[name.split('.')[-1]]
                try:
                    snapshot = self.static()
                except OSError:
                    snapshot = None
                if snapshot is None:
                    return self.reply(503,ASSET_ERROR if name=='index.html' else b'',mime)
                version, assets = snapshot
                if (query or name != 'index.html') and query != version:
                    return self.reply(409,b'',mime)
                return self.reply(200,assets[name],mime)
            if not path.startswith('/v2/'):
                return self.reply(404)
            data = json.loads(req.body) if post else {}
            if not isinstance(data,dict):
                return self.reply(400)
            values = [c.strip().split('=',1)[1] for c in h.get('Cookie','').split(';')
                      if c.strip().startswith(self.name+'=')]
            secret = values[0] if len(values)==1 else None
            ip = ws.remote_address[0] if self.direct else h.get('X-Forwarded-For','tailnet')[:64]
            result = dispatch(self.owner,self.mode,self.origin,path,post,data,secret,
                              h.get('X-NX-CSRF'),ip,h.get('User-Agent',''))
            if channel:
                ws.session = result
                return None
            code,body,cookie = result
            return self.reply(code,body,secret=cookie)
        except (PermissionError, KeyError):
            return self.reply(403)
        except Exception:
            return self.reply(400)


def session_fields(mode):
    import hashlib
    import socket
    short = socket.gethostname().split('.')[0]
    return dict(route=mode, hostName='PC-'+hashlib.sha256(short.encode()).hexdigest()[:8],
                capabilities=dict(sustainedMouse=True, extendedKeys=True, middleButton=True,
                                  xButtons=True, horizontalWheel=True, multiClick=True))


def dispatch(owner, mode, origin, path, post, data, secret, csrf, ip, ua, *, slot=None, current=None):
    """One business boundary for listeners and authenticated virtual requests."""
    with owner.lock:
        if current and not current():
            raise PermissionError
        if post and path=='/v2/pair':
            if slot and (not owner.auth.ticket or owner.auth.ticket.get('slot') is not slot):
                raise PermissionError
            try:
                result, cookie = owner.pair(data,mode,origin,ip,ua)
            except PairEnded:
                return 403,dict(authorization='ended'),None
            return (200 if cookie else 202),result,cookie
        if not secret:
            if path=='/v2/session' and not post:
                return 403,dict(authorization='missing'),None
            raise PermissionError
        try:
            session = owner.auth.session(mode,secret)
        except PermissionError:
            if path=='/v2/session' and not post:
                return 403,dict(authorization='ended'),''
            raise
        if session.get('slot') is not slot:
            if path=='/v2/session' and not post:
                return 403,dict(authorization='ended'),''
            raise PermissionError
        if path in ('/v2/control','/v2/frames'):
            return session
        if post and (not session['write'] or csrf != session['csrf']):
            raise PermissionError
        if path=='/v2/session' and not post:
            return 200,dict(csrf=session['csrf'],write=session['write'],autoEnter=session['autoEnter'],**session_fields(mode)),None
    if path=='/v2/status' and not post:
        return 200,owner.bridge.status(),None
    if post and path in ('/v2/accounts/switch','/v2/resume/toggle'):
        return (*owner.write(session,path,data,current),None)
    return 404,{},None
