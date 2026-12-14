import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

from test_remote_routes import fixture
from nx import remote_rtc as rtc
from nx.remote_control import Authority
from nx.remote_h264 import AccessUnits, START


class TransportTests(unittest.TestCase):
    def setUp(self):
        self.owner = self.enterContext(fixture())
        self.g = SimpleNamespace(session=dict(mode='wifi',notify=Mock()),wid='w',
                                 epoch='jpeg',authority=Authority(),reset_geometry=Mock())
        self.owner.grant = self.g
        self.peer = self.g.peer = rtc.Peer(self.owner,self.g)

    def tearDown(self):
        self.owner.grant = None
        self.peer.close()

    def test_stop_detaches_dead_peer_before_frame_loop_rechecks(self):
        self.g.close = Mock()
        self.owner.stop_window()
        self.assertTrue(self.peer.dead.is_set())
        self.assertIsNone(self.g.peer)
        self.g.close.assert_called_once()

    def test_missing_exe_and_tailscale_keep_jpeg(self):
        self.g.peer = None
        with patch.object(rtc,'worker') as worker:
            with patch.object(Path,'is_file',return_value=False):
                rtc.upgrade(self.owner,self.g,True)
            self.g.session['mode']='tailscale'
            with patch.object(Path,'is_file',return_value=True):
                rtc.upgrade(self.owner,self.g,True)
            worker.assert_not_called()
            self.assertIsNone(self.g.peer)

    def test_missing_turn_keeps_jpeg_without_starting_helper(self):
        link = Mock()
        link.turn.return_value = [],[]
        self.g.session.update(mode='relay',slot=object(),channels={'/v2/control':SimpleNamespace(link=link)})
        self.peer = self.g.peer = rtc.Peer(self.owner,self.g)
        with patch.dict('os.environ',NX_ICE_SERVERS='[]'), patch.object(rtc,'launch') as launch:
            self.peer.run()
            launch.assert_not_called()
        link.turn.assert_called_once()
        self.assertTrue(rtc.transition(self.owner,self.g))
        self.g.reset_geometry.assert_not_called()
        self.assertIsNone(self.g.peer)

    def test_encoder_failure_resets_active_grant_for_jpeg(self):
        self.peer.connected.set()
        self.peer.active=True
        with patch.object(self.peer,'video',side_effect=OSError):
            self.assertTrue(rtc.transition(self.owner,self.g))
        self.g.reset_geometry.assert_called_once()
        self.g.session['notify'].assert_called_once_with(dict(self.peer.binding,op='end'))
        self.assertIsNone(self.g.peer)

    def test_move_reordering_does_not_consume_reliable_sequence(self):
        self.peer.active=True
        self.g.seq,self.g.lease=5,'fixture'
        with patch.object(self.owner,'live'), patch.object(self.owner,'command') as command:
            command.return_value={'type':'ack'}
            for number in (3,1,3):
                self.peer.input('move',dict(type='move',leaseId='fixture',moveId=number,x=.2,y=.3))
            self.assertEqual(command.call_count,1)
            self.assertEqual(self.g.seq,5)
            self.peer.input('ctl',dict(type='tap',leaseId='fixture',moveId=7,seq=6))
            self.peer.input('move',dict(type='move',leaseId='fixture',moveId=6,x=.2,y=.3))
            self.assertEqual(command.call_count,2)

    def test_forced_idr_restores_parameter_sets(self):
        units = AccessUnits(31)
        params = START+b'\x67\x42\xe0\x1f'+START+b'\x68\x02'
        key = START+b'\x65\x01'
        self.assertEqual(units.normalize(params+key),params+key)
        self.assertEqual(units.normalize(key,True),params+key)
        with self.assertRaises(PermissionError):
            units.normalize(START+b'\x41\x01',True)
