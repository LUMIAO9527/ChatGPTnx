"""Own the packaged Remote bridge and its network routes."""
from __future__ import annotations

from contextlib import closing, contextmanager
import ctypes
import http.client
import io
import json
import os
from pathlib import Path
import re
import secrets
import socket
import ssl
import subprocess
import sys
import threading
import time
from urllib.parse import urlsplit

from .credentials import assert_safe_path, secure_path
from .storage import atomic_bytes
from .remote_routes import PairProxy, WIFI_PORT, local_certificate, pair_parameters, pem_link, wifi_interface

NO_WINDOW = 0x08000000
FUNNEL_PORT = 10000
HOST_ENV = 'CHATGPT_REMOTE_DESKTOP_HOST_CONFIG'
# A Wi-Fi pairing request keeps the LAN listener alive long enough for the
# person to scan the code, then the port closes again unless a Wi-Fi device
# was actually paired.
WIFI_DEMAND_SECONDS = 600.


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


def query_json(connection, path, payload=None, headers=None):
    try:
        request_headers = {'Accept': 'application/json', **(headers or {})}
        data = None
        if payload is not None:
            request_headers['Content-Type'] = 'application/json'
            data = json.dumps(payload, ensure_ascii=False).encode('utf-8')
        connection.request('POST' if data is not None else 'GET', path, data, request_headers)
        response = connection.getresponse()
        value = json.loads(response.read(512 * 1024 + 1))
        if response.status != 200 or not isinstance(value, dict) or value.get('ok') is not True:
            raise OSError('remote_request_failed')
        return value
    finally:
        connection.close()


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


