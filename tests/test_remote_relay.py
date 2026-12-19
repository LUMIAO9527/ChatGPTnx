"""Deterministic transport and lifecycle checks, independent of the public network."""
import json
import queue
from pathlib import Path
import sys
import tempfile
import threading
from types import SimpleNamespace
import time
import unittest
from unittest.mock import Mock, patch

from cryptography.exceptions import InvalidTag
from PIL import Image

sys.path.insert(0,str(Path(__file__).resolve().parents[1]/'src'))
from nx.remote import Remote
from nx.remote_auth import digest, token
from nx.remote_relay import RelayRoute, Link, Task, dial
from nx.remote_relay_crypto import Slot, canonical, encode, identity
from nx.remote_stream import packet


class ProfileChecks(unittest.TestCase):
    def test_tls_upgrade_and_peer_failures(self):
        from nx.remote_relay import public_socket,probe_relay
        origin = 'https://relay.example'
        with patch('socket.getaddrinfo',return_value=[(2,1,6,'',('8.8.8.8',443))]),patch('socket.socket') as sock:
            sock.return_value.getpeername.return_value = ('127.0.0.1',443)
            with self.assertRaises(PermissionError):
                public_socket(origin)
            sock.return_value.close.assert_called_once()
        with patch('nx.remote_relay.public_socket'), patch('ssl.create_default_context') as tls, patch('nx.remote_relay.connect') as connect:
            tls.return_value.wrap_socket.side_effect = OSError
            self.assertEqual(len(probe_relay(origin,None,'')['steps']),1)
            connect.assert_not_called()
            tls.return_value.wrap_socket.side_effect = None
            connect.side_effect = PermissionError('redirect')
            self.assertEqual(len(probe_relay(origin,None,'')['steps']),2)
            self.assertIsNotNone(connect.call_args.kwargs['sock'])
            connect.assert_called_once()

    def test_legacy_identity_and_concurrent_saves(self):
        from concurrent.futures import ThreadPoolExecutor
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        r = Remote(SimpleNamespace(data=root))
        self.addCleanup(r.close)
        origins = ['https://one.example','https://two.example']
        r.configure_relay(origins[0])
        old = r.relay_identity
        next(r.root.glob('relay-*.dat')).rename(r.root/'relay.dat')
        with ThreadPoolExecutor(2) as pool:
            list(pool.map(r.configure_relay,origins*2))
        self.assertEqual(json.loads((r.root/'devices.json').read_bytes())['relay_url'],r.relay_identity['origin'])
        self.assertEqual(old,identity(r.root,origins[0]))
        self.assertNotEqual(old['host'],identity(r.root,origins[1])['host'])


