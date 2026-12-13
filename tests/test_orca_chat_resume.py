"""Synthetic accounts, Orca journals and CLI replies only."""
from contextlib import closing
import json
import sqlite3
import time
from unittest.mock import Mock, patch
from uuid import uuid4

import test_core
from test_limit_watch import database
from nx import orca_resume as orca
from nx.limit_watch import UsageLimitWatcher
from nx.quota_policy import ModelRelay
from nx.relay_scope import ScopeUnavailable

A, B, C = 'a@example.com', 'b@example.com', 'c@example.com'
MODEL = 'gpt-6.3-astra'
ERROR = {'codexErrorInfo': 'modelNotFound', 'message': f"The '{MODEL}' model is not supported."}


def event():
    return dict(thread_id=str(uuid4()), turn_id=str(uuid4()), failure_kind='model_not_supported',
                rejected_model=MODEL, completed_at=int(time.time()))


class ModelTests(test_core.Fixture):
    def test_watcher_message_and_exact_context(self):
        home = self.paths.home
        path = home / 'thread_history_1.sqlite'
        with database(path):
            pass
        watcher = UsageLimitWatcher(home)
        self.assertTrue(watcher.prime())
        a, b = event(), event()
        rollout = home / 'sessions' / 'test.jsonl'
        rollout.parent.mkdir()
        rollout.write_text(chr(10).join(json.dumps(dict(type='turn_context', payload=dict(
            turn_id=e['turn_id'], model=m))) for e, m in [(a, 'other'), (b, MODEL)]))
        with closing(sqlite3.connect(home / 'state_5.sqlite')) as db, db:
            db.execute('CREATE TABLE threads (id, rollout_path)')
            db.execute('INSERT INTO threads VALUES (?,?)', (b['thread_id'], str(rollout)))
        with closing(sqlite3.connect(path)) as db, db:
            for i, (e, error) in enumerate([(a, ERROR), (b, dict(ERROR, message='unknown'))]):
                db.execute('INSERT INTO thread_turns VALUES (?,?,?,?,?,?,?)',
                           (e['thread_id'], e['turn_id'], i, 'failed', json.dumps(error), 1, 2+i))
        self.assertEqual([(e['failure_kind'], e['rejected_model']) for e in watcher.poll()],
                         [('model_not_supported', MODEL)] * 2)
        self.assertFalse(watcher.poll())

    def test_ttl_and_cap_are_independent(self):
        policy = ModelRelay()
        e = event()
        a = dict(email=A, plan='plus')
        with patch('nx.quota_policy.time.monotonic', return_value=1) as clock:
            policy.reject(A, MODEL)
            policy.switched([e, e])
            self.assertFalse(policy.capped(e['thread_id']))
            policy.switched([e])
            self.assertTrue(policy.capped(e['thread_id']))
            self.assertFalse(policy.available(a, [MODEL]))
            self.assertTrue(policy.available(a, ['other']))
            clock.return_value = 602
            self.assertFalse(policy.capped(e['thread_id']))
            self.assertFalse(policy.available(a, [MODEL]))
            clock.return_value = 86402
            self.assertTrue(policy.available(a, [MODEL]))

    def test_switch_and_enqueue_despite_remaining_quota(self):
        self.refresh()
        self.service.set_preferences(dict(auto_relay=True, task_continuation=True))
        e = event()
        self.assertTrue(self.service.auto_relay_on_usage_limit(A, [e])['accepted'])
        self.wait()
        self.assertEqual(self.accounts.current(), B)
        session = self.service.resumer.sessions[-1]
        self.assertEqual(session['items'][0]['turn_id'], e['turn_id'])
        self.assertEqual(session['phase'], 'resuming')
        self.assertFalse(self.service.model_relay.available(dict(email=A, plan='plus'), [MODEL]))

    def test_rank_exclude_stop_and_retire(self):
        self.refresh()
        self.service.set_preferences(dict(auto_relay=True))
        data = self.service.get_data()
        a, b = sorted(data['accounts'], key=lambda x: x['email'])
        data['accounts'] += [dict(b, email=C, plan='pro'), dict(b, email='free', plan='free')]
        data['settings']['relay_pick'] = B
        relay = self.service.auto_relay_on_usage_limit
        with patch.object(self.service, 'get_data', return_value=data), patch.object(
                self.service, '_switch', return_value={'accepted': True}) as switch:
            relay(A, [event()])
            self.assertEqual(switch.call_args.args[0], C)
            self.service.model_relay.reject(C, MODEL)
            relay(A, [event()])
            self.assertEqual(switch.call_args.args[0], B)
            e = event()
            self.service.model_relay.switched([e])
            self.service.model_relay.switched([e])
            self.assertEqual(relay(A, [e])['reason'], 'model_switch_limit')
            self.service.model_relay.reject(B, MODEL)
            e = event()
            self.service.resumer.note_limit_events([e], A, True)
            self.assertEqual(relay(A, [e])['reason'], 'model_no_candidate')
            self.assertFalse(self.service.resumer.pending)
            self.assertEqual(switch.call_count, 2)


