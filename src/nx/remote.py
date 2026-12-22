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
from . import credentials
from .remote_routes import Route, Listener, wifi_interface, WIFI_PORT, adapters, private_config
from .remote_auth import Auth, digest, token
from .remote_stream import Streams
from .remote_windows import require, unlocked
from .remote_relay import RelayRoute, background, probe_relay
from .remote_relay_crypto import Slot, canonical, identity, registration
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


def start_child(args, *, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, **kwargs):
    import win32job

    job = win32job.CreateJobObject(None, '')
    limits = win32job.QueryInformationJobObject(job, win32job.JobObjectExtendedLimitInformation)
    limits['BasicLimitInformation']['LimitFlags'] |= win32job.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    win32job.SetInformationJobObject(job, win32job.JobObjectExtendedLimitInformation, limits)
    with system_dll_search():
        process = subprocess.Popen(args, stdin=stdin, stdout=stdout,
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

    bitmap = zxingcpp.create_barcode(value, zxingcpp.BarcodeFormat.QRCode).to_image(scale=12)
    pixels = memoryview(bitmap)
    data = io.BytesIO()
    with Image.frombytes('L', (pixels.shape[1], pixels.shape[0]), bytes(pixels)) as image:
        # The pairing card supplies one clean white quiet zone; keep the PNG
        # itself borderless so the slot does not stack a second white margin.
        mask = image.point(lambda pixel: 255 if pixel < 128 else 0)
        bounds = mask.getbbox()
        mask.close()
        if not bounds:
            raise ValueError('empty qr image')
        image = image.crop(bounds)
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


RELAY_DEVICE_LIMIT = 10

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
        self.devices_retry = set()
        # Device ids the owner removed. Written to devices.json (independent of
        # paired.dat) before anything else, so a session can never be restored
        # for a revoked device, whatever happened to the authorization store.
        self.revoked_ids = []
        self.preferred_mode = ''
        self.changes = 0
        self.pair_card = self.child = self.grant = None
        self.stop = threading.Event()
        self.private = None
        self.generations = {}
        self.relay_url = ''
        self.relay_identity = None
        self.relay_retry = 0.0
        self.saved = 0.0
        self._paired_retry_at = None
        self._stop_saves = {}  # device id -> marker saved in devices.json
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
        # Authorization first, metadata second. A revocation therefore lands on
        # disk before anything else can fail, and a device row that survives a
        # failed metadata write cannot resurrect a session: load_paired only
        # restores sessions whose device row still exists.
        self.save_paired()
        self.save_meta()

    def save_meta(self):
        private_json(self.root/'devices.json', dict(id_scheme=3, private=self.private, generations=self.generations, relay_profile='custom' if self.relay_url else 'default', preferred_mode=self.preferred_mode, relay_url=self.relay_url, key=self.key, devices=self.devices, enabled=self.enabled, revoked=list(self.revoked_ids)))
        for ident in self._stop_saves:
            if self.devices.get(ident, {}).get('windowsStopped') or ident in self.revoked_ids:
                self._stop_saves[ident] = True

    def revoke_device(self, ident):
        """Remove one device durably, refusing to hide a failure.

        1. tombstones the id in devices.json (independent of paired.dat),
        2. revokes the live sessions so the phone is dead right now,
        3. commits the authorization store, and only then
        4. drops the device row.
        A failure keeps the state consistent with what is on disk and returns a
        message the owner can act on; the tombstone alone already stops a
        restore, so no retry is needed for security, only for tidiness.
        """
        require(isinstance(ident,str) and ident)
        # A tombstone that is already committed is never rewritten or rolled
        # back: dropping it would let a restart restore the device.
        if ident not in self.revoked_ids:
            self.revoked_ids.append(ident)
            try:
                self.save_meta()
            except OSError:
                self.revoked_ids.remove(ident)
                self.devices_retry.add(ident)
                return '移除失败：无法写入设备列表，请再次点移除重试'
        route = self.routes.get('relay')
        if route and any(s['mode']=='relay' and s['device']==ident for s in self.auth.sessions.values()):
            # Let the connected host publish the unbind even for its last phone.
            route.drain_until = time.monotonic()+2
        self.auth.sessions = {k:v for k,v in self.auth.sessions.items() if v['device']!=ident}
        self.devices_retry.discard(ident)
        self.monitor()
        try:
            self.save_paired()
        except OSError:
            self.devices_retry.add(ident)
            return '已吊销该设备，但无法写入已配对设备记录，请再次点移除重试'
        if ident in self.devices:
            self.devices.pop(ident)
            try:
                self.save_meta()
            except OSError:
                return '已移除设备，但设备列表保存失败，请重启后再次移除'
        return ''

    def persist(self):
        """Commit sessions and slot keys now; callers must see a failure."""
        self.save_paired()

    def save_paired(self):
        """Sessions and slot keys are DPAPI-protected, never plaintext."""
        payload = self.auth.dump()
        if payload['sessions']:
            payload['generations'] = self.generations
        # Always overwrite atomically, empty included: a stale document must
        # never outlive a revocation, and a failed write must raise.
        credentials.write_credential_bytes(self.root/'paired.dat',
                                           json.dumps(payload,allow_nan=False).encode())
        # A failed write must not consume the dirty flag or advance the last commit.
        self.saved = time.time()
        self.auth.touched = False
        self._paired_retry_at = None
        self._stop_saves.clear()

    def _flush_paired(self, stopped=None):
        # Retry the current store under self.lock. Never retain a session snapshot
        # across device removal, another pairing, or a change of profile.
        try:
            self.save_paired()
            return True
        except Exception:
            self.auth.touched = True
            self._paired_retry_at = time.monotonic()+30
        if stopped is not None:
            ident = stopped.get('device')
            self._stop_saves.setdefault(ident, False)
            if ident in self.devices:
                self.devices[ident]['windowsStopped'] = True
        if any(not saved and ident in self.devices for ident, saved in self._stop_saves.items()):
            try:
                self.save_meta()
            except Exception:
                # Storage and serialization failures share the primary retry deadline.
                pass
        return bool(self._stop_saves) and all(self._stop_saves.values())

    def load_paired(self):
        """Reattach paired phones, but only where the device still exists."""
        try:
            raw = assert_safe_path(self.root/'paired.dat').read_bytes()
            envelope = json.loads(raw.decode('utf-8-sig'))
            require(isinstance(envelope,dict) and envelope.get(credentials.FORMAT_KEY)==1
                    and envelope.get('protection')=='dpapi-current-user')
            payload = json.loads(credentials.decode_credential_bytes(raw))
            require(payload.get('version')==1 and isinstance(payload.get('sessions'),list))
            rows, stale = [], False
            for row in payload['sessions']:
                if not isinstance(row,dict):
                    continue
                mode = row.get('mode')
                if payload.get('generations',{}).get(mode)!=self.generations.get(mode):
                    stale = True
                    continue
                device = self.devices.get(row.get('device'))
                # A revoked id is refused even when its row is still listed and
                # even when the store still holds an older authorization.
                if row.get('device') in self.revoked_ids:
                    stale = True
                    continue
                # A device row that was removed, renamed or re-paired elsewhere
                # must not be resurrected from an older document.
                if not isinstance(device,dict) or device.get('mode')!=row.get('mode'):
                    continue
                if device.get('windowsStopped'):
                    if row.get('windowsStopped') is not True or row.get('autoEnter'):
                        self.auth.touched = True
                    row['windowsStopped'] = True
                    row['autoEnter'] = False
                rows.append(row)
            slots, names = {}, {row.get('slot') for row in rows if row.get('mode')=='relay'}
            host = (self.relay_identity or {}).get('host')
            if self.relay_url and host:
                for name in names:
                    try:
                        slots[name] = Slot.restore(self.relay_url,host,(payload.get('slots') or {})[name])
                    except Exception:
                        continue
            restored = self.auth.restore(rows,slots)
            if stale:
                # Best effort: leave the store without the revoked sessions.
                try:
                    self.save_paired()
                except OSError:
                    pass
            return restored
        except FileNotFoundError:
            return 0
        except Exception:
            return 0

    def start(self):
        path = self.root/'devices.json'
        if path.exists():
            try:
                data = json.loads(assert_safe_path(path).read_bytes())
                require(data['id_scheme'] in (2,3) and isinstance(data['key'],str) and isinstance(data['devices'],dict))
                self.key,self.devices,self.enabled = data['key'],data['devices'],data['enabled'] is True
                revoked = data.get('revoked')
                if isinstance(revoked,list):
                    # Never truncate: a tombstone is the only record that keeps
                    # a removed device out of the store, so it stays until the
                    # store and the device row are both gone (they are dozens of
                    # bytes each, and the owner only removes devices rarely).
                    self.revoked_ids = [value for value in revoked
                                        if isinstance(value,str) and 0<len(value)<=96]
                if data.get('preferred_mode') in ('relay','wifi','tailscale'):
                    self.preferred_mode = data['preferred_mode']
                self.generations = data.get('generations',{})
                self.private = data.get('private')
                if data['id_scheme']==2:
                    self.save()
                elif data['id_scheme']==3:
                    self.relay_url = canonical(data.get('relay_url',''))
                    if self.relay_url:
                        self.relay_identity = identity(self.root,self.relay_url)
            except Exception:
                self.relay_identity = None
                self.enabled = False
        self.load_paired()
        self.bridge.key = self.key.encode()
        threading.Thread(target=self.watch,daemon=True).start()

    def watch(self):
        self.supported = supported(self.paths.resources)
        threading.Thread(target=self.check_grant,daemon=True).start()
        while not self.stop.wait(1):
            if self.actions.acquire(False):
                try:
                    self.collect()
                    self.resume_relay()
                    for mode,route in list(self.routes.items()):
                        try:
                            if mode=='relay':
                                continue
                            if mode=='tailscale' and self.private:
                                require(private_config(self.private,check=False)==self.private)
                            elif mode=='wifi':
                                require(wifi_interface()==route.interface)
                            else:
                                require(self.child[0].poll() is None and self.verified(route))
                        except Exception:
                            self.drop(mode)
                            self.reasons[mode] = 'wifi_unavailable' if mode=='wifi' else ('private_offline' if self.private else 'tailscale_offline')
                finally:
                    self.actions.release()

    def resume_relay(self):
        """Keep a paired phone reachable without anyone opening the panel.

        A paired device means the phone already holds a slot key, so the tunnel
        is re-established silently at startup, after an unlock, and after the
        relay drops. Nothing is opened when no phone is paired.
        """
        if not (self.enabled and self.relay_identity and not self.changes):
            return
        if not any(s['mode']=='relay' for s in self.auth.sessions.values()):
            return
        route = self.routes.get('relay')
        if route is None:
            if self.relay_retry > time.monotonic():
                return
            try:
                self.open_route('relay')
            except Exception:
                self.relay_retry = time.monotonic()+15
            return
        if route.link is not None or route.alive:
            return
        if route.reason not in ('relay_denied','relay_certificate','relay_offline'):
            return
        if self.relay_retry > time.monotonic():
            return
        self.relay_retry = time.monotonic()+(60 if route.reason!='relay_offline' else 10)
        # Replace the dead generation but keep the paired sessions: dropping
        # them here is what used to force a fresh scan.
        self.drop('relay',keep=True)

    def revoke_relay(self):
        if 'relay' in self.routes:
            self.drop('relay',keep=True)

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
        with self.actions, self.lock:
            if origin==self.relay_url and (not origin or self.relay_identity):
                return
            self.root.mkdir(parents=True,exist_ok=True)
            secure_path(self.root)
            row = identity(self.root,origin,True) if origin else None
            self.commit_profile('relay',origin,row)
            self.reasons['relay'] = 'relay_idle' if origin else 'relay_empty'
            self.relay_retry = 0.0

    def commit_profile(self,mode,value,row=None):
        # One atomic metadata replacement invalidates old paired.dat rows,
        # even on a crash immediately after switching away and back.
        old = self.relay_url,self.relay_identity,self.private,self.generations
        self.generations = {**self.generations,mode:token()}
        if mode=='relay':
            self.relay_url,self.relay_identity = value,row
        else:
            self.private = value
        try:
            self.save_meta()
        except Exception:
            self.relay_url,self.relay_identity,self.private,self.generations = old
            raise
        self.drop(mode)

    def private_candidate(self,data):
        current = None
        if self.private and 'tailscale' in self.routes:
            current = self.private['ip'],self.private['port']
        return private_config(data,current)

    def connection_settings(self,action,data):
        try:
            if action=='interfaces':
                return dict(interfaces=adapters())
            if action=='test-relay':
                origin = canonical(data['relay_url'].strip())
                if not origin:
                    return dict(error='请先配置自建中继地址')
                with self.lock:
                    active = ''
                    if origin==self.relay_url and 'relay' in self.routes:
                        active = '已登记' if self.relay_status()=='ready' else '请检查当前登记状态'
                    try:
                        row = identity(self.root,origin)
                    except FileNotFoundError:
                        row = None
                return probe_relay(origin,row,active)
            if not data.get('id'):
                if action=='test-private':
                    host = self.tailscale_host()
                    if self.child:
                        require(self.child[0].poll() is None and self.verified(self.routes['tailscale']))
                    else:
                        require(serve_config(self._tailscale_json('serve','status','--json'),host,None))
                    return dict(steps=[host+':10000','Serve 已验证' if self.child else 'Serve 端口空闲'])
                candidate = None
            else:
                candidate = self.private_candidate(data)
            if action=='test-private':
                return dict(steps=['网卡与地址匹配','端口可用','来源与网段有效'])
            with self.actions,self.lock:
                if candidate!=self.private:
                    self.root.mkdir(parents=True,exist_ok=True)
                    secure_path(self.root)
                    self.commit_profile('tailscale',candidate)
                    self.reasons['tailscale'] = 'network'
                return dict(steps=['已保存'])
        except Exception as exc:
            if action=='test-relay':
                return dict(error='请检查 HTTPS 来源及电脑凭据')
            if not data.get('id'):
                return dict(error='请检查 Tailscale 登录与 Serve 配置')
            return dict(error=str(exc) if type(exc) is ValueError else '请检查网卡、DNS、端口占用与存储权限')

    def check_grant(self):
        while not self.stop.wait(.25):
            with self.lock:
                if self.stop.is_set():
                    return
                self.auth.expire()
                now = time.time()
                # A locked desktop cannot be controlled, but the tunnel and the
                # paired session stay: unlocking resumes the same phone.
                self.monitor()
                due = (now-self.saved>300 if self._paired_retry_at is None
                       else time.monotonic()>=self._paired_retry_at)
                if self.auth.touched and due:
                    self._flush_paired()

    def close(self):
        with self.actions:
            with self.lock:
                if self.stop.is_set():
                    return
                self.stop.set()
                # drop() removes sessions. Make one final attempt while they still exist.
                if self._stop_saves:
                    self._flush_paired()
            for mode in list(self.routes):
                self.drop(mode)

    def wifi_listening(self):
        return 'wifi' in self.routes

    def drop(self,mode,keep=False):
        with self.lock:
            route = self.routes.pop(mode,None)
            if route and mode=='relay':
                self.reasons[mode] = route.reason
            if route:
                route.enabled = False
            if self.auth.ticket and self.auth.ticket['mode']==mode:
                self.auth.cancel()
            if not keep:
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
            route = self.routes.get(mode)
            draining = mode=='relay' and route and route.link and time.monotonic()<route.drain_until
            if mode not in wanted and not draining:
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
            if self.private:
                self.private_candidate(self.private)
                tail = 'ready'
            elif 'tailscale' in self.routes:
                ready = self.child[0].poll() is None and self.verified(self.routes['tailscale'])
                tail = 'ready' if ready else 'tailscale_offline'
            else:
                host = self.tailscale_host()
                config = self._tailscale_json('serve','status','--json')
                tail = 'ready' if serve_config(config,host,None) else 'route_busy'
        except FileNotFoundError:
            tail = 'tailscale_missing'
        except Exception:
            tail = 'private_offline' if self.private else 'tailscale_offline'
        return dict(relay=self.relay_status(),wifi=wifi,tailscale=tail)

    def open_route(self,mode):
        require(mode in ('relay','wifi','tailscale'))
        if mode=='relay':
            require(self.relay_identity and not self.changes)
            route = RelayRoute(self)
        elif self.private and mode=='tailscale':
            cfg = private_config(self.private,check=False)
            require(cfg==self.private)
            sock = Listener(cfg['ip'],cfg['port'],ipaddress.IPv4Network(cfg['cidr']))
            try:
                port = '' if cfg['port']==80 else ':'+str(cfg['port'])
                route = Route(self,mode,sock,'http://'+cfg['host']+port)
            except Exception:
                sock.close()
                raise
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
                self.devices[ident] = dict(id=ident,mode=mode,name=result['name'])
                try:
                    self.save()
                except Exception:
                    self.devices.pop(ident)
                    self.auth.sessions.pop(digest(secret),None)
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
        if action in ('interfaces','test-relay','test-private','configure-private'):
            return self.connection_settings(action,payload or {})
        if action=='stop':
            with self.lock:
                if self.grant:
                    session = self.grant.session
                    session['windowsStopped'] = True
                    session['autoEnter'] = False
                    self.stop_window()
                    if not self._flush_paired(session):
                        return self.snapshot('共享已停止，但停止状态尚未保存。系统将自动重试，请在重启前确认或移除该设备')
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
            if action in ('pair','clear') and self.enabled and 'mode' in data and not data.get('automatic'):
                with self.lock:
                    require(data['mode'] in ('relay','wifi','tailscale'))
                    if self.preferred_mode != data['mode']:
                        self.preferred_mode = data['mode']
                        self.save()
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
                            if self.relay_pairing_full():
                                return self.snapshot(f'已达中继设备上限（{RELAY_DEVICE_LIMIT} 台），请先移除一台设备。')
                            route = self.routes.get(mode)
                            if route and route.reason in ('relay_denied','relay_certificate'):
                                self.drop(mode,keep=True)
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
                        self.reasons[mode] = 'private_offline' if self.private else 'tailscale_offline'
            with self.lock:
                self.auth.expire()
                if action=='enter' and not self.enabled:
                    self.enabled = True
                    self.save()
                if action in ('close','clear','toggle'):
                    self.auth.cancel()
                if action=='toggle':
                    self.enabled = not self.enabled
                    self.stop_window()
                    if not self.enabled:
                        # Pausing closes the tunnel but keeps the paired phones
                        # valid, so resuming needs no new scan.
                        self.auth.cancel()
                        for mode in list(self.routes):
                            self.drop(mode,keep=True)
                        self.relay_retry = 0.0
                    self.save()
                if action in ('allow','deny'):
                    if self.auth.ticket and self.auth.ticket['mode']=='relay':
                        unlocked()
                        require(not self.changes)
                    self.auth.decide(data['id'],action=='allow',write=True)
                    if action=='deny' and self.auth.ticket and self.auth.ticket['mode']=='relay':
                        self.auth.cancel()
                if action in ('rename','revoke'):
                    ident = data['deviceId']
                    row = self.devices[ident]
                    if action=='rename':
                        row['name'] = data['name'][:100]
                        self.save()
                    else:
                        error = self.revoke_device(ident)
                if not self.auth.ticket:
                    self.pair_card = None
            self.collect()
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

    def relay_pairing_full(self):
        return sum(session['mode']=='relay' for session in self.auth.sessions.values()) >= RELAY_DEVICE_LIMIT

    def snapshot(self,error):
        with self.lock:
            self.reasons['relay'] = self.relay_status()
            g = self.grant
            live = {s['device'] for s in self.auth.sessions.values()
                    if s['mode']!='relay' or '/v2/control' in s['channels']}
            return dict(private=self.private,preferred_mode=self.preferred_mode,
                issuing=bool(self.auth.ticket and not self.pair_card),
                relayDeviceLimit=RELAY_DEVICE_LIMIT if self.relay_pairing_full() else None,
                relay_url=self.relay_url,registration=registration(self.relay_identity),
                enabled=self.enabled, desktop='paused' if not self.enabled else 'connected',
                stopSave=('backup' if all(self._stop_saves.values()) else 'pending') if self._stop_saves else '',
                pairingReady=self.enabled,deviceManagementReady=True,error=error,routes=self.reasons.copy(),
                pair=self.pair_card if self.auth.ticket else None,alert=self.auth.alert,
                pending=[dict(id=r['id'],ip='云中继' if self.auth.ticket['mode']=='relay' else r['ip'],ua=r['ua']) for r in self.auth.pending.values() if 'write' not in r],
                devices=[dict(r,live=r['id'] in live,retry=r['id'] in self.devices_retry)
                         for r in self.devices.values()],
                sharing=dict(id=g.device,name=self.devices[g.device]['name'],window=g.item[-2],
                             control=bool(g.lease)) if g else None)
