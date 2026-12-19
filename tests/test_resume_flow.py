"""Black-box continuation, restart and failure-injection tests. No live clients."""
import json
import os
import sqlite3
import tempfile
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path
from unittest.mock import Mock, patch
from uuid import uuid4

import test_core
from test_orca_chat_resume import register, event, A, B
from nx import continuation as continuation_module
from nx.continuation import Continuation
from nx.continuation_store import Store, digest
from nx.history_store import normalized_path
from nx.storage import account_identity_key, atomic_bytes, fingerprint
from nx.turns import UsageLimitWatcher
from nx.adapters import desktop, cli


class Journal(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name)
        self.task = event()

    def test_legacy_readonly_union_and_idempotent_import(self):
        old = self.folder/'resume.json'
        plain = event()
        old.write_text(json.dumps(dict(claims=[digest(self.task['turn_id'])], pending=[event()],
            sessions=[dict(phase='switching',items=[dict(plain,state='acting')])])))
        for _ in range(2):
            store = Store(self.folder)
            self.assertFalse(store.blocked)
            self.assertTrue(store.consumed(dict(self.task,thread_id=str(uuid4()))))
            self.assertTrue(store.consumed(plain))
            self.assertFalse(store.data['work'])
            self.assertEqual(len(store.data['history']),2)
            self.assertEqual(old.read_bytes(),(self.folder/'resume.legacy.json').read_bytes())

    def test_corruption_and_missing_ledger_disable_send(self):
        old = self.folder/'resume.json'
        for raw in ('{','{"claims":[false]}','{"blocked":true}'):
            old.write_text(raw)
            self.assertTrue(Store(self.folder).blocked)
            self.assertEqual(old.read_text(),raw)
        old.write_text('{}')
        store = Store(self.folder)
        store.ledger.unlink()
        self.assertTrue(Store(self.folder).blocked)

    def test_concurrent_claim_and_partial_tail(self):
        a,b = Store(self.folder), Store(self.folder)
        def occupy(store):
            with store.transaction():
                return store.append(self.task.copy())
        with ThreadPoolExecutor(2) as pool:
            self.assertEqual(sum(pool.map(occupy,[a,b])),1)
        with a.ledger.open('ab') as f:
            f.write(b'{"incomplete')
        store = Store(self.folder)
        self.assertTrue(store.consumed(self.task))
        with store.transaction():
            self.assertTrue(store.append(event()))
        self.assertEqual(len(store.ledger.read_text().splitlines()),2)
        with store.ledger.open('ab') as f:
            f.write(b'bad\n')
        self.assertTrue(Store(self.folder).blocked)


class FlowFixture(unittest.TestCase):
    originator = "codex_cli_rs"
    wait = test_core.Fixture.wait
    runner = test_core.Fixture.runner
    tearDown = test_core.Fixture.tearDown

    def setUp(self):
        test_core.Fixture.setUp(self)
        self.service.set_preferences(dict(task_continuation=True,auto_relay=True))
        self.flow = self.service.resumer
        self.e = register(self.service,dict(event(),failure_kind='usage_limit'), originator=self.originator)
        self.thread = self.e['thread_id']
        self.history = self.paths.home/'thread_history_1.sqlite'
        self.lookup = patch('nx.adapters.cli.shutil.which',return_value='fixture.exe')
        self.lookup.start()
        self.addCleanup(self.lookup.stop)
        send = patch.object(cli,'send_once',return_value=('failed','已调用 CLI，请核对原任务'))
        self.send = send.start()
        self.addCleanup(send.stop)

    def switch(self, switch_started_at=None):
        before = fingerprint(self.paths.auth)
        self.runner('-To',B)
        self.flow.committed(A,B,'auto-limit',before,fingerprint(self.paths.auth),[self.e],False,
                            switch_started_at=switch_started_at)