class ChatTests(test_core.Fixture):
    def setUp(self):
        super().setUp()
        self.item = event()
        self.sid = str(uuid4())
        self.turn = str(uuid4())
        self.home = self.paths.home
        self.client = Mock(root=self.paths.root, executable='fixture')
        self.client.profile_settings.return_value = {}
        self.place = dict(kind='chat', orcaSessionId=self.sid, hostId='local', state='done',
                          agent='codex', paneKey='tab')
        self.places = [self.place]
        self.after = dict(turn_id=self.turn, status='inProgress', started_at=1)
        self.receipt = dict(status='accepted', receipt=dict(kind='chat', orcaSessionId=self.sid,
                            chat=dict(sessionId=self.sid, epoch='ep', operationId='op'),
                            requestId='req', delivery='admitted_submitted'))
        self.owner = dict(hostId='local', processStartTimeMs=int(time.time()*1000)+5)
        self.lease = dict(runtimeKind='native', unreconciled=False, claimStatus='live',
                          runtimeFence=2, ownerProcess=self.owner)
        self.domain = self.paths.root / 'agent-session-domain.db'
        self.orch = self.paths.root / 'orchestration.db'
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.executescript("""
            CREATE TABLE agent_session_records(session_id, record_json);
            CREATE TABLE journal_chat_state(session_id, epoch);
            CREATE TABLE agent_session_background(session_id);
            CREATE TABLE agent_session_tabs(session_id);
            CREATE TABLE journal_submission_attempts(session_id, epoch, dispatch_fence,
                codex_thread_id, codex_turn_id, current, dispatch_state, ordinal, message_id);
            """)
            db.execute("INSERT INTO journal_chat_state VALUES (?, 'ep')", (self.sid,))
            db.execute('INSERT INTO agent_session_tabs VALUES (?)', (self.sid,))
            db.execute("INSERT INTO journal_submission_attempts VALUES (?, 'ep', 2, ?, ?, 1, 'accepted', 1, 'original')",
                       (self.sid, self.item['thread_id'], self.item['turn_id']))
        with closing(sqlite3.connect(self.orch)) as db, db:
            db.executescript("""
                CREATE TABLE runs(coordinator_orca_session_id);
                CREATE TABLE bot_conversation_acts_for(session_id);
                CREATE TABLE dispatch_contexts(assignee_orca_session_id, creator_orca_session_id);
            """)
        self.save_lease()
        self.client.run.side_effect = self.command
        self.stop = Mock()
        self.stop.is_set.return_value = False
        self.stop.wait.return_value = True
        for p in (patch.object(orca, 'OrcaProfiles', return_value=self.client),
                  patch.object(orca, 'continuation_guard', return_value=('digest', '')),
                  patch.object(orca, 'fingerprint', return_value='digest'),
                  patch.object(orca, 'latest_turn', side_effect=lambda h, t, u=None:
                      self.after if u else dict(turn_id=self.item['turn_id'], status='failed', error=ERROR))):
            p.start()
            self.addCleanup(p.stop)

    def save_lease(self):
        home = dict(variable='CODEX_HOME', path=str(self.home))
        record = dict(sessionId=self.sid, provider='codex', location=dict(executionHostId='local'),
                      providerHandleChain=[dict(handle=dict(threadId=self.item['thread_id']))],
                      accountHome=home, launchedAccount=dict(accountHome=home, fence=(
                          self.lease['runtimeFence'] if self.lease['ownerProcess'] else 2)), lease=self.lease)
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute('DELETE FROM agent_session_records')
            db.execute('INSERT INTO agent_session_records VALUES (?,?)', (self.sid, json.dumps(record)))

    def command(self, *args):
        if args[0] == 'account':
            return dict(activeAccountIdsByRuntime=dict(host=None))
        if args[1] == 'list':
            return dict(agents=[self.place], truncated=False)
        if args[1] == 'show':
            return dict(kind='chat', orcaSessionId=self.sid, places=self.places)
        self.assertEqual(args, ('agent', 'send', 'orca_session_id:' + self.sid, '继续工作'))
        if self.lease['claimStatus'] == 'released':
            self.lease.update(claimStatus='live', runtimeFence=4, ownerProcess=dict(hostId='local',
                              processStartTimeMs=int(time.time()*1000)))
            self.save_lease()
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("INSERT INTO journal_submission_attempts VALUES (?, 'ep', ?, ?, ?, 1, 'accepted', 2, 'op')",
                       (self.sid, self.lease['runtimeFence'], self.item['thread_id'], self.turn))
        return self.receipt

    def resume(self):
        return orca.resume_chat(self.home, self.item, '继续工作', self.stop)

    def test_coordinator_claim_and_late_refusal(self):
        svc = self.service
        svc.set_preferences(dict(task_continuation=True, resume_message='继续工作'))
        flow = svc.resumer
        with closing(sqlite3.connect(self.home / 'state_5.sqlite')) as db, db:
            db.execute('CREATE TABLE threads (id, source, originator, archived)')
            db.execute("INSERT INTO threads VALUES (?, 'vscode', 'orca_desktop', 0)",
                       (self.item['thread_id'],))
        session = flow.prepare(B, A, 'auto-limit', [], [self.item])
        flow.switched(session)
        key, item = flow._ready()
        self.assertIn(flow._claim_key(item), json.loads(flow.path.read_bytes())['claims'])
        with patch('nx.resume_flow.attempt_terminal_continuation') as cli:
            state, reason = flow._continue(item)
            cli.assert_not_called()
        self.assertEqual((state, reason), ('done', 'orca_chat_resumed'))
        flow._persist_outcome(key, item, state, reason)
        self.after.update(status='failed', error=ERROR)
        with patch('nx.resume_flow.latest_turn', return_value=self.after):
            self.assertIsNone(flow._ready())
        self.assertEqual(flow.sessions[-1]['items'][0]['reason'], 'model_not_supported')

    def test_exact_turn_and_single_send(self):
        self.assertEqual(self.resume(), ('done', 'orca_chat_resumed'))
        self.assertEqual(self.item['observed_turn_id'], self.turn)
        self.assertEqual(self.resume(), orca.SKIP)
        self.assertEqual(sum(c.args[1] == 'send' for c in self.client.run.call_args_list), 1)

    def test_old_process_not_charged_or_sent(self):
        self.owner['processStartTimeMs'] = 1
        self.save_lease()
        self.assertEqual(orca.model_refusal_guard(self.home, self.item), orca.STALE[1])
        self.assertEqual(self.resume(), orca.STALE)
        self.lease.update(claimStatus='released', ownerProcess=None, runtimeFence=3,
                          deathEvidence=dict(kind='exit-observed', ownerFence=2))
        self.save_lease()
        self.assertEqual(self.resume(), ('done', 'orca_chat_resumed'))

    def test_repeated_model_failure_overrides_receipt(self):
        self.after.update(status='failed', error=ERROR)
        self.assertEqual(self.resume(), ('failed', 'model_not_supported'))

    def test_restart_during_send_cannot_claim_success_without_fresh_owner(self):
        def race(*args):
            result = self.command(*args)
            if args[1] == 'send':
                self.owner['processStartTimeMs'] = 1
                self.save_lease()
            return result
        self.client.run.side_effect = race
        self.assertEqual(self.resume(), orca.UNKNOWN)

    def test_stale_event_is_not_assigned_to_current_account(self):
        self.owner['processStartTimeMs'] = 1
        self.save_lease()
        self.service.set_preferences(dict(auto_relay=True))
        with closing(sqlite3.connect(self.home / 'state_5.sqlite')) as db, db:
            db.execute('CREATE TABLE threads (id, source, originator, archived)')
            db.execute("INSERT INTO threads VALUES (?, 'vscode', 'orca_desktop', 0)",
                       (self.item['thread_id'],))
        with patch('nx.core.native_continuation', return_value=False):
            self.service._record_usage_limit_events([self.item])
        self.assertFalse(self.service.model_relay.refused_until)
        self.assertFalse(self.service.resumer.pending)
        self.assertEqual(self.service.resumer.sessions[-1]['items'][0]['reason'], orca.STALE[1])

    def test_wrong_receipt(self):
        self.receipt['receipt']['orcaSessionId'] = 'other'
        self.assertEqual(self.resume(), orca.UNKNOWN)

    def test_orchestration_and_background_never_sent(self):
        for dbpath, table in [(self.orch, 'bot_conversation_acts_for'), (self.orch, 'runs'),
                              (self.orch, 'dispatch_contexts'), (self.domain, 'agent_session_background'),
                              (self.domain, 'agent_session_tabs')]:
            with closing(sqlite3.connect(dbpath)) as db:
                values = '(?,NULL)' if table == 'dispatch_contexts' else '(?)'
                with db:
                    db.execute(f'INSERT INTO {table} VALUES {values}', (self.sid,))
                self.assertEqual(self.resume(), orca.SKIP)
                with db:
                    db.execute(f'DELETE FROM {table} WHERE rowid=last_insert_rowid()')
        self.client.run.assert_not_called()

    def test_cli_unavailable_ambiguous_or_managed(self):
        self.client.executable = None
        self.assertEqual(self.resume(), orca.SKIP)
        self.client.executable = 'fixture'
        self.places.append(self.place)
        self.assertEqual(self.resume(), orca.SKIP)
        self.places.pop()
        for setting in ('automaticAccountSwitching', 'experimentalSharedCodexServers'):
            self.client.profile_settings.return_value = {setting: True}
            self.assertEqual(self.resume(), orca.SKIP)
        self.client.profile_settings.return_value = {}
        for key, value in [('kind', 'structworker'), ('state', 'working'), ('botId', 'bot')]:
            old = self.place.get(key)
            self.place[key] = value
            self.assertEqual(self.resume(), orca.SKIP)
            self.place[key] = old
        self.client.run.side_effect = ScopeUnavailable()
        self.assertEqual(self.resume(), orca.SKIP)
        self.assertFalse(any(c.args[1] == 'send' for c in self.client.run.call_args_list))
