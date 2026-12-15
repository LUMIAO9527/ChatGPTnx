"""Deterministic WSS scheduling and ABI tests, no WGC, hardware or network."""
from collections import deque
from contextlib import nullcontext
import json
from types import SimpleNamespace as NS
from unittest import TestCase
from unittest.mock import Mock, patch

from test_remote_wss_video import KEY, DELTA, Authority, video
from nx import remote_h264 as abi


class Scenario:
    def __init__(self, *, idle=True, rtt=.020, resume=30.012, end=30.32, size=350):
        self.now = 0.
        self.rtt, self.resume, self.end, self.size = rtt, resume, end, size
        self.polls = self.encodes = self.peak = self.checked = 0
        self.sent, self.answers = [], deque()
        self.action = {}
        self.hook = lambda: None
        self.session = dict(slot=object())
        self.slot = self.session['slot']
        self.g = NS(authority=Authority(),stream=self,epoch='first',item=(101,),
                    bounds=((0,0,800,600),(0,0,800,600),96),size=(800,600),
                    frames={},deadline=90,used=0.,refresh=self.refresh,sync_pause=lambda:None)
        self.r = NS(lock=nullcontext(),paths=NS(resources=None),grant=self.g,changes=0,
                    live=lambda s:None)
        self.idle = idle

    def monotonic(self):
        return self.now

    time=monotonic

    def sleep(self,duration):
        self.now += max(0,duration)
        self.hook()
        if self.now >= self.end:
            self.r.grant = None

    def refresh(self):
        self.checked += 1

    def send(self,data):
        meta=json.loads(data[4:4+int.from_bytes(data[:4],'big')])
        n=meta['frameId']
        self.sent.append((n,self.now,meta['key'],len(data)+16))
        self.answers.append((n,self.now+self.rtt))
        self.peak=max(self.peak,len(self.answers))

    def recv(self,timeout):
        n,t=self.answers[0]
        if t-self.now>timeout:
            self.sleep(timeout)
            raise TimeoutError
        self.sleep(t-self.now)
        self.answers.popleft()
        return json.dumps(dict(ack=n,video=self.action.get(n)))

    def read(self,key,*,repeat=True):
        self.polls+=1
        if not repeat and self.now<self.resume:
            self.hook()
            return abi.NO_SURFACE
        self.encodes+=1
        self.sleep(.005)
        return (KEY if key else DELTA)+b'X'*self.size,5000

    def run(self):
        def read(*args,**kwargs):
            return self.read(*args,**kwargs)
        read.wss_idle=self.idle
        with patch.object(video,'time',self), patch.object(video,'encoder',
                return_value=nullcontext((read,(0,0,1056,704)))):
            return video.Video(self.r,self.g,self,len(self.sent)).run()


