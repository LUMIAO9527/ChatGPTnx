"""Remote v2 lifecycle, local desktop approvals and private routes."""
from __future__ import annotations

from contextlib import contextmanager
import ctypes
import io
import json
import os
from pathlib import Path
import re
import ipaddress
import subprocess
import sys
import threading
import time

from .credentials import assert_safe_path, secure_path
from .storage import atomic_bytes
from .remote_routes import Route, Listener, wifi_interface, WIFI_PORT
from .remote_auth import Auth, token
from .remote_stream import Streams
from .remote_windows import Grant, catalogue, require, unlocked
from .remote_relay import RelayRoute, background
from .remote_relay_crypto import canonical, identity, registration
from .remote_capture import supported

NO_WINDOW = 0x08000000
def private_json(path, value):
    atomic_bytes(assert_safe_path(path), json.dumps(value).encode(), private=True)


@contextmanager
def system_dll_search():
    if not getattr(sys, 'frozen', False):
        yield
        return
    dll_directory = ctypes.windll.kernel32.SetDllDirectoryW
    dll_directory(None)
    try:
        yield
    finally:
        dll_directory(sys._MEIPASS)


def start_child(args, **kwargs):
    import win32job

    job = win32job.CreateJobObject(None, '')
    limits = win32job.QueryInformationJobObject(job, win32job.JobObjectExtendedLimitInformation)
    limits['BasicLimitInformation']['LimitFlags'] |= win32job.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    win32job.SetInformationJobObject(job, win32job.JobObjectExtendedLimitInformation, limits)
    with system_dll_search():
        process = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                   stderr=subprocess.DEVNULL, creationflags=NO_WINDOW, **kwargs)
    try:
        win32job.AssignProcessToJobObject(job, int(process._handle))
    except BaseException:
        process.kill()
        process.wait()
        job.Close()
        raise
    return process, job


def stop_child(child):
    if child:
        process, job = child
        job.Close()
        try:
            process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=3)


def qr_image(value):
    import base64
    from PIL import Image
    import zxingcpp

    bitmap = zxingcpp.create_barcode(value, zxingcpp.BarcodeFormat.QRCode).to_image(scale=4)
    pixels = memoryview(bitmap)
    data = io.BytesIO()
    with Image.frombytes('L', (pixels.shape[1], pixels.shape[0]), bytes(pixels)) as image:
        image.save(data, format='PNG')
    return 'data:image/png;base64,' + base64.b64encode(data.getvalue()).decode('ascii')



class RouteBusy(Exception):
    pass


def serve_config(config, host, target):
    """Only a verified private foreground mapping may reach the backend."""
    if not isinstance(config,dict):
        return False
    foreground = config.get('Foreground', {})
    if not isinstance(foreground, dict):
        return False
    maps = [config, *foreground.values()]
    if any(not isinstance(m, dict) or not isinstance(m.get('AllowFunnel', {}), dict) for m in maps):
        return False
    if any(enabled and key.endswith(':10000') for m in maps
           for key, enabled in m.get('AllowFunnel', {}).items()):
        return False
    matching = [m for m in maps if '10000' in (m.get('TCP') or {})]
    if not target:
        return not matching
    return (len(matching)==1 and matching[0]['TCP']['10000'].get('HTTPS') is True
            and matching[0].get('Web',{}).get(host,{}).get('Handlers',{}).get('/',{}).get('Proxy')==target)


