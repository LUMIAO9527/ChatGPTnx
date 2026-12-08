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
from nx.remote_routes import PairProxy, _select_wifi_interface, local_certificate, pair_parameters, relay_configuration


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
        self.send_response(200)
        self.send_header('Content-Type','text/event-stream')
        self.end_headers()
        self.wfile.write(b'data: {"type":"ready"}\n\n')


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

    def test_routed_relay_maps_one_device_credential_and_keeps_sse(self):
        server = PairProxy(('127.0.0.1',0),'https://device.example.test',self.bridge.server_port,routed=True)
        self.addCleanup(server.close)
        connection = http.client.HTTPConnection('127.0.0.1',server.server_port)
        connection.request('GET','/v1/events',headers={'Host':'device.example.test','Cookie':'nx-device='+'t'*32})
        self.assertEqual(connection.getresponse().status,200)
        self.assertEqual(TestBridge.bridge_headers['Authorization'],'Bearer '+'t'*32)
        self.assertNotIn('Cookie',TestBridge.bridge_headers)
        connection.close()

    def test_authenticated_hosts_advertise_routes_without_another_pairing(self):
        routes = [{'mode': 'relay', 'origin': 'https://relay.example.test'},
                  {'mode': 'tailscale', 'origin': 'https://device.ts.net:10000'},
                  {'mode': 'wifi', 'origin': 'https://192.168.137.1:8767', 'wifiPrefix': 24}]
        private_cookie = 'nx-device=' + 't' * 32
        for via_relay in (False, True):
            server = PairProxy(('127.0.0.1', 0), 'https://device.example.test', self.bridge.server_port,
                               routes=lambda: routes, routed=via_relay)
            self.addCleanup(server.close)
            connection = http.client.HTTPConnection('127.0.0.1', server.server_port)
            connection.request('GET', '/v1/hosts', headers={'Host': 'device.example.test'})
            response = connection.getresponse()
            self.assertEqual(response.status, 401)
            self.assertNotIn('routes', json.load(response))
            connection.close()
            connection = http.client.HTTPConnection('127.0.0.1', server.server_port)
            headers = {'Host': 'device.example.test', 'Authorization': 'Bearer tablet'}
            if via_relay:
                headers['Cookie'] = private_cookie
            connection.request('GET', '/v1/hosts', headers=headers)
            response = connection.getresponse()
            self.assertEqual(response.status, 200)
            self.assertEqual(json.load(response), {'ok': True, 'hosts': [{'hostId': 'test'}], 'routes': routes})
            connection.close()

    def test_qr_has_selected_origin_and_keeps_secrets_out(self):
        config = relay_configuration({'endpoint':'https://relay.example.test','deviceOrigin':'https://device.example.test',
                                      'route':'a'*32,'key':'b'*64,'routed':True})
        url = pair_parameters('relay',config['device'],'single-use',config['route'],'certificate')
        self.assertEqual(parse_qs(urlsplit(url).query),
                         {'mode':['relay'],'pair':['single-use'],'route':['a'*32],'ca':['certificate']})
        self.assertNotIn(config['key'],url)
        self.assertEqual(pair_parameters('tailscale','https://device.ts.net','single-use'),
                         'https://device.ts.net/?pair=single-use')
        wifi = pair_parameters('wifi','https://192.168.137.1:8767','single-use',ca='certificate',prefix=24)
        self.assertEqual(parse_qs(urlsplit(wifi).query)['prefix'], ['24'])


if __name__ == '__main__':
    unittest.main()
