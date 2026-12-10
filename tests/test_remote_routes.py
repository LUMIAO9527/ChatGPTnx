"""Exercise the forwarding routes without using a desktop account."""
import http.client
import ipaddress
import json
from pathlib import Path
import ssl
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

sys.path.insert(0,str(Path(__file__).resolve().parents[1] / 'src'))
from nx.remote_routes import PairProxy, _select_wifi_interface, local_certificate, pair_parameters


class WifiInterfaceTests(unittest.TestCase):
    def test_prefers_the_shared_lan_over_a_hotspot_or_virtual_tunnel(self):
        def wire(address):
            return int.from_bytes(ipaddress.IPv4Address(address).packed, 'little')

        mask = '255.255.255.0'
        hotspot = ipaddress.IPv4Address('192.168.137.1')
        lan = (wire('10.8.3.20'), 8, wire(mask))
        access_point = (wire(hotspot), 15, wire(mask))
        default = (0, 0, 0, wire('10.8.3.1'), 8, 0, 0, 0, 0, 10)
        local = (wire('192.168.137.0'), wire(mask), 0, 0, 15, 0, 0, 0, 0, 0)
        expected_lan = ipaddress.IPv4Interface('10.8.3.20/24')

        tunnel = (wire('198.18.0.1'), 22, wire(mask))
        tunnel_route = (0, 0, 0, wire('198.18.0.2'), 22, 0, 0, 0, 0, 1)
        self.assertEqual(_select_wifi_interface([default, local, tunnel_route], [lan, access_point, tunnel]), expected_lan)
        self.assertIsNone(_select_wifi_interface([local], [access_point]))
        self.assertEqual(_select_wifi_interface([default], [lan, access_point]), expected_lan)
        self.assertEqual(_select_wifi_interface([default, local], [lan]), expected_lan)


class TestBridge(BaseHTTPRequestHandler):
    bridge_headers = {}
    def log_message(self,*_):
        pass
    def do_GET(self):
        type(self).bridge_headers = dict(self.headers)
        if self.path == '/v1/hosts':
            authenticated = self.headers.get('Authorization') == 'Bearer tablet'
            body = json.dumps({'ok': authenticated, 'hosts': [{'hostId': 'test'}] if authenticated else []}).encode()
            self.send_response(200 if authenticated else 401)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        if self.path in ('/', '/native.html'):
            body = PAGE
            self.send_response(200)
            self.send_header('Content-Type', 'text/html; charset=utf-8')
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        self.send_response(200)
        self.send_header('Content-Type','text/event-stream')
        self.end_headers()
        self.wfile.write(b'data: {"type":"ready"}\n\n')


PAGE = ('<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">'
        '<title>ChatGPT Remote</title><link rel="stylesheet" href="/mobile.css?v=8">'
        '</head><body class="native-app"><main id="nativeApp"></main>'
        '<script src="/native.js?v=9" defer></script></body></html>').encode('utf-8')


