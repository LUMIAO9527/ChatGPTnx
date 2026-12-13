"""Synthetic accounts, Orca journals and CLI replies only."""
from contextlib import closing
import json
import sqlite3
import subprocess
import time
from unittest.mock import Mock, patch
from uuid import uuid4

import test_core
from test_limit_watch import database
from nx import orca_resume as orca
from nx.limit_watch import UsageLimitWatcher
from nx.quota_policy import ModelRelay
from nx.relay_scope import OrcaProfiles, ScopeUnavailable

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
        with patch('nx.quota_policy.time.monotonic', return_value=1) as clock, \
                patch('nx.quota_policy.time.time', new=clock):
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
        self.error = ERROR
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
                codex_thread_id, codex_turn_id, current, dispatch_state, ordinal, message_id, item_id);
            CREATE TABLE journal_items(session_id, epoch, item_id, ordinal, message_role, live_work);
            CREATE TABLE journal_queue_cards(session_id, epoch, state);
            """)
            db.execute("INSERT INTO journal_chat_state VALUES (?, 'ep')", (self.sid,))
            db.execute('INSERT INTO agent_session_tabs VALUES (?)', (self.sid,))
            db.execute("INSERT INTO journal_submission_attempts VALUES (?, 'ep', 2, ?, ?, 1, 'accepted', 1, 'original', 'user1')",
                       (self.sid, self.item['thread_id'], self.item['turn_id']))
        with closing(sqlite3.connect(self.orch)) as db, db:
            db.executescript("""
                CREATE TABLE runs(coordinator_orca_session_id, updated_at);
                CREATE TABLE bot_conversation_acts_for(session_id);
                CREATE TABLE dispatch_contexts(assignee_orca_session_id, creator_orca_session_id, status, completed_at, dispatched_at);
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
                      self.after if u else dict(turn_id=self.item['turn_id'], status='failed', error=self.error))):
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
            db.execute("INSERT INTO journal_submission_attempts VALUES (?, 'ep', ?, ?, ?, 1, 'accepted', 2, 'op', 'user2')",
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
        self.assertEqual(self.resume(), ('skipped', 'orca_turn_not_latest'))
        self.assertEqual(sum(c.args[1] == 'send' for c in self.client.run.call_args_list), 1)

    def old_limit(self, source='auto-limit'):
        profile = patch.object(orca.Path, 'home', return_value=self.paths.root)
        profile.start()
        self.addCleanup(profile.stop)
        self.home = self.paths.home = self.paths.root / '.codex'
        self.home.mkdir()
        (self.home / 'auth.json').write_bytes(self.paths.auth.read_bytes())
        self.paths.auth = self.home / 'auth.json'
        self.error = {'codexErrorInfo': 'usageLimitExceeded'}
        self.owner['processStartTimeMs'] = 1
        self.save_lease()
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("INSERT INTO journal_items VALUES (?, 'ep', 'user1', 1, 'user', 0)", (self.sid,))
        self.service.set_preferences(dict(task_continuation=True))
        flow = self.service.resumer
        self.item.update(failure_kind='usage_limit')
        session = flow.prepare(B, A, source, [], [self.item])
        flow.switched(session)
        self.key, self.item = flow._ready()

    def sends(self):
        return sum(c.args[1] == 'send' for c in self.client.run.call_args_list)

    def test_limit_send_retires_old_owner(self):
        self.old_limit()
        def retire(*args):
            if args[1] == 'send':
                self.lease['runtimeFence'] += 2
                self.owner['processStartTimeMs'] = self.paths.auth.stat().st_mtime_ns // 1000000 + 1
                self.save_lease()
            return self.command(*args)
        self.client.run.side_effect = retire
        self.assertEqual(self.resume(), ('done', 'orca_chat_resumed'))
        self.assertEqual(self.item['observed_turn_id'], self.turn)
        self.assertEqual(self.sends(), 1)

    def test_limit_requires_automatic_source(self):
        self.old_limit('manual')
        self.assertEqual(self.resume(), orca.STALE)
        self.assertEqual(self.sends(), 0)

    def test_old_owner_rejects_model_guard_and_changed_failure(self):
        self.old_limit()
        self.assertEqual(orca.model_refusal_guard(self.home, self.item), orca.STALE[1])
        self.error = ERROR
        self.assertEqual(self.resume(), orca.STALE)
        self.item['failure_kind'] = 'model_not_supported'
        self.assertEqual(self.resume(), orca.STALE)
        self.assertEqual(self.sends(), 0)

    def test_old_owner_requires_matching_submission_and_launch(self):
        self.old_limit()
        with closing(sqlite3.connect(self.domain)) as db:
            with db:
                db.execute('UPDATE journal_submission_attempts SET dispatch_fence=1')
            self.assertEqual(self.resume(), orca.STALE)
            with db:
                db.execute('UPDATE journal_submission_attempts SET dispatch_fence=2')
                db.execute("UPDATE agent_session_records SET record_json=json_set(record_json,'$.launchedAccount.fence',1)")
            self.assertEqual(self.resume(), orca.STALE)
        self.assertEqual(self.sends(), 0)

    def test_limit_excludes_concurrent_work_and_new_user_input(self):
        self.old_limit()
        with closing(sqlite3.connect(self.domain)) as db:
            for role, live in [('assistant', 1), ('user', 0)]:
                with db:
                    db.execute("DELETE FROM journal_items WHERE ordinal=2")
                    db.execute("INSERT INTO journal_items VALUES (?, 'ep', 'other', 2, ?, ?)", (self.sid, role, live))
                self.assertEqual(self.resume(), orca.STALE)
        self.assertEqual(self.sends(), 0)

    def test_limit_unchanged_generation_is_terminal_even_with_new_timestamp(self):
        self.old_limit()
        def same_generation(*args):
            if args[1] == 'send':
                self.owner['processStartTimeMs'] = self.paths.auth.stat().st_mtime_ns // 1000000 + 1
                self.save_lease()
            return self.command(*args)
        self.client.run.side_effect = same_generation
        result = self.resume()
        self.assertEqual(result, orca.UNKNOWN)
        flow = self.service.resumer
        flow._persist_outcome(self.key, self.item, *result)
        self.assertIsNone(flow._ready())
        self.assertFalse(flow.retry_task(self.key, self.item['thread_id'])['ok'])
        self.assertEqual(self.sends(), 1)

    def test_limit_new_generation_still_requires_fresh_start(self):
        self.old_limit()
        def stale(*args):
            if args[1] == 'send':
                self.lease['runtimeFence'] += 2
                self.save_lease()
            return self.command(*args)
        self.client.run.side_effect = stale
        self.assertEqual(self.resume(), orca.UNKNOWN)
        self.assertEqual(self.sends(), 1)

    def test_limit_completed_turn_with_released_new_owner(self):
        self.old_limit()
        self.after['status'] = 'completed'
        def released(*args):
            if args[1] != 'send':
                return self.command(*args)
            self.lease['runtimeFence'] = 4
            result = self.command(*args)
            self.lease.update(claimStatus='released', runtimeFence=5, ownerProcess=None,
                              deathEvidence=dict(kind='exit-observed', ownerFence=4))
            self.save_lease()
            return result
        self.client.run.side_effect = released
        self.assertEqual(self.resume(), ('done', 'orca_chat_resumed'))
        self.assertEqual(self.sends(), 1)

    def test_limit_queue_without_turn_is_not_success(self):
        self.old_limit()
        self.receipt['receipt']['delivery'] = 'admitted_queued'
        self.client.run.side_effect = lambda *a: self.receipt if a[1] == 'send' else self.command(*a)
        self.assertEqual(self.resume(), orca.UNKNOWN)
        self.assertEqual(self.sends(), 1)

    def test_limit_no_retry_request_after_lost_receipt(self):
        self.old_limit()
        def lost(*args):
            if args[1] == 'send':
                error = ScopeUnavailable()
                error.request_id = 'req'
                raise error
            return self.command(*args)
        self.client.run.side_effect = lost
        self.assertEqual(self.resume(), orca.UNKNOWN)
        self.assertEqual(self.sends(), 1)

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
                values = {'dispatch_contexts': "(?,NULL,'dispatched',NULL,NULL)",
                          'runs': "(?,datetime('now'))"}.get(table, '(?)')
                with db:
                    db.execute(f'INSERT INTO {table} VALUES {values}', (self.sid,))
                expected = 'orca_ambiguous_place' if dbpath == self.domain else orca.SKIP[1]
                self.assertEqual(self.resume(), ('skipped', expected))
                with db:
                    db.execute(f'DELETE FROM {table} WHERE rowid=last_insert_rowid()')
        self.client.run.assert_not_called()

    def test_cli_unavailable_ambiguous_or_managed(self):
        self.client.executable = None
        self.assertEqual(self.resume()[1], 'orca_cli_missing')
        self.client.executable = 'fixture'
        self.places.append(self.place)
        self.assertEqual(self.resume()[1], 'orca_ambiguous_place')
        self.places.pop()
        for setting in ('automaticAccountSwitching', 'experimentalSharedCodexServers'):
            self.client.profile_settings.return_value = {setting: True}
            self.assertEqual(self.resume(), orca.SKIP)
        self.client.profile_settings.return_value = {}
        for key, value in [('kind', 'structworker'), ('state', 'working'), ('botId', 'bot')]:
            old = self.place.get(key)
            self.place[key] = value
            self.assertEqual(self.resume()[1], 'orca_ambiguous_place')
            self.place[key] = old
        self.client.run.side_effect = ScopeUnavailable()
        self.assertEqual(self.resume()[1], 'orca_unavailable')
        self.assertFalse(any(c.args[1] == 'send' for c in self.client.run.call_args_list))

    def test_history_and_active_ownership(self):
        with closing(sqlite3.connect(self.orch)) as db:
            for status in ('dispatched', 'pending'):
                for assignee, creator in ((self.sid, None), (None, self.sid)):
                    with db:
                        db.execute("INSERT INTO dispatch_contexts VALUES(?,?,?,NULL,datetime('now'))",
                                   (assignee, creator, status))
                    self.assertEqual(self.resume(), orca.SKIP)
                    with db:
                        db.execute("UPDATE dispatch_contexts SET completed_at=datetime('now')")
            with db:
                db.execute("INSERT INTO dispatch_contexts VALUES(?,NULL,'pending',NULL,datetime('now','-2 days'))",
                           (self.sid,))
            with db:
                db.execute("INSERT INTO runs VALUES(?,datetime('now','-2 days'))", (self.sid,))
                db.execute("ALTER TABLE runs ADD COLUMN status")
                db.execute("INSERT INTO runs VALUES(?,datetime('now'),'failed')", (self.sid,))
            self.assertEqual(self.resume()[0], 'done')

    def test_optional_launch_and_multiple_ordinals(self):
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("UPDATE agent_session_records SET record_json=json_remove(record_json,'$.launchedAccount')")
            db.execute("INSERT INTO journal_submission_attempts SELECT session_id,epoch,1,codex_thread_id,"
                       "codex_turn_id,current,dispatch_state,0,message_id,item_id FROM journal_submission_attempts")
        batch = {}
        for _ in range(2):
            self.assertIsNone(orca.model_refusal_guard(self.home, self.item, batch))
        self.assertEqual(self.client.run.call_count, 1)
        self.assertEqual(self.resume()[0], 'done')

    def test_missing_launch_and_death_can_retry_after_reconciliation(self):
        self.lease.update(claimStatus='released', runtimeFence=3, ownerProcess=None, deathEvidence=None)
        self.save_lease()
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("UPDATE agent_session_records SET record_json=json_remove(record_json,'$.launchedAccount')")
        self.assertEqual(self.resume(), ('skipped', 'orca_no_death_evidence'))
        self.client.run.assert_not_called()
        self.service.set_preferences(dict(task_continuation=True))
        flow = self.service.resumer
        flow.retire_events([self.item], A, orca.model_refusal_guard(self.home, self.item))
        self.lease.update(deathEvidence=dict(kind='pid-absent', ownerFence=2))
        self.save_lease()
        with patch('nx.resume_flow.latest_turn', return_value=dict(
                turn_id=self.item['turn_id'], status='failed', error=ERROR)):
            self.assertTrue(flow.retry_task(flow.sessions[-1]['id'], self.item['thread_id'])['ok'])
            key, item = flow._ready()
            outcome = orca.resume_chat(self.home, item, '继续工作', self.stop)
            flow._persist_outcome(key, item, *outcome)
            self.assertEqual(outcome, ('done', 'orca_chat_resumed'))
            self.assertFalse(flow.retry_task(key, self.item['thread_id'])['ok'])

    def test_release_evidence(self):
        self.lease.update(claimStatus='released', runtimeFence=5, ownerProcess=None, deathEvidence=None)
        self.save_lease()
        self.assertEqual(self.resume()[1], 'orca_no_death_evidence')
        for kind in ('exit-observed', 'pid-absent', 'kill-delivered', 'identity-mismatch'):
            self.lease.update(deathEvidence=dict(kind=kind, ownerFence=4))
            self.save_lease()
            self.assertTrue(orca._binding(self.paths.root, self.home, self.item).safe_to_launch)
        self.lease['deathEvidence']['ownerFence'] = 6
        self.save_lease()
        self.assertEqual(self.resume(), orca.STALE)

    def test_unverified_owners(self):
        self.owner['processStartTimeMs'] = None
        for status in ('live', 'reserved', 'conflicted'):
            self.lease.update(claimStatus=status)
            self.save_lease()
            self.assertEqual(self.resume(), orca.STALE)
        self.client.run.assert_not_called()

    def test_cli_recovery_id_only_from_structured_error(self):
        profile = OrcaProfiles(root=self.paths.root, executable='fixture')
        with patch('nx.relay_scope.subprocess.run') as run:
            run.side_effect = subprocess.TimeoutExpired('fixture', 8)
            with self.assertRaises(ScopeUnavailable) as timeout:
                profile.run('agent', 'send', 'fixture', 'fixture')
            self.assertFalse(hasattr(timeout.exception, 'request_id'))
            run.side_effect = None
            run.return_value = Mock(returncode=1, stdout=json.dumps(
                {'ok': False, 'error': {'data': {'orchestrationRequestId': 'req'}}}))
            with self.assertRaises(ScopeUnavailable) as unknown:
                profile.run('agent', 'send', 'fixture', 'fixture')
            self.assertEqual(unknown.exception.request_id, 'req')

    def test_queue_and_replay(self):
        self.receipt['receipt']['delivery'] = 'admitted_queued'
        sends = []
        def run(*args):
            if args[1] != 'send':
                return self.command(*args)
            sends.append(args)
            if len(sends) == 1:
                failure = ScopeUnavailable()
                failure.request_id = 'req'
                raise failure
            return self.receipt
        self.client.run.side_effect = run
        self.assertEqual(self.resume(), ('done', 'orca_chat_queued'))
        self.assertEqual(sends, [sends[0], (*sends[0], '--retry-request', 'req')])

    def test_timeout_no_request_and_schema(self):
        def run(*args):
            if args[1] == 'send':
                raise subprocess.TimeoutExpired('orca', 8)
            return self.command(*args)
        self.client.run.side_effect = run
        self.assertEqual(self.resume(), orca.UNKNOWN)
        self.assertEqual(sum(c.args[1] == 'send' for c in self.client.run.call_args_list), 1)
        self.client.run.side_effect = lambda *a: {} if a[0] == 'account' else self.command(*a)
        with self.assertLogs(orca.log, 'WARNING'):
            self.assertEqual(self.resume()[1], 'orca_schema_drift')

    def test_retry_skipped_only_when_latest(self):
        self.service.set_preferences(dict(task_continuation=True))
        flow = self.service.resumer
        flow.retire_events([self.item], A, 'orca_cli_missing')
        session = flow.sessions[-1]
        with patch('nx.resume_flow.latest_turn', return_value=self.after) as latest:
            self.assertFalse(flow.retry_task(session['id'], self.item['thread_id'])['ok'])
            latest.return_value = dict(turn_id=self.item['turn_id'], status='failed', error=ERROR)
            self.assertTrue(flow.retry_task(session['id'], self.item['thread_id'])['ok'])
            self.assertEqual(flow._ready()[1]['turn_id'], self.item['turn_id'])