class Remote:
    def __init__(self, paths):
        self.paths = paths
        self.root = paths.data / 'remote'
        self.profile = self.root / 'desktop'
        self.data = self.root / 'bridge'
        self.settings = self.root / 'preferences.json'
        self.token = self.profile / 'runtime-capability'
        self.adapter = paths.resources / 'remote' / 'ChatGPTRemote.Native.exe'
        self.tailscale = Path(os.environ.get('ProgramFiles', r'C:\Program Files')) / 'Tailscale' / 'tailscale.exe'
        self._lock = threading.RLock()
        self._stop = threading.Event()
        self._worker = None
        self._bridge = self._route = None
        self._funnel_proxy = None
        self._published_routes = []
        self._switching = False
        self._origin = ''
        self._ready = False
        self._ticket = None
        self._retry_at = 0.
        self._route_reason = 'network'
        self._devices = []
        self._wifi = None
        self._wifi_link = None
        self._wifi_devices = set()
        self._wifi_want_until = 0.
        self._wifi_ca = ''
        self._wifi_authority = None
        self._wifi_certificate_mtime = None
        self._wifi_check_at = 0.
        self._wifi_reason = 'wifi_unavailable'
        self._next_aux = 0.
        self._proxy_factory = PairProxy
        self._enhance = None
        self._settling = False
        self.bridge = None
        self.tailscale_enabled = False
        try:
            saved = json.loads(assert_safe_path(self.settings).read_text(encoding='utf-8'))
            self.enabled = saved.get('enabled') is True
            self.tailscale_enabled = saved.get('tailscaleEnabled') is True
            self.host_id = saved.get('hostId', '')
            self.port = saved.get('port', 0)
            if not re.fullmatch(r'nx-[0-9a-f]{32}', self.host_id) or type(self.port) is not int or not 1024 <= self.port <= 65535:
                raise ValueError('invalid_remote_settings')
            self._devices = self._saved_devices()
            saved_wifi = saved.get('wifiDevices')
            if isinstance(saved_wifi, list):
                self._wifi_devices = {value for value in saved_wifi
                                      if isinstance(value, str) and 0 < len(value) <= 64}
        except (OSError, ValueError, AttributeError, TypeError):
            self.enabled = False
            self.host_id, self.port = '', 0

    def _saved_devices(self):
        import sqlite3

        database = assert_safe_path(self.data / 'native.sqlite3')
        if not database.is_file():
            return []
        try:
            with closing(sqlite3.connect(database.as_uri() + '?mode=ro', uri=True, timeout=.3)) as conn:
                return [{'id': ident, 'name': name}
                        for ident, name in conn.execute('SELECT id,name FROM devices ORDER BY rowid')]
        except sqlite3.Error:
            return []

    def _prepare(self):
        for folder in (self.root, self.profile, self.data):
            assert_safe_path(folder).mkdir(parents=True, exist_ok=True)
            secure_path(folder)
        if not self.port:
            with socket.socket() as reservation:
                reservation.bind(('127.0.0.1', 0))
                self.port = reservation.getsockname()[1]
        if not self.host_id:
            self.host_id = 'nx-' + secrets.token_hex(16)
        if not self.token.is_file():
            atomic_bytes(assert_safe_path(self.token), secrets.token_urlsafe(48).encode('ascii'), private=True)

    def _save(self):
        self._prepare()
        private_json(self.settings, {'enabled': self.enabled, 'hostId': self.host_id, 'port': self.port,
                                     'tailscaleEnabled': self.tailscale_enabled,
                                     'wifiDevices': sorted(self._wifi_devices)})

    def _mobile_assets(self):
        """The ChatGPTnx mobile layer, served by the proxy beside upstream pages."""
        if self._enhance is None:
            try:
                self._enhance = {name: assert_safe_path(self.paths.resources / name).read_text(encoding='utf-8')
                                 for name in ('remote-mobile.css', 'remote-mobile.js')}
            except OSError:
                self._enhance = {}
        return self._enhance or None

    def _open_proxy(self, address, origin, port, **options):
        return self._proxy_factory(address, origin, port, routes=self._route_catalog,
                                   nx=self.bridge, enhance=self._mobile_assets(), **options)

    def start(self):
        with self._lock:
            if self._worker is None:
                self._worker = threading.Thread(target=self._run, name='nx-remote', daemon=True)
                self._worker.start()

    def close(self):
        self._stop.set()
        with self._lock:
            self._close_children()

    def _close_children(self):
        self._stop_aux()
        self._stop_funnel()
        stop_child(self._bridge)
        self._bridge = None
        self._ready = False
        self._ticket = None
        self._published_routes = []

    @contextmanager
    def account_change(self):
        with self._lock:
            if self.enabled:
                self._close_children()
            self._switching = True
        try:
            yield
        finally:
            with self._lock:
                self._switching = False

    def _tailscale_json(self, *args):
        with system_dll_search():
            result = subprocess.run([str(self.tailscale), *args], capture_output=True, check=True,
                                    timeout=2, creationflags=NO_WINDOW)
        return json.loads(result.stdout)

    def _find_origin(self):
        if not self.tailscale_enabled:
            self._route_reason = 'tailscale_disabled'
            return ''
        if not self.tailscale.is_file():
            self._route_reason = 'tailscale_missing'
            return ''
        value = self._tailscale_json('status', '--json')
        host = value.get('Self', {}).get('DNSName', '').rstrip('.').lower()
        if value.get('BackendState') != 'Running' or not re.fullmatch(r'[a-z0-9.-]+\.ts\.net', host):
            self._route_reason = 'tailscale_offline'
            return ''
        self._route_reason = 'network'
        return f'https://{host}:{FUNNEL_PORT}'

    def _bridge_port(self):
        if not self._bridge or self._bridge[0].poll() is not None:
            raise OSError('bridge_stopped')
        path = assert_safe_path(self.data / 'server.json')
        state = json.loads(path.read_text(encoding='utf-8'))
        url = urlsplit(state.get('url', ''))
        if (state.get('pid') != self._bridge[0].pid or state.get('hostId') != self.host_id or
                url.scheme != 'http' or url.netloc != f'127.0.0.1:{url.port}' or not url.port):
            raise OSError('bridge_state_mismatch')
        return url.port

    def _admin(self, path='/v1/manage', payload=None):
        port = self._bridge_port()
        key = assert_safe_path(self.data / 'management-token').read_text(encoding='ascii').strip()
        return query_json(http.client.HTTPConnection('127.0.0.1', port, timeout=1.2), path, payload,
                          {'X-Management-Token': key})

    def _set_devices(self, result):
        previous = {device.get('id') for device in self._devices}
        ticket = self._ticket
        self._devices = result['devices']
        live = {device.get('id') for device in self._devices}
        live.discard(None)
        if ticket and not result['ticketPending']:
            self._ticket = None
            if ticket.get('mode') == 'wifi':
                # The code is spent either way, so the temporary request for
                # the LAN port ends here; only a recorded device keeps it.
                self._wifi_want_until = 0.
                fresh = live - previous
                if fresh:
                    self._wifi_devices |= fresh
                    self._remember_wifi_devices()
        elif not self._wifi_devices <= live:
            # Only an authoritative upstream list may prune the roster.
            self._wifi_devices &= live
            self._remember_wifi_devices()
        self._settle_wifi()

    def _remember_wifi_devices(self):
        try:
            self._save()
        except OSError:
            pass

    def _wifi_demand(self):
        """A LAN listener exists only for a Wi-Fi phone or an explicit code."""
        return bool(self._wifi_devices) or time.monotonic() < self._wifi_want_until

    def _settle_wifi(self):
        """Close the LAN listener the moment nothing needs it any more."""
        if self._settling:
            return
        self._settling = True
        try:
            if not self._wifi_devices and time.monotonic() >= self._wifi_want_until:
                self._wifi_want_until = 0.
            if not self._wifi_demand():
                self._close_wifi()
        finally:
            self._settling = False

    def _forget_expired_ticket(self):
        """A timed-out pairing code must never keep the LAN port open."""
        if not self._ticket or self._ticket['expiresAt'] > time.time():
            return False
        wifi = self._ticket.get('mode') == 'wifi'
        self._ticket = None
        if wifi:
            self._wifi_want_until = 0.
            self._settle_wifi()
        return True

    def wifi_listening(self):
        """True while a non-loopback LAN listener is open."""
        return bool(self._wifi)

    def _poll_route(self):
        if not self._origin:
            return
        port = self._bridge_port()
        if self._route and self._route[0].poll() is not None:
            self._stop_funnel()
            self._route_reason = 'funnel_unavailable'
            self._retry_at = time.monotonic() + 8
        if not self._route:
            self._ready = False
        if not self._route and time.monotonic() >= self._retry_at:
            existing = self._tailscale_json('serve', 'status', '--json') or {}
            configs = [existing, *(existing.get('Foreground') or {}).values()]
            if any(str(FUNNEL_PORT) in (config.get('TCP') or {}) for config in configs):
                self._route_reason = 'route_busy'
                self._retry_at = time.monotonic() + 8
                return
            self._route_reason = 'network'
            self._funnel_proxy = self._open_proxy(('127.0.0.1', 0), self._origin, port)
            try:
                self._route = start_child([str(self.tailscale), 'funnel', '--yes', f'--https={FUNNEL_PORT}',
                                           f'http://127.0.0.1:{self._funnel_proxy.server_port}'])
            except Exception:
                self._stop_funnel()
                raise
        if self._route:
            target = urlsplit(self._origin)
            value = query_json(http.client.HTTPSConnection(target.hostname, target.port, timeout=1.5), '/v1/health')
            self._ready = value.get('hostId') == self.host_id

    def _stop_funnel(self):
        stop_child(self._route)
        self._route = None
        if self._funnel_proxy:
            self._funnel_proxy.close()
            self._funnel_proxy = None

    def _stop_aux(self):
        if self._wifi:
            self._wifi.close()
        self._wifi = None
        self._wifi_link = None
        # The persisted Wi-Fi roster survives a bridge restart: it is the only
        # record that lets an already paired phone be listened for again.
        self._wifi_want_until = 0.
        self._wifi_ca = ''
        self._wifi_authority = None
        self._wifi_certificate_mtime = None
        self._wifi_check_at = 0.
        self._wifi_reason = 'wifi_unavailable'
        self._next_aux = 0.

    def _poll_aux(self):
        if time.monotonic() < self._next_aux:
            return
        port = self._bridge_port()
        self._next_aux = time.monotonic() + 12
        try:
            link = wifi_interface()
            self._wifi_link = link
            if not link:
                self._close_wifi()
                self._wifi_reason = 'wifi_unavailable'
                return
            # Startup stays loopback-only: Windows asks for a firewall rule
            # every time a new build listens on a LAN address, and the app has
            # no reason to open one before a phone actually pairs over Wi-Fi.
            if not self._wifi_demand():
                self._close_wifi()
                self._wifi_reason = 'ready'
                return
            self._listen_wifi(link, port)
            self._wifi_reason = 'ready' if self._wifi else 'wifi_unavailable'
        except (OSError, ValueError, subprocess.SubprocessError):
            self._wifi_reason = 'wifi_error'

    def _listen_wifi(self, link, port):
        changed = bool(not self._wifi or self._wifi.server_address[0] != str(link.ip)
                       or self._wifi.subnet != link.network)
        if not changed and time.monotonic() < self._wifi_check_at:
            return
        cert, key, authority = local_certificate(self.root, link.ip)
        certificate_mtime = cert.stat().st_mtime_ns
        if changed or certificate_mtime != self._wifi_certificate_mtime:
            tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            tls.minimum_version = ssl.TLSVersion.TLSv1_2
            tls.load_cert_chain(cert, key)
            if self._wifi:
                self._close_wifi()
            self._wifi = self._open_proxy((str(link.ip), WIFI_PORT), f'https://{link.ip}:{WIFI_PORT}',
                                          port, subnet=link.network, tls=tls)
            self._wifi_authority = authority
            self._wifi_ca = pem_link(authority.read_text(encoding='ascii'))
            self._wifi_certificate_mtime = certificate_mtime
        self._wifi_check_at = time.monotonic() + 86400

    def _open_wifi(self):
        """Bind the LAN port for the pairing code the person just requested."""
        link = self._wifi_link or wifi_interface()
        self._wifi_link = link
        if not link:
            self._wifi_reason = 'wifi_unavailable'
            return False
        if (self._wifi and getattr(self._wifi, 'server_address', ('',))[0] == str(link.ip)
                and self._wifi.subnet == link.network):
            self._wifi_reason = 'ready'
            return True
        try:
            self._listen_wifi(link, self._bridge_port())
        except (OSError, ValueError):
            self._wifi_reason = 'wifi_error'
            return False
        self._wifi_reason = 'ready' if self._wifi else 'wifi_unavailable'
        return bool(self._wifi)

    def _close_wifi(self):
        if not self._wifi:
            return
        self._wifi.close()
        self._wifi = None
        self._wifi_ca = ''
        self._wifi_authority = None
        if self._ticket and self._ticket['mode'] == 'wifi':
            try:
                self._cancel()
            except (OSError, ValueError, KeyError, http.client.HTTPException):
                self._ticket = None

    def _routes(self):
        return {
            'tailscale': 'ready' if self._ready else self._route_reason,
            'wifi': self._wifi_reason,
        }

    def _route_catalog(self):
        return self._published_routes

    def _discover_routes(self):
        routes = []
        if self._ready and self._origin:
            routes.append({'mode': 'tailscale', 'origin': self._origin})
        if self._wifi_reason == 'ready' and self._wifi:
            routes.append({'mode': 'wifi', 'origin': self._wifi.origin, 'ca': self._wifi_ca,
                           'wifiPrefix': self._wifi.subnet.prefixlen})
        self._published_routes = routes

    def _tick(self):
        if self._switching or not self.enabled or not self.adapter.is_file():
            return
        if not self._bridge or self._bridge[0].poll() is not None:
            self._close_children()
            self._prepare()
            try:
                self._origin = self._find_origin()
            except (OSError, ValueError, subprocess.SubprocessError):
                self._origin = ''
                self._route_reason = 'tailscale_offline'
            env = os.environ.copy()
            env.pop(HOST_ENV, None)
            args = [str(self.adapter), '--server', 'serve', '--data-dir', str(self.data), '--port', '0',
                    '--host-id', self.host_id, '--endpoint', f'ws://127.0.0.1:{self.port}',
                    '--native-token-file', str(self.token), '--desktop-host-status',
                    str(self.profile / 'desktop-listener.json')]
            if self._origin:
                args += ['--public-url', self._origin]
            self._bridge = start_child(args, env=env)
        elif self.tailscale_enabled and not self._origin and time.monotonic() >= self._retry_at:
            self._retry_at = time.monotonic() + 8
            self._origin = self._find_origin()
        self._forget_expired_ticket()
        self._settle_wifi()
        self._poll_aux()
        self._poll_route()

    def _run(self):
        while not self._stop.is_set():
            with self._lock:
                if self._stop.is_set():
                    return
                try:
                    self._tick()
                except (OSError, ValueError, KeyError, http.client.HTTPException, subprocess.SubprocessError):
                    self._ready = False
                self._discover_routes()
            self._stop.wait(1.5)

    def _desktop_connection(self, desktop_running):
        if desktop_running is not True:
            return 'closed' if desktop_running is False else 'connecting'
        if not self._managed_runtime_running():
            return 'unshared'
        try:
            health = query_json(http.client.HTTPConnection('127.0.0.1', self._bridge_port(), timeout=1.2),
                                '/v1/health')
            if health.get('connectionError') in ('account_unavailable', 'account_identity_unavailable'):
                return 'account'
        except (OSError, ValueError, KeyError, http.client.HTTPException):
            pass
        return 'connecting'

    def _managed_runtime_running(self):
        import win32api
        import win32con
        import win32event
        import win32process

        path = assert_safe_path(self.profile / 'desktop-listener.json')
        try:
            proof = json.loads(path.read_text(encoding='utf-8'))
            pid = proof['pid']
            if proof['endpoint'] != f'ws://127.0.0.1:{self.port}' or type(pid) is not int or pid <= 0:
                return False
            access = win32con.PROCESS_QUERY_LIMITED_INFORMATION | win32con.SYNCHRONIZE
            process = win32api.OpenProcess(access, False, pid)
            try:
                started = win32process.GetProcessTimes(process)['CreationTime'].timestamp()
                return (started <= path.stat().st_mtime
                        and win32event.WaitForSingleObject(process, 0) == win32event.WAIT_TIMEOUT)
            finally:
                process.Close()
        except (OSError, ValueError, TypeError, KeyError, win32api.error):
            return False

    def _status(self, desktop_running=None):
        reason = 'paused'
        desktop = 'paused'
        pairing_ready = device_management_ready = False
        if self.enabled:
            if self._switching:
                reason = desktop = 'switching'
            elif not self.adapter.is_file():
                reason = desktop = 'package'
            else:
                desktop = 'closed' if desktop_running is False else 'connecting'
                try:
                    value = self._admin()
                    self._set_devices(value)
                    device_management_ready = True
                    pairing_ready = value.get('pairingReady', value['accountReady'])
                    if value['accountReady']:
                        desktop = 'connected'
                        reason = 'ready' if 'ready' in self._routes().values() else self._route_reason
                    else:
                        reason = 'desktop'
                        desktop = self._desktop_connection(desktop_running)
                except (OSError, ValueError, KeyError, http.client.HTTPException):
                    reason = 'starting'
        self._forget_expired_ticket()
        return {'enabled': self.enabled, 'reason': reason, 'desktop': desktop,
                'devices': self._devices, 'pair': self._ticket, 'routes': self._routes(),
                'wifiListening': self.wifi_listening(),
                'pairingReady': pairing_ready, 'deviceManagementReady': device_management_ready}

    def _issue(self, mode='tailscale'):
        if mode not in ('tailscale', 'wifi'):
            raise OSError('pairing_not_ready')
        # Raise or drop the demand before any status sweep: a Wi-Fi code must
        # not close and reopen the same listener inside one request, and a
        # Tailscale code must not keep a Wi-Fi port alive.
        self._wifi_want_until = time.monotonic() + WIFI_DEMAND_SECONDS if mode == 'wifi' else 0.
        try:
            status = self._status()
            if not status['pairingReady']:
                raise OSError('pairing_not_ready')
            if status['routes'].get(mode) != 'ready':
                raise OSError('pairing_route_not_ready')
            if mode == 'wifi' and not self._open_wifi():
                raise OSError('pairing_route_not_ready')
            target, ca = (self._wifi.origin, self._wifi_ca) if mode == 'wifi' else (self._origin, '')
            value = self._admin('/v1/pair', {'action': 'ticket', 'followAccount': True})
            prefix = self._wifi.subnet.prefixlen if mode == 'wifi' else None
            url = pair_parameters(mode,target,value['ticket'],ca=ca,prefix=prefix)
            qr = qr_image(url)
            # Read the lifetime inside the same guard: a response without it is
            # a failed request, not a ticket of unknown length.
            expires_at = int(time.time()) + int(value['expiresIn'])
        except (OSError, ValueError, KeyError, TypeError, http.client.HTTPException):
            # A failed ticket must not leave the LAN port listening for a code
            # that does not exist.
            if mode == 'wifi':
                self._wifi_want_until = 0.
                self._settle_wifi()
            raise
        self._ticket = {'url': url, 'qr': qr, 'mode': mode, 'expiresAt': expires_at}

    def request(self, action='status', payload=None, *, desktop_running=None):
        with self._lock:
            try:
                if self._switching and action != 'status':
                    raise OSError('account_switch_in_progress')
                if action == 'toggle':
                    if not self.adapter.is_file():
                        raise OSError('remote_package_missing')
                    self.enabled = not self.enabled
                    try:
                        self._save()
                    except Exception:
                        self.enabled = not self.enabled
                        raise
                    if not self.enabled:
                        self._close_children()
                elif action == 'pair':
                    self._issue(payload.get('mode','tailscale') if isinstance(payload,dict) else 'tailscale')
                elif action == 'enable-tailscale':
                    previous = self.tailscale_enabled
                    self.tailscale_enabled = True
                    try:
                        self._save()
                    except Exception:
                        self.tailscale_enabled = previous
                        raise
                    self._route_reason = 'network'
                    self._retry_at = 0.
                elif action == 'export-wifi-certificate' and isinstance(payload,dict):
                    authority = self._wifi_authority
                    if authority is None:
                        link = self._wifi_link or wifi_interface()
                        if not link:
                            raise OSError('wifi_unavailable')
                        _, _, authority = local_certificate(self.root, link.ip)
                    path = assert_safe_path(Path(payload['path']))
                    if path.suffix.casefold() != '.cer':
                        raise ValueError('wifi_certificate_extension')
                    data = ssl.PEM_cert_to_DER_cert(authority.read_text(encoding='ascii'))
                    atomic_bytes(path,data)
                elif action == 'recheck':
                    # Retry the routes immediately instead of waiting for the
                    # next background attempt.
                    self._retry_at = 0.
                    self._next_aux = 0.
                    self._wifi_check_at = 0.
                    self._route_reason = 'network'
                    self._settle_wifi()
                    if self.enabled and self._wifi_demand():
                        self._open_wifi()
                elif action == 'close':
                    self._cancel()
                elif action in ('rename', 'revoke') and isinstance(payload, dict):
                    body = dict(payload)
                    body['action'] = action
                    self._set_devices(self._admin(payload=body))
                elif action != 'status':
                    raise ValueError('invalid_remote_action')
                return self._status(desktop_running)
            except (OSError, ValueError, KeyError, http.client.HTTPException, subprocess.SubprocessError):
                return {**self._status(desktop_running), 'error': '操作未完成，请重试'}

    def _cancel(self):
        try:
            if self._ticket:
                self._set_devices(self._admin(payload={'action': 'cancelTicket'}))
        finally:
            # The temporary request for a code ends here whatever happens: an
            # already paired phone keeps the port through its roster entry, but
            # it must never inherit the cancelled code's ten-minute window.
            self._ticket = None
            self._wifi_want_until = 0.
            self._settle_wifi()
