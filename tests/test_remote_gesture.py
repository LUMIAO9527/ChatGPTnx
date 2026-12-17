import json
import threading
import time
import unittest
from unittest.mock import Mock, patch
import test_remote_routes
from nx.remote_control import Authority
from nx.remote_windows import Display, Grant
from nx.remote_stream import Streams, window_rows
from nx.remote_routes import dispatch, session_fields
from nx import remote_input as inputs


class Metadata(unittest.TestCase):
    def test_session_and_first_list_match(self):
        for mode in ('wifi','tailscale','relay'):
            r = Streams()
            r.lock,r.auth,r.bridge,r.supported = threading.Lock(),Mock(),Mock(),True
            ws = Mock()
            slot = object() if mode=='relay' else None
            ws.session = dict(mode=mode,slot=slot,csrf='c',write=True,autoEnter=False,
                              channels={'/v2/control':ws})
            r.auth.session.return_value = ws.session
            r.auth.sessions = {'s':ws.session}
            r.grant = None
            r.bridge.status.return_value = dict(revision=1,wifiListening=mode!='wifi')
            _,body,_ = dispatch(r,mode,'','/v2/session',False,None,'s',None,'','',slot=slot)
            ws.recv.side_effect = EOFError
            with self.assertRaises(EOFError):
                r.control(ws)
            first = json.loads(ws.send.call_args.args[0])
            for k,v in session_fields(mode).items():
                self.assertEqual(body[k],v)
                self.assertEqual(first[k],v)

    def test_fields(self):
        rows = window_rows({'a':(Display(1,(),True),'a',0),'b':(Display(2,(),False),'b',0),
                            'c':(42,'App',0)})
        self.assertEqual([(r['kind'],r['primary']) for r in rows],
                         [('display',True),('display',False),('window',False)])
        for mode in ('relay','wifi','tailscale'):
            with patch('socket.gethostname',return_value='private.example'):
                data = session_fields(mode)
            self.assertEqual(data['route'],mode)
            self.assertRegex(data['hostName'],r'^PC-[a-f0-9]{8}$')
            for key in ('sustainedMouse','extendedKeys','middleButton','xButtons'):
                self.assertTrue(data['capabilities'][key])


class Lifecycle(unittest.TestCase):
    def test_interrupt(self):
        from nx.remote_control import Drag
        for action in ('release','physical','block','terminate','watchdog','publish'):
            a = Authority(lambda: 0)
            a.issue(0,a.protection,False)
            up = Mock()
            a.drag = Drag('one','left',up,0,1)
            if action=='watchdog':
                a.clock = lambda: 9_000_000_000
                a.checked = a.clock()
            getattr(a,action)(*([0,1,False] if action=='publish' else []))
            a.end_drag()
            up.assert_called_once_with()
            self.assertIsNone(a.drag)

    def test_failed_up_blocks_new_grant(self):
        from nx.remote_control import retry_up
        up = Mock(side_effect=[PermissionError,None])
        with patch('nx.remote_control.threading.Timer'):
            retry_up(up)
            a = Authority()
            self.assertIsNone(a.issue(0,a.protection,False))
            retry_up(up)
            self.assertTrue(a.issue(0,a.protection,False))


