import unittest
import json
from unittest.mock import Mock
from PIL import Image
from test_remote_routes import fixture
from nx.remote_stream import packet


class StreamTests(unittest.TestCase):
    def test_frame_contract(self):
        frame=packet(Image.new('RGB',(1920,1080)),dict(epoch='a',frameId=4),960)
        end=4+int.from_bytes(frame[:4],'big')
        self.assertEqual(json.loads(frame[4:end])['encoded'],[960,540])
        self.assertEqual(frame[end:end+2],b'\xff\xd8')

    def test_release_preserves_grant_other_device_busy(self):
        with fixture() as r:
            g=r.grant=Mock()
            g.session={}
            self.assertEqual(r.command({},dict(type='acquire'))['type'],'busy')
            r.command(g.session,dict(type='release'))
            self.assertIsNone(g.lease)
            self.assertIs(g,r.grant)
            r.command(g.session,dict(type='leave'))
            self.assertIsNone(g.stream)

    def test_real_control_connection_auth_and_disconnect(self):
        from nx.remote import Remote
        from websockets.sync.client import connect
        with fixture() as r:
            r.control = Remote.control.__get__(r)
            proof,_ = r.pair({'ticket':r.url.split('=')[1]},'wifi',r.origin,'local','test')
            r.request('allow',dict(id=proof['id']))
            _,token = r.pair(proof,'wifi',r.origin,'local','test')
            session = r.auth.session('wifi',token)
            with connect(r.origin.replace('http','ws')+'/v2/control',origin=r.origin,
                         additional_headers={'Cookie':'nx_lan='+token},proxy=None,open_timeout=3) as ws:
                ws.send(json.dumps({'csrf':session['csrf']}))
                self.assertEqual(json.loads(ws.recv(timeout=2))['windows'],[])
                ws.send(json.dumps({'type':'ping'}))
                self.assertEqual(json.loads(ws.recv(timeout=2))['type'],'pong')
                r.request('revoke',{'deviceId':session['device']})
                ws.send(json.dumps({'type':'ping'}))
                from websockets.exceptions import ConnectionClosed
                with self.assertRaises(ConnectionClosed):
                    ws.recv(timeout=2)

    def test_physical_input_timeout_and_dead_session(self):
        import time
        from unittest.mock import patch
        for reason in ('physical','expired','revoked'):
            with fixture() as r:
                g=r.grant=Mock()
                g.deadline=time.monotonic()+(0 if reason=='expired' else 100)
                g.session=dict(mode='wifi',end=time.time()+100,seen=time.time())
                g.used=time.monotonic()
                if reason!='revoked':
                    r.auth.sessions['key']=g.session
                with patch('nx.remote_input.check',side_effect=PermissionError):
                    r.monitor()
                    self.assertIsNone(r.grant)
                    g.close.assert_called_once()