class IdleTests(TestCase):
    def test_thirty_seconds_then_motion(self):
        old, new = Scenario(idle=False), Scenario()
        for s in (old,new):
            s.run()
            self.assertEqual(s.encodes,len(s.sent))
            self.assertEqual([n for n,*_ in s.sent],list(range(1,len(s.sent)+1)))
            self.assertLessEqual(s.peak,video.WINDOW)
            self.assertEqual(s.checked,s.polls)
        def still(s):
            return sum(t<30 for _,t,_,_ in s.sent)
        self.assertGreater(still(old),530)
        self.assertLess(still(new),50)
        times=[t for _,t,_,_ in new.sent]
        self.assertLess(max(b-a for a,b in zip(times,times[1:])),.8)
        active=[t for t in times if t>=new.resume]
        self.assertLessEqual(active[0]-new.resume,1/video.FPS+.0051)
        self.assertGreaterEqual(len(active),5)
        print('static encodes',still(old),still(new),'polls',new.polls,
              'resume ms',round(1000*(active[0]-new.resume),3),
              'max gap ms',round(1000*max(b-a for a,b in zip(times,times[1:])),3))

    def test_input_and_idr_bypass_idle(self):
        s=Scenario(end=.33)
        s.action[1]='idr'
        def input_while_encoding():
            if s.encodes==2:
                s.g.used=.06
        s.hook=input_while_encoding
        s.run()
        self.assertEqual([key for _,_,key,_ in s.sent],[True,True,False])
        self.assertLess(s.sent[-1][1]-.06,.062)

    def test_slow_ack_and_budget(self):
        s=Scenario(rtt=.24,resume=0,end=4)
        s.run()
        self.assertEqual(s.peak,3)
        b=Scenario(resume=0,size=16000,end=4)
        b.run()
        self.assertLessEqual(sum(row[3] for row in b.sent),video.RATE*(b.end+.2)+16500)
        slow=Scenario(rtt=1.55,end=5)
        self.assertFalse(slow.run()[1])
        self.assertLessEqual(slow.peak,video.WINDOW)

    def test_protection_switch_and_revoke_during_idle(self):
        for kind in ('switch','mask','revoke','slot'):
            s=Scenario(end=1)
            def change():
                if s.polls==2:
                    if kind=='switch':
                        s.g.item=(102,)
                        s.g.epoch='second'
                    elif kind=='mask':
                        s.g.authority.block()
                    elif kind=='slot':
                        s.session['slot']=object()
                    else:
                        s.r.grant=None
            s.hook=change
            if kind=='slot':
                with self.assertRaises(PermissionError):
                    s.run()
            else:
                s.run()
            self.assertEqual((s.polls,len(s.sent)),(2,1))
            self.assertLess(s.now,.1)
            if kind in ('switch','mask'):
                s.hook=lambda:None
                a=s.g.authority
                if kind=='mask':
                    a.publish(a.protection.version,101,True)
                s.end=s.now+.1
                s.run()
                self.assertTrue(s.sent[1][2])

    def test_stale_lease_and_auth_checks_are_not_suspended(self):
        for kind in ('deadline','stopped','changes','session'):
            s=Scenario(end=1)
            def change():
                if s.polls==2:
                    if kind=='deadline':
                        s.g.deadline=s.now
                    elif kind=='stopped':
                        s.session['windowsStopped']=True
                    elif kind=='changes':
                        s.r.changes=1
                    else:
                        s.r.live=Mock(side_effect=PermissionError)
            s.hook=change
            with self.assertRaises(PermissionError):
                s.run()
            self.assertEqual((s.polls,len(s.sent)),(2,1))

    def test_no_output_fault_and_bad_idle(self):
        for result in (None,OSError(),abi.NO_SURFACE):
            s=Scenario(end=3)
            s.read=Mock(side_effect=result) if isinstance(result,Exception) else Mock(return_value=result)
            self.assertEqual(s.run(),(0,False))
            if result is None:
                self.assertAlmostEqual(s.now,1,delta=.01)
            self.assertFalse(s.sent)

    def test_abi_optional_and_legacy_rtc_path(self):
        for updated in (False, True):
            lib=NS(h264_open=Mock(return_value=2),h264_close=Mock(),close=Mock(),
                   h264_name=Mock(return_value='synthetic'))
            def encode(handle,codec,buf,cap,key,us):
                buf[:len(KEY)]=KEY
                return len(KEY)
            lib.h264_read=Mock(side_effect=encode)
            def skip(handle,codec,buf,cap,key,us,repeat,idle):
                if not repeat:
                    idle.value=1
                    return 0
                return encode(handle,codec,buf,cap,key,us)
            if updated:
                lib.h264_read_wss=Mock(side_effect=skip)
            with patch.object(abi,'library',return_value=lib),patch.object(abi,'open_source',return_value=1), \
                    abi.encoder(None,101,False,video.SIZE) as (read,_):
                self.assertIs(read.wss_idle,updated)
                self.assertTrue(read(True))
                self.assertTrue(read(False))
                self.assertEqual(lib.h264_read.call_count,2)
                self.assertTrue(read(True,repeat=True))
                self.assertEqual(read(False,repeat=False) is abi.NO_SURFACE,updated)
                self.assertEqual(lib.h264_read.call_count,2 if updated else 4)
            lib.close.assert_called_once()
            lib.h264_close.assert_called_once()
