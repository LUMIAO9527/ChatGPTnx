"""Only synthetic OS boundaries. No monitor capture or system input."""
from types import SimpleNamespace as NS
from unittest.mock import patch
import unittest
import test_remote_picker as fixture
from nx import remote_cursor as cursor


class Receipts(unittest.TestCase):
    def setUp(self):
        sim = self.sim = fixture.SingleWindow()
        sim.setUp()
        self.addCleanup(sim.doCleanups)
        self.g, self.s = g,s = sim.g,sim.s
        s.update(mode='relay',slot=object())
        ws = self.ws = NS(session=s,slot=s['slot'],current=lambda:True)
        s['channels']['/v2/control'] = ws
        g.stream.slot = s['slot']
        g.overlay = True
        g.cursor_channel = cursor.negotiate(g,g.stream,dict(cursor=cursor.PROTOCOL))
        self.msg = dict(type='move',seq=1,x=.1,y=80/600,windowId=g.wid,epoch=g.epoch,
                        leaseId=g.lease,generation=sim.a.generation,frameId=1,
                        protection=sim.a.protection.version,**g.follow.fields())

    def sample(self):
        answer = dict(type='ack',seq=1)
        cursor.receipt(self.g,self.ws,self.msg,answer)
        return answer.get('cursor')

    def test_binding_and_sequence(self):
        g = self.g
        self.assertIsNone(self.sample())
        order=[]
        def read():
            order.append(('read',g.seq))
            return 80,80
        with patch.object(fixture.inp.win32gui,'GetCursorPos',read), patch.object(
                fixture.inp,'dispatch',lambda _:order.append(('dispatch',g.seq))), self.sim.r.lock:
            answer = self.sim.r.command(self.s,self.msg)
            self.assertEqual(answer['type'],'ack')
            cursor.receipt(g,self.ws,self.msg,answer)
        self.assertEqual(order,[('read',0),('dispatch',0),('read',1),('read',1)])
        row=answer['cursor']
        self.assertEqual((row['x'],row['y'],row['seq']),(80.5/800,80.5/600,1))
        for name in ('windowId','epoch','leaseId','generation','protection','followId','targetId','targetRev'):
            self.assertEqual(row[name],self.msg[name])
            with patch.dict(self.msg,{name:None}):
                self.assertIsNone(self.sample())
        g.seq=2
        self.assertIsNone(self.sample())

    def test_no_implicit_negotiation(self):
        g=self.g
        for hello in ({},dict(cursor='cursor-v2')):
            self.assertIsNone(cursor.negotiate(g,g.stream,hello))
        g.seq=1
        for change in (dict(mode='wifi'),dict(slot=object()),dict(slot=None)):
            with patch.dict(self.s,change):
                self.assertIsNone(cursor.negotiate(g,g.stream,dict(cursor=cursor.PROTOCOL)))
                self.assertIsNone(self.sample())
        for change in (dict(write=False),dict(windowsStopped=True)):
            with patch.dict(self.s,change):
                self.assertIsNone(self.sample())
        for field,value in [('peer',object()),('cursor_channel',None),('control',False),
                            ('overlay',False),('deadline',0),('stream',None)]:
            with patch.object(g,field,value):
                self.assertIsNone(self.sample())
        self.ws.slot=object()
        self.assertIsNone(self.sample())

    def test_unconfirmed_or_unsafe_position(self):
        self.g.seq=1
        for reads in ([(79,80)],[(80,80),(81,80)],OSError()):
            with patch.object(fixture.inp.win32gui,'GetCursorPos',side_effect=reads):
                self.assertIsNone(self.sample())
        self.sim.fg=fixture.OTHER
        self.assertIsNone(self.sample())
        self.sim.fg=fixture.ROOT
        with patch.object(fixture.inp.u,'WindowFromPoint',return_value=fixture.OTHER):
            self.assertIsNone(self.sample())
        self.sim.secret=True
        self.assertIsNone(self.sample())
        self.sim.secret=False
        def interrupt():
            self.sim.a.block()
            return 80,80
        with patch.object(fixture.inp.win32gui,'GetCursorPos',interrupt):
            self.assertIsNone(self.sample())

    def test_outside_client_initial_and_revoked(self):
        g=self.g
        for pos in ((-1,0),(800,0),(0,600),(5,-1),(0,0),(799,599)):
            answer=dict(type='acquired',leaseId=g.lease,**self.sim.a.status())
            with patch.object(fixture.inp.win32gui,'GetCursorPos',return_value=pos):
                cursor.receipt(g,self.ws,dict(self.msg,type='acquire'),answer)
            self.assertEqual('cursor' in answer,pos in ((0,0),(799,599)))
        g.seq=1
        self.sim.a.release()
        self.assertIsNone(self.sample())