class Actions(unittest.TestCase):
    def setUp(self):
        g = self.g = Grant.__new__(Grant)
        g.authority = a = Authority()
        a.publish(0,1,True)
        a.issue(0,a.protection,False)
        rect = (0,0,100,100)
        g.item,g.bounds = (Display(1,rect,True),1),(rect,)
        g.check = g.check_identity = Mock()
        g.seq,g.used,g.frames,g.wid,g.epoch = 0,time.monotonic(),{1:time.monotonic()},'w','e'
        self.msg = dict(windowId='w',epoch='e',protection=0,frameId=1,leaseId=g.lease)
        self.send = self.enterContext(patch.object(inputs,'dispatch'))
        gui = self.enterContext(patch.object(inputs,'win32gui',error=inputs.win32gui.error))
        gui.GetForegroundWindow.return_value = 1
        gui.GetCursorPos.return_value = (10,10)
        user = self.enterContext(patch.object(inputs,'u'))
        user.GetThreadDpiAwarenessContext.return_value = -4
        user.GetAsyncKeyState.return_value = 0
        user.GetSystemMetrics.side_effect = lambda i:rect[i-76]
        self.enterContext(patch.object(inputs,'hit',return_value=(1,1)))

    def fire(self,kind,**args):
        return inputs.execute(self.g,dict(self.msg,type=kind,seq=self.g.seq+1,**args))

    def flags(self):
        return [e.data.mouse.flags for e in self.send.call_args.args[0]]

    def test_actions(self):
        for kind,flags in [('middle_click',[32,64]),('double_click',[2,4]*2),
                           ('triple_click',[2,4]*3),('xbutton',[128,256])]:
            self.fire(kind,value='back')
            self.assertEqual(self.flags(),flags)
        self.fire('xbutton',value='forward')
        self.assertEqual(self.send.call_args.args[0][0].data.mouse.data,2)
        for axis,flag in [('horizontal',4096),('vertical',2048)]:
            self.g.authority.wheel_at = None
            self.fire('wheel',value=-4,axis=axis)
            self.assertEqual(self.flags(),[flag])
            for value in (1,5,0,True):
                with self.assertRaises(PermissionError):
                    self.fire('wheel',value=value)

    def test_keys(self):
        for name,codes in inputs.CHORDS.items():
            self.fire('key',value=name)
            events = [e.data.key for e in self.send.call_args.args[0]]
            self.assertEqual([k.vk for k in events],codes+codes[::-1])
            self.assertEqual([k.flags & 2 for k in events],[0]*len(codes)+[2]*len(codes))
        with self.assertRaises(KeyError):
            self.fire('key',value='Alt+F4')

    def test_drag(self):
        down = dict(button='left',gestureId='one',x=.2,y=.3)
        for stale in (dict(frameId=2),dict(leaseId='old'),dict(mask_rev=1)):
            with self.assertRaises(PermissionError):
                self.fire('mouse_down',**down,**stale)
        self.fire('mouse_down',**down)
        self.fire('mouse_down',**down)
        self.assertEqual(self.send.call_count,1)
        self.assertEqual(self.flags(),[0xc001,2])
        for delta in (3,-1):
            self.fire('move',gestureId='one',dx=delta,dy=0)
        for kind,args in [('move',dict(gestureId='old',dx=1,dy=1)),('key',dict(value='Alt+Tab'))]:
            with self.assertRaises(PermissionError):
                self.fire(kind,**args)
        self.g.authority.end_drag()
        self.assertEqual(self.flags(),[4])
        with self.assertRaises(PermissionError):
            self.fire('mouse_down',**down)

    def channel(self):
        r = Streams()
        r.changes = False
        g = r.grant = self.g
        g.session = {}
        g.deadline = time.monotonic()+60
        g.control = g.stream = True
        return r

    def test_invalid_key_keeps_window(self):
        r = self.channel()
        g = self.g
        g.item = (1,1)
        lease = g.lease
        for value in ('Alt+F4', []):
            reply = r.command(g.session,dict(self.msg,type='key',value=value,seq=g.seq+1))
            self.assertEqual(reply['error'],'denied')
            self.assertIs(r.grant,g)
            self.assertEqual(g.lease,lease)
        self.send.assert_not_called()

    def test_long_text_keeps_window(self):
        r = self.channel()
        g = self.g
        g.item = (1,1)
        lease = g.lease
        for text in ('x'*257,'x\x00'):
            reply = r.command(g.session,dict(self.msg,type='text',value=text,seq=g.seq+1))
            self.assertEqual(reply['error'],'invalid_text')
            self.assertIs(r.grant,g)
            self.assertEqual(g.lease,lease)
        self.send.assert_not_called()
        with patch.object(inputs,'check'):
            reply = r.command(g.session,dict(self.msg,type='text',value='ok',seq=g.seq+1))
        self.assertEqual(reply['type'],'ack')

    def test_cleanup_channel(self):
        r = self.channel()
        g = self.g
        down = dict(self.msg,type='mouse_down',gestureId='a',button='middle',x=.2,y=.2,seq=1)
        for _ in range(2):
            self.assertEqual(r.command(g.session,down)['type'],'ack')
        self.assertEqual(self.send.call_count,1)
        g.frames.clear()
        up = dict(type='mouse_up',gestureId='a',leaseId=g.lease)
        for stale in (dict(gestureId='b'),dict(leaseId='old')):
            self.assertEqual(r.command(g.session,dict(up,**stale))['type'],'rejected')
        for _ in range(2):
            self.assertEqual(r.command(g.session,up)['type'],'ack')
        self.assertEqual(self.send.call_count,2)
        self.assertEqual(self.flags(),[64])

    def test_switch(self):
        self.fire('mouse_down',button='right',gestureId='a',x=.2,y=.2)
        self.g.reset_geometry()
        self.assertEqual(self.flags(),[16])

    def test_stop(self):
        r = self.channel()
        self.fire('mouse_down',button='right',gestureId='a',x=.2,y=.2)
        r.stop_window()
        self.assertEqual(self.flags(),[16])

    def test_disconnect(self):
        r = self.channel()
        g = self.g
        self.fire('mouse_down',button='left',gestureId='a',x=.2,y=.2)
        r.lock,r.live,r.control = threading.Lock(),Mock(),Mock(side_effect=EOFError)
        ws = Mock()
        ws.session = g.session
        g.session.update(csrf='c',channels={})
        ws.request.path = '/v2/control'
        ws.recv.return_value = json.dumps(dict(csrf='c'))
        r.stream(ws)
        self.assertIsNone(r.grant)
        self.assertEqual(self.flags(),[4])
