"""Deterministic transport tests. Never open a display, device or socket."""
from contextlib import nullcontext
import json
import os
from pathlib import Path
import sys
import time
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0,str(Path(__file__).resolve().parents[1]/'src'))
from nx import remote_wss_video as video
from nx.remote_control import Authority
from nx.remote_h264 import START


def au(*nals):
    return b''.join(START+nal for nal in nals)


SPS = bytes.fromhex('2742401f95b0')
PPS = bytes.fromhex('28ce3c80')
AUD = bytes.fromhex('0910')
SEI = bytes.fromhex('0680')
IDR = bytes.fromhex('2588')
KEY = au(SPS,PPS,AUD,SEI,IDR)
DELTA = au(AUD,SEI,b'A123')


class VideoTests(unittest.TestCase):
    def setUp(self):
        self.ws = Mock(slot=object())
        self.ws.session = dict(mode='relay',slot=self.ws.slot)
        self.g = SimpleNamespace(authority=Authority(),stream=self.ws,epoch='first',
                                 size=(500,300),bounds=((),(0,0,500,300)),frames={},
                                 deadline=time.monotonic()+30,item=(12,),refresh=Mock(),sync_pause=Mock())
        self.owner = Mock(lock=nullcontext(),grant=self.g,changes=0)
        self.v = video.Video(self.owner,self.g,self.ws,7)
        self.read = Mock(side_effect=lambda key:(KEY if key else DELTA,100))
        self.factory = self.enterContext(patch.object(video,'encoder',
            return_value=nullcontext((self.read,(0,0,1056,704)))))
        self.enterContext(patch.object(video.time,'sleep'))
        self.hello = dict(video=video.PROTOCOL,codec=video.FORMAT)

    def test_capability_requires_exact_offer_and_bound_encrypted_slot(self):
        with patch.dict(os.environ,NX_WSS_H264='1'):
            self.assertTrue(video.offered(self.ws,self.hello))
            for offer in ({},dict(self.hello,video='unknown'),dict(self.hello,codec='vp9')):
                self.assertFalse(video.offered(self.ws,offer))
            for mode in ('wifi','tailscale'):
                self.ws.session['mode'] = mode
                self.assertFalse(video.offered(self.ws,self.hello))
            self.ws.session['mode']='relay'
            self.ws.session['slot']=object()
            self.assertFalse(video.offered(self.ws,self.hello))
        self.ws.session['slot']=self.ws.slot
        with patch.dict(os.environ,NX_WSS_H264='0'):
            self.assertFalse(video.offered(self.ws,self.hello))

    def test_aud_moves_once_without_altering_other_bytes(self):
        self.assertEqual(video.access_unit(KEY),(True,au(AUD,SPS,PPS,SEI,IDR)))
        self.assertEqual(video.access_unit(DELTA),(False,DELTA))
        bare = au(SPS,PPS,IDR)
        self.assertEqual(video.access_unit(bare),(True,bare))
        for bad in (au(IDR),au(AUD,AUD,b'A'),au(PPS,SEI),b'bad',au(SPS[:2],PPS,IDR)):
            with self.assertRaises(PermissionError):
                video.access_unit(bad)

    def test_backpressure_key_request_and_ordered_drain(self):
        outstanding = []
        def reply(timeout):
            if timeout<1:raise TimeoutError
            n = 8+len(outstanding)
            outstanding.append(self.ws.send.call_count-(n-8))
            return json.dumps(dict(ack=n,video={8:'idr',9:'idr',10:'jpeg'}.get(n)))
        self.ws.recv.side_effect=reply
        self.assertEqual(self.v.run(),(12,False))
        self.assertEqual(outstanding,[3,3,3,2,1])
        self.assertEqual([c.args[0] for c in self.read.call_args_list],[True,False,False,True,False])
        self.assertFalse(self.v.pending)
        for i,c in enumerate(self.ws.send.call_args_list,8):
            b=c.args[0]
            h=json.loads(b[4:4+int.from_bytes(b[:4],'big')])
            self.assertEqual(h['frameId'],i)
            self.assertEqual(h['key'],i in (8,11))
            self.assertEqual(h['epoch'],'first')
            self.assertEqual(h['video'],video.PROTOCOL)

    def test_lost_encoder_and_excessive_access_unit_use_jpeg(self):
        self.read.side_effect = [None,(KEY+bytes(262144),0)]
        self.assertEqual(self.v.run(),(7,False))
        self.factory.side_effect=OSError()
        self.assertEqual(video.Video(self.owner,self.g,self.ws,7).run(),(7,False))
        self.ws.send.assert_not_called()

    def test_focus_change_during_encode_discards_frame(self):
        self.g.refresh.side_effect = self.g.authority.block
        self.assertEqual(self.v.run(),(7,True))
        self.ws.send.assert_not_called()

    def test_detach_after_send_never_reads_another_grants_ack(self):
        self.ws.send.side_effect=lambda _:setattr(self.g,'stream',None)
        self.assertEqual(self.v.run(),(8,True))
        self.ws.recv.assert_not_called()

    def test_revoke_resize_and_session_failure_do_not_send(self):
        for update in (lambda:setattr(self.g,'epoch','new'),self.g.authority.terminate):
            self.g.refresh.side_effect=update
            self.v.run()
        self.ws.send.assert_not_called()
        self.g.authority=Authority()
        self.owner.live.side_effect=PermissionError
        with self.assertRaises(PermissionError):
            self.v.run()
        self.ws.send.assert_not_called()

    def test_out_of_order_ack_fails_closed(self):
        self.v.pending.append((8,time.monotonic()))
        self.ws.recv.return_value='{"ack":9}'
        with self.assertRaises(PermissionError):
            self.v.receive()