class Flow(FlowFixture):
    def advance_chain(self, kinds, next_kind):
        for index, kind in enumerate(kinds):
            row = self.flow.rows()[0]
            self.assertEqual((row['state'], row['chain']), ('queued', kinds[:index]))
            self.assertEqual(row['failure_kind'], kind)
            self.flow.recover_current(A)
            with patch.object(self.flow, 'inspect', return_value=('cli', {}, None, 'continue')):
                self.flow.tick()
            self.assertEqual(self.send.call_count, index + 1)
            follow = dict(event(), thread_id=self.thread,
                          failure_kind=(kinds + [next_kind])[index+1])
            self.flow._change(self.flow.rows()[0], linked=follow['turn_id'], unresolved=False)
            self.flow = Continuation(self.service)
            self.assertEqual(self.flow.rows()[0]['chain'], kinds[:index+1])
            self.assertEqual(self.flow.details()[0]['items'][0]['remaining'], 2-index)
            with patch.object(self.flow, '_source', return_value='cli'):
                self.flow.note_limit_events([follow], A, True)
        row = self.flow.rows()[0]
        self.assertEqual((row['state'], row['note']), ('blocked', '已达接力次数上限'))
        self.flow.recover_current(A)
        self.flow.tick()
        self.assertEqual(self.send.call_count, len(kinds))

    def test_three_sends_then_fourth_blocked_across_restart(self):
        self.advance_chain(['usage_limit','model_not_supported','usage_limit'], 'model_not_supported')

    def test_two_same_failures_stop_early_across_restart(self):
        self.advance_chain(['usage_limit'] * 2, 'usage_limit')

    def test_no_ready_on_unverified_target(self):
        with self.assertRaises(RuntimeError):
            self.flow.committed(A,B,'auto-limit','source','wrong',[self.e],False)
        self.assertFalse(self.flow.store.data['switches'])
        self.flow.tick()
        self.send.assert_not_called()

    def test_confirmation_reads_the_live_credential_once(self):
        # Digest, identity and mtime must come from one read; two reads can
        # describe two different files.
        before = fingerprint(self.paths.auth)
        self.runner('-To', B)
        expected = fingerprint(self.paths.auth)
        reads = []
        real_open, real_read = open, Path.read_bytes
        def counted(path):
            reads.append(path)
        def counting_open(file, *args, **kwargs):
            if Path(file) == self.paths.auth:
                counted(file)
            return real_open(file, *args, **kwargs)
        def counting_read(path):
            if Path(path) == self.paths.auth:
                counted(path)
            return real_read(path)
        with patch('builtins.open', side_effect=counting_open), \
                patch.object(Path, 'read_bytes', counting_read):
            self.flow.committed(A, B, 'auto-limit', before, expected, [self.e], False)
        self.assertEqual(len(reads), 1)
        fact = self.flow.store.data['switches'][0]
        self.assertEqual(fact['target_auth_sha'], expected)
        self.assertEqual(fact['expected_account_key'],
                         account_identity_key(self.paths.snapshot(B), B))
        self.assertEqual(fact['commit_fence'], self.paths.auth.stat().st_mtime_ns // 1000000)

    def test_atomic_replacement_inside_the_confirmation_window_is_rejected(self):
        # The live file is replaced between the digest and the identity check of
        # the old confirmation; the single-read check must see the final bytes.
        before = fingerprint(self.paths.auth)
        self.runner('-To', B)
        expected = fingerprint(self.paths.auth)
        body = self.paths.auth.read_bytes()
        real = continuation_module.live_credential
        def swap(home, expected_key):
            atomic_bytes(self.paths.auth, body + b' ')
            return real(home, expected_key)
        with patch.object(continuation_module, 'live_credential', side_effect=swap):
            with self.assertRaises(RuntimeError):
                self.flow.committed(A, B, 'auto-limit', before, expected, [self.e], False)
        self.assertEqual(self.flow.store.data['switches'], [])
        self.assertNotEqual(fingerprint(self.paths.auth), expected)

    def test_confirmation_records_the_mtime_of_the_read_it_verified(self):
        # Freshness must come from the same open as the digest: a file touched
        # after that read may not lend its newer mtime to the older digest.
        before = fingerprint(self.paths.auth)
        self.runner('-To', B)
        expected = fingerprint(self.paths.auth)
        read_ns = 1600000000_000_000_000
        os.utime(self.paths.auth, ns=(read_ns, read_ns))
        real = continuation_module.live_credential
        def touch_after_read(home, expected_key):
            facts, reason = real(home, expected_key)
            later = read_ns + 5_000_000_000
            os.utime(self.paths.auth, ns=(later, later))
            return facts, reason
        with patch.object(continuation_module, 'live_credential', side_effect=touch_after_read):
            self.flow.committed(A, B, 'auto-limit', before, expected, [self.e], False)
        fact = self.flow.store.data['switches'][0]
        self.assertEqual(fact['commit_fence'], read_ns // 1000000)
        self.assertEqual(fact['switch_at'], read_ns // 1000000 / 1000)
        self.assertEqual(fact['target_auth_sha'], expected)

    def test_disabled_and_account_change(self):
        self.switch()
        self.service.set_preferences(dict(task_continuation=False))
        self.flow.tick()
        self.service.set_preferences(dict(task_continuation=True))
        self.runner('-To',A)
        self.assertIsNone(self.flow.details()[0]['items'][0]['retry_action'])
        self.send.assert_not_called()

    def test_duplicate_and_superseded(self):
        self.switch()
        self.flow.note_limit_events([self.e,self.e],B,True)
        with closing(sqlite3.connect(self.history)) as db,db:
            db.execute("INSERT INTO thread_turns VALUES (?,?,2,'inProgress',NULL,1,NULL)",
                       (self.thread,str(uuid4())))
        self.flow.tick()
        self.assertEqual(len(self.flow.rows()),1)
        self.assertEqual(self.flow.rows()[0]['state'],'blocked')
        self.send.assert_not_called()

    def test_revision_recovery_and_double_click(self):
        self.switch()
        with patch('nx.adapters.cli.locate_codex', return_value=None):
            self.flow.tick()
            self.assertIsNone(self.flow.details()[0]['items'][0]['retry_action'])
        item = self.flow.details()[0]['items'][0]
        self.assertEqual(item['retry_action'],'retry')
        with ThreadPoolExecutor(2) as pool:
            replies = list(pool.map(lambda _:self.flow.retry_task(item['revision'],self.thread),range(2)))
        self.assertEqual(sum(r['ok'] for r in replies),1)
        self.flow.tick()
        self.assertEqual(self.send.call_count,1)
        self.assertIsNone(self.flow.details()[0]['items'][0]['retry_action'])

    def test_disk_full_after_claim_manual_ack_only(self):
        self.switch()
        with patch('nx.continuation_store.atomic_bytes',side_effect=OSError('disk full')):
            with self.assertRaises(OSError):
                self.flow.tick()
        self.send.assert_not_called()
        flow = Continuation(self.service)
        flow.tick()
        item = flow.details()[0]['items'][0]
        self.assertTrue(item['can_ack'])
        self.assertFalse(flow.retry_task(item['revision'],self.thread)['ok'])
        self.assertTrue(flow.retry_task(item['revision'],self.thread,True)['ok'])
        self.assertFalse(flow.retry_task(item['revision'],self.thread,True)['ok'])
        flow.tick()
        self.send.assert_not_called()
        self.assertTrue(flow.retry_task(flow.rows()[0]['revision'],self.thread)['ok'])
        flow.tick()
        self.assertEqual(self.send.call_count,1)
        entries = [json.loads(line) for line in flow.store.ledger.read_text().splitlines()]
        self.assertEqual([e['cause'] for e in entries],['usage_limit','manual_ack','usage_limit'])

    def test_after_call_crash_no_restart_or_clear_replay(self):
        self.switch()
        self.send.side_effect = SystemExit()
        with self.assertRaises(SystemExit):
            self.flow.tick()
        for _ in range(2):
            flow = Continuation(self.service)
            flow.clear_history()
            flow.note_limit_events([self.e],B,True)
            flow.tick()
            self.assertTrue(flow.rows()[0]['unresolved'])
        self.assertEqual(self.send.call_count,1)

    def test_fsync_failure_never_calls_adapter(self):
        self.switch()
        with patch('nx.continuation_store.os.fsync',side_effect=OSError()):
            with self.assertRaises(OSError):
                self.flow.tick()
        self.send.assert_not_called()

    def test_changed_route_blocks_both_channels(self):
        self.switch()
        with closing(sqlite3.connect(self.paths.home/'state_5.sqlite')) as db,db:
            db.execute("UPDATE threads SET originator='Codex Desktop'")
        with patch.object(desktop, 'inspect') as probe, patch.object(desktop, 'send_once') as send:
            self.flow.tick()
            probe.assert_not_called()
            send.assert_not_called()
            self.send.assert_not_called()

    def test_persistent_overlap_and_minute_audit(self):
        watcher = UsageLimitWatcher(self.paths.home,self.flow.store)
        self.assertTrue(watcher.prime())
        boundary = watcher.completed_at
        for delta in (0,-5,-6):
            thread,turn = str(uuid4()),str(uuid4())
            with closing(sqlite3.connect(self.history)) as db,db:
                db.execute("INSERT INTO thread_turns VALUES (?,?,1,'failed',?,1,?)",
                    (thread,turn,json.dumps(dict(codexErrorInfo='usageLimitExceeded')),boundary+delta))
            if delta == -6:
                self.assertEqual(watcher.poll(),[])
                watcher.audit = 0
            self.assertEqual(watcher.poll()[0]['turn_id'],turn)
            watcher = UsageLimitWatcher(self.paths.home,Store(self.paths.data))
            watcher.prime()
            self.assertEqual(watcher.poll(),[])


class DesktopFlow(FlowFixture):
    originator = 'Codex Desktop'

    def interrupt(self, delay=1, error=None, *, legacy=False):
        watcher = UsageLimitWatcher(self.paths.home, self.flow.store)
        self.assertTrue(watcher.prime())
        self.switch(None if legacy else time.time()-4)
        at = self.flow.store.data['switches'][-1]['switch_at']
        turn = str(uuid4())
        with closing(sqlite3.connect(self.history)) as db, db:
            db.execute("INSERT INTO thread_turns VALUES (?,?,2,'interrupted',?,?,?)",
                       (self.thread, turn, error, at-30, at+delay))
        watcher.audit = 0
        watcher.poll(self.service._record_usage_limit_events)
        return turn

    def test_interrupted_native_once(self):
        path = self.paths.home / 'sessions' / 'active.jsonl'
        path.parent.mkdir(exist_ok=True)
        path.write_text('{}\n')
        with closing(sqlite3.connect(self.paths.home/'state_5.sqlite')) as db, db:
            db.execute('ALTER TABLE threads ADD COLUMN rollout_path')
            db.execute('UPDATE threads SET rollout_path=?', ('\\\\?\\' + str(path.resolve()),))
        turn = self.interrupt(-3)
        fact = Store(self.paths.data).data['switches'][-1]
        self.assertLess(fact['switch_started_at'], fact['switch_at']-3)
        row = self.flow.rows()[0]
        self.assertEqual(row['turn_id'], turn)
        self.assertEqual(row['operation'], self.flow.store.data['switches'][-1]['operation_id'])
        with patch.object(desktop, 'title_prefix', return_value='unique'), patch.object(
                desktop, '_invoke', side_effect=[Mock(returncode=0, stdout='ready:native_continue'),
                                                Mock(returncode=0, stdout='clicked:native_continue')]) as run, patch.object(
                desktop.app_bridge, 'resume_existing') as bridge:
            self.flow.tick()
            self.flow.dispatch(row)
            self.assertEqual(['-DryRun' in c.args[0] for c in run.call_args_list], [True, False])
            self.assertTrue(Store(self.paths.data).consumed(row))
            bridge.assert_not_called()
            self.send.assert_not_called()

    def test_stop_before_switch(self):
        self.assert_no_continue(-9)

    def test_legacy_window(self):
        turn = self.interrupt(-15, legacy=True)
        self.assertEqual(self.flow.rows()[0]['turn_id'], turn)

    def test_legacy_outside_window(self):
        turn = self.interrupt(-16, legacy=True)
        self.assertNotEqual(self.flow.rows()[0]['turn_id'], turn)

    def test_unc_normalization_without_network(self):
        with patch.object(Path, 'resolve', return_value=Path(r'\\?\UNC\server\share\folder')):
            self.assertEqual(normalized_path('unused'), Path(r'\\server\share\folder'))

    def test_native_observe(self):
        turn = self.interrupt()
        now = int(time.time())
        item = dict(self.flow.rows()[0], occupied_at=now + .3)
        receipt = dict(native=True, turn=turn)
        def observe():
            return desktop.observe(self.paths.home, item, receipt)
        self.assertIsNone(observe())
        with closing(sqlite3.connect(self.history)) as db:
            for status in ('inProgress', 'completed'):
                with db:
                    db.execute('UPDATE thread_turns SET status=? WHERE turn_id=?', (status, turn))
                self.assertEqual(observe(), ('done', '已在桌面端接续', turn))
            newer = str(uuid4())
            with db:
                db.execute("UPDATE thread_turns SET status='interrupted' WHERE turn_id=?", (turn,))
                db.execute("INSERT INTO thread_turns VALUES (?,?,3,'inProgress',NULL,?,NULL)",
                           (self.thread, newer, now-1))
            self.assertIsNone(observe())
            with db:
                db.execute('UPDATE thread_turns SET started_at=? WHERE turn_id=?', (now, newer))
            # A same-second later turn is still an independent action; only an
            # explicit bridged turn id can prove continuation.
            self.assertIsNone(observe())
            self.assertEqual(desktop.observe(self.paths.home, item, dict(turn=newer)),
                             ('done', '已在桌面端接续', newer))
            self.assertIsNone(desktop.observe(self.paths.home, item, dict(turn=turn)))

    def test_stop_after_window(self):
        self.assert_no_continue(11)

    def test_explicit_stop_in_window(self):
        self.assert_no_continue(1, '{"reason":"user_stop"}')

    def test_late_rollout_stop_vetoes_click(self):
        turn = self.interrupt()
        path = self.paths.home / 'sessions' / 'stop.jsonl'
        path.parent.mkdir(exist_ok=True)
        path.write_text(json.dumps(dict(type='event_msg', payload=dict(
            type='turn_aborted', turn_id=turn, reason='interrupted'))))
        with closing(sqlite3.connect(self.paths.home/'state_5.sqlite')) as db, db:
            db.execute('ALTER TABLE threads ADD COLUMN rollout_path')
            db.execute('UPDATE threads SET rollout_path=?', (str(path),))
        with patch.object(desktop, '_invoke') as run:
            self.flow.tick()
            run.assert_not_called()
            self.assertEqual(self.flow.rows()[0]['state'], 'blocked')

    def assert_no_continue(self, delay, error=None):
        turn = self.interrupt(delay, error)
        self.assertNotEqual(self.flow.rows()[0]['turn_id'], turn)
        with patch.object(desktop, '_invoke') as run:
            self.flow.tick()
            run.assert_not_called()

    def test_details_only_reads_background_retry_probe(self):
        self.interrupt()
        self.flow._change(self.flow.rows()[0], state='blocked')
        def item():
            return self.service.get_resume_details()[0]['items'][0]
        with patch.object(desktop, 'title_prefix', return_value='unique'), patch.object(
                desktop, '_invoke', return_value=Mock(returncode=0, stdout='ready:native_continue')) as run:
            self.assertIsNone(item()['retry_action'])
            run.assert_not_called()
            self.flow.tick()
            self.assertEqual(item()['retry_action'], 'retry')
            self.assertEqual(run.call_count, 1)
            run.return_value = Mock(returncode=1, stdout='')
            self.assertFalse(self.flow.retry_task(item()['revision'], self.thread)['ok'])
            self.assertIsNone(item()['retry_action'])
            self.assertEqual(run.call_count, 2)

    def test_desktop_dry_run_pins_one_native_action(self):
        self.switch()
        self.assertEqual(self.flow.rows()[0]['route'], 'desktop')
        with patch.object(desktop,'title_prefix',return_value='unique'), patch.object(
                desktop,'_invoke',side_effect=[Mock(returncode=0,stdout='ready:native_continue'),
                                               Mock(returncode=1,stdout='uncertain:native_continue')]) as run, patch.object(
                desktop.app_bridge,'resume_existing') as bridge:
            self.flow.tick()
            self.assertEqual(run.call_count,2)
            self.assertIn('-DryRun',run.call_args_list[0].args[0])
            bridge.assert_not_called()
            self.send.assert_not_called()
            self.assertEqual(self.flow.rows()[0]['state'],'failed')