class Remote(Streams):
    def __init__(self, paths):
        self.paths = paths
        self.root = paths.data / 'remote/v2'
        self.tailscale = Path(os.environ.get('ProgramFiles',r'C:\Program Files'))/'Tailscale/tailscale.exe'
        self.lock = threading.RLock()
        self.actions = threading.RLock()
        self.auth = Auth()
        self.enabled = self.supported = False
        self.routes = {}
        self.devices = {}
        self.windows = {}
        self.changes = 0
        self.pair_card = self.child = self.grant = None
        self.stop = threading.Event()
        self.relay_url = ''
        self.relay_identity = None
        self.reasons = dict(relay='relay_empty',wifi='network',tailscale='network')
        self.key = token()

    def begin_change(self):
        with self.lock:
            self.changes += 1
            self.revoke_relay()
            self.stop_window()

    def end_change(self):
        with self.lock:
            self.changes -= 1

    @contextmanager
    def account_change(self):
        self.begin_change()
        try:
            yield
        finally:
            self.end_change()

    def save(self):
        self.root.mkdir(parents=True,exist_ok=True)
        secure_path(self.root)
        private_json(self.root/'devices.json', dict(id_scheme=3, relay_url=self.relay_url, key=self.key, devices=self.devices, enabled=self.enabled))

    def start(self):
        path = self.root/'devices.json'
        if path.exists():
            try:
                data = json.loads(assert_safe_path(path).read_bytes())
                require(data['id_scheme'] in (2,3) and isinstance(data['key'],str) and isinstance(data['devices'],dict))
                self.key,self.devices,self.enabled = data['key'],data['devices'],data['enabled'] is True
                if data['id_scheme']==2:
                    self.save()
                elif data['id_scheme']==3:
                    self.relay_url = canonical(data.get('relay_url',''))
                    if self.relay_url:
                        self.relay_identity = identity(self.root,self.relay_url)
            except Exception:
                self.relay_identity = None
                self.enabled = False
        self.bridge.key = self.key.encode()
        threading.Thread(target=self.watch,daemon=True).start()

    def watch(self):
        self.supported = supported(self.paths.resources)
        threading.Thread(target=self.check_grant,daemon=True).start()
        while not self.stop.wait(1):
            if self.routes and self.actions.acquire(False):
                try:
                    self.collect()
                    for mode,route in list(self.routes.items()):
                        try:
                            if mode=='relay':
                                continue
                            if mode=='wifi':
                                require(wifi_interface()==route.interface)
                            else:
                                require(self.child[0].poll() is None and self.verified(route))
                        except Exception:
                            self.drop(mode)
                            self.reasons[mode] = 'wifi_unavailable' if mode=='wifi' else 'tailscale_offline'
                finally:
                    self.actions.release()

    def revoke_relay(self):
        if 'relay' in self.routes:
            self.drop('relay')

    def relay_status(self):
        route = self.routes.get('relay')
        if route:
            return route.reason
        if not self.relay_url:
            return 'relay_empty'
        if not self.relay_identity:
            return 'relay_identity'
        return self.reasons.get('relay') if self.reasons.get('relay') in (
            'relay_denied','relay_certificate','relay_offline') else 'relay_idle'

    def configure_relay(self,url):
        origin = canonical(url.strip())
        if origin!=self.relay_url or (origin and not self.relay_identity):
            self.revoke_relay()
            self.root.mkdir(parents=True,exist_ok=True)
            secure_path(self.root)
            self.relay_identity = identity(self.root,origin,True) if origin else None
            self.relay_url = origin
            self.reasons['relay'] = 'relay_idle'
            self.save()

    def check_grant(self):
        previous = time.time()
        while not self.stop.wait(.25):
            with self.lock:
                self.auth.expire()
                now = time.time()
                if 'relay' in self.routes:
                    try:
                        unlocked()
                        require(0<=now-previous<6)
                    except Exception:
                        self.revoke_relay()
                previous = now
                self.monitor()

    def close(self):
        self.stop.set()
        with self.actions:
            for mode in list(self.routes):
                self.drop(mode)

    def wifi_listening(self):
        return 'wifi' in self.routes

    def drop(self,mode):
        with self.lock:
            route = self.routes.pop(mode,None)
            if route and mode=='relay':
                self.reasons[mode] = route.reason
            if route:
                route.enabled = False
            if self.auth.ticket and self.auth.ticket['mode']==mode:
                self.auth.cancel()
            self.auth.sessions = {k:v for k,v in self.auth.sessions.items() if v['mode']!=mode}
            self.monitor()
        if route:
            route.close()
        if mode=='tailscale':
            stop_child(self.child)
            self.child = None

    def collect(self):
        with self.lock:
            self.auth.expire()
            wanted = {s['mode'] for s in self.auth.sessions.values()}
            if self.auth.ticket:
                wanted.add(self.auth.ticket['mode'])
        for mode in list(self.routes):
            if mode not in wanted:
                self.drop(mode)

    def _tailscale_json(self, *args):
        with system_dll_search():
            result = subprocess.run([str(self.tailscale), *args], capture_output=True, check=True,
                                    timeout=2, creationflags=NO_WINDOW)
        return json.loads(result.stdout)


    def verified(self,route):
        return serve_config(self._tailscale_json('serve','status','--json'),route.origin[8:],route.target)

    def tailscale_host(self):
        status = self._tailscale_json('status','--json')
        host = status['Self']['DNSName'].rstrip('.').lower()
        require(status['BackendState']=='Running' and re.fullmatch(r'[a-z0-9.-]+\.ts\.net',host))
        return host

    def probe_routes(self):
        try:
            wifi = 'ready' if wifi_interface() else 'wifi_unavailable'
        except (OSError, ValueError):
            wifi = 'wifi_error'
        try:
            if 'tailscale' in self.routes:
                ready = self.child[0].poll() is None and self.verified(self.routes['tailscale'])
                tail = 'ready' if ready else 'tailscale_offline'
            else:
                host = self.tailscale_host()
                config = self._tailscale_json('serve','status','--json')
                tail = 'ready' if serve_config(config,host,None) else 'route_busy'
        except FileNotFoundError:
            tail = 'tailscale_missing'
        except Exception:
            tail = 'tailscale_offline'
        return dict(relay=self.relay_status(),wifi=wifi,tailscale=tail)

    def open_route(self,mode):
        require(mode in ('relay','wifi','tailscale'))
        if mode=='relay':
            require(self.relay_identity and not self.changes)
            route = RelayRoute(self)
        elif mode=='wifi':
            interface = wifi_interface()
            if not interface:
                raise ValueError
            address = interface[0]
            sock = Listener(str(address.ip),WIFI_PORT,address.network)
            try:
                route = Route(self,mode,sock,f'http://{address.ip}:{WIFI_PORT}')
                route.interface = interface
            except Exception:
                sock.close()
                raise
        else:
            host = self.tailscale_host()
            if not serve_config(self._tailscale_json('serve','status','--json'),host,None):
                raise RouteBusy
            sock = Listener('127.0.0.1',0,ipaddress.ip_network('127.0.0.1/32'))
            route = Route(self,mode,sock,'https://'+host+':10000')
            route.target = 'http://127.0.0.1:'+str(sock.getsockname()[1])
            try:
                self.child = start_child([str(self.tailscale),'serve','--https=10000',route.target])
                for _ in range(20):
                    time.sleep(.15)
                    require(self.child[0].poll() is None)
                    if self.verified(route):
                        break
                else:
                    raise PermissionError
            except Exception:
                route.close()
                stop_child(self.child)
                self.child = None
                raise
        route.enabled = True
        self.routes[mode] = route
        if mode=='relay':
            background(route.run)
        return route

    def pair(self,data,mode,origin,ip,ua):
        with self.lock:
            require(self.enabled and (mode!='relay' or not self.changes))
            now = time.monotonic()
            if 'ticket' in data:
                self.auth.failures = {k:v for k,v in self.auth.failures.items() if v[0]>now}
                entry = self.auth.failures.setdefault(ip,[now+60,0])
                entry[1] += 1
                require(entry[1]<=10)
            result,secret = self.auth.pair(data,mode,origin,ip,ua)
            if secret:
                ident = result['device']
                self.pair_card = None
                self.devices[ident] = dict(id=ident,mode=mode,name='手机 '+data['id'][:4])
                try:
                    self.save()
                except Exception:
                    self.devices.pop(ident)
                    self.auth.sessions.clear()
                    raise
                return {'ok':True},secret
            return result,None

    def write(self,s,path,data,current=None):
        with self.actions:
            with self.lock:
                self.live(s)
                require(s['write'] and (not current or current()))
                s['seen'] = time.time()
            if path.endswith('/toggle'):
                require(set(data)=={'enabled'})
                result = self.bridge.resume(data)
                if result.get('ok') and self.bridge.status()['resume']['enabled']!=data['enabled']:
                    return 409,{}
                return 200,result
            require(set(data)=={'id','revision','requestId'})
            rid = data['requestId']
            require(isinstance(rid,str) and 8<=len(rid)<=96)
            if rid in s['results']:
                return 200,s['results'][rid]
            if data['revision']!=self.bridge.status()['revision']:
                return 409,{}
            with self.lock:
                self.live(s)
                require(not current or current())
            result = self.bridge.switch(data)
            if len(s['results'])>=128:
                s['results'].pop(next(iter(s['results'])))
            s['results'][rid] = result
            return 200,result

    def request(self,action='status',payload=None):
        if action=='stop':
            with self.lock:
                self.stop_window()
                return self.snapshot('')
        with self.actions:
            data = payload or {}
            error = ''
            if action in ('enter','recheck'):
                self.reasons = self.probe_routes()
            if action=='configure-relay':
                try:
                    with self.lock:
                        self.configure_relay(data['relay_url'])
                except Exception:
                    error = '请填写有效的 HTTPS 中继地址，并检查本地凭据存储。'
            if action=='pair' and self.enabled:
                mode = data['mode']
                require(mode in ('wifi','tailscale','relay'))
                with self.lock:
                    self.auth.cancel()
                    self.pair_card = None
                try:
                    if mode=='relay':
                        with self.lock:
                            unlocked()
                            require(not self.changes and self.relay_identity)
                            self.auth.expire()
                            if sum(s['mode']=='relay' for s in self.auth.sessions.values())>=4:
                                return self.snapshot('已连接四台手机，请先移除一台设备。')
                            route = self.routes.get(mode)
                            if route and route.reason in ('relay_denied','relay_certificate'):
                                self.drop(mode)
                                route = None
                            route = route or self.open_route(mode)
                            route.issue()
                            route.retry()
                    else:
                        route = self.routes.get(mode) or self.open_route(mode)
                        self.issue_local(mode,route)
                except RouteBusy:
                    self.reasons[mode] = 'route_busy'
                except Exception as exc:
                    if mode=='relay':
                        error = '请检查中继地址及电脑锁定状态。'
                    elif mode=='wifi':
                        self.reasons[mode] = 'wifi_busy' if getattr(exc,'winerror',0) in (10048,10013) else 'wifi_error'
                    else:
                        self.reasons[mode] = 'tailscale_offline'
            with self.lock:
                self.auth.expire()
                if action=='enter' and not self.enabled:
                    self.enabled = True
                    self.save()
                if action in ('close','clear','toggle'):
                    self.auth.cancel()
                if action=='toggle':
                    self.enabled = not self.enabled
                    self.auth.sessions.clear()
                    self.stop_window()
                    self.save()
                if action in ('allow','deny'):
                    if self.auth.ticket and self.auth.ticket['mode']=='relay':
                        unlocked()
                        require(not self.changes)
                    self.auth.decide(data['id'],action=='allow',data.get('write'))
                    if action=='deny' and self.auth.ticket and self.auth.ticket['mode']=='relay':
                        self.auth.cancel()
                if action in ('rename','revoke','share'):
                    ident = data['deviceId']
                    row = self.devices[ident]
                    if action=='rename':
                        row['name'] = data['name'][:100]
                    elif action=='revoke':
                        self.devices.pop(ident)
                        self.auth.sessions = {k:v for k,v in self.auth.sessions.items() if v['device']!=ident}
                        self.monitor()
                    else:
                        require(self.supported and not self.changes)
                        session = next(s for s in self.auth.sessions.values() if s['device']==ident)
                        require(session['mode']!='relay' or '/v2/control' in session['channels'])
                        self.stop_window()
                        wid = data['windowId']
                        self.grant = Grant(ident,wid,self.windows[wid],data.get('control') is True,time.monotonic()+1800)
                        self.grant.session = session
                        session['autoEnter'] = data.get('autoEnter') is True
                    self.save()
                if not self.auth.ticket:
                    self.pair_card = None
            self.collect()
            if self.supported and self.auth.sessions:
                self.windows = catalogue(self.windows)
            return self.snapshot(error)

    def issue_local(self,mode,route):
        with self.lock:
            self.reasons[mode] = 'ready'
            url = self.auth.issue(mode,route.origin)
            try:
                qr = qr_image(url)
            except Exception:
                qr = ''
            self.pair_card = dict(mode=mode,url=url,qr=qr,expiresAt=self.auth.ticket['expiresAt'])

    def snapshot(self,error):
        with self.lock:
            self.reasons['relay'] = self.relay_status()
            g = self.grant
            live = {s['device'] for s in self.auth.sessions.values()
                    if s['mode']!='relay' or '/v2/control' in s['channels']}
            return dict(relay_url=self.relay_url,registration=registration(self.relay_identity),
                enabled=self.enabled, desktop='paused' if not self.enabled else 'connected',
                pairingReady=self.enabled,deviceManagementReady=True,error=error,routes=self.reasons.copy(),
                pair=self.pair_card if self.auth.ticket else None,alert=self.auth.alert,
                pending=[dict(id=r['id'],ip='云中继' if self.auth.ticket['mode']=='relay' else r['ip'],ua=r['ua']) for r in self.auth.pending.values() if 'write' not in r],
                devices=[dict(r,live=r['id'] in live) for r in self.devices.values()],
                windows=[dict(id=k,label=v[-1]+' · '+str(i+1)) for i,(k,v) in enumerate(self.windows.items())],
                sharing=dict(name=self.devices[g.device]['name'],window=g.item[-1],control=bool(g.lease)) if g else None)
