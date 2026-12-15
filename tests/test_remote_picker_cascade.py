"""Nested HWND lifetime is separate from visibility, enabled bits and focus."""
import unittest
import test_remote_picker_lifetime as lifetime
import test_remote_picker_return_order as f
from test_remote_picker import ROOT, PICK, NEST, win, raw, Mouse, State


class Cascade(unittest.TestCase):
    enter = f.ReturnOrder.enter
    masked = f.ReturnOrder.masked
    no_authority = f.ReturnOrder.no_authority
    new_frame = f.ReturnOrder.new_frame
    blocked = lifetime.Replay.blocked

    def setUp(self):
        f.ReturnOrder.setUp(self)
        self.enter(True)
        self.root_view = self.g.follow.stack[0].view
        self.entries = {e.item[0]:e for e in self.g.follow.stack}

    def destroy(self, hwnd):
        self.live.remove(hwnd)
        self.s.props.pop((hwnd,self.entries[hwnd].marker))
        self.assertFalse(win.gui.IsWindow(hwnd))

    def sample(self, fg, outer_visible):
        self.s.fg = fg
        self.s.disabled = fg != ROOT
        self.s.visible = outer_visible
        self.s.nested = False
        self.s.r.monitor()

    def denied(self):
        self.no_authority()
        self.b.no_replay(self.old)
        self.assertFalse(self.g.frames)
        self.assertFalse(self.g.follow.receipts)
        self.assertEqual(self.s.injected,self.sent)

    def test_inner_only_direct_return(self):
        self.destroy(NEST)
        self.sample(PICK,True)
        self.blocked()
        self.assertEqual(self.g.follow.request[0],PICK)
        self.b.tick_proof()
        self.new_frame()

    def test_hidden_inner_no_return(self):
        self.sample(PICK,True)
        self.blocked()
        self.assertIsNone(self.g.follow.request)

    def test_hidden_outer_cannot_skip(self):
        self.destroy(NEST)
        self.sample(ROOT,False)
        self.denied()

    def test_visible_outer_cannot_skip(self):
        self.destroy(NEST)
        self.sample(ROOT,True)
        self.denied()

    def test_outer_only_no_return(self):
        self.destroy(PICK)
        self.sample(ROOT,False)
        self.denied()

    def test_inner_reappears(self):
        self.sample(PICK,True)
        self.blocked()
        self.s.nested = True
        self.s.fg = NEST
        self.s.r.monitor()
        self.denied()
        self.assertIsNone(self.s.r.grant)

    def test_reused_inner_during_parent_proof(self):
        self.destroy(NEST)
        self.sample(PICK,True)
        self.blocked()
        self.live.add(NEST)
        self.b.tick_proof()
        self.denied()
        self.assertIsNone(self.s.r.grant)

    def test_changed_root_identity(self):
        self.destroy(NEST)
        saved = win.win32process.GetWindowThreadProcessId
        win.win32process.GetWindowThreadProcessId = lambda h: (999,saved(h)[1]) if h==ROOT else saved(h)
        self.sample(PICK,True)
        self.denied()
        self.assertIsNone(self.s.r.grant)

    def local_only(self):
        # A safe view may resume; physical takeover still forbids input.
        self.b.no_replay(self.old)
        for kind in ('acquire','resume','tap'):
            self.assertIn(self.s.request(kind)['type'],('busy','rejected'))
        self.assertIsNone(self.g.lease)
        self.assertEqual(self.s.injected,self.sent)

    def test_reused_outer_before_root_sample(self):
        self.destroy(NEST)
        self.destroy(PICK)
        self.live.add(PICK)
        self.sample(ROOT,False)
        self.denied()

    def test_changed_root_after_both_close(self):
        self.destroy(NEST)
        self.destroy(PICK)
        saved = win.win32process.GetWindowThreadProcessId
        win.win32process.GetWindowThreadProcessId = lambda h: (999,saved(h)[1]) if h==ROOT else saved(h)
        self.sample(ROOT,False)
        self.denied()

    def test_takeover_direct_parent(self):
        self.destroy(NEST)
        self.sample(PICK,True)
        self.blocked()
        raw(self.s.a,17,Mouse(buttons=1))
        self.b.tick_proof()
        self.assertEqual(self.s.a.state,State.LOCAL_BUSY)
        self.local_only()

    def test_takeover_before_both_close(self):
        raw(self.s.a,17,Mouse(buttons=1))
        self.assertEqual(self.s.a.state,State.LOCAL_BUSY)
        self.destroy(NEST)
        self.destroy(PICK)
        self.sample(ROOT,False)
        if self.s.r.grant:
            self.b.tick_proof()
            self.assertEqual(self.s.a.state,State.LOCAL_BUSY)
        self.local_only()

    def test_outer_dies_during_parent_proof(self):
        self.destroy(NEST)
        self.sample(PICK,True)
        self.blocked()
        self.assertEqual(self.g.follow.request[0],PICK)
        self.destroy(PICK)
        self.sample(ROOT,False)
        self.blocked()
        self.assertEqual(self.g.follow.request[0],ROOT)
        self.parent,self.view = ROOT,self.root_view
        self.b.tick_proof()
        self.new_frame()


if __name__=='__main__':
    unittest.main()
