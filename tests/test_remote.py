import unittest
from unittest.mock import Mock
from test_remote_routes import fixture
from nx.remote import serve_config


class Lifecycle(unittest.TestCase):
    def test_close_pause_expiry_and_recheck(self):
        for action in ('close','toggle','expire'):
            with fixture() as r:
                self.assertTrue(r.wifi_listening())
                if action=='expire':
                    r.auth.ticket['expiresAt']=0
                r.request(action)
                self.assertFalse(r.wifi_listening())
                r.request('recheck')
                self.assertFalse(r.routes)

    def test_last_revocation_closes_port(self):
        with fixture() as r:
            args=('wifi',r.origin,'localhost','test')
            proof,_=r.pair({'ticket':r.url.split('=')[1]},*args)
            r.request('allow',{'id':proof['id']})
            r.pair(proof,*args)
            self.assertTrue(r.wifi_listening())
            r.request('revoke',{'deviceId':next(iter(r.devices))})
            self.assertFalse(r.routes)

    def test_switch_revokes_before_work_and_nested_scope(self):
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
        self.assertFalse(serve_config(dict(cfg,AllowFunnel={'host':True}),'host','target'))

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