class RelayHandshake(unittest.TestCase):
    def connection(self,channel='frames'):
        from websockets.client import ClientProtocol
        from websockets.sync.client import ClientConnection
        from websockets.uri import parse_uri
        with patch('nx.remote_relay.public_socket'), patch('nx.remote_relay.connect',return_value=Mock(subprotocol='nx.relay.v1')) as call:
            dial('https://relay.example.com',channel)
        url, = call.call_args.args
        options = call.call_args.kwargs
        self.assertEqual(url,'wss://relay.example.com/_relay/'+channel)
        self.assertEqual(options['subprotocols'],['nx.relay.v1'])
        self.assertEqual((options['open_timeout'],options['close_timeout']),(5,1))
        self.assertNotIn('ssl',options)
        protocol = ClientProtocol(parse_uri(url),subprotocols=options['subprotocols'])
        sock = Mock()
        replies = queue.Queue()
        sock.recv.side_effect = lambda size:replies.get(timeout=2)
        sock.shutdown.side_effect = lambda how:replies.put(b'')
        entered = threading.Event()
        class Probe(options.get('create_connection',ClientConnection)):
            def recv_events(self):
                entered.set()
                super().recv_events()
        ws = Probe(sock,protocol)
        self.addCleanup(self.finish,ws)
        self.assertTrue(entered.wait(2))
        return ws,sock,replies

    def finish(self,ws):
        if ws.recv_events_thread.is_alive():
            ws.close_socket()
        ws.recv_events_thread.join(2)
        self.assertFalse(ws.recv_events_thread.is_alive())

    def test_upgrade_is_written_before_first_tls_read(self):
        from websockets.utils import accept_key
        for channel in ('host','frames'):
            with self.subTest(channel=channel):
                ws,sock,replies = self.connection(channel)
                def write(request):
                    self.assertTrue(request.startswith(b'GET /_relay/'+channel.encode()+b' HTTP/1.1'))
                    sock.recv.assert_not_called()
                    key = ws.request.headers['Sec-WebSocket-Key']
                    replies.put(('HTTP/1.1 101 Switching Protocols\r\n'
                                 'Upgrade: websocket\r\nConnection: Upgrade\r\n'
                                 'Sec-WebSocket-Accept: '+accept_key(key)+'\r\n'
                                 'Sec-WebSocket-Protocol: nx.relay.v1\r\n\r\n').encode())
                sock.sendall.side_effect = write
                ws.handshake(timeout=2)
                self.assertEqual(ws.subprotocol,'nx.relay.v1')
                sock.sendall.assert_called_once()
                self.assertTrue(sock.recv.called)
                self.finish(ws)

    def test_failed_or_cancelled_first_write_unblocks_receiver(self):
        from asyncio import CancelledError
        from websockets.exceptions import ConnectionClosed
        for error,expected in [(OSError,ConnectionClosed),(CancelledError,CancelledError)]:
            with self.subTest(error=error):
                ws,sock,_ = self.connection()
                sock.sendall.side_effect = error
                with self.assertRaises(expected):
                    ws.handshake(timeout=2)
                ws.recv_events_thread.join(2)
                self.assertFalse(ws.recv_events_thread.is_alive())
                self.assertTrue(sock.close.called)

    def test_close_before_first_write_unblocks_receiver(self):
        ws,sock,_ = self.connection()
        self.finish(ws)
        sock.sendall.assert_not_called()
        self.assertTrue(sock.close.called)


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
                         dict(old,id_scheme=3,private=None,generations={},relay_profile='default',preferred_mode='',relay_url='',revoked=[]))
        self.assertFalse(r.routes)
        self.assertTrue(r.enabled)

    def test_profile_commit(self):
        r = self.r
        with patch('nx.remote.private_json',side_effect=OSError),self.assertRaises(OSError):
            r.configure_relay('https://new.example')
        self.assertIs(r.routes['relay'],self.route)
        self.assertTrue(r.auth.sessions)
        r.configure_relay('https://new.example')
        original = r.relay_identity
        r.configure_relay('')
        self.assertIsNone(r.relay_identity)
        r.configure_relay('https://new.example')
        self.assertEqual(original,r.relay_identity)

    def test_public_only(self):
        from nx.remote_relay import public_socket
        for addr in ('127.0.0.1','169.254.169.254','10.0.0.1','::ffff:8.8.8.8','::1','224.0.0.1'):
            with patch('socket.getaddrinfo',return_value=[(('8.8.8.8',443),),((addr,443),)]),self.assertRaises(PermissionError):
                public_socket('https://example.org')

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
        next(r.root.glob('relay-*.dat')).write_text(json.dumps(r.relay_identity))
        with self.assertRaises(PermissionError):
            identity(r.root,origin)

    def test_turn_scope_and_expiry(self):
        from nx.remote_relay import issued_turn
        def check(url,ttl=600):
            pair = [[dict(urls=[url],username=f'{int(time.time())+ttl}:{i}',credential='fixture')] for i in range(2)]
            self.assertEqual(issued_turn(self.r.relay_url,pair),pair)
        tcp = 'turn:relay.example.com:3478?transport=tcp'
        check(tcp)
        check('turns:relay.example.com:5349?transport=tcp')
        for value in ['stun:relay.example.com',tcp.replace('tcp','udp'),tcp.replace('relay.example.com','localhost')]:
            with self.assertRaises(PermissionError):
                check(value)
        with self.assertRaises(PermissionError):
            check(tcp,-1)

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
        # A private login recycles the tunnel but must not cost the phone a
        # new scan: the paired session survives and is resumed afterwards.
        self.r.begin_change()
        self.assertFalse(self.r.routes)
        self.assertIs(self.r.auth.session('relay',self.secret),self.session)
        self.r.end_change()
        with patch.object(self.r,'open_route') as open_route:
            self.r.resume_relay()
            open_route.assert_called_once_with('relay')

    @patch('nx.remote.unlocked')
    def test_pair_wakes_offline_relay_without_dropping_approved_session(self, unlocked):
        self.route.lost(self.link, 'relay_offline')
        result = self.r.request('pair', {'mode': 'relay'})
        self.assertEqual(result['routes']['relay'], 'relay_connecting')
        self.assertTrue(self.route.wake.is_set())
        self.assertIs(self.r.routes['relay'], self.route)
        self.assertIs(self.r.auth.session('relay', self.secret), self.session)

    @patch('nx.remote.unlocked')
    def test_relay_accepts_tenth_phone_and_rejects_eleventh(self, unlocked):
        with patch.object(self.route, 'issue') as issue, patch.object(self.route, 'retry'):
            for i in range(8):
                self.r.auth.sessions[digest(token())] = dict(self.session, device=f'phone-{i}')
            self.r.auth.sessions[digest(token())] = dict(self.session, end=0)
            state = self.r.request('pair', {'mode':'relay'})
            self.assertIsNone(state['relayDeviceLimit'])
            issue.assert_called_once()

            self.r.auth.sessions[digest(token())] = dict(self.session, device='phone-9')
            state = self.r.request('pair', {'mode':'relay'})
            self.assertEqual(state['relayDeviceLimit'], 10)
            self.assertIn('10 台', state['error'])
            self.assertIsNone(state['pair'])
            self.assertEqual(len(self.r.auth.sessions), 10)
            issue.assert_called_once()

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
