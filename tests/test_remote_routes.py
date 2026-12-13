"""Exercise the v2 routes without using a desktop account."""
import http.client
import ipaddress
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0,str(Path(__file__).resolve().parents[1] / 'src'))
from nx.remote_routes import _select_wifi_interface


class WifiInterfaceTests(unittest.TestCase):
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
        for flag in ['HttpOnly','SameSite=Strict','Path=/v2','Max-Age=28800']:
            self.assertIn(flag,cookie)
        self.assertEqual(self.call(path,proof)[0],403)
        session=self.call('/v2/session',Cookie=cookie.split(';')[0])
        self.assertEqual(session[0],200)
        self.assertFalse(session[2]['write'])
        self.assertEqual(self.call('/v2/resume/toggle',{'enabled':True},Cookie=cookie)[0],403)

    def test_origin_host_size_auth_and_legacy(self):
        for h in [dict(Origin='https://invalid'),dict(Host='invalid')]:
            self.assertEqual(self.call('/v2/pair',{},**h)[0],403)
        self.assertEqual(self.call('/v2/pair',{'a':'x'*8300})[0],413)
        self.assertEqual(self.call('/v2/status')[0],403)
        self.assertEqual(self.call('/v1/threads')[0],404)
