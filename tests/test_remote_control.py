import threading
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from unittest.mock import patch

from test_remote_routes import fixture
from nx import remote_input as inputs, remote_windows as windows
from nx.remote_control import Authority, State
from nx.remote_observer import Mouse, Keyboard, MARK, raw


class ControlTests(unittest.TestCase):
    def setUp(self):
        self.now = 0
        self.remote = r = self.enterContext(fixture())
        screen = windows.Display(1,(0,0,800,600),True)
        self.unlocked = self.enterContext(patch.object(windows,'unlocked'))
        self.enterContext(patch.object(windows,'display',return_value=screen))
        self.enterContext(patch.object(inputs,'acquire'))
        self.s = dict(mode='wifi',device='test',write=True,seen=time.time(),end=time.time()+100,channels={})
        r.auth.sessions['test'] = self.s
        self.g = g = windows.Grant('test','w',(screen,None),True,float('inf'))
        self.a = g.authority = Authority(lambda:self.now)
        g.stream,g.session = object(),self.s
        g.frames[1] = time.monotonic()
        g.size = screen.rect[2:]
        g.bounds = windows.geometry(screen,g.size)
        r.grant = g
        self.addCleanup(r.stop_window)
        self.first = self.command('acquire')['leaseId']

    def command(self,kind,**fields):
        msg = dict(type=kind,windowId='w',epoch=self.g.epoch,generation=self.a.generation)
        msg.update(fields)
        with self.remote.lock:
            return self.remote.command(self.s,msg)

    def test_boundary_concurrent_resume_and_replay(self):
        a = self.a
        a.physical()
        generation = a.generation
        with a.gate:
            a.ready()
        self.assertTrue(a.status()['autoResume'])
        self.assertEqual(a.status()['remainingMs'],0)
        self.assertEqual(self.command('acquire')['type'],'rejected')
        with ThreadPoolExecutor(8) as pool:
            answers = list(pool.map(lambda _:self.command('resume',generation=generation),range(8)))
        self.assertEqual(sum(m['type']=='acquired' for m in answers),1)
        self.assertNotEqual(self.first,self.g.lease)
        with patch.object(inputs,'execute') as dispatch:
            self.assertEqual(self.command('tap',leaseId=self.first,seq=1)['type'],'rejected')
            dispatch.assert_not_called()
        self.assertEqual(self.command('resume')['type'],'rejected')

    def test_release_cancels_auto_resume_across_physical_lease_loss(self):
        a = self.a
        old = self.first
        a.physical([('key', True)])
        self.assertEqual(a.state, State.LOCAL_BUSY)
        self.assertTrue(a.auto_resume)
        release = dict(windowId='w', epoch=self.g.epoch, leaseId=old)
        self.assertEqual(self.command('release', **{**release, 'leaseId': 'wrong'})['type'], 'rejected')
        self.assertTrue(a.auto_resume)
        self.assertEqual(self.command('release', **release)['type'], 'released')
        self.assertFalse(a.auto_resume)
        self.assertEqual(self.command('release', **release)['type'], 'rejected')
        a.physical([('key', False)])
        with a.gate:
            a.ready()
        self.assertEqual(a.state, State.LOCAL_READY)
        self.assertFalse(a.status()['autoResume'])
        generation = a.generation
        self.assertEqual(self.command('resume', generation=generation, automatic=True)['type'], 'rejected')
        self.assertEqual(self.command('resume', generation=generation)['type'], 'acquired')

    def test_pre_pause_lease_release_cancels_inflight_auto_resume(self):
        a = self.a
        old = self.first
        a.physical([('key', True)])
        a.physical([('key', False)])
        with a.gate:
            a.ready()
        self.assertEqual(a.state, State.LOCAL_READY)
        self.assertTrue(a.status()['autoResume'])
        generation = a.generation
        with patch.object(inputs, 'check'):
            self.assertEqual(self.command('resume', generation=generation, automatic=True)['type'], 'acquired')
        self.assertNotEqual(self.g.lease, old)
        # The release was already in flight when the automatic resume issued
        # a new lease: it must revoke that lease rather than be rejected.
        self.assertEqual(self.command('release', leaseId=old)['type'], 'released')
        self.assertIsNone(self.g.lease)
        self.assertFalse(a.auto_resume)
        self.assertEqual(a.state, State.VIEWING)
        self.assertEqual(self.command('release', leaseId=old)['type'], 'rejected')
        self.assertEqual(self.command('acquire')['type'], 'acquired')

    def test_auto_resume_can_retry_and_manual_lease_retires_old_binding(self):
        a = self.a
        old = self.first
        a.physical([('key', True)])
        a.physical([('key', False)])
        with a.gate:
            a.ready()
        self.assertEqual(a.state, State.LOCAL_READY)
        self.assertTrue(a.status()['autoResume'])
        generation = a.generation
        with patch.object(inputs, 'check', side_effect=PermissionError):
            self.assertEqual(self.command('resume', generation=generation, automatic=True)['type'], 'rejected')
        self.assertTrue(a.status()['autoResume'])
        manual = self.command('resume', generation=generation)
        self.assertEqual(manual['type'], 'acquired')
        self.assertNotEqual(manual['leaseId'], old)
        self.assertEqual(self.g.lease, manual['leaseId'])
        self.assertFalse(a.auto_resume)
        # The stale pre-pause release cannot revoke the manual lease.
        self.assertEqual(self.command('release', leaseId=old)['type'], 'rejected')
        self.assertEqual(self.g.lease, manual['leaseId'])
        self.assertEqual(a.state, State.CONTROLLING)

    def test_automatic_reacquire_requires_fresh_safe_frame_without_activation(self):
        a,g = self.a,self.g
        a.block(focus=True)
        a.publish(a.protection.version,42,False)
        g.sync_pause()
        a.block(focus=True)
        a.publish(a.protection.version,42,True)
        g.sync_pause()
        g.frame_binding = True
        proof = dict(frameId=2,protection=a.protection.version,automatic=True)
        with patch.object(inputs,'check') as check, patch.object(inputs,'acquire') as activate:
            self.assertEqual(self.command('acquire',**proof)['type'],'rejected')
            check.assert_not_called()
            g.frames[2] = time.monotonic()
            self.assertEqual(self.command('acquire',**proof)['type'],'acquired')
            check.assert_called_once()
            activate.assert_not_called()
        self.assertNotEqual(g.lease,self.first)
        self.assertFalse(a.confirm)

    def test_auto_resume_never_moves_cursor_or_replays_old_input(self):
        a = self.a
        a.physical([('key',True)])
        with patch.object(inputs,'check') as check, patch.object(inputs,'acquire') as activate:
            self.assertEqual(self.command('resume',automatic=True)['type'],'rejected')
            check.assert_not_called()
            a.physical([('key',False)])
            self.assertEqual(self.command('resume',automatic=True)['type'],'acquired')
            check.assert_called_once()
            activate.assert_not_called()
        with patch.object(inputs,'execute') as dispatch:
            for i in range(10000):
                reply = self.command(('tap','move')[i%2],leaseId=self.first,seq=1,generation=1)
                self.assertEqual(reply['type'],'rejected')
            dispatch.assert_not_called()
        self.assertEqual(self.g.seq,0)

    def test_raw_devices_holds_repeat_and_unknown(self):
        a = self.a
        raw(a,None,Mouse(x=5,extra=MARK))
        raw(a,None,Keyboard(vk=65,extra=MARK))
        raw(a,17,Mouse())
        self.assertEqual(self.first,self.g.lease)
        for event in (Mouse(buttons=1),Keyboard(vk=65),Keyboard(vk=65)):
            raw(a,17,event)
        self.assertIsNone(self.g.lease)
        self.now += 4_000_000_000
        self.assertEqual(self.command('resume')['state'],'LOCAL_BUSY')
        raw(a,17,Mouse(buttons=2))
        self.now += 3_000_000_000
        self.assertTrue(self.command('resume')['held'])
        raw(a,17,Keyboard(vk=65,flags=1))
        self.assertEqual(self.command('resume')['type'],'acquired')
        raw(a,None,Mouse(buttons=0x400))
        self.assertEqual(a.reason,'source')
        self.assertIsNone(self.g.lease)

    def test_ready_push_without_client_ping(self):
        a = self.a
        a.clock = time.monotonic_ns
        a.physical()
        sent = threading.Event()
        def notify(m):
            if m['state']=='LOCAL_READY':
                sent.set()
        self.s['notify'] = notify
        worker = threading.Thread(target=self.remote.notify_control,args=(self.g,),daemon=True)
        worker.start()
        try:
            self.assertTrue(sent.wait(3))
            self.assertEqual(a.status()['remainingMs'],0)
            self.assertIsNone(self.g.lease)
        finally:
            self.remote.stop_window()
            worker.join(1)
        self.assertFalse(worker.is_alive())

    def test_revoke_cannot_resume(self):
        self.a.physical()
        self.remote.devices['test'] = dict(id='test',name='phone')
        self.remote.request('revoke',dict(deviceId='test'))
        self.assert_terminated()

    def test_private_account_change_cannot_resume(self):
        self.a.physical()
        self.remote.begin_change()
        self.remote.end_change()
        self.assert_terminated()

    def test_stop_cannot_resume(self):
        self.a.physical()
        self.remote.request('stop')
        self.assert_terminated()

    def test_locked_cannot_resume(self):
        self.a.physical()
        self.unlocked.side_effect = PermissionError
        self.remote.monitor()
        self.unlocked.side_effect = None
        self.assert_terminated()

    def test_secure_desktop_cannot_resume(self):
        self.a.physical()
        self.a.terminate()
        self.remote.monitor()
        self.assert_terminated()

    def assert_terminated(self):
        self.now += 3_000_000_000
        self.assertEqual(self.command('resume',automatic=True)['type'],'busy')
        self.assertEqual(self.command('acquire',automatic=True)['type'],'busy')
        self.assertEqual(self.a.state,State.TERMINATED)
        self.assertIsNone(self.g.lease)

    def test_focus_review_is_bounded_and_never_authorizes_input(self):
        a = self.a
        for hwnd in range(1,101):
            a.block(focus=True)
            self.assertTrue(a.status()['checking'])
            self.assertFalse(a.protection.safe)
            a.publish(a.protection.version,hwnd,True)
            self.assertFalse(a.status()['masked'])
            self.assertEqual(self.g.lease,self.first)
        a.block(focus=True)
        self.now += 1_500_000_000
        a.watchdog()
        self.assertFalse(a.status()['checking'])
        self.assertTrue(a.status()['masked'])
        a.publish(a.protection.version,42,False)
        self.assertTrue(a.confirm)
        self.assertIsNone(self.g.lease)

    def test_gate_race_and_sensitive_pause(self):
        a = self.a
        stamp = a.generation,a.protection
        old = self.g.epoch
        a.block()
        a.block()
        a.publish(1,1,True)
        self.assertFalse(a.protection.safe)
        with patch.object(inputs,'dispatch') as send,patch.object(self.g,'check'):
            with self.assertRaises(PermissionError):
                inputs.inject(self.g,[],stamp)
            a.publish(2,1,False)
            self.assertEqual(a.state,State.PROTECTED_PAUSE)
            self.g.sync_pause()
            self.assertNotEqual(self.g.epoch,old)
            self.assertFalse(self.g.frames)
            a.block()
            a.publish(3,1,True)
            self.assertEqual(a.state,State.VIEWING)
            self.assertIsNone(self.g.lease)
            self.assertEqual(self.command('resume')['type'],'rejected')
            stamp = a.generation,a.protection
            a.physical()
            with self.assertRaises(PermissionError):
                inputs.inject(self.g,[],stamp)
            send.assert_not_called()

    def test_focus_change_during_encoding_drops_inflight_frame(self):
        from contextlib import nullcontext
        from unittest.mock import Mock
        from PIL import Image
        from nx.remote_stream import Streams
        g,a = self.g,self.a
        ws = g.stream = Mock(session=self.s)
        self.s['channels']['/v2/control'] = object()
        g.frames.clear()
        def encode(image,header,edge,*,with_status=False):
            if header['frameId']==1:
                a.block()
                a.publish(a.protection.version,42,False)
                a.block()
                a.publish(a.protection.version,42,True)
                return (b'unsafe', True) if with_status else b'unsafe'
            self.assertTrue(header['confirm'])
            return (b'safe', True) if with_status else b'safe'
        def ack(timeout):
            g.stream = None
            return '{"ack":2}'
        ws.recv.side_effect = ack
        with (patch('nx.remote_stream.observe'),patch.object(self.remote,'notify_control'),
              patch('nx.remote_stream.packet',side_effect=encode),
              patch('nx.remote_stream.capture',return_value=nullcontext(lambda:(Image.new('RGB',g.item[0].rect[2:]),1))),
              patch.object(windows.gui,'GetForegroundWindow',return_value=42)):
            Streams.frames(self.remote,ws,dict(windowId='w'))
        ws.send.assert_called_once_with(b'safe')
        self.assertEqual(list(g.frames),[2])
        self.assertIsNone(g.lease)

    def test_desktop_targets_and_transient_denials(self):
        a = self.a
        with (patch.object(windows,'focused_sensitive',return_value=False),
              patch.object(windows.win32process,'GetWindowThreadProcessId',return_value=(1,2)),
              patch.object(windows,'executable') as exe,
              patch.object(windows.gui,'GetClassName') as cls,
              patch.object(windows.gui,'GetWindowText',return_value='Document'),
              patch.object(windows.gui,'GetForegroundWindow',return_value=42),
              patch.object(inputs.win32gui,'GetCursorPos',return_value=(50,50)),
              patch.object(inputs,'u') as user, patch.object(inputs,'dispatch') as send):
            user.GetThreadDpiAwarenessContext.return_value = -4
            user.GetAsyncKeyState.return_value = 0
            user.WindowFromPoint.return_value = user.GetAncestor.return_value = 42
            for name,app in [('#32770','app'),('#32768','explorer'),('Panel','ChatGPTnx'),
                             ('Progman','explorer'),('Shell_TrayWnd','explorer'),
                             ('Windows.UI.Core.CoreWindow','StartMenuExperienceHost'),
                             ('NotifyIconOverflowWindow','explorer')]:
                cls.return_value,exe.return_value = name,app+'.exe'
                for i in range(100):
                    a.block()
                    self.g.refresh()
                    self.assertEqual(self.command('tap',seq=self.g.seq+1,leaseId=self.first,
                                                  frameId=1,value='left')['type'],'rejected')
                    windows.safe_desktop_target(42)
                    a.publish(a.protection.version,42,True)
                    self.g.frames[1] = time.monotonic()
                    result = self.command('tap',seq=self.g.seq+1,leaseId=self.first,frameId=1,value='left')
                    self.assertEqual(result['type'],'ack')
                    self.assertIs(self.g,self.remote.grant)
                    self.assertEqual(self.g.lease,self.first)
            self.assertEqual(send.call_count,700)
