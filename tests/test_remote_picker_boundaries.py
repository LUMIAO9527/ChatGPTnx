"""Exercise real picker, process/token, trust and focus policy with fake OS calls."""
import ctypes
import ntpath
import time
import unittest
from types import SimpleNamespace as NS
from unittest.mock import patch
from uuid import UUID

import test_remote_picker as fixture
from test_remote_picker import ROOT, PICK, NEST, SIZE, win, picker, raw, Mouse, State

HOST = r'd:\fixture\windows\explorer.exe'
ROOT_IMAGE = r'd:\fixture\orca.exe'
SYSTEM = r'D:\Fixture\Windows\System32'
ROOT_PID = 41001


class BoundaryTests(unittest.TestCase):
    def setUp(self):
        # Reuse the window tree and transport doubles, but restore production
        # functions before constructing the grant exercised by these tests.
        host, probe, executable = picker.system_host, picker.Follow.probe, win.executable
        s = self.s = fixture.SingleWindow()
        self.addCleanup(s.doCleanups)
        s.setUp()
        s.r.stop_window()
        self.enterContext(patch.object(picker,'system_host',host))
        self.enterContext(patch.object(picker.Follow,'probe',probe))
        self.enterContext(patch.object(win,'executable',executable))
        self.reject = None
        self.calls = []
        self.trust_result = 0
        self.image = HOST
        self.protected = True

        def session(pid):
            self.calls.append(('session',pid))
            return 9 if pid==s.pid and self.reject=='session' else 7

        def query(handle,flags,buffer,size):
            pid = handle.value
            self.calls.append(('image',pid))
            buffer.value = self.image if pid==s.pid else ROOT_IMAGE
            return True

        def token(handle,access):
            self.calls.append(('token',int(handle)))
            if handle==s.pid and self.reject=='token':
                raise OSError('OpenProcessToken denied')
            return fixture.Handle(handle+100000)

        def information(handle,field):
            pid = handle-100000
            self.calls.append(('info',pid,field))
            if pid==s.pid and self.reject==('query',field):
                raise OSError('GetTokenInformation denied')
            if field==win.win32security.TokenElevation:
                return pid==s.pid and self.reject=='elevated'
            if field==win.win32security.TokenUser:
                return ('other' if pid==s.pid and self.reject=='sid' else 'sid',0)
            raise AssertionError(field)

        def protected(server,path):
            self.calls.append(('wrp',server,path.value))
            return self.protected

        def verify(hwnd,action,ptr):
            data = ptr._obj
            self.calls.append(('trust',UUID(bytes_le=action.raw[:16]),data.file.contents.path,
                               data.ui,data.choice,data.flags))
            if self.trust_result is None:
                raise OSError('WinVerifyTrust unavailable')
            return self.trust_result

        win.os.path = NS(normcase=ntpath.normcase,realpath=ntpath.normpath)
        win.win32api.GetSystemDirectory = lambda: SYSTEM
        win.win32api.OpenProcess = lambda access,inherit,pid: fixture.Handle(pid)
        win.win32ts.ProcessIdToSessionId = session
        win.win32security.OpenProcessToken = token
        win.win32security.GetTokenInformation = information
        win.c.create_unicode_buffer = ctypes.create_unicode_buffer
        win.c.windll.kernel32.QueryFullProcessImageNameW = query
        # Local ctypes facade: real ABI construction, no host DLL or global patch.
        dlls = NS(sfc=NS(SfcIsFileProtected=protected),wintrust=NS(WinVerifyTrust=verify))
        api = NS(windll=dlls, **{name:getattr(ctypes,name) for name in
                 ('Structure','c_void_p','POINTER','sizeof','pointer','create_string_buffer','byref')})
        self.enterContext(patch.object(picker,'c',api))
        g = s.g = s.r.grant = win.Grant('fixture','root-id',win.identity(ROOT),True,float('inf'))
        s.a = g.authority
        g.authority.clock = lambda:s.now
        g.session,g.stream = s.s,s.s['channels']['/v2/frames']
        g.follow = picker.Follow(g)
        s.prime()
        self.g = g
        self.root = g.follow.fields()
        self.assertEqual(g.item[-1],ROOT_IMAGE)

    def tick_proof(self):
        # Single deterministic UIA worker iteration. Only the IsPassword value
        # comes from a stub; request keys, deadlines and verification are real.
        class EndTick(Exception):
            pass
        self.assertIsNotNone(self.g.follow.request)
        with patch.object(self.s.a.inspect,'wait',side_effect=[True,EndTick()]):
            with self.assertRaises(EndTick):
                self.g.follow.inspect(lambda:False)
        self.s.r.monitor()

    def snapshot(self):
        g = self.g
        n = max(g.frames)
        return dict(g.follow.fields(),epoch=g.epoch,generation=self.s.a.generation,
                    protection=self.s.a.protection.version,frameId=n,shown=g.follow.receipts[n][0],
                    leaseId=g.lease,seq=g.seq+1)

    def no_replay(self,old):
        s = self.s
        n = len(s.injected)
        for kind in ('acquire','tap'):
            self.assertIn(s.request(kind,**old)['type'],('busy','rejected'))
        self.assertEqual(len(s.injected),n)
        self.assertIsNone(self.g.lease)

    def start(self):
        s = self.s
        self.assertEqual(s.request('tap')['type'],'ack')
        old = self.snapshot()
        s.open_picker()
        s.r.monitor()
        self.assertIsNone(self.g.lease)
        self.assertFalse(self.g.frames)
        return old

    def denied(self,reason):
        self.reject = reason
        old = self.start()
        self.assertIsNone(self.s.r.grant)
        self.assertEqual(self.s.a.state,State.TERMINATED)
        self.assertFalse(self.s.props)
        self.assertFalse(self.s.sources)
        self.assertEqual(self.s.injected,[ROOT])
        self.no_replay(old)
        self.assertIn(('image',self.s.pid),self.calls)
        if reason:
            self.assertFalse(any(row[0]=='trust' for row in self.calls))

    def test_foreign_sid(self):
        self.denied('sid')
        self.assertIn(('info',self.s.pid,win.win32security.TokenUser),self.calls)

    def test_foreign_session(self):
        self.denied('session')
        self.assertIn(('session',self.s.pid),self.calls)
        self.assertNotIn(('token',self.s.pid),self.calls)

    def test_elevated_host_only(self):
        self.denied('elevated')
        self.assertIn(('info',self.s.pid,win.win32security.TokenElevation),self.calls)
        self.assertNotIn(('info',self.s.pid,win.win32security.TokenUser),self.calls)

    def test_token_open_error(self):
        self.denied('token')
        self.assertIn(('token',self.s.pid),self.calls)

    def test_elevation_query_error(self):
        self.denied(('query',win.win32security.TokenElevation))
        self.assertIn(('info',self.s.pid,win.win32security.TokenElevation),self.calls)

    def test_user_query_error(self):
        self.denied(('query',win.win32security.TokenUser))
        self.assertIn(('info',self.s.pid,win.win32security.TokenUser),self.calls)

    def assert_trust_call(self):
        self.assertIn(('wrp',None,HOST),self.calls)
        self.assertIn(('trust',UUID('00aac56b-cd44-11d0-8cc2-00c04fc295ee'),HOST,2,1,0x1000),self.calls)

    def test_bad_signature(self):
        self.trust_result = -2146762496  # TRUST_E_NOSIGNATURE
        self.denied(None)
        self.assert_trust_call()

    def test_signature_api_error(self):
        self.trust_result = None
        self.denied(None)
        self.assert_trust_call()

    def test_unprotected_binary(self):
        self.protected = False
        self.denied(None)
        self.assertIn(('wrp',None,HOST),self.calls)
        self.assertFalse(any(row[0]=='trust' for row in self.calls))

    def test_named_like_explorer_elsewhere(self):
        self.image = r'd:\fixture\downloads\explorer.exe'
        self.denied(None)
        self.assertFalse(any(row[0] in ('trust','wrp') for row in self.calls))

    def enter(self):
        old = self.start()
        self.assert_trust_call()
        self.assertTrue(self.g.follow.waiting)
        self.tick_proof()
        self.assertEqual(self.g.item[0],PICK)
        self.no_replay(old)
        self.s.prime()

    def close_all(self,enabled=True):
        s = self.s
        s.visible = s.nested = False
        s.disabled = not enabled
        s.fg = ROOT
        s.r.monitor()

    def returned(self,old):
        self.tick_proof()
        self.assertIs(self.s.r.grant,self.g)
        self.assertEqual(self.g.item[0],ROOT)
        self.assertEqual(self.g.follow.fields()['viewId'],self.root['viewId'])
        self.assertNotEqual(self.g.follow.target,self.root['targetId'])
        self.assertEqual(len(self.s.props),1)
        self.assertFalse(self.g.frames)
        self.no_replay(old)
        self.assertEqual(self.s.request('acquire')['type'],'rejected')
        self.s.prime()
        self.assertNotEqual(old['leaseId'],self.g.lease)

    def lose_marker(self, target=PICK, fg=ROOT, disabled=False, alive=False):
        s = self.s
        put = win.u.SetPropW
        self.attempts = []
        win.gui.IsWindow = lambda h: s.nested if h==NEST else (s.visible if h==PICK else True)
        def mark(hwnd,key,value):
            if hwnd.value!=target:
                return put(hwnd,key,value)
            self.attempts.append(hwnd.value)
            if not alive:
                if target==NEST:
                    s.nested = False
                else:
                    s.visible = False
                s.disabled = disabled
                s.fg = fg
            return 0
        win.u.SetPropW = mark

    def test_close_between_host_check_and_marker(self):
        self.lose_marker()
        old = self.start()
        self.assert_trust_call()
        self.assertEqual(self.attempts,[PICK])
        self.assertEqual(self.s.injected,[ROOT])
        self.assertIs(self.s.r.grant,self.g,'fast close terminated the original grant')
        self.assertFalse(self.s.a.protection.safe)
        self.assertIsNone(self.g.follow.pending)
        self.s.r.monitor()
        self.returned(old)

    def test_marker_denied_live_hwnd(self):
        self.lose_marker(alive=True)
        old = self.start()
        self.assertTrue(win.gui.IsWindow(PICK))
        self.assertIsNone(self.s.r.grant)
        self.assertFalse(self.s.props)
        self.no_replay(old)

    def test_marker_close_then_reuse_during_proof(self):
        self.lose_marker()
        old = self.start()
        self.s.r.monitor()
        self.assertIsNotNone(self.g.follow.request,'parent proof was never requested')
        self.assertEqual(self.g.follow.request[0],ROOT)
        self.s.visible = True  # same numeric handle now belongs to a new object
        self.tick_proof()
        self.assertIsNone(self.s.r.grant)
        self.no_replay(old)

    def test_marker_close_foreground_stolen(self):
        self.lose_marker(fg=fixture.OTHER)
        old = self.start()
        self.s.r.monitor()
        self.assertIsNone(self.s.r.grant)
        self.no_replay(old)
        self.assertEqual(self.s.injected,[ROOT])

    def test_marker_close_no_foreground_then_disabled_parent(self):
        self.lose_marker(fg=0,disabled=True)
        old = self.start()
        self.assertIs(self.s.r.grant,self.g)
        self.assertFalse(self.s.a.protection.safe)
        self.no_replay(old)
        self.s.fg = ROOT
        self.s.r.monitor()
        self.assertIsNone(self.g.follow.request)
        self.assertFalse(self.s.a.protection.safe)
        self.no_replay(old)
        self.close_all()
        self.returned(old)

    def test_marker_close_parent_reused(self):
        self.lose_marker()
        old = self.start()
        self.assertIs(self.s.r.grant,self.g)
        self.s.props.pop((ROOT,self.g.marker))
        self.s.r.monitor()
        self.assertIsNone(self.s.r.grant)
        self.no_replay(old)

    def test_marker_close_parent_uia_password(self):
        self.lose_marker()
        old = self.start()
        self.s.r.monitor()
        self.assertIsNotNone(self.g.follow.request,'parent proof was never requested')
        self.assertEqual(self.g.follow.request[0],ROOT)
        self.g.follow.inspect(lambda:True)
        self.s.r.monitor()
        self.assertIsNone(self.s.r.grant)
        self.no_replay(old)

    def test_marker_close_nested_returns_to_verified_direct_parent(self):
        self.enter()
        s = self.s
        before = self.g.follow.fields()
        self.lose_marker(target=NEST,fg=PICK,disabled=True)
        win.win32process.GetWindowThreadProcessId = lambda h:(1000+h,ROOT_PID if h==ROOT else s.pid)
        self.assertEqual(s.request('tap')['type'],'ack')
        old = self.snapshot()
        s.nested,s.fg = True,NEST
        s.r.monitor()
        self.assertEqual(self.attempts,[NEST])
        self.assertIs(s.r.grant,self.g)
        self.assertFalse(self.g.frames)
        self.assertIsNone(self.g.lease)
        s.r.monitor()
        self.tick_proof()
        self.assertEqual(self.g.item[0],PICK)
        after = self.g.follow.fields()
        self.assertEqual(before['viewId'],after['viewId'])
        self.assertNotEqual(before['targetId'],after['targetId'])
        self.no_replay(old)
        self.assertEqual(s.request('acquire')['type'],'rejected')
        s.prime()
        self.assertNotEqual(self.g.lease,old['leaseId'])
        self.assertEqual(s.injected,[ROOT,PICK])

    def test_marker_close_physical_takeover_during_parent_probe(self):
        s = self.s
        self.lose_marker()
        old = self.start()
        s.r.monitor()
        self.assertIsNotNone(self.g.follow.request)
        raw(s.a,17,Mouse(buttons=1))
        self.tick_proof()
        self.no_replay(old)
        self.assertEqual(s.a.state,State.LOCAL_BUSY)
        self.g.bounds,self.g.size = win.geometry(ROOT,SIZE),SIZE
        self.g.frames[1] = time.monotonic()
        picker.frame_fields(self.g,1)
        self.assertEqual(s.request('acquire')['type'],'rejected')
        self.assertEqual(s.request('resume')['type'],'rejected')
        self.assertIsNone(self.g.lease)
        self.assertEqual(s.injected,[ROOT])

    def test_marker_close_parent_identity_changed(self):
        self.lose_marker()
        old = self.start()
        self.assertIs(self.s.r.grant,self.g)
        win.win32security.LookupAccountName = lambda *_:('replacement-sid',)
        self.s.r.monitor()
        self.assertIsNone(self.s.r.grant)
        self.no_replay(old)

    def test_marker_close_unknown_hwnd_state_not_treated_as_destroyed(self):
        self.lose_marker()
        win.gui.IsWindow = lambda h:None
        old = self.start()
        self.assertIsNone(self.s.r.grant)
        self.no_replay(old)

    def test_marker_close_during_root_read_discards_pre_transition_image(self):
        s = self.s
        self.lose_marker()
        def first_read_after_tap():
            s.on_read = lambda:None
            s.open_picker()
            s.r.monitor()
            self.assertIs(s.r.grant,self.g)
            self.assertFalse(self.g.frames)
            s.r.monitor()
            self.tick_proof()
            self.no_replay(self.old)

        def ack(n):
            if n==1:
                self.assertEqual(s.request('acquire')['type'],'acquired')
                self.assertEqual(s.request('tap')['type'],'ack')
                self.old = self.snapshot()
                s.on_read = first_read_after_tap
            else:
                self.assertEqual(n,2)
                self.assertIsNone(self.g.lease)
                self.assertEqual(s.request('acquire',shown=self.old['shown'])['type'],'rejected')
                self.assertEqual(s.request('acquire')['type'],'acquired')
                self.g.stream = None
        s.play(ack)
        self.assertEqual(s.sources,[ROOT,ROOT])
        self.assertEqual([h for h,_ in s.sent],[ROOT,ROOT])
        first,last = [m for _,m in s.sent]
        self.assertNotEqual(first['targetId'],last['targetId'])
        self.assertEqual(first['viewId'],last['viewId'])
        self.assertEqual(last['read_epoch'],last['epoch'])
        self.assertEqual(list(self.g.frames),[last['frameId']])
        self.assertEqual(s.injected,[ROOT])

    def test_close_before_picker_focus_proof(self):
        old = self.start()
        self.assertEqual(self.g.follow.request[0],PICK)
        self.close_all()
        self.assertIsNotNone(self.g.follow.request,'parent proof was never requested')
        self.assertEqual(self.g.follow.request[0],ROOT)
        self.returned(old)
        self.assertEqual(self.s.injected,[ROOT])
        self.assertFalse(self.s.sources)

    def test_nested_dialogs_close_together(self):
        self.enter()
        s = self.s
        self.assertEqual(s.request('tap')['type'],'ack')
        s.nested,s.fg = True,NEST
        # Nested picker belongs to the outer picker process.
        win.win32process.GetWindowThreadProcessId = lambda h:(1000+h,ROOT_PID if h==ROOT else s.pid)
        s.r.monitor()
        self.tick_proof()
        self.assertEqual(len(s.props),3)
        self.assertEqual(self.g.item[0],NEST)
        s.prime()
        old = self.snapshot()
        # Both HWNDs have actually died between monitor iterations.
        live = {ROOT,PICK,NEST}
        win.gui.IsWindow = live.__contains__
        for hwnd in (NEST,PICK):
            live.remove(hwnd)
            s.props.pop((hwnd,next(e.marker for e in self.g.follow.stack if e.item[0]==hwnd)))
            self.assertFalse(win.gui.IsWindow(hwnd))
        self.close_all()
        self.returned(old)
        self.assertEqual(s.injected,[ROOT,PICK])

    def test_parent_enable_delayed(self):
        self.enter()
        old = self.snapshot()
        self.close_all(enabled=False)
        for _ in range(3):
            self.s.r.monitor()
            self.assertFalse(self.s.a.protection.safe)
            self.assertFalse(self.g.frames)
            self.no_replay(old)
        self.close_all()
        self.returned(old)

    def test_takeover_while_parent_disabled(self):
        self.enter()
        old = self.snapshot()
        self.close_all(enabled=False)
        s = self.s
        raw(s.a,17,Mouse(buttons=1))
        self.close_all()
        self.tick_proof()
        self.no_replay(old)
        self.assertEqual(self.g.item[0],ROOT)
        self.g.bounds,self.g.size = win.geometry(ROOT,SIZE),SIZE
        self.g.frames[1] = time.monotonic()
        picker.frame_fields(self.g,1)
        s.now += 3_000_000_000
        self.assertEqual(s.request('resume')['type'],'rejected')
        raw(s.a,17,Mouse(buttons=2))
        s.now += 2_000_000_000
        picker.frame_fields(self.g,1)
        self.assertEqual(s.request('acquire')['type'],'rejected')
        self.assertIsNone(self.g.lease)
        self.assertEqual(s.request('resume')['type'],'acquired')
        self.assertNotEqual(old['leaseId'],self.g.lease)
        self.assertEqual(s.injected,[ROOT])

    def test_return_during_jpeg_read_drops_picker_and_queued_click(self):
        s = self.s
        def during_read():
            s.on_read = lambda:None
            self.close_all()
            self.tick_proof()
            self.no_replay(self.old)

        def ack(n):
            if n==1:
                self.assertEqual(s.request('acquire')['type'],'acquired')
                self.start()
                self.tick_proof()
                self.assertEqual(self.g.item[0],PICK)
            elif n==2:
                self.assertEqual(s.request('acquire')['type'],'acquired')
                self.old = self.snapshot()
                s.on_read = during_read
            else:
                self.assertEqual(n,3)
                self.assertIsNone(self.g.lease)
                self.g.stream = None

        s.play(ack)
        self.assertEqual(s.sources,[ROOT,PICK,ROOT])
        self.assertEqual([h for h,_ in s.sent],[ROOT,PICK,ROOT])
        first,dialog,last = [m for _,m in s.sent]
        self.assertEqual(first['viewId'],last['viewId'])
        self.assertNotEqual(first['targetId'],last['targetId'])
        self.assertNotEqual(dialog['targetId'],last['targetId'])
        self.assertEqual(last['read_epoch'],last['epoch'])
        self.assertEqual(list(self.g.frames),[last['frameId']])
        self.assertEqual(s.injected,[ROOT])
