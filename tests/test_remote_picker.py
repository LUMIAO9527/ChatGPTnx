"""Synthetic single-window regression probes. No native capture, hooks or input.

Picker trust is a fixture premise, not evidence about Orca's real window tree.
"""
import json
import threading
import time
import unittest
from contextlib import nullcontext
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import sys
from pathlib import Path
sys.path.insert(0,str(Path(__file__).resolve().parents[1]/"src"))
from nx import remote_picker as picker
from nx import remote_input as inp, remote_stream as stream, remote_windows as win
from nx.remote_control import State
from nx.remote_observer import Mouse, raw

ROOT, PICK, OTHER, SECRET, VIEW, NAME, OK, CANCEL, NEST = range(101, 110)
native_probe = picker.Follow.probe
SIZE = (800, 600)
RECT = (0, 0, *SIZE)


class Handle(int):
    def close(self):
        pass


def value(h):
    return getattr(h, 'value', h)


class SingleWindow(unittest.TestCase):
    def replace(self, module, **changes):
        self.enterContext(patch.multiple(module, **changes))

    def setUp(self):
        self.fg = ROOT
        self.nested = self.already = self.missing = False
        self.host = self.enterContext(patch.object(picker, 'system_host'))
        self.probe = self.enterContext(patch.object(picker.Follow,'probe',return_value=True))
        self.disabled = self.visible = self.secret = False
        self.owner = ROOT
        self.pid = 41002
        self.props = {}
        self.injected = []
        self.now = 0
        self.on_read = lambda: None
        self.sources = []
        self.sent = []
        self.fail_native = Mock(side_effect=AssertionError('native operation forbidden'))
        self.addCleanup(self.fail_native.assert_not_called)
        children = {VIEW: PICK, NAME: PICK, OK: PICK, SECRET: ROOT}
        classes = {ROOT: 'Chrome_WidgetWin_1', OTHER: 'Chrome_WidgetWin_1',
                   PICK: '#32770', VIEW: 'SHELLDLL_DefView', NAME: 'Edit',
                   OK: 'Button', CANCEL: 'Button', NEST:'#32770', SECRET: 'Edit'}

        def ancestor(h, flag):
            if self.nested and value(h)==NAME:
                return NEST
            h = children.get(value(h), value(h))
            return (self.owner or h) if flag == 3 and h == PICK else h

        def relation(h, flag):
            assert flag == 4  # GW_OWNER
            if value(h)==NEST:
                return PICK
            return self.owner if value(h) == PICK else 0

        def enumerate_children(h, callback, arg):
            if h in (PICK,NEST):
                for child in (NAME,OK,CANCEL) if self.missing else (VIEW,NAME,OK,CANCEL):
                    if not callback(child, arg):
                        break

        def info(tid, ptr):
            data = ptr._obj
            data.active = tid - 1000
            data.focus = (SECRET if self.secret else ROOT) if data.active == ROOT else NAME
            return 1

        def prop(h, k, v):
            self.props[value(h), k] = v
            return 1

        gui = NS(GetForegroundWindow=lambda: self.fg, GetAncestor=ancestor,
                 GetWindow=relation, EnumChildWindows=enumerate_children,
                 EnumWindows=lambda cb,arg: [cb(h,arg) for h in [ROOT]+([PICK] if self.visible or self.already else [])],
                 GetDlgCtrlID=lambda h: {NAME: 1148, OK: 1, CANCEL: 2}.get(h, 0),
                 IsWindowVisible=lambda h: self.nested if h==NEST else h != PICK or self.visible,
                 IsWindow=lambda h: h != PICK or self.visible,
                 IsIconic=lambda h: False, IsWindowEnabled=lambda h: not self.nested if h==PICK else h != ROOT or not self.disabled,
                 GetWindowLong=lambda h, k: win.ES_PASSWORD if h == SECRET and k == -16 else 0,
                 GetWindowRect=lambda h: RECT, GetClassName=classes.__getitem__,
                 GetWindowText=lambda h: 'same caption', GetCursorPos=lambda: (80, 80),
                 error=OSError)
        u = NS(SetPropW=prop, GetPropW=lambda h,k: self.props.get((value(h), k)),
               RemovePropW=lambda h,k: self.props.pop((value(h), k), None),
               GetGUIThreadInfo=info, GetAncestor=ancestor, GetWindow=relation,
               GetForegroundWindow=gui.GetForegroundWindow, GetAsyncKeyState=lambda k: 0,
               GetThreadDpiAwarenessContext=lambda: -4, AreDpiAwarenessContextsEqual=lambda *_: 1,
               WindowFromPoint=lambda p: self.fg, MonitorFromPoint=lambda *_: 1,
               GetSystemMetrics=lambda k: RECT[k-76], SendInput=self.fail_native,
               SetForegroundWindow=self.fail_native)
        api = NS(OpenProcess=lambda *args: Handle(11), GetUserName=lambda: 'fixture')
        sec = NS(OpenProcessToken=lambda *_: Handle(12), TokenElevation=1, TokenUser=2,
                 GetTokenInformation=lambda _, k: False if k == 1 else ('sid',),
                 LookupAccountName=lambda *_: ('sid',))
        proc = NS(GetWindowThreadProcessId=lambda h: (1000+h, self.pid if h == PICK else 41001))
        # Proxy ctypes in this module only. Never mutate kernel32/user32 exports.
        kernel = NS(GetProcessTimes=lambda *_: 1)
        ct = NS(windll=NS(kernel32=kernel), byref=win.c.byref, sizeof=win.c.sizeof)
        geo = lambda h, size: (RECT, RECT, 96)
        self.replace(win, gui=gui, u=u, c=ct, win32api=api, win32security=sec, win32process=proc,
                     win32ts=NS(ProcessIdToSessionId=lambda _: 7), unlocked=lambda: None,
                     os=NS(getpid=lambda: 60000), geometry=geo, dwm=lambda h,k,out: out,
                     executable=lambda pid: (r'C:\Windows\explorer.exe' if pid == 41002
                                             else r'D:\fixture\orca.exe'))
        self.replace(inp, win32gui=gui, u=u, dispatch=lambda events: self.injected.append(self.fg))
        self.replace(stream, geometry=geo, observe=lambda *_: None, capture=self.capture,
                     threading=NS(Thread=lambda **_: NS(start=lambda: None)),
                     time=NS(time=time.time, monotonic=time.monotonic, sleep=lambda _: None))
        self.r = r = stream.Streams()
        r.lock = threading.RLock()
        r.paths = NS(resources=None)
        r.changes = 0
        self.s = dict(device='fixture', write=True, mode='usb', channels={'/v2/control': object()})
        r.auth = NS(expire=lambda: None, sessions={'fake': self.s})
        self.g = g = r.grant = win.Grant('fixture','root-id',win.identity(ROOT),True,float('inf'))
        self.addCleanup(r.stop_window)
        g.follow = picker.Follow(g)
        self.a = g.authority
        self.a.clock = lambda: self.now
        g.session, g.stream = self.s, Mock(session=self.s)
        self.s['channels']['/v2/frames'] = g.stream
        self.prime()

    def prime(self):
        self.g.size, self.g.bounds = SIZE, win.geometry(ROOT, SIZE)
        self.g.frames[1] = time.monotonic()
        picker.frame_fields(self.g,1)
        self.assertEqual(self.request('acquire')['type'], 'acquired')

    def request(self, kind, **fields):
        g = self.g
        msg = dict(type=kind, windowId=g.wid, epoch=g.epoch, generation=self.a.generation,
                   protection=self.a.protection.version, frameId=max(g.frames, default=0))
        msg.update(g.follow.fields(),shown=g.follow.receipts.get(msg['frameId'],(None,))[0])
        if kind == 'tap':
            msg.update(leaseId=g.lease, seq=g.seq+1, x=.1, y=.1, value='left')
        msg.update(fields)
        with self.r.lock:
            return self.r.command(self.s, msg)

    def open_picker(self):
        self.disabled = self.visible = True
        self.fg = PICK

    def capture(self, resources, hwnd, *, monitor, overlay):
        self.assertFalse(monitor)
        self.sources.append(hwnd)
        def read():
            old_epoch = self.g.epoch
            self.on_read()
            return NS(size=SIZE, hwnd=hwnd, read_epoch=old_epoch), 1
        return nullcontext(read)

    def play(self, after, during=lambda _: None):
        # Use the actual frame loop and ACK flow. No socket, JPEG or live thread.
        g = self.g
        ws = g.stream
        self.a.release()
        g.frames.clear()
        def packet(image, meta, edge, *, with_status=False):
            self.assertLess(meta['frameId'], 8)
            during(meta)
            data = (image.hwnd, dict(meta, read_epoch=image.read_epoch))
            return (data, True) if with_status else data
        def recv(timeout):
            n = len(self.sent)
            self.assertLessEqual(n, 4)
            after(n)
            return json.dumps({'ack': self.sent[-1][1]['frameId']})
        ws.send.side_effect, ws.recv.side_effect = self.sent.append, recv
        with patch.object(stream, 'packet', packet):
            try:
                self.r.frames(ws, {'windowId': g.wid})
            except PermissionError:
                # Same grant teardown as Streams.stream's finally on rejection.
                self.r.stop_window()

    def test_root_disabled_before_popup_keeps_grant_without_lease(self):
        self.assertEqual(self.request('tap')['type'], 'ack')
        self.disabled = True
        self.r.monitor()
        self.assertIsNone(self.g.lease)
        self.assertIs(self.r.grant, self.g, self.a.state)

    def round_trip(self, pid):
        self.pid = pid
        def after(n):
            self.assertIs(self.r.grant, self.g)
            self.assertEqual(self.g.wid, 'root-id')
            self.assertIsNone(self.g.lease)
            self.assertEqual(self.request('acquire')['type'], 'acquired')
            self.assertEqual(self.request('tap')['type'], 'ack')
            if n == 1:
                self.open_picker()
            elif n == 2:
                self.visible = self.disabled = False
                self.fg = ROOT  # identical OS close event on OK or Cancel
            else:
                self.g.stream = None
        self.play(after)
        expected = [ROOT, PICK, ROOT]
        self.assertEqual([h for h, _ in self.sent], expected, self.a.state)
        self.assertEqual(self.injected, expected)
        self.assertEqual(len({m['targetId'] for _,m in self.sent}),3)
        self.assertEqual(self.sent[0][1]['viewId'],self.sent[2][1]['viewId'])
        self.assertEqual(self.host.called,pid==41002)
        self.assertEqual(len({m['epoch'] for _,m in self.sent}), 3)

    def test_same_process_picker_round_trip(self):
        self.round_trip(41001)

    def test_cross_process_picker_round_trip(self):
        self.round_trip(41002)

    def denied(self):
        self.r.monitor()
        self.assertIsNone(self.g.lease)
        self.assertFalse(self.injected)
        self.assertTrue(self.r.grant is None or not self.a.protection.safe)

    def test_unrelated_foreground_even_same_pid_and_caption(self):
        self.fg = OTHER
        self.denied()

    def test_picker_without_owner(self):
        self.owner = 0
        self.open_picker()
        self.disabled = False  # isolate lost ownership from disabled root
        self.denied()

    def test_password_edit_in_root(self):
        self.secret = True
        self.assertTrue(win.focused_sensitive(ROOT))
        self.denied()

    def test_picker_is_not_a_standalone_share_target(self):
        self.open_picker()
        with self.assertRaises(PermissionError):
            win.identity(PICK)

    def test_old_click_after_epoch_change_and_frame_id_reuse(self):
        old = dict(leaseId=self.g.lease, epoch=self.g.epoch, seq=1, frameId=1,
                   generation=self.a.generation)
        self.g.reset_geometry()
        self.prime()
        for fields in (old, dict(epoch=old['epoch']), dict(leaseId=old['leaseId'])):
            self.assertEqual(self.request('tap', **fields)['type'], 'rejected')
        self.assertFalse(self.injected)
        self.assertEqual(self.request('tap')['type'], 'ack')
        self.assertEqual(self.injected, [ROOT])

    def test_old_frame_returns_from_capture_after_epoch_change(self):
        def change_once():
            self.on_read = lambda: None
            self.g.reset_geometry()
        self.on_read = change_once
        self.play(lambda n: setattr(self.g, 'stream', None))
        self.assertEqual(len(self.sent), 1)
        _, meta = self.sent[0]
        self.assertEqual(meta['read_epoch'], meta['epoch'], 'old capture relabelled with new epoch')

    def test_old_frame_finishes_encoding_after_epoch_change(self):
        def during(meta):
            if meta['frameId'] == 1:
                self.g.reset_geometry()
        self.play(lambda n: setattr(self.g, 'stream', None), during)
        self.assertEqual([(h,m['frameId'],m['epoch']) for h,m in self.sent], [(ROOT,2,self.g.epoch)])
        self.assertEqual(list(self.g.frames), [2])

    def test_physical_takeover_held_then_explicit_resume(self):
        old = self.g.lease
        raw(self.a,17,Mouse(buttons=1))
        self.assertIsNone(self.g.lease)
        self.assertEqual(self.a.state, State.LOCAL_BUSY)
        self.assertEqual(self.request('tap',leaseId=old)['type'], 'rejected')
        self.now += 3_000_000_000
        self.assertEqual(self.request('resume')['type'], 'rejected')
        raw(self.a,17,Mouse(buttons=2))
        self.now += 2_000_000_000
        self.assertEqual(self.request('acquire')['type'], 'rejected')
        self.assertEqual(self.request('resume')['type'], 'rejected')
        picker.frame_fields(self.g,1)
        self.assertEqual(self.request('resume')['type'], 'acquired')
        self.assertNotEqual(self.g.lease, old)
        self.assertFalse(self.injected)

    def begin(self):
        self.assertEqual(self.request('tap')['type'],'ack')
        self.open_picker()
        self.r.monitor()

    def rejected_picker(self):
        self.begin()
        self.assertIsNone(self.g.lease)
        self.assertFalse(self.g.frames)
        self.assertEqual(self.g.item[0],ROOT)
        self.assertTrue(self.r.grant is None or not self.a.protection.safe)

    def test_no_trigger_cannot_follow(self):
        self.open_picker()
        self.denied()

    def test_owner_required_after_real_command(self):
        self.owner=0
        self.rejected_picker()

    def test_existing_dialog_not_armed(self):
        self.already=True
        self.rejected_picker()

    def test_structure_missing(self):
        self.missing=True
        self.rejected_picker()

    def test_wrong_host_signature(self):
        self.host.side_effect=PermissionError
        self.rejected_picker()
        self.host.assert_called_once()

    def test_password_child_beats_native_structure(self):
        win.gui.GetWindowLong=lambda h,k: win.ES_PASSWORD if h==NAME and k==-16 else 0
        self.rejected_picker()

    def test_credential_broker_not_a_picker(self):
        old=win.executable
        win.executable=lambda pid: 'credentialuibroker.exe' if pid==self.pid else old(pid)
        self.rejected_picker()
        self.host.assert_not_called()

    def test_elevated_process_not_a_picker(self):
        self.assertEqual(self.request('tap')['type'],'ack')
        self.open_picker()
        win.win32security.GetTokenInformation=lambda *args: True
        self.r.monitor()
        self.assertIsNone(self.r.grant)

    def test_revocation_while_parent_disabled(self):
        self.request('tap')
        self.disabled=True
        self.r.monitor()
        self.assertFalse(self.a.protection.safe)
        self.r.auth.sessions.clear()
        self.open_picker()
        self.r.monitor()
        self.assertIsNone(self.r.grant)
        self.assertFalse(self.props)

    def test_reused_root_rejected_on_return(self):
        self.begin()
        self.assertEqual(self.g.item[0],PICK)
        self.props.pop((ROOT,self.g.marker))
        self.fg=ROOT
        self.visible=self.disabled=False
        self.r.monitor()
        self.assertIsNone(self.r.grant)
        self.assertFalse(self.props)

    def test_reused_dialog_handle_rejected(self):
        self.begin()
        self.props.pop((PICK,self.g.follow.stack[-1].marker))
        self.r.monitor()
        self.assertIsNone(self.r.grant)

    def test_nested_back_chain(self):
        self.begin()
        self.prime()
        old = self.g.follow.fields()
        self.assertEqual(self.request('tap')['type'],'ack')
        self.nested=True
        self.fg=NEST
        self.r.monitor()
        self.assertEqual(self.g.item[0],NEST)
        self.assertEqual(len(self.props),3)
        self.nested=False
        # WM_NCDESTROY of the inner HWND precedes this parent sample.
        previous = win.gui.IsWindow
        win.gui.IsWindow = lambda h: False if h==NEST else previous(h)
        self.fg=PICK
        self.r.monitor()
        current=self.g.follow.fields()
        self.assertEqual(current['viewId'],old['viewId'])
        self.assertNotEqual(current['targetId'],old['targetId'])
        self.assertEqual(len(self.props),2)
        self.fg=ROOT
        self.disabled=self.visible=False
        self.r.monitor()
        self.assertEqual(self.g.item[0],ROOT)
        self.assertEqual(len(self.props),1)

    def test_receipt_required_and_old_control_messages_rejected(self):
        stale=self.g.follow.fields()
        old=self.g.lease
        self.begin()
        self.assertEqual(self.request('acquire')['type'],'rejected')
        self.g.bounds,self.g.size=win.geometry(PICK,SIZE),SIZE
        self.g.frames[1]=time.monotonic()
        picker.frame_fields(self.g,1)
        self.assertEqual(self.request('acquire',shown=None)['type'],'rejected')
        self.assertEqual(self.request('acquire',shown='invented')['type'],'rejected')
        self.assertEqual(self.request('acquire',**stale)['type'],'rejected')
        self.assertEqual(self.request('acquire')['type'],'acquired')
        new=self.g.lease
        self.assertNotEqual(new,old)
        self.assertEqual(self.request('tap',**stale)['type'],'rejected')
        self.assertEqual(self.request('release',leaseId=old,**stale)['type'],'rejected')
        self.assertEqual(new,self.g.lease)
        self.assertEqual(self.injected,[ROOT])

    def test_physical_event_between_trigger_and_dialog(self):
        self.request('tap')
        raw(self.a,17,Mouse(x=1))
        self.open_picker()
        self.r.monitor()
        self.assertFalse(self.a.protection.safe)
        self.assertIsNone(self.g.lease)
        self.assertEqual(self.g.item[0],ROOT)

    def test_no_dialog_before_deadline_terminates(self):
        self.request('tap')
        self.disabled=True
        self.r.monitor()
        self.g.follow.until=time.monotonic()-1
        self.r.monitor()
        self.assertIsNone(self.r.grant)

    def test_uia_pending_masks_input_and_expiry_blocks(self):
        self.probe.return_value=False
        self.rejected_picker()
        self.probe.return_value=True
        self.r.monitor()
        self.assertEqual(self.g.item[0],PICK)
        self.g.follow.event(False)
        self.probe.return_value=False
        self.r.monitor()
        self.assertFalse(self.a.protection.safe)
        self.assertFalse(self.g.frames)

    def test_rtc_retired_before_picker_activation(self):
        peer=self.g.peer=Mock(active=False)
        self.begin()
        peer.close.assert_called_once()
        self.assertEqual(self.g.item[0],PICK)
        self.assertIsNone(self.g.lease)

    def test_unnegotiated_release_keeps_real_grant(self):
        self.r.stop_window()
        g = self.r.grant = win.Grant('fixture','root-id',win.identity(ROOT),True,float('inf'))
        self.assertIsNone(g.follow)
        g.session = self.s
        a = g.authority
        lease = a.issue(a.generation,a.protection,False)
        self.assertTrue(lease)
        self.assertEqual(self.r.command({},dict(type='acquire'))['type'],'busy')
        self.assertEqual(g.lease,lease)
        self.assertEqual(self.r.command(self.s,dict(type='release')),dict(type='released',left=False))
        self.assertIsNone(g.lease)
        self.assertIs(self.r.grant,g)

    def test_negotiated_release_requires_current_target_and_lease(self):
        g = self.g
        lease = g.lease
        self.assertTrue(lease)
        release = dict(type='release',leaseId=lease,**g.follow.fields())
        for stale in (dict(targetId='old'),dict(targetRev=release['targetRev']-1),
                      dict(followId='old'),dict(leaseId='old')):
            self.assertEqual(self.r.command(self.s,{**release,**stale})['type'],'rejected')
            self.assertEqual(g.lease,lease)
        self.assertEqual(self.r.command(self.s,release),dict(type='released',left=False))
        self.assertIsNone(g.lease)
        self.assertIs(self.r.grant,g)

    def test_legacy_does_not_follow(self):
        self.g.follow=None
        self.a.follow=None
        self.open_picker()
        self.r.monitor()
        self.assertIsNone(self.r.grant)
        self.assertFalse(self.props)

    def test_cross_session_picker_refused(self):
        win.win32ts.ProcessIdToSessionId=lambda pid: 9 if pid==self.pid else 7
        self.rejected_picker()

    def test_pending_picker_reused_before_uia_result(self):
        self.probe.return_value=False
        self.begin()
        marker=self.g.follow.candidate.marker
        self.props.pop((PICK,marker))
        self.probe.return_value=True
        self.r.monitor()
        self.assertIsNone(self.r.grant)

    def test_uia_password_revokes_pending_grant(self):
        follow=self.g.follow
        self.probe.side_effect=lambda h: native_probe(follow,h)
        self.begin()
        self.assertFalse(self.a.protection.safe)
        worker=threading.Thread(target=follow.inspect,args=(lambda:True,),daemon=True)
        worker.start()
        worker.join(1)
        self.assertFalse(worker.is_alive())
        self.r.monitor()
        self.assertIsNone(self.r.grant)
        self.assertFalse(self.props)

    def test_unrelated_focus_cannot_become_trigger(self):
        self.request('tap')
        self.fg=OTHER
        self.r.monitor()
        self.open_picker()
        self.r.monitor()
        self.assertEqual(self.g.item[0],ROOT)
        self.assertFalse(self.a.protection.safe)

    def test_wss_ack_for_root_cannot_authorize_picker(self):
        from nx import remote_wss_video as video
        g=self.g
        ws=g.stream
        self.s['slot']=ws.slot
        self.request('tap')
        def ack(timeout):
            self.open_picker()
            self.r.monitor()
            return json.dumps({'ack':2})
        ws.recv.side_effect=ack
        with (patch.object(video,'encoder',return_value=nullcontext((lambda force:(b'data',1),RECT))),
              patch.object(video,'access_unit',return_value=(True,b'data'))):
            count,enabled=video.Video(self.r,g,ws,1).run()
        self.assertEqual((count,enabled),(2,True))
        data=ws.send.call_args.args[0]
        meta=json.loads(data[4:4+int.from_bytes(data[:4],'big')])
        self.assertEqual(g.item[0],PICK)
        self.assertFalse(g.frames)
        self.assertFalse(g.follow.matches(meta))
        self.assertEqual(self.request('acquire',frameId=2,shown=meta['shown'])['type'],'rejected')

    def test_rtc_target_metadata_and_peer_retirement(self):
        from nx import remote_rtc as rtc
        g=self.g
        peer=g.peer=NS(owner=self.r,g=g,binding={'epoch':g.epoch},size=SIZE,
                       key=threading.Event(),dead=threading.Event(),active=False)
        peer.close=peer.dead.set
        def send(row,data,gate):
            meta=row['data']
            self.assertTrue(g.follow.matches(meta))
            self.assertTrue(g.follow.shown(meta))
            msg=dict(meta,type='acquire',windowId=g.wid)
            self.assertEqual(self.r.command(self.s,msg,peer)['type'],'acquired')
            msg.update(type='tap',value='left',leaseId=g.lease,generation=self.a.generation,seq=1)
            self.assertEqual(self.r.command(self.s,msg,peer)['type'],'ack')
            self.open_picker()
            self.r.monitor()
            self.assertTrue(peer.dead.is_set())
            self.assertFalse(g.follow.matches(meta))
        peer.send=send
        with (patch.object(rtc,'encoder',return_value=nullcontext((lambda force:(b'data',1),RECT))),
              patch.object(rtc,'geometry',win.geometry)):
            rtc.Peer.video(peer)
        self.assertEqual(g.item[0],PICK)
        self.assertFalse(g.frames)
        self.assertIsNone(g.lease)

    def race(self, change):
        real_hit = inp.hit
        reached = []
        def hit(*args):
            result = real_hit(*args)
            if not reached:
                reached.append(True)
                change()
            return result
        with patch.object(inp, 'hit', hit):
            try:
                self.request('tap')
            except PermissionError:
                pass
        self.assertTrue(reached)
        self.assertFalse(self.injected, 'dispatch reached after target changed')

    def test_physical_input_between_hit_and_dispatch(self):
        self.race(lambda: raw(self.a,17,Mouse(x=1)))

    def test_focus_stolen_between_hit_and_dispatch(self):
        self.race(lambda: setattr(self, 'fg', OTHER))


if __name__ == '__main__':
    unittest.main()