class PairingRoutesTests(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.TemporaryDirectory()
        self.addCleanup(self.root.cleanup)
        self.bridge = ThreadingHTTPServer(('127.0.0.1',0),TestBridge)
        self.addCleanup(self.bridge.server_close)
        self.addCleanup(self.bridge.shutdown)
        threading.Thread(target=self.bridge.serve_forever,daemon=True).start()

    def test_wifi_tls_preserves_events_and_isolates_management(self):
        ip = ipaddress.IPv4Address('127.0.0.1')
        cert,key,authority = local_certificate(Path(self.root.name),ip)
        server_tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        server_tls.load_cert_chain(cert,key)
        server = PairProxy(('127.0.0.1',0),'https://127.0.0.1',self.bridge.server_port,
                           subnet=ipaddress.IPv4Network('127.0.0.0/8'),tls=server_tls)
        self.addCleanup(server.close)
        trust = ssl.create_default_context(cafile=str(authority))
        with self.subTest('loopback proxy does not export management'):
            connection = http.client.HTTPSConnection('127.0.0.1',server.server_port,context=trust)
            connection.request('GET','/v1/manage',headers={'Host':'127.0.0.1'})
            self.assertEqual(connection.getresponse().status,404)
            connection.close()
        with self.subTest('stream and headers'):
            connection = http.client.HTTPSConnection('127.0.0.1',server.server_port,context=trust)
            connection.request('GET','/v1/events',headers={'Host':'127.0.0.1','Origin':'https://127.0.0.1',
              'Authorization':'Bearer example', 'Last-Event-ID':'previous','X-Management-Token':'private-only'})
            response = connection.getresponse()
            self.assertEqual(response.status,200)
            self.assertEqual(response.readline(),b'data: {"type":"ready"}\n')
            self.assertEqual(TestBridge.bridge_headers['Last-Event-ID'],'previous')
            self.assertNotIn('X-Management-Token',TestBridge.bridge_headers)
            self.assertNotIn('Origin',TestBridge.bridge_headers)
            connection.close()

    def test_certificate_trust_stays_the_same_across_lan_addresses(self):
        root = Path(self.root.name)
        _, _, authority = local_certificate(root, ipaddress.IPv4Address('192.168.0.5'))
        original = authority.read_bytes()
        _, _, new_authority = local_certificate(root, ipaddress.IPv4Address('10.0.0.6'))
        self.assertEqual(new_authority.read_bytes(),original)

    def test_authenticated_hosts_advertise_routes_without_another_pairing(self):
        routes = [{'mode': 'tailscale', 'origin': 'https://device.ts.net:10000'},
                  {'mode': 'wifi', 'origin': 'https://192.168.137.1:8767', 'wifiPrefix': 24}]
        server = PairProxy(('127.0.0.1', 0), 'https://device.example.test', self.bridge.server_port,
                           routes=lambda: routes)
        self.addCleanup(server.close)
        connection = http.client.HTTPConnection('127.0.0.1', server.server_port)
        connection.request('GET', '/v1/hosts', headers={'Host': 'device.example.test'})
        response = connection.getresponse()
        self.assertEqual(response.status, 401)
        self.assertNotIn('routes', json.load(response))
        connection.close()
        connection = http.client.HTTPConnection('127.0.0.1', server.server_port)
        connection.request('GET', '/v1/hosts', headers={'Host': 'device.example.test', 'Authorization': 'Bearer tablet'})
        response = connection.getresponse()
        self.assertEqual(response.status, 200)
        self.assertEqual(json.load(response), {'ok': True, 'hosts': [{'hostId': 'test'}], 'routes': routes})
        connection.close()

    def test_qr_has_selected_origin_and_transport_parameters(self):
        self.assertEqual(pair_parameters('tailscale','https://device.ts.net','single-use'),
                         'https://device.ts.net/?pair=single-use')
        wifi = pair_parameters('wifi','https://192.168.137.1:8767','single-use',ca='certificate',prefix=24)
        self.assertEqual(parse_qs(urlsplit(wifi).query),
                         {'pair':['single-use'],'mode':['wifi'],'ca':['certificate'],'prefix':['24']})


class MobileBridgeStub:
    def __init__(self):
        self.calls = []
    def status(self):
        self.calls.append(('status', None))
        return {'ok': True, 'accounts': [], 'current': {'name': 'w***@example.com'}, 'readAt': 1}
    def switch(self, payload):
        self.calls.append(('switch', payload))
        return {'ok': True, 'accepted': True, 'target': 'w***@example.com'}
    def resume(self, payload):
        self.calls.append(('resume', payload))
        return {'ok': True, 'enabled': payload.get('enabled') is True}


class MobileLayerTests(unittest.TestCase):
    """The ChatGPTnx layer served beside the upstream Remote client."""

    ORIGIN = 'https://device.example.test'
    HOST = 'device.example.test'

    def setUp(self):
        self.bridge = ThreadingHTTPServer(('127.0.0.1', 0), TestBridge)
        self.addCleanup(self.bridge.server_close)
        self.addCleanup(self.bridge.shutdown)
        threading.Thread(target=self.bridge.serve_forever, daemon=True).start()
        self.nx = MobileBridgeStub()
        self.proxy = PairProxy(('127.0.0.1', 0), self.ORIGIN, self.bridge.server_port, nx=self.nx,
                               enhance={'css': '.m-toast{bottom:8px}', 'js': 'window.NXLayer=1;'})
        self.addCleanup(self.proxy.close)

    def request(self, method, path, *, body=None, token='tablet', host=None, headers=None, raw=None):
        connection = http.client.HTTPConnection('127.0.0.1', self.proxy.server_port, timeout=5)
        try:
            sent = {'Host': host or self.HOST, **(headers or {})}
            if token:
                sent['Authorization'] = 'Bearer ' + token
            payload = raw if raw is not None else (json.dumps(body).encode() if body is not None else None)
            if payload is not None:
                sent['Content-Type'] = 'application/json'
            connection.request(method, path, body=payload, headers=sent)
            response = connection.getresponse()
            return response.status, dict(response.getheaders()), response.read()
        finally:
            connection.close()

    def test_authorization_comes_before_the_body_is_judged(self):
        # An unpaired caller learns nothing about its own payload: neither a
        # malformed body nor an oversized one may answer 400 before the 401.
        for raw in (b'not json at all', b'["list"]', b'x' * 9000):
            for path in ('/v1/nx/resume/toggle', '/v1/nx/accounts/switch'):
                status, _, body = self.request('POST', path, token=None, raw=raw)
                self.assertEqual(status, 401, path)
                self.assertEqual(json.loads(body)['code'], 'pairing_required')
        self.assertEqual(self.nx.calls, [])
        # A paired caller still gets the precise protocol error.
        self.assertEqual(self.request('POST', '/v1/nx/resume/toggle', raw=b'not json')[0], 400)
        self.assertEqual(self.request('POST', '/v1/nx/accounts/switch', raw=b'[]')[0], 400)
        self.assertEqual(self.request('POST', '/v1/nx/resume/toggle', raw=b'x' * 9000)[0], 400)
        self.assertEqual(self.nx.calls, [])

    def test_unpaired_callers_get_no_status_and_no_bridge_work(self):
        status, headers, body = self.request('GET', '/v1/nx/status', token=None)
        self.assertEqual(status, 401)
        self.assertEqual(json.loads(body), {'ok': False, 'code': 'pairing_required',
                                            'error': 'pairing_required'})
        self.assertEqual(self.nx.calls, [])
        status, _, _ = self.request('GET', '/v1/nx/status', token='expired')
        self.assertEqual(status, 401)
        self.assertEqual(self.nx.calls, [])

    def test_paired_phone_reads_status_and_writes_actions(self):
        status, headers, body = self.request('GET', '/v1/nx/status')
        self.assertEqual(status, 200)
        self.assertEqual(headers['Content-Type'], 'application/json; charset=utf-8')
        self.assertEqual(json.loads(body)['current']['name'], 'w***@example.com')
        self.assertEqual(self.nx.calls[0], ('status', None))
        status, _, body = self.request('POST', '/v1/nx/accounts/switch', body={'id': 'a' * 16})
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body)['accepted'], True)
        self.assertEqual(self.nx.calls[-1], ('switch', {'id': 'a' * 16}))
        status, _, body = self.request('POST', '/v1/nx/resume/toggle', body={'enabled': False})
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body), {'ok': True, 'enabled': False})
        self.assertEqual(self.nx.calls[-1], ('resume', {'enabled': False}))

    def test_mobile_endpoints_are_strict_about_method_and_size(self):
        self.assertEqual(self.request('POST', '/v1/nx/status', body={})[0], 405)
        self.assertEqual(self.request('GET', '/v1/nx/resume/toggle')[0], 405)
        self.assertEqual(self.request('POST', '/v1/nx/resume/toggle', body=[1, 2])[0], 400)
        huge = {'enabled': 'x' * 9000}
        self.assertEqual(self.request('POST', '/v1/nx/resume/toggle', body=huge)[0], 400)
        self.assertEqual(self.request('GET', '/v1/nx/status', host='other.example.test')[0], 403)
        self.assertEqual(self.nx.calls, [])

    def test_a_failing_bridge_is_reported_without_the_pairing_session(self):
        self.nx.status = lambda: (_ for _ in ()).throw(OSError('bridge down'))
        status, _, body = self.request('GET', '/v1/nx/status')
        self.assertEqual(status, 503)
        value = json.loads(body)
        self.assertFalse(value['ok'])
        self.assertNotIn('bridge down', body.decode('utf-8'))

    def test_upstream_page_gains_one_link_and_one_script(self):
        status, headers, body = self.request('GET', '/native.html')
        self.assertEqual(status, 200)
        text = body.decode('utf-8')
        self.assertIn('<link rel="stylesheet" href="/nx-enhance.css"></head>', text)
        self.assertIn('<script src="/nx-enhance.js" defer></script></body>', text)
        self.assertIn('<title>ChatGPT Remote</title>', text)
        self.assertIn('href="/mobile.css?v=8"', text)
        self.assertEqual(int(headers['Content-Length']), len(body))
        again = self.request('GET', '/')[2].decode('utf-8')
        self.assertEqual(again.count('/nx-enhance.css'), 1)
        self.assertEqual(again.count('/nx-enhance.js'), 1)

    def test_the_overlay_is_served_by_the_proxy_itself(self):
        status, headers, body = self.request('GET', '/nx-enhance.css')
        self.assertEqual(status, 200)
        self.assertEqual(headers['Content-Type'], 'text/css; charset=utf-8')
        self.assertEqual(headers['X-Content-Type-Options'], 'nosniff')
        self.assertEqual(body, b'.m-toast{bottom:8px}')
        status, headers, body = self.request('GET', '/nx-enhance.js')
        self.assertEqual(status, 200)
        self.assertEqual(headers['Content-Type'], 'application/javascript; charset=utf-8')
        self.assertEqual(body, b'window.NXLayer=1;')

    def test_a_proxy_without_assets_leaves_upstream_pages_untouched(self):
        plain = PairProxy(('127.0.0.1', 0), self.ORIGIN, self.bridge.server_port)
        self.addCleanup(plain.close)
        connection = http.client.HTTPConnection('127.0.0.1', plain.server_port, timeout=5)
        try:
            connection.request('GET', '/native.html', headers={'Host': self.HOST})
            response = connection.getresponse()
            self.assertEqual(response.status, 200)
            self.assertEqual(response.read(), PAGE)
            connection.close()
            connection = http.client.HTTPConnection('127.0.0.1', plain.server_port, timeout=5)
            connection.request('GET', '/nx-enhance.css', headers={'Host': self.HOST})
            self.assertEqual(connection.getresponse().status, 404)
        finally:
            connection.close()


if __name__ == '__main__':
    unittest.main()
