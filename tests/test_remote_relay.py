"""Deterministic transport and lifecycle checks, independent of the public network."""
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import time
import unittest
from unittest.mock import Mock, patch

from cryptography.exceptions import InvalidTag
from PIL import Image

sys.path.insert(0,str(Path(__file__).resolve().parents[1]/'src'))
from nx.remote import Remote
from nx.remote_auth import digest, token
from nx.remote_relay import RelayRoute, Link, Task
from nx.remote_relay_crypto import Slot, canonical, encode, identity
from nx.remote_stream import packet


class Relay(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.r = r = Remote(SimpleNamespace(data=self.root))
        self.addCleanup(r.close)
        r.enabled = True
        r.bridge = Mock()
        r.relay_url = 'https://relay.example.com'
        r.relay_identity = dict(host='h',secret=token())
        self.route = r.routes['relay'] = RelayRoute(r)
        self.link = self.route.link = Link(self.route)
        self.slot = Slot(r.relay_url,'h')
        self.secret = token()
        self.session = r.auth.sessions[digest(self.secret)] = dict(
            mode='relay',slot=self.slot,device='phone',channels={},write=True,csrf=token(),
            end=time.time()+1000,seen=time.time(),autoEnter=False,results={})

    def test_scheme_two_migrates_without_losing_devices(self):
        r = Remote(self.r.paths)
        r.bridge = Mock()
        r.root.mkdir(parents=True)
        path = r.root/'devices.json'
        old = dict(id_scheme=2,devices={'phone':dict(id='phone',name='old')},key=token(),enabled=True)
        path.write_text(json.dumps(old))
        with patch('nx.remote.threading.Thread'):
            r.start()
        self.assertEqual(json.loads(path.read_text()),
                         dict(old,id_scheme=3,preferred_mode='',relay_url='',windowApps=[]))
        self.assertFalse(r.routes)
        self.assertTrue(r.enabled)

    def test_origin_and_identity(self):
        for url in ['http://example.com','https://example.com?q','https://x@example.com',
                    'https://example.com/path','https://example.com/#x','https://example.com:0']:
            with self.assertRaises((PermissionError,ValueError)):
                canonical(url)
        origin = canonical('https://EXAMPLE.com:443/')
        self.assertEqual(origin,'https://example.com')
        r = self.r
        r.configure_relay(origin)
        # Changing the relay address invalidates the stored slot, so a phone
        # paired against the previous address is released here.
        self.assertFalse(r.auth.sessions)
        self.assertEqual(identity(r.root,origin),r.relay_identity)
        (r.root/'relay.dat').write_text(json.dumps(r.relay_identity))
        with self.assertRaises(PermissionError):
            identity(r.root,origin)

    def test_disconnect_revokes_only_window_and_pending(self):
        self.route.issue()
        self.r.grant = grant = Mock(session=self.session)
        self.session['channels']['/v2/control'] = object()
        self.route.lost(self.link,'relay_offline')
        self.r.collect()
        grant.close.assert_called_once()
        self.assertFalse(self.session['channels'])
        self.assertIsNone(self.r.auth.ticket)
        self.assertIs(self.r.auth.session('relay',self.secret),self.session)
        self.assertIn('relay',self.r.routes)
        # An account switch recycles the tunnel but must not cost the phone a
        # new scan: the paired session survives and is resumed afterwards.
        self.r.begin_change()
        self.assertFalse(self.r.routes)
        self.assertIs(self.r.auth.session('relay',self.secret),self.session)
        self.r.end_change()
        with patch.object(self.r,'open_route') as open_route:
            self.r.resume_relay()
            open_route.assert_called_once_with('relay')

    @patch('nx.remote.executable', return_value='windowsterminal.exe')
    @patch('nx.remote.unlocked')
    def test_pair_wakes_offline_relay_without_dropping_approved_session(self, unlocked, executable):
        self.route.lost(self.link, 'relay_offline')
        result = self.r.request('pair', {'mode': 'relay'})
        self.assertEqual(result['routes']['relay'], 'relay_connecting')
        self.assertTrue(self.route.wake.is_set())
        self.assertIs(self.r.routes['relay'], self.route)
        self.assertIs(self.r.auth.session('relay', self.secret), self.session)

    def test_slots_directions_and_cookie_are_not_interchangeable(self):
        slot = self.slot
        other = Slot(self.r.relay_url,'h')
        cookie = slot.cookie(self.secret)
        self.assertEqual(slot.unseal(cookie),self.secret)
        with self.assertRaises(InvalidTag):
            other.unseal(cookie)
        data = slot.crypt('up',0,b'hello')
        self.assertEqual(slot.crypt('up',0,data,True),b'hello')
        for target,purpose,seq in [(other,'up',0),(slot,'down',0),(slot,'up',1)]:
            with self.assertRaises(InvalidTag):
                target.crypt(purpose,seq,data,True)
        with self.assertRaises(InvalidTag):
            slot.crypt('up',0,bytes([data[0]^1])+data[1:],True)

    @patch('nx.remote_relay.unlocked')
    def test_replay_challenge_and_write(self,unlocked):
        path = '/v2/resume/toggle'
        self.r.bridge.resume.return_value = {'ok':True}
        self.r.bridge.status.return_value = {'resume':{'enabled':True}}
        def attempt(seq,csrf):
            task = Task(self.link,seq,self.slot,path,self.slot.cookie(self.secret))
            suffix = bytes(16)
            plain = json.dumps([{'enabled':True},csrf,'challenge']).encode()
            raw = self.slot.crypt('req|'+path+'|'+encode(suffix),seq,plain)
            task.http(encode(seq.to_bytes(8,'big')+suffix+raw),'test')
            return json.loads(self.link.out.get_nowait())[2]
        self.slot.challenge = 'challenge',time.monotonic()-1,self.link
        self.assertEqual(attempt(1,self.session['csrf']),403)
        self.slot.challenge = 'challenge',time.monotonic()+10,self.link
        self.assertEqual(attempt(2,'wrong'),403)
        self.slot.challenge = 'challenge',time.monotonic()+10,self.link
        self.assertEqual(attempt(3,self.session['csrf']),200)
        with self.assertRaises(PermissionError):
            attempt(3,self.session['csrf'])
        self.assertEqual(attempt(4,self.session['csrf']),403)
        self.r.bridge.resume.assert_called_once()

    def test_noise_is_reencoded_below_wire_limit(self):
        image = Image.effect_noise((1280,1280),128).convert('RGB')
        self.assertLessEqual(len(packet(image,dict(frameId=1),1280))+16,256*1024)
