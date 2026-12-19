"""Synthetic contracts, role routing and durable claims."""
from contextlib import closing
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from nx.adapters import orca
from nx.adapters.orca_contract import capabilities, decode, failure
from nx.continuation_store import Store
import test_orca_handoff as fixture


class Contracts(unittest.TestCase):
    def test_window(self):
        now = 1800000000000
        cut = ('turn', 2, now + 3600000)
        with patch('time.time', return_value=now / 1000):
            for delta in [-1, 0, 179999, 180000, 180001]:
                plan = decode({fixture.NATIVE: True}, {}, cut, False, True, dict(continueAt=now + delta))
                if delta > 180000:
                    orca.permit(plan, {})
                else:
                    with self.assertRaisesRegex(orca.Excluded, 'orca_reset_pending'):
                        orca.permit(plan, {})
            for data in [dict(state='failed'), dict(state='off'), dict(chain=5), dict(state='unknown')]:
                with self.assertRaises(orca.Excluded):
                    orca.permit(decode({fixture.NATIVE: True}, {}, cut, False, True, data), {})
            for bad in (True, 1800000000, float(now)):
                with self.assertRaises(orca.Excluded):
                    decode({}, {}, ('turn', 1, bad), False, True)
            orca.permit(decode(fixture.OFF, {}, cut, False, True), {})

    def test_cross_process(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store = Store(root)
            program = """
import sys, os
from pathlib import Path
from nx.continuation_store import Store
s = Store(Path(sys.argv[1]))
with s.transaction():
    ok = s.append(dict(thread_id=sys.argv[2], turn_id='t', failure_kind='usage_limit',
                       cut_key=['profile','sid','epoch','turn']))
    if ok:
        os._exit(23)
"""
            workers = [subprocess.Popen([sys.executable, '-B', '-c', program, tmp, alias])
                       for alias in ('a', 'b')]
            self.assertEqual(sorted(p.wait(timeout=20) for p in workers), [0, 23])
            with store.transaction():
                self.assertFalse(store.append(dict(thread_id='c', turn_id='t', failure_kind='usage_limit',
                                                  cut_key=['profile','sid','epoch','turn'])))
                row = dict(thread_id='x', turn_id='old', failure_kind='usage_limit')
                self.assertTrue(store.append(row))
            self.assertTrue(Store(root).consumed(dict(row, cut_key=['p','s','e','t'])))


class Flow(fixture.Handoff):
    def test_contract_versions(self):
        self.setup_chain()
        registry = self.client.capability_registry.return_value
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute('ALTER TABLE journal_items ADD COLUMN future')
            for version in ('1.4.310', '1.4.311', '1.5.0', '2.0.0'):
                registry.update(version=version, future={})
                registry['commands'].reverse()
                capabilities(self.client)
            registry['commands'] = [c for c in registry['commands'] if c['command'] != 'agent wait']
            send = next(c for c in registry['commands'] if c['command'] == 'agent send')
            send['positionalArgs'].append('optional')
            self.assertIsNone(capabilities(self.client))
            db.execute('ALTER TABLE journal_items RENAME COLUMN root TO unknown')
            with self.assertRaises(orca.Excluded):
                capabilities(self.client)
            db.execute('ALTER TABLE journal_items RENAME COLUMN unknown TO root')
            capabilities(self.client)

    def test_contract_duplicates(self):
        self.setup_chain()
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("INSERT INTO journal_items SELECT session_id,epoch,'copy',4,NULL,0,'status',"
                       "owner_fence,NULL,NULL,payload_json,0,0,0 FROM journal_items WHERE kind='status'")
            args = db, self.sid, 'ep', self.item['thread_id'], self.item['turn_id']
            self.assertEqual(failure(*args)[0], 'turn1')
            db.execute("UPDATE journal_items SET owner_fence=3 WHERE root=0")
            with self.assertRaises(orca.Excluded):
                failure(*args)
            db.execute("UPDATE journal_items SET owner_fence=2,payload_json=json_set(payload_json,"
                       "'$.body.failure.usageLimit.resetsAt',1800000000000) WHERE root=0")
            with self.assertRaises(orca.Excluded):
                failure(*args)

    def test_contract_released_worker(self):
        def released():
            with closing(sqlite3.connect(self.orch)) as db, db:
                db.execute("INSERT INTO dispatch_contexts VALUES (?,NULL,'dispatched',NULL,NULL)", (self.sid,))
            with closing(sqlite3.connect(self.domain)) as db, db:
                db.execute("ALTER TABLE journal_submission_attempts ADD COLUMN submitted_at")
                db.execute("UPDATE journal_submission_attempts SET submitted_at=?",
                           (self.owner['processStartTimeMs'] + 1000,))
            self.lease.update(claimStatus='released', runtimeFence=3, ownerProcess=None,
                              deathEvidence=dict(kind='exit-observed', ownerFence=2))
            self.save_lease()
        self.setup_chain({**fixture.OFF, fixture.NATIVE: True}, before_poll=released)
        self.target()
        self.flow.tick()
        self.assertEqual(self.flow.rows()[0]['orca_role'], 'structworker')
        self.assertEqual(self.flow.rows()[0]['state'], 'delegated')
        self.assertIsNone(self.flow.summary())
        self.assertEqual(self.sends(), 0)

    def test_contract_pending_place(self):
        self.setup_chain()
        ledger = self.flow.store.ledger
        before = ledger.read_bytes() if ledger.exists() else b''
        for state in ('working', 'waiting'):
            self.place['state'] = state
            self.flow.tick()
            row, = self.flow.rows()
            self.assertEqual((row['state'], row['reason'], self.sends()), ('queued', 'orca_state_pending', 0))
            self.assertEqual(ledger.read_bytes() if ledger.exists() else b'', before)
            self.flow._change(row, wake_at=0)
        self.place['state'] = 'done'
        self.done()

    def test_contract_expired_handoff(self):
        self.setup_chain()
        for reason in ('orca_state_pending', 'orca_no_death_evidence'):
            self.flow._change(self.flow.rows()[0], state='queued', reason=reason, recheck_until=1, wake_at=0)
            self.flow.tick()
            self.assertEqual(self.flow.rows()[0]['state'], 'blocked')
            self.assertEqual(self.sends(), 0)

    def test_contract_native_summary(self):
        self.setup_chain()
        row, = self.flow.rows()
        old = dict(row, orca_role='structworker', state='blocked', note='已换号，等待 Orca 原生接续')
        with self.flow.store.transaction() as data:
            data['work'][row['thread_id']] = old
        self.assertIsNone(self.flow.summary())
        item, = self.flow.details()[0]['items']
        self.assertEqual((item['state'], item['retry_action']), ('delegated', None))
        for state in ('done', 'blocked', 'failed'):
            with self.flow.store.transaction() as data:
                data['work']['other'] = dict(row, thread_id='other', state=state)
            summary = self.flow.summary()
            self.assertEqual((summary['total'], summary[state], summary['delegated']), (1, 1, 1))
            self.assertEqual(summary['phase'], 'done' if state == 'done' else 'failed')

    def test_contract_window_closes_after_claim(self):
        def approaching():
            import time
            with closing(sqlite3.connect(self.domain)) as db, db:
                db.execute("UPDATE agent_session_records SET record_json=json_set(record_json,"
                           "'$.usageLimitContinue',json_object('state','scheduled','continueAt',?))",
                           (int(time.time()*1000) + 90000,))
        self.after_claim(approaching, settings={**fixture.OFF, fixture.NATIVE: True})
        self.assertIn('等待 Orca', self.flow.rows()[0]['note'])

    def test_contract_external_link(self):
        self.setup_chain({**fixture.OFF, fixture.NATIVE: True})
        with closing(sqlite3.connect(self.profile)) as db, db:
            space = dict(id='folder', externalConversations=[dict(sessionId=self.sid, source='slack')])
            db.execute("UPDATE profile_state_documents SET payload=? WHERE domain='folderWorkspaces'",
                       (json.dumps([space]),))
        self.flow.tick()
        # Non-managed external bot threads are owned and resumed by NX.
        self.assertEqual(self.sends(), 1)

    def test_contract_crash_after_claim(self):
        self.setup_chain()
        def crash(*args):
            raise SystemExit()
        with patch.object(orca, 'recheck_limit', crash), self.assertRaises(SystemExit):
            self.flow.tick()
        self.restart()
        self.flow.tick()
        row, = self.flow.rows()
        self.assertTrue(row['unresolved'])
        self.assertEqual(len(row['cut_key']), 4)
        self.assertTrue(self.flow.store.consumed(row))
        self.assertEqual(self.sends(), 0)

    def test_contract_recheck(self):
        self.setup_chain()
        deadline = None
        for reason in ('orca_live_work', 'orca_end_pending', 'orca_state_pending', 'orca_no_death_evidence'):
            with patch.object(orca, 'recheck_limit', side_effect=orca.Excluded(reason)) as check:
                self.flow.tick()
                check.assert_called_once()
            self.restart()
            row, = self.flow.rows()
            self.assertEqual((row['state'], row['chain'], row['claim'], self.sends()), ('queued', [], None, 0))
            self.assertFalse(self.flow.store.consumed(row))
            self.assertEqual(row['reason'], reason)
            self.assertEqual(json.loads(self.flow.store.ledger.read_bytes().splitlines()[-1])['reason'], reason)
            deadline = deadline or row['recheck_until']
            self.assertEqual(deadline, row['recheck_until'])
            self.flow._change(row, wake_at=0)
        self.done()

    def test_contract_unexpected_inspect_error(self):
        self.setup_chain()
        self.target()
        private = 'secret-token private message private@example.com'
        with patch.object(orca, 'inspect', side_effect=TypeError(private)):
            with self.assertLogs(self.flow.log, level='WARNING') as logs:
                self.flow.tick()
        row, = self.flow.rows()
        self.assertEqual((row['state'], row['reason'], row['note'], self.sends()),
                         ('blocked', 'orca_adapter_error', 'Orca 接续出错', 0))
        logged = '\n'.join(logs.output)
        self.assertRegex(logged, r'stage=dispatch\.inspect reason=orca_adapter_error type=TypeError location=(continuation|scheduler)\.py:\d+')
        for text in ('secret-token', 'private message', 'private@example.com'):
            self.assertNotIn(text, logged)

    def test_contract_sqlite_lock_rechecks_before_sending(self):
        self.setup_chain()
        self.target()
        for method, message in (('inspect', 'database is locked'), ('recheck_limit', 'database is busy')):
            with self.subTest(method=method):
                with patch.object(orca, method, side_effect=sqlite3.OperationalError(message)) as check:
                    self.flow.tick()
                check.assert_called_once()
                row, = self.flow.rows()
                self.assertEqual((row['state'], row['reason'], row.get('claim'), self.sends()),
                                 ('queued', 'orca_unavailable', None, 0))
                self.assertFalse(self.flow.store.consumed(row))
                self.assertGreater(row['wake_at'], 0)
                self.flow._change(row, wake_at=0)
        self.done()

    def test_contract_null_profile_document_fails_closed(self):
        self.setup_chain()
        self.target()
        with closing(sqlite3.connect(self.profile)) as db, db:
            db.execute("UPDATE profile_state_documents SET payload='null' WHERE domain='bots'")
        self.flow.tick()
        row, = self.flow.rows()
        self.assertEqual((row['state'], row['reason'], self.sends()), ('blocked', 'orca_schema_drift', 0))

    def test_contract_null_limit_payload_fails_closed(self):
        self.setup_chain()
        self.target()
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("""UPDATE journal_items SET payload_json=json_set(payload_json,'$.body.failure.usageLimit',NULL)
                          WHERE kind='status'""")
        self.flow.tick()
        row, = self.flow.rows()
        self.assertEqual((row['state'], row['reason'], self.sends()), ('blocked', 'orca_schema_drift', 0))

    def test_contract_bot_home_null_stop(self):
        self.role_flow('local_bot_home', null_stop=True)

    def role_flow(self, expected, case=None, extra=None, *, null_stop=False):
        def configure():
            if null_stop:
                with closing(sqlite3.connect(self.domain)) as db, db:
                    db.execute("UPDATE journal_chat_state SET queue_manual_stop_json='null', queue_latest_stop_json=?",
                               (json.dumps(dict(sequence=1, event=dict(reason='host-stop'))),))
            if case:
                self.steer_journal(case)
                if extra:
                    with closing(sqlite3.connect(self.domain)) as db, db:
                        db.execute("""INSERT INTO journal_items(session_id,epoch,item_id,ordinal,message_role,live_work)
                                      VALUES (?,'ep','unknown',?,'user',0)""", (self.sid, extra))
            with closing(sqlite3.connect(self.orch)) as db, db:
                db.execute("INSERT INTO runs VALUES (?,datetime('now'))", (self.sid,))
                if expected == 'structworker':
                    db.execute("INSERT INTO dispatch_contexts VALUES (?,NULL,'dispatched',NULL,NULL)", (self.sid,))
                elif expected != 'ordinary_chat':
                    db.execute('INSERT INTO bot_conversation_acts_for VALUES (?)', (self.sid,))
            if expected in ('external_bot_thread', 'local_bot_home'):
                with closing(sqlite3.connect(self.profile)) as db, db:
                    bot = dict(id='bot', hostId='local', chatSessionId=self.sid)
                    link = dict(sessionId=self.sid, bot=dict(kind='bot-chat', botId='bot'))
                    db.execute("UPDATE profile_state_documents SET payload=? WHERE domain='bots'", (json.dumps([bot]),))
                    db.execute("UPDATE profile_state_documents SET payload=? WHERE domain='folderWorkspaces'",
                               (json.dumps([dict(id='folder', externalConversations=[link])]),))
                if expected == 'external_bot_thread':
                    with closing(sqlite3.connect(self.domain)) as db, db:
                        db.execute("INSERT INTO journal_connector_replies VALUES (?,NULL)", (self.sid,))
                self.client.run.side_effect = lambda *a: (
                    dict(chats=[dict(id=self.sid, home=True, closed=False)]) if a[0] == 'bot' else self.respond(*a))
        self.setup_chain({**fixture.OFF, fixture.NATIVE: True}, before_poll=configure)
        self.target()
        self.assertEqual(self.flow.rows()[0]['orca_role'], expected)
        if extra or expected == 'structworker':
            self.flow.tick()
            self.assertEqual(self.sends(), 0)
        else:
            if case:
                fresh = self.lease['runtimeFence'] + 1
                command = self.command
                def send(*args):
                    if args[:2] == ('agent', 'send'):
                        self.lease['runtimeFence'] = fresh
                        self.save_lease()
                    result = command(*args)
                    if args[:2] == ('agent', 'send'):
                        with closing(sqlite3.connect(self.domain)) as db, db:
                            db.execute("UPDATE journal_submission_attempts SET ordinal=100 WHERE item_id='user2'")
                    return result
                with patch.object(self, 'command', send):
                    self.flow.tick()
                    self.restart()
                    self.flow.tick()
                    self.flow.tick()
                self.assertEqual(self.sends(), 1, self.flow.rows()[0]['note'])
                self.assertEqual(self.flow.rows()[0]['state'], 'done')
            else:
                self.done()
                self.assertEqual(self.flow.rows()[0]['orca_role'], expected)
        subprocess.run.assert_not_called()

    def late_source(self, source):
        original = self.service.resumer.committed
        def commit(a, b, _, *args):
            return original(a, b, source, *args)
        with patch.object(self.service.resumer, 'committed', commit):
            self.late_limit(native=True)
        row, = self.flow.rows()
        self.assertTrue(row['crossed'])
        self.assertEqual(row['source'], source)
        self.assertEqual(self.flow.inspect(row)[0], 'orca')


for role in ('ordinary_chat', 'local_bot_home', 'external_bot_thread', 'structworker'):
    setattr(Flow, 'test_contract_' + role, lambda self, r=role: self.role_flow(r))
    for case in ('KaoGong', 'Me'):
        setattr(Flow, 'test_contract_' + role + '_' + case, lambda self, r=role, c=case: self.role_flow(r, c))
for case, ordinal in [('KaoGong', 1368), ('Me', 75), ('Me', 60)]:
    setattr(Flow, 'test_contract_extra_' + str(ordinal),
            lambda self, c=case, n=ordinal: self.role_flow('ordinary_chat', c, n))
for source in ('auto', 'auto-limit', 'manual', 'relay', 'recovery'):
    setattr(Flow, 'test_contract_' + source, lambda self, s=source: self.late_source(s))


def load_tests(loader, tests, pattern):
    return unittest.TestSuite([loader.loadTestsFromTestCase(Contracts)] + [
        Flow(n) for n in loader.getTestCaseNames(Flow) if n.startswith('test_contract_')])
