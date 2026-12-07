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
from nx.remote_routes import PairProxy, local_certificate, pair_parameters, relay_configuration


class TestBridge(BaseHTTPRequestHandler):
    bridge_headers = {}
    def log_message(self,*_):
        pass
    def do_GET(self):
        type(self).bridge_headers = dict(self.headers)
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
        cert,key = local_certificate(Path(self.root.name),ip)
        server_tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        server_tls.load_cert_chain(cert,key)
        server = PairProxy(('127.0.0.1',0),'https://127.0.0.1',self.bridge.server_port,
                           subnet=ipaddress.IPv4Network('127.0.0.0/8'),tls=server_tls)
        self.addCleanup(server.close)
        trust = ssl.create_default_context(cafile=str(cert))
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

    def test_routed_relay_maps_one_device_credential_and_keeps_sse(self):
        server = PairProxy(('127.0.0.1',0),'https://device.example.test',self.bridge.server_port,routed=True)
        self.addCleanup(server.close)
        connection = http.client.HTTPConnection('127.0.0.1',server.server_port)
        connection.request('GET','/v1/events',headers={'Host':'device.example.test','Cookie':'nx-device='+'t'*32})
        self.assertEqual(connection.getresponse().status,200)
        self.assertEqual(TestBridge.bridge_headers['Authorization'],'Bearer '+'t'*32)
        self.assertNotIn('Cookie',TestBridge.bridge_headers)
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


if __name__ == '__main__':
    unittest.main()
