"""Exercise the v2 routes without using a desktop account."""
import http.client
import base64
import hashlib
import ipaddress
import re
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0,str(Path(__file__).resolve().parents[1] / 'src'))
from nx.remote_routes import _select_wifi_interface
from nx.remote_auth import COOKIE_MAX_AGE


class WifiInterfaceTests(unittest.TestCase):
    def test_virtual(self):
        from nx.remote_routes import private_config
        from unittest.mock import patch
        row = dict(id='virtual',ip='10.8.0.1',network='10.8.0.1/32')
        with patch('nx.remote_routes.adapters',return_value=[row]):
            for cidr in ('','0.0.0.0/0','8.8.8.8/32','10.0.0.0/8'):
                with self.assertRaises(ValueError):
                    private_config(dict(id='virtual',cidr=cidr))
            with patch('nx.remote_routes.Listener') as listen:
                private_config(dict(id='virtual',cidr='10.9.0.2/32'))
                self.assertEqual(listen.call_args.args[:2],('10.8.0.1',8767))

    def test_manual_binding_and_roaming(self):
        from nx.remote_routes import private_config
        from unittest.mock import patch
        row = dict(id='nic',ip='10.8.0.1',network='10.8.0.0/24')
        with patch('nx.remote_routes.adapters',return_value=[row]), patch('nx.remote_routes.Listener',side_effect=OSError):
            with self.assertRaises(OSError):
                private_config(dict(id='nic'))
            cfg = private_config(dict(id='nic'),current=('10.8.0.1',8767))
            self.assertEqual(cfg['cidr'],row['network'])
            with patch('nx.remote_routes.resolve',return_value=[(2,1,6,'',('8.8.8.8',0))]),self.assertRaises(ValueError):
                private_config(dict(cfg,host='vpn.example'))
            row['id'] = 'changed-network'
            with self.assertRaises(ValueError):
                private_config(cfg,check=False)

    def test_campus_and_excluded_ranges(self):
        def select(ip):
            entry = ipaddress.IPv4Interface(ip + '/21')
            def wire(addr):
                return int.from_bytes(addr.packed, 'little')
            route = (0, 0, 0, wire(entry.network[1]), 25, 0, 0, 0, 0, 10)
            return _select_wifi_interface([route], [(wire(entry.ip), 25, wire(entry.netmask))])

        self.assertEqual(select('183.172.21.253'), ipaddress.IPv4Interface('183.172.21.253/21'))
        for ip in ('100.64.0.2', '198.19.0.2', '127.0.0.2', '169.254.1.2', '224.1.2.3', '240.0.0.2'):
            self.assertIsNone(select(ip), ip)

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



sys.path.insert(0,str(Path(__file__).resolve().parents[1]/'tools'))
from build_mobile_harness import fixture


