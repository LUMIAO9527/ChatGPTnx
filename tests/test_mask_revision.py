"""Synthetic auth/foreground only. No native media, process, input or sockets."""
import json
import time
import threading
import unittest
from contextlib import nullcontext
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import test_remote_picker as sim
from test_remote_wss_video import KEY
from nx import remote_auth, remote_cursor, remote_rtc, remote_wss_video as video
from nx.remote_control import State
from nx.remote_windows import Display, Grant


class End(Exception):
    pass


def unpack(data):
    return json.loads(data[4:4+int.from_bytes(data[:4],'big')])


class Screen(unittest.TestCase):
    def setUp(self):
        f = self.f = sim.SingleWindow()
        self.addCleanup(f.doCleanups)
        f.setUp()
        f.r.stop_window()
        sim.stream.threading.Lock = threading.Lock
        r = self.r = f.r
        r.supported = True
        r.paths.resources = Path('.')
        r.bridge = NS(status=lambda:dict(revision=1))
        r.auth = remote_auth.Auth()
        self.s = s = dict(mode='relay',slot=object(),device='fake',write=True,autoEnter=False,
                          seen=time.time(),end=time.time()+100,channels={})
        r.auth.sessions['test'] = s
        self.ws = ws = NS(session=s,slot=s['slot'],current=lambda:True)
        self.media = media = Mock(session=s,slot=s['slot'],current=lambda:True)
        s['channels'] = {'/v2/control':ws,'/v2/frames':media}
        screen = Display(42,sim.RECT,True)
        self.enterContext(patch.object(sim.win,'display',return_value=screen))
        self.g = g = r.grant = Grant('fake','screen',(screen,None),True,float('inf'))
        g.session,g.stream,g.overlay = s,media,True
        g.cursor_channel = remote_cursor.negotiate(g,media,dict(cursor=remote_cursor.PROTOCOL))
        self.assertIs(g.cursor_channel,ws)
        g.size,g.bounds = sim.SIZE,sim.win.geometry(screen,sim.SIZE)
        self.a = a = g.authority
        self.clock = 0
        a.clock = lambda:self.clock
        self.short_mask(sim.ROOT)
        self.next_id = 0
        self.sent = []
        self.assertFalse(f.injected)

    def short_mask(self,fg=sim.OTHER):
        self.a.block()
        self.f.fg = fg
        self.a.publish(self.a.protection.version,fg,True)
        self.r.monitor()

    def command(self,msg):
        # Run the real ordered control loop including session liveness and cursor receipts.
        out = []
        self.ws.recv = Mock(side_effect=[json.dumps(msg),End()])
        self.ws.send = lambda data:out.append(json.loads(data))
        with self.assertRaises(End):
            self.r.control(self.ws)
        answer, = [m for m in out if m['type']!='list']
        return answer

    def wss(self,during=lambda:None):
        def read(key):
            during()
            return KEY,1
        def send(data):
            self.sent.append(unpack(data))
        def ack(timeout):
            return json.dumps(dict(ack=self.sent[-1]['frameId'],video='jpeg'))
        self.media.send.side_effect = send
        self.media.recv.side_effect = ack
        with patch.object(video,'encoder',return_value=nullcontext((read,sim.RECT))):
            self.next_id,_ = video.Video(self.r,self.g,self.media,self.next_id).run()

    def begin(self):
        self.wss()
        self.assertEqual(len(self.sent),1)
        answer = self.command(dict(type='acquire',windowId=self.g.wid,epoch=self.g.epoch,frameId=1))
        self.assertEqual(answer['type'],'acquired')
        self.assertEqual(answer['cursor']['seq'],0)
        self.assertFalse(self.f.injected)
        return self.message()

    def message(self,kind='tap'):
        g,a = self.g,self.a
        return dict(type=kind,value='left',x=.1,y=80/600,windowId=g.wid,epoch=g.epoch,
                    frameId=max(g.frames),seq=g.seq+1,generation=a.generation,
                    leaseId=g.lease,protection=a.protection.version)

    def peer(self):
        self.s.update(mode='wifi')
        p = self.g.peer = remote_rtc.Peer(self.r,self.g)
        p.active = True
        return p

    def rtc(self,cmd,channel='ctl'):
        p = self.g.peer
        p.input(channel,cmd.copy())
        if p.queue.empty():
            return
        data,stamp = p.queue.get_nowait()
        row = unpack(data)
        self.assertEqual(row['op'],'reply')
        return row['data']

    def test_short_mask_rejects_full_old_then_accepts_new(self):
        old = self.begin()
        self.short_mask()
        self.wss()
        answer = self.command(old)
        self.assertEqual(answer['type'],'rejected')
        self.assertNotIn('cursor',answer)
        self.assertFalse(self.f.injected)
        current = self.message()
        answer = self.command(current)
        self.assertEqual(answer['type'],'ack')
        self.assertEqual(self.f.injected,[sim.OTHER])
        self.assertEqual(answer['cursor']['protection'],current['protection'])

    def test_delayed_without_protection(self):
        old = self.begin()
        del old['protection']
        self.short_mask()
        self.wss()
        answer = self.command(old)
        self.assertNotIn('cursor',answer)
        self.assertFalse(self.f.injected,answer['type'])

    def test_delayed_without_both(self):
        old = self.begin()
        del old['protection'], old['generation']
        self.short_mask()
        self.wss()
        answer = self.command(old)
        self.assertNotIn('cursor',answer)
        self.assertFalse(self.f.injected,answer['type'])

    def test_current_stamp_old_frame(self):
        old = self.begin()
        self.short_mask()
        self.wss()
        answer = self.command(dict(self.message(),frameId=old['frameId']))
        self.assertFalse(self.f.injected,(answer['type'],'cursor' in answer))

    def test_write_flag_downgrade(self):
        old = self.begin()
        self.s['write']=False
        self.r.monitor()
        self.assertIsNone(self.r.grant)
        self.assertIsNone(self.g.lease)
        self.assertFalse(self.f.injected)

    def test_legacy_current_frame_no_stamps(self):
        self.begin()
        self.short_mask()
        self.wss()
        msg = self.message()
        del msg['generation'],msg['protection']
        answer = self.command(msg)
        self.assertEqual(answer['type'],'ack')
        self.assertNotIn('cursor',answer)
        self.assertEqual(self.f.injected,[sim.OTHER])

    def test_legacy_missing_generation_still_checks_explicit_protection(self):
        old = self.begin()
        del old['generation']
        self.short_mask()
        self.wss()
        self.assertEqual(self.command(old)['type'],'rejected')
        self.assertFalse(self.f.injected)

    def test_no_id_initial_claim_then_mask_boundary(self):
        self.wss()
        claim = dict(type='acquire',windowId=self.g.wid,epoch=self.g.epoch)
        self.assertEqual(self.command(claim)['type'],'acquired')
        self.a.release()
        self.short_mask()
        self.wss()
        self.assertEqual(self.command(claim)['type'],'rejected')
        self.assertEqual(self.command(dict(claim,frameId=2))['type'],'acquired')

    def test_old_claim_after_mask(self):
        self.wss()
        claim = dict(type='acquire',windowId=self.g.wid,epoch=self.g.epoch,frameId=1)
        self.short_mask()
        self.wss()
        self.assertEqual(self.command(claim)['type'],'rejected')
        self.assertIsNone(self.g.lease)
        self.assertEqual(self.command(dict(claim,frameId=2))['type'],'acquired')

    def test_physical_resume_old_frame(self):
        old = self.begin()
        self.a.physical()
        self.clock = 3_000_000_000
        self.short_mask()
        self.wss()
        resume = dict(type='resume',windowId=self.g.wid,epoch=self.g.epoch,
                      generation=self.a.generation,frameId=1)
        self.assertEqual(self.command(resume)['type'],'rejected')
        self.assertIsNone(self.g.lease)
        reply = self.command(dict(resume,frameId=2))
        self.assertEqual(reply['type'],'acquired')
        self.assertNotEqual(reply['leaseId'],old['leaseId'])
        self.assertEqual(self.command(old)['type'],'rejected')
        self.assertFalse(self.f.injected)

    def test_hard_pause_requires_manual_confirmation(self):
        old = self.begin()
        self.a.block()
        self.a.publish(self.a.protection.version,0,False)
        self.g.sync_pause()
        self.assertIsNone(self.g.lease)
        self.assertFalse(self.g.frames)
        self.assertNotEqual(self.g.epoch,old['epoch'])
        self.short_mask()
        self.g.size,self.g.bounds = sim.SIZE,sim.win.geometry(self.g.item[0],sim.SIZE)
        self.wss()
        claim = dict(type='acquire',windowId=self.g.wid,epoch=self.g.epoch,frameId=2)
        self.assertEqual(self.command(claim)['type'],'rejected')
        self.assertEqual(self.command(dict(claim,generation=self.a.generation))['type'],'acquired')
        self.assertEqual(self.command(old)['type'],'rejected')
        self.assertFalse(self.f.injected)

    def test_wss_inflight_and_delayed_cursor(self):
        msg = self.begin()
        reply = self.command(msg)
        self.assertIn('cursor',reply)
        self.wss(self.short_mask)
        self.assertEqual(len(self.sent),1)
        self.wss()
        self.assertEqual([m['protection'] for m in self.sent],[1,2])
        stale = dict(type='ack',seq=msg['seq'])
        remote_cursor.receipt(self.g,self.ws,dict(msg,protection=2),stale)
        self.assertFalse('cursor' in stale)

    def test_rtc_video_drops_inflight_and_allows_current(self):
        # The second read straddles the mask, so only reads 1 and 3 may reach the queue.
        self.wss()
        self.g.frame_binding = True
        p = self.peer()
        reads = []
        rows = []
        def read(force):
            reads.append(force)
            if len(reads)==2:
                data,gate = p.queue.get_nowait()
                rows.append(unpack(data)['data'])
                self.assertEqual(gate,self.a.protection)
                self.assertEqual(rows[-1]['frameBinding'],'protection-v1')
                claim = dict(type='acquire',windowId=self.g.wid,epoch=self.g.epoch,frameId=1,
                             protection=gate.version)
                self.assertEqual(self.rtc(claim)['type'],'acquired')
                self.old = self.message()
                self.short_mask()
            if len(reads)==4:
                raise End()
            return KEY,len(reads)
        with (patch.object(remote_rtc,'encoder',return_value=nullcontext((read,sim.RECT))),
              patch.object(remote_rtc,'geometry',sim.win.geometry),self.assertRaises(End)):
            p.video()
        data,gate = p.queue.get_nowait()
        rows.append(unpack(data)['data'])
        self.assertTrue(p.queue.empty())
        self.assertEqual(gate,self.a.protection)
        self.assertEqual([(m['encodeUs'],m['protection']) for m in rows],[(1,1),(3,2)])
        self.assertEqual(self.rtc(self.old)['type'],'rejected')
        self.assertFalse(self.f.injected)
        reply = self.rtc(self.message())
        self.assertEqual(reply['type'],'ack')
        self.assertNotIn('cursor',reply)
        self.assertEqual(self.f.injected,[sim.OTHER])

    def test_rtc_move_legacy_and_fresh_sequence(self):
        old = self.begin()
        p = self.peer()
        old.update(type='move',moveId=1)
        del old['protection'],old['generation'],old['seq']
        self.short_mask()
        self.g.sync_pause()
        self.g.frames[2] = time.monotonic()
        self.rtc(old,'move')
        self.assertFalse(self.f.injected)
        self.assertEqual(self.g.seq,0)
        self.rtc(dict(self.message('move'),moveId=2),'move')
        self.assertEqual(self.g.seq,0)
        self.assertEqual(self.rtc(self.message())['type'],'ack')
        self.assertEqual(self.f.injected,[sim.OTHER]*2)

    def test_rtc_expired_session(self):
        old = self.begin()
        peer = self.peer()
        self.s['end'] = time.time()-1
        self.assertIsNone(self.rtc(old))
        self.assertTrue(peer.dead.is_set())
        self.assertIsNone(self.r.grant)
        self.assertFalse(self.f.injected)

    def test_session_removed_and_idle_expired(self):
        self.begin()
        self.s['seen'] = time.time()-remote_auth.SESSION_IDLE-5
        self.r.monitor()
        self.assertFalse(self.r.auth.sessions)
        self.assertIsNone(self.r.grant)
        self.assertIsNone(self.g.lease)

    def test_revoke_session_during_wss_read(self):
        self.begin()
        with self.assertRaises(PermissionError):
            self.wss(self.r.auth.sessions.clear)
        self.assertEqual(len(self.sent),1)
        self.r.monitor()
        self.assertIsNone(self.r.grant)
        self.assertIsNone(self.g.lease)
        self.assertFalse(self.f.injected)

    def test_bound_claim_requires_protection_and_frame(self):
        self.g.frame_binding = True
        self.wss()
        self.assertEqual(self.sent[-1].get('frameBinding'),'protection-v1')
        claim = dict(type='acquire',windowId=self.g.wid,epoch=self.g.epoch)
        for extra in ({},{'frameId':1},{'protection':1},{'frameId':1,'protection':0}):
            self.assertEqual(self.command(dict(claim,**extra))['type'],'rejected')
        self.assertEqual(self.command(dict(claim,frameId=1,protection=1))['type'],'acquired')

    def test_legacy_expired_frame_cannot_claim(self):
        self.wss()
        self.g.frames[1] -= 3
        claim = dict(type='acquire',windowId=self.g.wid,epoch=self.g.epoch)
        self.assertEqual(self.command(claim)['type'],'rejected')
        self.assertEqual(self.command(dict(claim,frameId=1))['type'],'rejected')

    def test_jpeg_negotiation_and_old_read(self):
        g = self.g
        calls = []
        def source(resources,target,*,monitor,overlay):
            self.assertTrue(monitor)
            self.assertEqual(target,42)
            def read():
                calls.append(self.a.protection.version)
                if len(calls)==1:
                    self.short_mask()
                return NS(size=sim.SIZE),len(calls)
            return nullcontext(read)
        sent = []
        self.media.send.side_effect = lambda _:None
        def packet(image,header,edge):
            sent.append(header)
            return b'ok'
        def ack(timeout):
            g.stream = None
            return json.dumps(dict(ack=sent[-1]['frameId']))
        self.media.recv.side_effect = ack
        with patch.object(sim.stream,'capture',source),patch.object(sim.stream,'packet',packet):
            self.r.frames(self.media,dict(windowId=g.wid,frameBinding='protection-v1'))
        self.assertEqual(calls,[1,2])
        self.assertEqual(len(sent),1)
        self.assertEqual(sent[0]['timestamp'],2)
        self.assertEqual(sent[0]['frameBinding'],'protection-v1')
        self.assertEqual(sent[0]['protection'],2)

    def test_legacy_unbound_initial_no_cursor_without_frame(self):
        self.wss()
        self.assertNotIn('frameBinding',self.sent[0])
        answer = self.command(dict(type='acquire',windowId=self.g.wid,epoch=self.g.epoch))
        self.assertEqual(answer['type'],'acquired')
        self.assertFalse('cursor' in answer)

    def test_rejected_late_input_consumes_one_sequence_only(self):
        old = self.begin()
        self.short_mask()
        self.wss()
        current = dict(self.message(),seq=2)
        for msg in (old,old):
            self.assertEqual(self.command(msg)['type'],'rejected')
        self.assertEqual(self.g.seq,1)
        self.assertEqual(self.command(current)['type'],'ack')
        self.assertEqual(self.f.injected,[sim.OTHER])

    def test_safe_to_unsafe_between_check_and_injection(self):
        msg = self.begin()
        original = sim.inp.hit
        def changed(*args):
            result = original(*args)
            self.a.block()
            return result
        with patch.object(sim.inp,'hit',side_effect=changed):
            self.assertEqual(self.command(msg)['type'],'rejected')
        self.assertFalse(self.f.injected)
        self.assertEqual(self.g.lease,msg['leaseId'])
        self.a.publish(self.a.protection.version,sim.ROOT,True)
        self.wss()
        self.assertEqual(self.command(self.message())['type'],'ack')

    def test_same_foreground_short_mask_old_legacy_message(self):
        msg = self.begin()
        del msg['generation'],msg['protection']
        self.short_mask(sim.ROOT)
        self.assertEqual(self.command(msg)['type'],'rejected')
        self.assertFalse(self.f.injected)
        self.wss()
        self.assertEqual(self.command(self.message())['type'],'ack')

    def test_selector_stays_stricter_than_legacy_display(self):
        f = sim.SingleWindow()
        self.addCleanup(f.doCleanups)
        f.setUp()
        before = f.g.follow.fields()
        self.assertEqual(f.request('tap',protection=None)['type'],'rejected')
        self.assertEqual(f.request('tap',generation=None)['type'],'rejected')
        self.assertFalse(f.injected)
        f.a.release()
        self.assertEqual(f.request('acquire',shown=None)['type'],'rejected')
        self.assertEqual(f.g.follow.fields(),before)
