import unittest
from unittest.mock import Mock, patch
from test_remote_routes import fixture
from nx.remote import serve_config


class Lifecycle(unittest.TestCase):
    def test_saved_route(self):
        from nx.remote import Remote
        with fixture() as r:
            r.save = Remote.save.__get__(r)
            for mode in ('wifi','relay','tailscale'):
                r.request('clear',{'mode':mode})
                restored = Remote(r.paths)
                restored.bridge = Mock()
                with patch('nx.remote.threading.Thread'):
                    restored.start()
                self.assertEqual(restored.request()['preferred_mode'],mode)

    def test_route_failures(self):
        import ipaddress
        for value in (None, [], True, 'invalid'):
            self.assertFalse(serve_config({'AllowFunnel':value}, 'host', None))
        with fixture() as r:
            r.enabled = True
            r.tailscale_host = Mock(return_value='example.ts.net')
            r._tailscale_json = Mock(return_value={'TCP':{'10000':{}}})
            self.assertEqual(r.request('pair',{'mode':'tailscale'})['routes']['tailscale'], 'route_busy')
            interface = (ipaddress.IPv4Interface('192.168.1.2/24'),)
            with patch('nx.remote.wifi_interface',return_value=interface), patch(
                    'nx.remote.Listener') as listener, patch('nx.remote.Route',side_effect=OSError):
                with self.assertRaises(OSError):
                    r.open_route('wifi')
                listener.return_value.close.assert_called_once_with()

    @patch('nx.remote.wifi_interface', return_value=None)
    def test_line_probes_and_child_cleanup(self, wifi):
        import sys
        from nx.remote import start_child
        with fixture() as r:
            r.request('close')
            r._tailscale_json = Mock(side_effect=FileNotFoundError)
            self.assertEqual(r.request('enter')['routes'], dict(relay='relay_empty',tailscale='tailscale_missing',wifi='wifi_unavailable'))
            import ipaddress
            wifi.return_value = (ipaddress.IPv4Interface('183.172.21.253/21'), b'if', b'net')
            status = {'BackendState':'Running','Self':{'DNSName':'example.ts.net.'}}
            r._tailscale_json = Mock(side_effect=[status,{'AllowFunnel':{'example:10000':True}}])
            self.assertEqual(r.request('recheck')['routes'], dict(relay='relay_empty',tailscale='route_busy',wifi='ready'))
            for action in ('close','toggle','pair'):
                r.enabled = True
                r._tailscale_json = Mock(side_effect=[status,{'AllowFunnel':{'example:443':True}}])
                with patch('nx.remote.Listener') as listener, patch('nx.remote.Route') as route, \
                     patch('nx.remote.start_child') as start, patch.object(r,'verified',return_value=True):
                    listener.return_value.getsockname.return_value = ('127.0.0.1',12345)
                    route.return_value.origin = 'https://example.ts.net:10000'
                    start.side_effect = lambda args: start_child([sys.executable,'-B','-c','import time; time.sleep(30)'])
                    self.assertTrue(r.request('pair',{'mode':'tailscale'})['pair'])
                    child = r.child[0]
                    if action=='pair':
                        self.assertEqual(r.request(action,{'mode':'wifi'})['pair']['mode'],'wifi')
                        r.request('close')
                    else:
                        r.request(action)
                    self.assertFalse(r.routes)
                    self.assertIsNotNone(child.poll())
                    self.assertIsNone(r.child)
                    self.assertNotIn('tailscale',r.routes)

    @patch('nx.remote.Remote.probe_routes', return_value={})
    def test_close_pause_expiry_and_recheck(self, probe):
        for action in ('close','toggle','expire'):
            with fixture() as r:
                self.assertTrue(r.wifi_listening())
                if action=='expire':
                    r.auth.ticket['expiresAt']=0
                r.request(action)
                self.assertFalse(r.wifi_listening())
                r.request('recheck')
                self.assertFalse(r.routes)

    def test_sharing_state_uses_the_application_label(self):
        with fixture() as r:
            r.devices['p'] = dict(id='p', name='手机')
            r.grant = Mock(device='p', item=(11,1,2,3,'Orca',r'C:\Program Files\X\orca.exe'),
                           lease=None)
            sharing = r.snapshot('')['sharing']
            self.assertEqual(sharing['id'], 'p')
            self.assertEqual(sharing['window'], 'Orca')

    def test_last_revocation_closes_port(self):
        with fixture() as r:
            args=('wifi',r.origin,'localhost','test')
            proof,_=r.pair({'ticket':r.url.split('=')[1]},*args)
            r.request('allow',{'id':proof['id']})
            r.pair(proof,*args)
            self.assertTrue(r.wifi_listening())
            r.request('revoke',{'deviceId':next(iter(r.devices))})
            self.assertFalse(r.routes)

    def test_private_account_change_revokes_before_work_and_nested_scope(self):
        with fixture() as r:
            g=r.grant=Mock()
            with r.account_change():
                self.assertIsNone(r.grant)
                g.close.assert_called_once()
                with r.account_change():
                    self.assertEqual(r.changes,2)
                self.assertEqual(r.changes,1)
            self.assertFalse(r.changes)

    def test_private_mapping_only(self):
        cfg={'TCP':{'10000':{'HTTPS':True}},'Web':{'host':{'Handlers':{'/':{'Proxy':'target'}}}}}
        self.assertTrue(serve_config(cfg,'host','target'))
        self.assertFalse(serve_config(cfg,'host',None))
        self.assertFalse(serve_config(cfg,'host','other'))
        other = {'host:443': True, 'host:8443': True, 'host:10000': False}
        self.assertTrue(serve_config({'AllowFunnel': other}, 'host', None))
        self.assertTrue(serve_config(dict(cfg, AllowFunnel=other), 'host', 'target'))
        exposed = {'AllowFunnel': {'other:10000': True}}
        for config in (exposed, {'Foreground': {'id': exposed}}):
            self.assertFalse(serve_config(config, 'host', None))
            self.assertFalse(serve_config(dict(cfg, **config), 'host', 'target'))

    @patch('nx.remote.Remote.probe_routes', return_value={'wifi':'ready','tailscale':'tailscale_missing'})
    def test_enter_enables_once_and_status_respects_pause(self, probe):
        with fixture() as r:
            r.request('toggle')
            self.assertFalse(r.request()['enabled'])
            self.assertTrue(r.request('enter')['enabled'])
            self.assertTrue(r.request('enter')['enabled'])

    def test_idempotent_switch_stale_revision_and_strict_scope(self):
        with fixture() as r:
            session={'mode':'wifi','write':True,'results':{},'seen':0,'end':0}
            r.bridge=Mock()
            r.bridge.status.return_value={'revision':4}
            r.bridge.switch.return_value={'ok':True}
            payload={'id':'x','requestId':'12345678','revision':4}
            with self.assertRaises(PermissionError):
                r.write(session,'/v2/accounts/switch',payload)
            import time
            session.update(end=time.time()+300,seen=time.time())
            r.auth.sessions['key']=session
            for _ in range(2):
                self.assertEqual(r.write(session,'/v2/accounts/switch',payload)[0],200)
            self.assertEqual(r.write(session,'/v2/accounts/switch',dict(payload,revision=3,requestId='87654321'))[0],409)
            r.bridge.switch.assert_called_once()
            session['write']=False
            with self.assertRaises(PermissionError):
                r.write(session,'/v2/accounts/switch',payload)