class AssetTests(unittest.TestCase):
    """The phone must never keep running a cached build of the page."""

    def setUp(self):
        import ipaddress, shutil, tempfile
        from types import SimpleNamespace
        from nx.remote_routes import Listener, Route
        from nx.remote_assets import FILES
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        mobile = root/'remote-mobile'
        mobile.mkdir()
        for name in FILES:
            source = Path(__file__).resolve().parents[1]/'src/ui'/('' if name=='tokens.css' else 'remote-mobile')/name
            shutil.copy(source,mobile/name)
        owner = SimpleNamespace(paths=SimpleNamespace(resources=root),stream=lambda ws: None)
        sock = Listener('127.0.0.1',0,ipaddress.ip_network('127.0.0.1/32'))
        self.origin = 'http://127.0.0.1:'+str(sock.getsockname()[1])
        self.route = Route(owner,'wifi',sock,self.origin)
        self.route.enabled = True
        self.addCleanup(self.route.close)

    def get(self,path):
        c = http.client.HTTPConnection(self.origin[7:],timeout=3)
        try:
            c.request('GET',path,headers={'Origin':self.origin})
            response = c.getresponse()
            return response.status,dict(response.getheaders()),response.read()
        finally:
            c.close()

    def test_reviewed_source_pin_matches_both_servers_and_line_endings(self):
        from nx.remote_assets import FILES, SOURCE_SHA256, source_digest
        root = Path(__file__).resolve().parents[1]
        relay = (root/'tools/nx-relay/server.mjs').read_text(encoding='utf-8')
        self.assertIn("source.digest('hex') === '"+SOURCE_SHA256+"'",relay)
        mobile = self.route.owner.paths.resources/'remote-mobile'
        files = {n:(mobile/n).read_bytes().replace(b'\r\n',b'\n') for n in FILES}
        self.assertEqual(source_digest(files),SOURCE_SHA256)
        self.assertEqual(source_digest({n:b.replace(b'\n',b'\r\n') for n,b in files.items()}),SOURCE_SHA256)

    def test_build_rejects_stale_delivery_or_relay(self):
        from build import check_mobile_assets
        from nx.remote_assets import SOURCE_SHA256
        root = Path(__file__).resolve().parents[1]
        mobile = self.route.owner.paths.resources/'remote-mobile'
        relay = root/'tools/nx-relay/server.mjs'
        check_mobile_assets(mobile,relay)
        stale = mobile.parent/'server.mjs'
        stale.write_bytes(relay.read_bytes().replace(SOURCE_SHA256.encode(),b'0'*64))
        with self.assertRaises(RuntimeError):
            check_mobile_assets(mobile,stale)
        (mobile/'viewport.js').write_bytes(b'older content')
        with self.assertRaises(RuntimeError):
            check_mobile_assets(mobile,relay)

    def test_source_damage_rejected_before_version_and_sri_are_generated(self):
        from nx.remote_assets import FILES
        for name in FILES:
            path = self.route.owner.paths.resources/'remote-mobile'/name
            data = path.read_bytes()
            mid = len(data)//2
            for broken in (None,b'',data[:-16],data[:mid]+data[mid+16:]):
                with self.subTest(name=name,size=None if broken is None else len(broken)):
                    if broken is None:
                        path.unlink()
                    else:
                        path.write_bytes(broken)
                    code,headers,body = self.get('/')
                    self.assertEqual(code,503)
                    self.assertIn('no-store',headers['Cache-Control'])
                    self.assertIn(b'<style>body{color-scheme:light dark',body)
                    self.assertIn(b'button{min-height:44px}',body)
                    self.assertIn('<main id="startup"><strong>ChatGPTnx</strong><h1>资源更新中</h1>'.encode(),body)
                    self.assertIn('<form method="get"><button>重试</button></form>'.encode(),body)
                    self.assertEqual(self.get('/?')[::2],(503,body))
                    self.assertNotIn(b'<script',body)
                    self.assertEqual(self.get('/app.js?v=0123456789ab')[::2],(503,b''))
                    path.write_bytes(data)
        self.assertEqual(self.get('/')[0],200)
        self.assertEqual(self.get('/?')[0],200)

    def test_assets_are_uncacheable_and_versioned_by_content(self):
        code,headers,body = self.get('/')
        self.assertEqual(code,200)
        self.assertIn('no-store',headers['Cache-Control'])
        self.assertEqual(headers['Pragma'],'no-cache')
        self.assertNotIn(b'__NXV__',body)
        self.assertRegex(body.decode(),r'\./app\.js\?v=[0-9a-f]{12}')
        version = re.search(rb'app\.js\?v=([0-9a-f]{12})',body)[1].decode()
        code,_,script = self.get('/app.js?v='+version)
        self.assertEqual(code,200)
        self.assertNotIn(b'__NXV__',script)
        self.assertIn(b"from './window.js?v=",script)
        self.assertIn(('surface.js?v='+version).encode(),script)
        for name in ('app.js','mobile.css','tokens.css'):
            content = self.get('/'+name+'?v='+version)[2]
            digest = base64.b64encode(hashlib.sha256(content).digest())
            self.assertIn((name+'?v='+version).encode()+b'" integrity="sha256-'+digest+b'"',body)
        self.assertNotIn(b'__SRI_',body)
        self.assertEqual(self.get('/index.html')[2],body)
        for asset in ('app.js','surface.js','mobile.css','tokens.css'):
            self.assertEqual(self.get('/'+asset+'?v='+version)[0],200)
            for suffix in ('','?v=0123456789ab','?v=stale'):
                code,headers,data = self.get('/'+asset+suffix)
                self.assertEqual(code,409)
                self.assertIn('no-store',headers['Cache-Control'])
                self.assertNotIn(b'import ',data)
        code,_,_ = self.get('/app.js?v=unknown%20thing')
        self.assertEqual(code,403)
        self.assertEqual(self.get('/v2/session?v=0123456789ab')[0],403)


class RouteTests(unittest.TestCase):
    def setUp(self):
        self.r = self.enterContext(fixture())
        self.origin = self.r.origin
        self.headers={'Origin':self.origin,'Content-Type':'application/json'}

    def call(self,path,data=None,**headers):
        c=http.client.HTTPConnection(self.origin[7:],timeout=3)
        try:
            c.request('GET' if data is None else 'POST',path,None if data is None else json.dumps(data),
                      self.headers|headers)
            response=c.getresponse()
            return response.status,dict(response.getheaders()),json.loads(response.read())
        finally:
            c.close()

    def test_http_pair_requires_confirmation_and_cookie(self):
        path='/v2/pair'
        ticket={'ticket':self.r.url.split('=')[1]}
        code,h,proof=self.call(path,ticket)
        self.assertEqual(code,202)
        self.assertNotIn('Set-Cookie',h)
        self.assertEqual(self.call(path,proof)[0],202)
        self.r.request('allow',{'id':proof['id']})
        code,h,_=self.call(path,proof)
        self.assertEqual(code,200)
        self.assertNotIn('Strict-Transport-Security',h)
        cookie=h['Set-Cookie']
        for flag in ['HttpOnly','SameSite=Strict','Path=/v2','Max-Age='+str(COOKIE_MAX_AGE)]:
            self.assertIn(flag,cookie)
        self.assertEqual(self.call(path,proof)[0],403)
        session=self.call('/v2/session',Cookie=cookie.split(';')[0],**{'X-NX-CSRF':'client'})
        self.assertEqual(session[0],200)
        self.assertTrue(session[2]['write'])
        self.assertEqual(self.call('/v2/resume/toggle',{'enabled':True},Cookie=cookie)[0],403)

    def test_origin_host_size_auth_and_legacy(self):
        for h in [dict(Origin='https://invalid'),dict(Host='invalid'),dict(Host='127.0.0.1:1'),
                  {'Tailscale-User-Login':'fake'}, {'X-Forwarded-For':'fake'},
                  {'Forwarded':'fake'}, {'X-NX-Client-IP':'fake'}, {'Sec-Fetch-Site':'cross-site'}]:
            self.assertEqual(self.call('/v2/pair',{},**h)[0],403)
        self.assertEqual(self.call('/v2/pair',{'a':'x'*8300})[0],413)
        self.assertEqual(self.call('/v2/status')[0],403)
        self.assertEqual(self.call('/v1/threads')[0],404)
