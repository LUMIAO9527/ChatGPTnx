import unittest
import test_remote_picker_return_order as f

class Replay(unittest.TestCase):
    setUp = f.ReturnOrder.setUp
    advance = f.ReturnOrder.advance
    enter = f.ReturnOrder.enter
    parent_enabled = f.ReturnOrder.parent_enabled
    masked = f.ReturnOrder.masked
    new_frame = f.ReturnOrder.new_frame
    no_authority = f.ReturnOrder.no_authority

    def blocked(self):
        self.masked()
        self.assertFalse(self.g.follow.receipts)
        self.assertFalse(f.win.record_frame(self.g,99,f.time.monotonic(),self.s.a.protection,12))
        self.assertNotIn('shown',f.picker.frame_fields(self.g,99))
        self.assertFalse(self.g.follow.receipts)
        self.b.no_replay(self.old)
        for kind in ('acquire','tap'):
            self.assertIn(self.s.request(kind)['type'],('busy','rejected'))
        self.masked()

    def sample(self, fg, visible):
        self.s.fg=fg
        if self.child==f.PICK:
            self.s.visible=visible
        else:
            self.s.nested=visible
        self.s.r.monitor()

    def test_hidden_first(self):
        self.enter()
        self.parent_enabled()
        self.sample(self.parent,False)
        self.blocked()
        self.assertIsNone(self.g.follow.request)
        self.live.remove(self.child)
        self.sample(self.parent,False)
        self.blocked()
        self.b.tick_proof()
        self.new_frame()

    def test_nested_hidden_first(self):
        self.enter(True)
        self.parent_enabled()
        self.sample(self.parent,False)
        self.blocked()
        self.assertIsNone(self.g.follow.request)
        self.live.remove(self.child)
        self.sample(self.parent,False)
        self.blocked()
        self.b.tick_proof()
        self.new_frame()

    def test_hidden_before_enable_reappears(self):
        self.enter()
        self.sample(self.child,False)
        self.blocked()
        self.sample(self.child,True)
        self.no_authority()
        self.assertIsNone(self.s.r.grant)

    def test_hidden_changed_owner(self):
        self.enter()
        self.parent_enabled()
        self.s.owner=f.OTHER
        self.sample(self.parent,False)
        self.no_authority()
        self.assertIsNone(self.s.r.grant)

    def test_hidden_first_deadline(self):
        self.enter()
        self.parent_enabled()
        self.sample(self.parent,False)
        self.blocked()
        self.advance(1900)
        self.live.remove(self.child)
        self.sample(self.parent,False)
        self.blocked()
        self.advance(101)
        self.b.tick_proof()
        self.no_authority()
        self.assertIsNone(self.s.r.grant)

    def test_reuse_during_proof(self):
        self.enter()
        self.parent_enabled()
        self.live.remove(self.child)
        self.sample(self.parent,False)
        self.blocked()
        self.live.add(self.child)
        self.b.tick_proof()
        self.no_authority()
        self.assertIsNone(self.s.r.grant)

    def test_takeover_after_destruction(self):
        self.enter()
        self.live.remove(self.child)
        self.b.close_all()
        f.raw(self.s.a, 17, f.Mouse(buttons=1))
        self.b.tick_proof()
        self.assertEqual(self.s.a.state, f.State.LOCAL_BUSY)
        self.b.no_replay(self.old)
        self.assertIsNone(self.g.lease)
        self.assertEqual(self.s.injected,self.sent)

    def test_skip_direct_parent(self):
        self.enter(True)
        self.live.remove(self.child)
        self.s.disabled=False
        self.sample(f.ROOT,False)
        self.no_authority()
        self.assertIsNone(self.s.r.grant)

    def observed(self,nested=False,reappear=False,other=False):
        self.enter(nested)
        self.parent_enabled()
        self.sample(self.child,True)
        self.blocked()
        until=self.g.follow.until
        self.sample(self.child,False)
        self.blocked()
        self.sample(self.parent,False)
        self.blocked()
        self.assertIsNone(self.g.follow.request)
        if other:
            self.sample(f.OTHER,False)
            self.no_authority()
            self.assertIsNone(self.s.r.grant)
            return
        if reappear:
            self.sample(self.child,True)
            self.no_authority()
            self.assertIsNone(self.s.r.grant)
            return
        self.assertEqual(until,self.g.follow.until)
        self.live.remove(self.child)
        self.sample(self.parent,False)
        self.blocked()
        self.assertEqual(self.g.follow.request[0],self.parent)
        self.b.tick_proof()
        self.new_frame()

    def test_seen(self): self.observed()
    def test_reappear(self): self.observed(reappear=True)
    def test_nested(self): self.observed(nested=True)
    def test_other(self): self.observed(other=True)

if __name__=='__main__':
    unittest.main()
