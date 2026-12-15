"""Replay modal close order on fake HWNDs, never on a real input device.

At t=0 the parent is enabled.  The child is hidden at +6.255 ms,
the parent becomes foreground at +75.379 ms, and the HWND is gone at
+258.470 ms.  These are observed samples, not hard product deadlines.
"""
from contextlib import nullcontext
from types import SimpleNamespace
from unittest.mock import patch
import time
import unittest

import test_remote_picker_boundaries as fixture
from nx import remote_wss_video as video
from test_remote_picker import ROOT, PICK, NEST, OTHER, SIZE, picker, win, raw, Mouse, State


class ReturnOrder(unittest.TestCase):
    def setUp(self):
        self.b = fixture.BoundaryTests()
        self.addCleanup(self.b.doCleanups)
        self.b.setUp()
        self.s, self.g = self.b.s, self.b.g
        self.clock = time.monotonic()
        self.enterContext(patch.object(picker, 'time', SimpleNamespace(monotonic=lambda: self.clock)))
        self.live = {ROOT, PICK, NEST}
        win.gui.IsWindow = self.live.__contains__
        self.parent, self.child = ROOT, PICK

    def advance(self, ms):
        self.clock += ms/1000
        self.s.now += round(ms*1e6)

    def enter(self, nested=False):
        s, g = self.s, self.g
        # Match the observed Orca process boundary. Keep the signed-host
        # boundary fixture for the nested case as a separate safety check.
        if not nested:
            s.pid = fixture.ROOT_PID
            self.b.image = fixture.ROOT_IMAGE
            self.b.start()
            self.b.tick_proof()
            self.assertEqual(g.item[0], PICK)
            s.prime()
        if nested:
            self.b.enter()
            self.parent, self.child = PICK, NEST
            win.win32process.GetWindowThreadProcessId = lambda h: (
                1000+h, fixture.ROOT_PID if h == ROOT else s.pid)
            self.assertEqual(s.request('tap')['type'], 'ack')
            s.nested, s.fg = True, NEST
            s.r.monitor()
            self.b.tick_proof()
            self.assertEqual(g.item[0], NEST)
            s.prime()
        self.view = g.follow.stack[-2].view
        self.assertEqual(s.request('tap')['type'], 'ack')
        self.old = self.b.snapshot()
        self.sent = list(s.injected)
        self.assertEqual(self.sent[-1], self.child)

    def parent_enabled(self, visible=True):
        s = self.s
        if self.child == PICK:
            s.disabled, s.visible = False, visible
        else:
            # A parent's enabled bit changes independently of child visibility.
            previous = win.gui.IsWindowEnabled
            win.gui.IsWindowEnabled = lambda h: True if h == PICK else previous(h)
            s.nested = visible
        self.assertEqual(s.fg, self.child)
        self.assertTrue(win.gui.IsWindowEnabled(self.parent))
        self.assertTrue(win.gui.IsWindow(self.child))
        self.assertEqual(win.gui.GetWindow(self.child, 4), self.parent)

    def masked(self):
        s, g = self.s, self.g
        self.assertIs(s.r.grant, g, 'sharing terminated before the parent returned')
        self.assertFalse(s.a.protection.safe)
        self.assertIsNone(g.lease)
        self.assertFalse(g.frames)
        self.assertEqual(s.injected, self.sent)
        self.assertTrue(g.follow.waiting)

    def no_authority(self):
        self.assertIsNone(self.g.lease)
        self.assertTrue(self.s.r.grant is None or not self.s.a.protection.safe)
        self.assertEqual(self.s.injected, self.sent)

    def new_frame(self):
        s, g = self.s, self.g
        self.assertIs(s.r.grant, g)
        self.assertEqual(g.item[0], self.parent)
        self.assertEqual(g.follow.fields()['viewId'], self.view)
        self.assertNotEqual(g.follow.target, self.old['targetId'])
        self.assertNotEqual(g.epoch, self.old['epoch'])
        self.assertFalse(g.frames)
        self.assertIsNone(g.lease)
        self.b.no_replay(self.old)
        self.assertEqual(s.request('acquire')['type'], 'rejected')
        g.bounds, g.size = win.geometry(self.parent, SIZE), SIZE
        self.assertTrue(win.record_frame(g, 7, time.monotonic(), s.a.protection, 12))
        picker.frame_fields(g, 7)
        self.assertEqual(s.request('acquire', shown=self.old['shown'])['type'], 'rejected')
        self.assertIsNone(g.lease)
        self.assertEqual(s.request('acquire')['type'], 'acquired')
        lease = g.lease
        self.assertNotEqual(lease, self.old['leaseId'])
        self.assertEqual(s.request('tap', **self.old)['type'], 'rejected')
        self.assertEqual(g.lease, lease)
        self.assertEqual(s.injected, self.sent)
        self.assertEqual(s.request('tap')['type'], 'ack')
        self.assertEqual(s.injected, self.sent + [self.parent])

    def ordered_return(self, *, nested=False, sample_visible=True, event=True):
        s, g = self.s, self.g
        self.enter(nested)
        self.parent_enabled()
        if event:
            g.follow.event(False)
        if sample_visible:
            s.r.monitor()
            self.masked()
        self.advance(6.255)
        if nested:
            s.nested = False
        else:
            s.visible = False
        s.r.monitor()
        self.masked()
        self.b.no_replay(self.old)
        self.masked()
        self.advance(75.379-6.255)
        s.fg = self.parent
        g.follow.event(True)
        s.r.monitor()
        self.masked()
        self.advance(258.470-75.379)
        self.live.remove(self.child)
        s.props.pop((self.child, g.follow.stack[-1].marker), None)
        s.r.monitor()
        self.masked()
        self.assertEqual(g.follow.request[0], self.parent)
        self.b.tick_proof()
        self.new_frame()

    def test_parent_enabled_child_still_visible(self):
        self.ordered_return()

    def test_first_sample_hidden_child_still_foreground(self):
        self.ordered_return(sample_visible=False)

    def test_no_focus_event_before_enable(self):
        self.ordered_return(event=False)

    def test_nested_direct_parent(self):
        self.ordered_return(nested=True)
        self.assertTrue(self.s.disabled)
        self.assertEqual(len(self.g.follow.stack), 2)

    def test_destroyed_before_first_parent_sample(self):
        self.enter()
        self.live.remove(PICK)
        self.b.close_all()
        self.masked()
        self.b.tick_proof()
        self.new_frame()

    def test_destroyed_before_foreground_available(self):
        self.enter()
        self.s.fg = 0
        self.s.visible = self.s.disabled = False
        self.live.remove(PICK)
        self.s.r.monitor()
        self.masked()
        self.s.fg = ROOT
        self.s.r.monitor()
        self.b.tick_proof()
        self.new_frame()

    def test_still_visible_child_blocks_parent(self):
        self.enter()
        self.parent_enabled()
        self.s.fg = ROOT
        self.s.r.monitor()
        self.masked()
        self.b.no_replay(self.old)
        self.masked()

    def test_deadline_cannot_roll_forward(self):
        self.enter()
        self.parent_enabled()
        self.g.follow.event(False)
        for _ in range(3):
            self.s.r.monitor()
            self.masked()
            self.advance(700)
        self.s.r.monitor()
        self.assertIsNone(self.s.r.grant)
        self.no_authority()

    def test_foreign_focus_does_not_receive_grant(self):
        self.enter()
        self.s.fg = OTHER
        self.s.disabled = False
        self.s.r.monitor()
        self.no_authority()
        self.b.no_replay(self.old)
        self.advance(2100)
        self.s.r.monitor()
        self.assertIsNone(self.s.r.grant)

    def test_live_child_owner_change_must_not_authorize_parent(self):
        self.enter()
        self.parent_enabled()
        self.s.owner = OTHER
        self.g.follow.event(False)
        self.s.r.monitor()
        self.no_authority()
        self.b.no_replay(self.old)

    def test_child_marker_replaced_while_closing(self):
        self.enter()
        self.parent_enabled()
        self.s.props.pop((PICK, self.g.follow.stack[-1].marker))
        self.g.follow.event(False)
        self.s.r.monitor()
        self.no_authority()
        self.b.no_replay(self.old)
        self.assertIsNone(self.s.r.grant)

    def test_nested_destroyed_before_parent_sample(self):
        self.enter(nested=True)
        self.s.nested = False
        self.live.remove(NEST)
        self.s.fg = PICK
        self.s.r.monitor()
        self.masked()
        self.b.tick_proof()
        self.new_frame()

    def test_changed_root_identity_rejected(self):
        self.enter()
        tidpid = win.win32process.GetWindowThreadProcessId
        win.win32process.GetWindowThreadProcessId = lambda h: (999, fixture.ROOT_PID) if h == ROOT else tidpid(h)
        self.b.close_all()
        self.no_authority()
        self.assertIsNone(self.s.r.grant)
        self.b.no_replay(self.old)

    def test_password_on_return_revokes(self):
        self.enter()
        self.s.secret = True
        self.b.close_all()
        self.no_authority()
        self.assertIsNone(self.s.r.grant)
        self.b.no_replay(self.old)

    def test_physical_takeover_during_parent_proof(self):
        self.enter()
        self.live.remove(PICK)
        self.b.close_all()
        raw(self.s.a, 17, Mouse(buttons=1))
        self.b.tick_proof()
        self.assertEqual(self.s.a.state, State.LOCAL_BUSY)
        self.b.no_replay(self.old)
        self.assertIsNone(self.g.lease)
        self.assertEqual(self.s.injected, self.sent)

    def test_takeover_after_trigger_before_root_returns(self):
        self.enter()
        self.parent_enabled()
        self.g.follow.event(False)
        raw(self.s.a, 17, Mouse(buttons=1))
        self.s.r.monitor()
        self.no_authority()
        self.s.visible = False
        self.live.remove(PICK)
        self.s.fg = ROOT
        self.s.r.monitor()
        if self.s.r.grant:
            self.b.tick_proof()
            self.assertEqual(self.s.a.state, State.LOCAL_BUSY)
        self.b.no_replay(self.old)
        self.assertEqual(self.s.injected, self.sent)

    def wss_frame(self, read):
        g = self.g
        ws = g.stream
        self.s.s['slot'] = ws.slot
        source = nullcontext((read, (0, 0, *SIZE)))
        with patch.object(video, 'encoder', return_value=source):
            result = video.Video(self.s.r, g, ws, 17).run()
        ws.send.assert_not_called()
        return result

    def test_inflight_wss_child_frame_at_enable_is_discarded(self):
        self.enter()

        def read(force):
            self.parent_enabled()
            self.g.follow.event(False)
            return video.START + bytes([7]) + bytes.fromhex(video.FORMAT[5:]) + (
                video.START + bytes([8]) + video.START + bytes([5])), 25

        self.assertEqual(self.wss_frame(read)[0], 17)
        self.masked()
        self.b.no_replay(self.old)
        self.masked()

    def test_encoder_stopped_alone_requests_jpeg_fallback(self):
        self.enter()

        def stopped(force):
            raise OSError('synthetic capture stop')

        self.assertEqual(self.wss_frame(stopped), (17, False))
        self.assertIs(self.s.r.grant, self.g)
        self.assertEqual(self.s.injected, self.sent)

    def test_second_round_takeover_before_picker_authorized(self):
        # Separate failure family: no picker lease ever issued, depth stays 0.
        s, g = self.s, self.g
        self.assertEqual(s.request('tap')['type'], 'ack')
        self.old = self.b.snapshot()
        self.sent = list(s.injected)
        s.disabled = True
        s.r.monitor()
        self.masked()
        self.advance(29)
        raw(s.a, 17, Mouse(x=1))
        s.open_picker()
        for _ in range(5):
            s.r.monitor()
            self.assertEqual(s.a.state, State.LOCAL_BUSY)
            self.assertEqual(g.follow.fields()['depth'], 0)
            self.masked()
            self.advance(350)
        self.advance(300)
        s.r.monitor()
        self.assertIsNone(s.r.grant)
        self.no_authority()
        self.b.no_replay(self.old)


if __name__ == '__main__':
    unittest.main()
