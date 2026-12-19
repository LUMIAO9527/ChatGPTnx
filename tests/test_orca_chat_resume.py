"""Synthetic accounts, Orca journals and CLI replies only."""
from contextlib import closing
import json
import os
import sqlite3
import subprocess
import time
import unittest
from unittest.mock import Mock, patch
from uuid import uuid4

import test_core
from test_limit_watch import database
from nx.adapters import orca
from nx.turns import UsageLimitWatcher
from nx.quota_policy import ModelRelay
from nx.relay_scope import OrcaProfiles, ScopeUnavailable

A, B, C = 'a@example.com', 'b@example.com', 'c@example.com'
MODEL = 'gpt-6.3-astra'
ERROR = {'codexErrorInfo': 'modelNotFound', 'message': f"The '{MODEL}' model is not supported."}


def event():
    return dict(thread_id=str(uuid4()), turn_id=str(uuid4()), failure_kind='model_not_supported',
                rejected_model=MODEL, completed_at=int(time.time()))



def register(svc, e, *, originator='codex_cli_rs'):
    with closing(sqlite3.connect(svc.paths.home/'state_5.sqlite')) as db, db:
        db.execute('CREATE TABLE threads (id,source,originator,archived)')
        db.execute("INSERT INTO threads VALUES (?, 'cli', ?,0)",(e['thread_id'], originator))
    with database(svc.paths.home/'thread_history_1.sqlite') as db:
        error = ERROR if e['failure_kind']=='model_not_supported' else dict(codexErrorInfo='usageLimitExceeded')
        db.execute("INSERT INTO thread_turns VALUES (?,?,1,'failed',?,?,?)",
                   (e['thread_id'],e['turn_id'],json.dumps(error),time.time()-5,e['completed_at']))
    svc.resumer.note_limit_events([e],A,True)
    return svc.resumer.rows()[0]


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
        refusal = event()
        self.refresh()
        self.service.set_preferences(dict(auto_relay=True, task_continuation=True))
        e = register(self.service, refusal)
        self.assertTrue(self.service.auto_relay_on_usage_limit(A, [e])['accepted'])
        self.wait()
        self.assertEqual(self.accounts.current(), B)
        self.assertEqual(self.service.resumer.rows()[0]['target'], B)
        self.assertEqual(self.service.resumer.summary()['phase'], 'resuming')
        self.assertFalse(self.service.model_relay.available(dict(email=A, plan='plus'), [MODEL]))

    @unittest.skipUnless(os.name == 'nt', 'Windows DPAPI credential store')
    def test_protected_target_snapshot_still_switches_and_enqueues(self):
        """The live store wraps snapshots; a confirmed switch must still commit.

        Regression: the post-switch check hashed the wrapper while auth.json held
        the plaintext document, so every real switch ended in
        '切换后未确认目标凭据' and the waiting task was never resumed.
        """
        from nx.credentials import read_credential_bytes, write_credential_bytes
        path = self.paths.snapshot(B)
        write_credential_bytes(path, path.read_bytes())
        def runner(*args):
            if '-To' in args:
                test_core.atomic_bytes(self.paths.auth,
                                       read_credential_bytes(self.paths.snapshot(args[-1])))
        self.service.runner = runner
        # A model refusal must be confirmed by quota fetched at or after it.
        refusal = event()
        self.refresh()
        self.service.set_preferences(dict(auto_relay=True, task_continuation=True))
        e = register(self.service, refusal)
        self.assertTrue(self.service.auto_relay_on_usage_limit(A, [e])['accepted'])
        self.wait()
        self.assertTrue(self.service.last_result['ok'], self.service.last_error)
        self.assertEqual(self.accounts.current(), B)
        self.assertEqual(self.service.resumer.rows()[0]['target'], B)
        self.assertEqual(self.service.resumer.summary()['phase'], 'resuming')

    def test_quota_before_model_refusal_requires_confirmation(self):
        now = int(time.time())
        with patch('time.time', return_value=now-1):
            self.refresh()
        self.service.set_preferences(dict(auto_relay=True, task_continuation=True))
        with patch('time.time', return_value=now):
            e = register(self.service, event())
            account = next(a for a in self.service.get_data()['accounts'] if a['email']==A)
            self.assertEqual((account['fetched_at'], e['created_at']), (now-1, now))
            with patch.object(self.service, '_switch') as switch:
                result = self.service.auto_relay_on_usage_limit(A, [e])
                self.assertFalse(result['accepted'])
                self.assertEqual(result['reason'], 'confirm_quota')
                switch.assert_not_called()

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
            self.assertFalse(self.service.resumer.has_limit_origin(A))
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
            db.execute("INSERT INTO journal_submission_attempts(session_id,epoch,dispatch_fence,codex_thread_id,codex_turn_id,current,dispatch_state,ordinal,message_id,item_id) VALUES (?, 'ep', 2, ?, ?, 1, 'accepted', 1, 'original', 'user1')",
                       (self.sid, self.item['thread_id'], self.item['turn_id']))
        with closing(sqlite3.connect(self.orch)) as db, db:
            db.executescript("""
                CREATE TABLE runs(coordinator_orca_session_id, updated_at);
                CREATE TABLE bot_conversation_acts_for(session_id);
                CREATE TABLE dispatch_contexts(assignee_orca_session_id, creator_orca_session_id, status, completed_at, dispatched_at);
            """)
            db.execute("SELECT 1")
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("INSERT INTO journal_items VALUES (?, 'ep','user1',1,'user',0)", (self.sid,))
        self.save_lease()
        self.client.run.side_effect = self.command
        self.stop = Mock()
        self.stop.is_set.return_value = False
        self.stop.wait.return_value = True
        for p in (patch.object(orca, 'OrcaProfiles', return_value=self.client),
                  patch.object(orca.subprocess, 'run', return_value=Mock(stdout=b'{}',returncode=0)),
                  patch.object(orca, 'latest_turn', side_effect=lambda h, t, u=None:
                      self.after if u else dict(turn_id=self.item['turn_id'], status='failed', error=self.error))):
            p.start()
            self.addCleanup(p.stop)

    def save_lease(self):
        home = dict(variable='CODEX_HOME', path=str(self.home))
        record = dict(sessionId=self.sid, provider='codex', location=dict(executionHostId='local'),
                      providerHandleChain=[dict(handle=dict(threadId=self.item['thread_id']))],
                      accountHome=home, launchedAccount=dict(accountHome=home, route='system', fence=(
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
            db.execute("INSERT INTO journal_submission_attempts(session_id,epoch,dispatch_fence,codex_thread_id,codex_turn_id,current,dispatch_state,ordinal,message_id,item_id) VALUES (?, 'ep', ?, ?, ?, 1, 'accepted', 2, 'op', 'user2')",
                       (self.sid, self.lease['runtimeFence'], self.item['thread_id'], self.turn))
        return self.receipt


    def resume(self):
        try:
            action = orca.inspect(self.home, self.item, evict=getattr(self,'evict',False)
                                  and self.error.get('codexErrorInfo')=='usageLimitExceeded')
        except Exception as exc:
            return 'skipped', orca._reason(exc, orca.log)
        try:
            receipt = orca.send_once(*action, '继续工作')
            outcome = orca.observe(self.home, self.item, receipt)
            if outcome:
                state,note,self.item['observed_turn_id'] = outcome
                return state, 'orca_chat_resumed' if state=='done' else note
        except (orca.Excluded,ScopeUnavailable,subprocess.TimeoutExpired):
            pass
        return orca.UNKNOWN

    def test_exact_turn_and_single_send(self):
        self.assertEqual(self.resume(), ('done', 'orca_chat_resumed'))
        self.assertEqual(self.item['observed_turn_id'], self.turn)
        self.assertEqual(self.resume(), ('skipped', 'orca_turn_not_latest'))
        self.assertEqual(sum(c.args[1] == 'send' for c in self.client.run.call_args_list), 1)

    def old_limit(self, source='auto-limit', *, journal=True):
        profile = patch.object(orca.Path, 'home', return_value=self.paths.root)
        profile.start()
        self.addCleanup(profile.stop)
        self.home = self.paths.home = self.paths.root / '.codex'
        self.home.mkdir()
        (self.home / 'auth.json').write_bytes(self.paths.auth.read_bytes())
        self.paths.auth = self.home / 'auth.json'
        self.error = {'codexErrorInfo': 'usageLimitExceeded'}
        self.owner['processStartTimeMs'] = int(time.time()*1000)-60000
        self.save_lease()
        self.evict = source == 'auto-limit'
        self.limit_profile()
        self.item.update(failure_kind='usage_limit')
        if journal:
            self.limit_journal()

    def limit_profile(self):
        profile = self.paths.root / 'profiles' / 'test' / 'profile-state.db'
        if profile.exists():
            return
        profile.parent.mkdir(parents=True)
        self.client.capability_registry.return_value = dict(commands=[
            dict(command='account list', flags=['json', 'agent'], positionalArgs=[]),
            dict(command='agent list', flags=['json'], positionalArgs=[]),
            dict(command='agent wait', flags=['json'], positionalArgs=['request-id']),
            dict(command='agent send', flags=['retry-request', 'json'], positionalArgs=['id', 'text']),
            dict(command='agent show', flags=['json'], positionalArgs=['id'])])
        self.client._profile_settings.return_value = ('test', {})
        with closing(sqlite3.connect(profile)) as db, db:
            db.executescript("""
                CREATE TABLE profile_state_documents(domain,payload);
                INSERT INTO profile_state_documents VALUES ('bots','[]'),('folderWorkspaces','[]'),('worktreeMeta','{}');
            """)
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.executescript("""
                CREATE TABLE agent_session_command_receipts(session_id,operation_id,caller_key,status);
                CREATE TABLE journal_connector_replies(session_id,sent_at);
                ALTER TABLE journal_chat_state ADD COLUMN queue_manual_stop_json;
                ALTER TABLE journal_chat_state ADD COLUMN queue_latest_stop_json;
                ALTER TABLE journal_submission_attempts ADD COLUMN accepted_sequence;
                ALTER TABLE journal_queue_cards ADD COLUMN message_id;
            """)

    def sends(self):
        return sum(c.args[1] == 'send' for c in self.client.run.call_args_list)

    def steer_journal(self, case):
        if case == 'KaoGong':
            first, old, fence, steers, failed, attempt = 1355, 45, 46, [1363], 1367, 72
        else:
            first, old, fence, steers, failed, attempt = 42, 2, 4, [56, 63, 70], 74, 1
        self.lease['runtimeFence'] = fence
        self.save_lease()
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.executescript("""
                ALTER TABLE journal_submission_attempts ADD COLUMN steer_turn_item_id;
                ALTER TABLE journal_submission_attempts ADD COLUMN signed_out DEFAULT 0;
                ALTER TABLE journal_items ADD COLUMN signed_out DEFAULT 0;
            """)
            db.execute("UPDATE journal_submission_attempts SET dispatch_fence=?,ordinal=?", (fence, attempt))
            db.execute("UPDATE journal_items SET owner_fence=?,ordinal=CASE kind WHEN 'turn' THEN ? ELSE ? END",
                       (fence, first+1, failed))
            db.execute("UPDATE journal_items SET kind='message',owner_fence=?,ordinal=? WHERE item_id='user1'",
                       (old, first))
            for n, ordinal in enumerate(steers, 1):
                key = 'steer' + str(n)
                db.execute("""INSERT INTO journal_items(session_id,epoch,item_id,ordinal,message_role,live_work,
                    kind,owner_fence,payload_json) VALUES (?,'ep',?,?,'user',0,'message',?,?)""",
                    (self.sid, key, ordinal, fence, json.dumps(dict(turnScope=dict(turnItemId='turn1')))))
                db.execute("""INSERT INTO journal_submission_attempts(session_id,epoch,item_id,ordinal,message_id,
                    codex_thread_id,codex_turn_id,dispatch_fence,current,dispatch_state,steer_turn_item_id)
                    VALUES (?,'ep',?,?,?,?,?,?,1,'accepted','turn1')""",
                    (self.sid, key, attempt+n, key, self.item['thread_id'], self.item['turn_id'], fence))

    def test_steer_guards(self):
        self.old_limit()
        self.steer_journal('Me')
        with closing(sqlite3.connect(self.domain)) as original:
            snapshot = original.serialize()
        for sql, reason in [
                ("UPDATE journal_items SET ordinal=75 WHERE item_id='steer3'", 'orca_new_input'),
                ("UPDATE journal_items SET payload_json='{}' WHERE ordinal=63", 'orca_new_input'),
                ("UPDATE journal_items SET signed_out=1 WHERE ordinal=63", 'orca_new_input'),
                ("UPDATE journal_submission_attempts SET current=0 WHERE ordinal=3", 'orca_new_input'),
                ("UPDATE journal_submission_attempts SET dispatch_fence=5 WHERE ordinal=3", 'orca_new_input'),
                ("UPDATE journal_submission_attempts SET steer_turn_item_id='other' WHERE ordinal=3", 'orca_new_input'),
                ("INSERT INTO journal_queue_cards VALUES ('" + self.sid + "','ep','queued','q')", 'orca_queue_pending'),
                ("UPDATE journal_chat_state SET queue_manual_stop_json=json_object('event',json_object("
                 "'reason','user-stop'),'sequence',999)", 'user_stop')]:
            with self.subTest(sql=sql):
                self.domain.write_bytes(snapshot)
                with closing(sqlite3.connect(self.domain)) as db, db:
                    db.execute(sql)
                with self.assertRaisesRegex(orca.Excluded, reason):
                    orca.inspect(self.home, self.item, evict=True)
                self.assertEqual(self.sends(), 0)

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
        with self.assertRaises(orca.Excluded):
            orca.inspect(self.home, self.item, source=True)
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
                    db.execute("INSERT INTO journal_items(session_id,epoch,item_id,ordinal,message_role,live_work) VALUES (?, 'ep', 'other', 2, ?, ?)", (self.sid, role, live))
                self.assertEqual(self.resume()[1], "orca_live_work" if live else "orca_new_input")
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
        self.owner['processStartTimeMs'] = int(time.time()*1000)-60000
        self.save_lease()
        with self.assertRaises(orca.Excluded):
            orca.inspect(self.home, self.item, source=True)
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
                self.owner['processStartTimeMs'] = int(time.time()*1000)-60000
                self.save_lease()
            return result
        self.client.run.side_effect = race
        self.assertEqual(self.resume(), orca.UNKNOWN)

    def test_wrong_receipt(self):
        self.receipt['receipt']['orcaSessionId'] = 'other'
        self.assertEqual(self.resume(), orca.UNKNOWN)

    def test_orchestration_and_background_never_sent(self):
        self.limit_profile()
        cases = [
            (self.orch, 'bot_conversation_acts_for', True, None),
            (self.orch, 'runs', True, None),
            (self.orch, 'dispatch_contexts', False, 'owned_by_orca_native'),
            (self.domain, 'agent_session_background', True, None),
            (self.domain, 'agent_session_tabs', False, 'orca_ambiguous_place'),
        ]
        for dbpath, table, allowed, expected in cases:
            with closing(sqlite3.connect(dbpath)) as db:
                values = {'dispatch_contexts': "(?,NULL,'dispatched',NULL,NULL)",
                          'runs': "(?,datetime('now'))"}.get(table, '(?)')
                with db:
                    db.execute(f'INSERT INTO {table} VALUES {values}', (self.sid,))
                if allowed:
                    self.assertTrue(orca.inspect(self.home, self.item))
                else:
                    with self.assertRaisesRegex(orca.Excluded, '^' + expected + '$'):
                        orca.inspect(self.home, self.item)
                with db:
                    db.execute(f'DELETE FROM {table} WHERE rowid=last_insert_rowid()')
        self.assertFalse(any(c.args[1] == 'send' for c in self.client.run.call_args_list))

    def test_cli_unavailable_ambiguous_or_managed(self):
        self.client.executable = None
        self.assertEqual(self.resume()[1], 'orca_cli_missing')
        self.client.executable = 'fixture'
        self.places.append(self.place)
        self.assertEqual(self.resume()[1], 'orca_ambiguous_place')
        self.places.pop()
        for setting, expected in (
            ('automaticAccountSwitching', 'external_managed'),
            ('experimentalSharedCodexServers', 'system_credential_shared'),
        ):
            self.client.profile_settings.return_value = {setting: True}
            self.assertEqual(self.resume(), ('skipped', expected))
        self.client.profile_settings.return_value = {}
        for key, value in [('kind', 'structworker'), ('state', 'working'), ('botId', 'bot')]:
            old = self.place.get(key)
            self.place[key] = value
            self.assertEqual(self.resume()[1], 'orca_state_pending' if key == 'state' else 'orca_ambiguous_place')
            self.place[key] = old
        self.client.run.side_effect = ScopeUnavailable()
        self.assertEqual(self.resume()[1], 'orca_unavailable')
        self.assertFalse(any(c.args[1] == 'send' for c in self.client.run.call_args_list))

    def test_history_and_active_ownership(self):
        self.limit_profile()
        with closing(sqlite3.connect(self.orch)) as db:
            def check(assignee, creator, status, completed, managed):
                with db:
                    db.execute("DELETE FROM dispatch_contexts")
                    db.execute("INSERT INTO dispatch_contexts VALUES(?,?,?,?,datetime('now'))",
                               (assignee, creator, status, completed))
                if managed:
                    with self.assertRaisesRegex(orca.Excluded, '^owned_by_orca_native$'):
                        orca.inspect(self.home, self.item)
                else:
                    self.assertTrue(orca.inspect(self.home, self.item))
            for status in ('dispatched', 'pending', 'circuit_broken'):
                check(self.sid, None, status, None, True)
                check(self.sid, None, status, '2026-12-18 00:00:00', False)
                check(None, self.sid, status, None, False)
            with db:
                db.execute("DELETE FROM dispatch_contexts")
                db.execute("INSERT INTO dispatch_contexts VALUES(?,NULL,'unexpected',NULL,datetime('now'))",
                           (self.sid,))
            with self.assertRaisesRegex(orca.Excluded, '^orca_dispatch_unknown$'):
                orca.inspect(self.home, self.item)
            with db:
                db.execute("DELETE FROM dispatch_contexts")
            self.assertEqual(self.resume()[0], 'done')

    def test_optional_launch_and_multiple_ordinals(self):
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("UPDATE agent_session_records SET record_json=json_remove(record_json,'$.launchedAccount')")
            db.execute("INSERT INTO journal_submission_attempts SELECT session_id,epoch,1,codex_thread_id,"
                       "codex_turn_id,current,dispatch_state,0,message_id,item_id FROM journal_submission_attempts")
        batch = {}
        self.assertEqual(self.resume()[0], 'done')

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
            run.side_effect = subprocess.TimeoutExpired('fixture', 8, output=json.dumps(
                {'ok': False, 'error': {'data': {'orchestrationRequestId': 'id-from-timeout'}}}).encode())
            with self.assertRaises(ScopeUnavailable) as recovered:
                profile.run('agent', 'send', 'fixture', 'fixture')
            self.assertEqual(recovered.exception.request_id, 'id-from-timeout')
            run.side_effect = None
            run.return_value = Mock(returncode=1, stdout=json.dumps(
                {'ok': False, 'error': {'code':'operation_unknown','data': {'orchestrationRequestId': 'req'}}}))
            with self.assertRaises(ScopeUnavailable) as unknown:
                profile.run('agent', 'send', 'fixture', 'fixture')
            self.assertEqual(unknown.exception.request_id, 'req')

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


    def test_stops_closed_and_unknown_status(self):
        with closing(sqlite3.connect(self.domain)) as db:
            with db:
                db.execute('ALTER TABLE journal_chat_state ADD COLUMN queue_manual_stop_json')
                db.execute('ALTER TABLE journal_chat_state ADD COLUMN queue_latest_stop_json')
                db.execute('ALTER TABLE journal_submission_attempts ADD COLUMN accepted_sequence')
                db.execute('UPDATE journal_submission_attempts SET accepted_sequence=7')
                db.execute('DELETE FROM agent_session_tabs')
            self.assertEqual(self.resume()[1], 'orca_closed')
            with db:
                db.execute('INSERT INTO agent_session_tabs VALUES (?)', (self.sid,))
                db.execute('UPDATE journal_chat_state SET queue_manual_stop_json=?',
                           (json.dumps(dict(sequence=6,event=dict(turnId=self.item['turn_id']))),))
            with self.assertRaisesRegex(orca.Excluded, '^user_stop$'):
                orca.inspect(self.home, self.item)
            with db:
                db.execute('UPDATE journal_chat_state SET queue_manual_stop_json=?,queue_latest_stop_json=?',
                           ('null', json.dumps(dict(sequence=8,event=dict(reason='user-stop')))))
            with self.assertRaisesRegex(orca.Excluded, '^user_stop$'):
                orca.inspect(self.home, self.item)
            with db:
                db.execute('UPDATE journal_chat_state SET queue_manual_stop_json=NULL,queue_latest_stop_json=NULL')
        with closing(sqlite3.connect(self.orch)) as db:
            for status in ('pending', 'dispatched', 'circuit_broken', 'unexpected'):
                with db:
                    db.execute('DELETE FROM dispatch_contexts')
                    db.execute("INSERT INTO dispatch_contexts VALUES(?,NULL,?,NULL,datetime('now','-3 days'))",
                               (self.sid, status))
                expected = ('skipped', 'orca_dispatch_unknown') if status == 'unexpected' else orca.SKIP
                self.assertEqual(self.resume(), expected)
        self.assertEqual(self.sends(),0)

    def test_null_stop_documents_send_once(self):
        self.limit_profile()
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("UPDATE journal_chat_state SET queue_manual_stop_json='null', queue_latest_stop_json='null'")
        self.assertEqual(self.resume(), ('done', 'orca_chat_resumed'))
        self.assertEqual(self.sends(), 1)

    def test_invalid_stop_documents_fail_closed(self):
        self.limit_profile()
        for column in ('queue_manual_stop_json', 'queue_latest_stop_json'):
            for raw in ('{', '[]', '{"sequence":1}', '{"sequence":"x","event":{}}',
                        '{"sequence":true,"event":{}}', '{"sequence":1,"event":null}'):
                with self.subTest(column=column, raw=raw):
                    with closing(sqlite3.connect(self.domain)) as db, db:
                        db.execute('UPDATE journal_chat_state SET queue_manual_stop_json=NULL, queue_latest_stop_json=NULL')
                        db.execute(f'UPDATE journal_chat_state SET {column}=?', (raw,))
                    with self.assertRaisesRegex(orca.Excluded, '^orca_schema_drift$'):
                        orca.inspect(self.home, self.item)
        self.assertEqual(self.sends(), 0)

    def test_generations_paths_and_attempts(self):
        with closing(sqlite3.connect(self.domain)) as db,db:
            db.execute("UPDATE agent_session_records SET record_json=json_set(record_json,"
                       "'$.accountHome.path',?,'$.launchedAccount',NULL)",(str(self.home).swapcase().replace(chr(92),'/'),))
            db.execute("ALTER TABLE journal_submission_attempts ADD COLUMN attempt_sequence DEFAULT 5")
            db.execute("INSERT INTO journal_submission_attempts SELECT session_id,epoch,1,codex_thread_id,"
                       "codex_turn_id,current,dispatch_state,ordinal,message_id,item_id,4 FROM journal_submission_attempts")
        with closing(sqlite3.connect(self.orch)) as db:
            with db:
                db.execute('ALTER TABLE runs ADD COLUMN coordinator_orca_session_id_generation')
                db.execute('ALTER TABLE runs ADD COLUMN consumer_generation')
                db.execute("INSERT INTO runs VALUES (?,datetime('now'),2,2)", (self.sid,))
            self.assertEqual(orca.inspect(self.home, self.item)[1].runtime, 2)
            with db:
                db.execute('UPDATE runs SET consumer_generation=3')
            self.assertEqual(orca.inspect(self.home,self.item)[1].runtime,2)
            with db:
                db.execute("UPDATE runs SET consumer_generation=2,updated_at=datetime('now','-2 days')")
            self.assertTrue(orca.inspect(self.home,self.item)[1].current_account_turn)

    def prepare_flow(self, crossed=False):
        self.limit_profile()
        from nx.storage import fingerprint
        self.service.set_preferences(dict(task_continuation=True,resume_message='继续工作'))
        self.flow = self.service.resumer
        self.home = self.paths.home
        self.native = patch('nx.core.selection_source', return_value='system')
        self.native.start()
        self.addCleanup(self.native.stop)
        with closing(sqlite3.connect(self.home/'state_5.sqlite')) as db,db:
            db.execute('CREATE TABLE threads (id,source,originator,archived)')
            db.execute("INSERT INTO threads VALUES (?,'vscode','orca_desktop',0)",(self.item['thread_id'],))
        self.hist = self.home/'thread_history_1.sqlite'
        self.item.update(failure_kind='usage_limit',started_at=time.time()-10,completed_at=time.time())
        self.error = dict(codexErrorInfo='usageLimitExceeded')
        with database(self.hist) as db:
            db.execute("INSERT INTO thread_turns VALUES (?,?,1,?,?,?,?)",
                       (self.item['thread_id'],self.item['turn_id'],'inProgress' if crossed else 'failed',
                        json.dumps(self.error),self.item['started_at'],None if crossed else self.item['completed_at']))
        self.watch = UsageLimitWatcher(self.home,self.flow.store)
        self.assertTrue(self.watch.prime())
        if not crossed:
            self.flow.note_limit_events([self.item],A,True)
            self.assertEqual(self.flow.rows()[0]['state'],'queued')
        before = fingerprint(self.paths.auth)
        self.runner('-To',B)
        self.flow.committed(A,B,'auto-limit',before,fingerprint(self.paths.auth),self.flow.rows(),False)
        if not crossed:
            self.lease['runtimeFence']=3
            self.owner['processStartTimeMs']=int(time.time()*1000)+100
            self.save_lease()

    def test_withdrawn_after_idempotent_recovery(self):
        from nx.continuation import Continuation
        self.prepare_flow()
        self.limit_journal()
        self.receipt['receipt']['delivery']='admitted_queued'
        calls=[]
        def lost(*args):
            if args[1]!='send':
                return self.command(*args)
            calls.append(args)
            if len(calls)==1:
                self.assertTrue(self.service.desktop_gate.locked())
                exc=ScopeUnavailable()
                exc.request_id='req'
                raise exc
            self.assertFalse(self.service.desktop_gate.locked())
            self.assertEqual(args,(*calls[0],'--retry-request','req'))
            return self.receipt
        self.client.run.side_effect=lost
        self.flow.tick()
        flow=Continuation(self.service)
        flow.tick()
        self.assertEqual(len(calls),2)
        self.assertEqual(flow.rows()[0]['note'],'排队中')
        self.assertEqual(flow.summary()['done'],0)
        with closing(sqlite3.connect(self.domain)) as db,db:
            db.execute("INSERT INTO journal_queue_cards VALUES (?,'ep','withdrawn','op')",(self.sid,))
        flow.tick()
        item=flow.details()[0]['items'][0]
        self.assertEqual(item['note'],'已撤回')
        self.assertTrue(item['can_ack'])
        self.assertIsNone(item['retry_action'])
        self.assertEqual(len(calls),2)

    def test_no_request_timeout_releases_gate(self):
        self.prepare_flow()
        self.limit_journal()
        self.client.run.side_effect=lambda *args: (_ for _ in ()).throw(
            subprocess.TimeoutExpired('fixture',8)) if args[1]=='send' else self.command(*args)
        self.flow.tick()
        self.assertFalse(self.service.desktop_gate.locked())
        self.assertTrue(self.flow.rows()[0]['unresolved'])
        self.flow.tick()
        self.assertEqual(self.sends(),1)

    def limit_journal(self, native=False, busy=False):
        with closing(sqlite3.connect(self.domain)) as db, db:
            for field in ('kind','owner_fence','provider_turn_id','lifecycle_state','payload_json'):
                db.execute('ALTER TABLE journal_items ADD COLUMN '+field)
            db.execute("""INSERT INTO journal_items VALUES
                (?, 'ep','turn1',2,NULL,?,'turn',2,?,'completed',NULL),
                (?, 'ep','status1',3,NULL,0,'status',2,NULL,NULL,?)""",
                (self.sid, busy, self.item['turn_id'], self.sid, json.dumps(dict(
                    turnScope=dict(turnItemId='turn1'), body=dict(failure=dict(
                        kind='usageLimitReached', usageLimit=dict(resetsAt=int((time.time()+3600)*1000))))))))
            self.finish_schema(db)
        self.client.profile_settings.return_value = dict(nativeChatAutoContinueAfterUsageLimit=native,
            nativeChatAutoContinueAfterUsageLimitDefaultedOn=True)

    def finish_schema(self, db):
        db.executescript("""
            ALTER TABLE journal_items ADD COLUMN root DEFAULT 1;
            ALTER TABLE journal_items ADD COLUMN hidden DEFAULT 0;
            ALTER TABLE journal_items ADD COLUMN unverified_end DEFAULT 0;
        """)

    def late_limit(self, native=False, busy=False):
        self.old_limit(journal=False)
        self.prepare_flow(True)
        switch = self.flow.store.data['switches'][-1]
        start = switch['switch_at'] + 10
        self.item.update(started_at=start, completed_at=start+5)
        with closing(sqlite3.connect(self.hist)) as db, db:
            db.execute("UPDATE thread_turns SET status='failed',started_at=?,completed_at=?", (start, start+5))
        self.limit_journal(native,busy)
        self.flow.note_limit_events([self.item], B, True)

    def same_second_limit(self, fresh):
        self.old_limit(journal=False)
        self.prepare_flow(True)
        switch = self.flow.store.data['switches'][-1]
        start = int(switch['switch_at'])
        if fresh:
            self.owner['processStartTimeMs'] = switch['commit_fence'] + 100
            self.save_lease()
        self.item.update(started_at=start, completed_at=start)
        with closing(sqlite3.connect(self.hist)) as db, db:
            db.execute("UPDATE thread_turns SET status='failed',started_at=?,completed_at=?", (start, start))
        self.limit_journal()
        self.flow.note_limit_events([self.item], B, True, active_since=switch['switch_at'])
        row, = self.flow.rows()
        if fresh:
            self.assertEqual(row['state'], 'queued', row['note'])
            self.assertFalse(row.get('crossed'))
            self.assertIsNone(row.get('target'))
        else:
            self.assertEqual((row['state'], row.get('reason')), ('blocked', 'orca_credentials_unconfirmed'),
                             row['note'])
            self.assertFalse(row.get('crossed'))
            self.assertIsNone(row.get('target'))
        self.assertEqual(self.sends(), 0)

    def test_same_second_fresh_owner(self):
        self.same_second_limit(True)

    def test_same_second_prior_owner(self):
        self.same_second_limit(False)

    def test_switch_gap_does_not_retire_origin(self):
        from nx.storage import fingerprint
        self.prepare_flow(True)
        with closing(sqlite3.connect(self.hist)) as db, db:
            db.execute("UPDATE thread_turns SET status='failed',completed_at=?", (self.item['completed_at'],))
        self.owner['processStartTimeMs'] = int(time.time()*1000)+100
        self.save_lease()
        self.item['started_at'] = time.time()+1
        with closing(sqlite3.connect(self.hist)) as db, db:
            db.execute("UPDATE thread_turns SET started_at=?", (self.item['started_at'],))
        self.flow.note_limit_events([self.item], B, True)
        before = fingerprint(self.paths.auth)
        with self.service.desktop_gate:
            self.runner('-To', A)
            self.flow.relay_due()
            self.assertEqual(self.flow.rows()[0]['state'], 'queued')
            self.flow.committed(B,A,'auto',before,fingerprint(self.paths.auth),[],False)
        self.assertEqual(self.flow.rows()[0]['target'], A)

    def test_late_limit_settles_then_sends_once(self):
        self.late_limit(busy=True)
        self.flow.tick()
        row = self.flow.rows()[0]
        self.assertIn('仍有工作', row['note'])
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute('UPDATE journal_items SET live_work=0')
        self.flow._change(row, wake_at=0)
        self.flow.relay_due()
        self.assertTrue(self.flow.rows()[0]['crossed'])
        def retire(*args):
            if args[1] == 'send':
                self.lease['runtimeFence'] += 1
                self.owner['processStartTimeMs'] = int(time.time()*1000)+100
                self.save_lease()
            return self.command(*args)
        self.client.run.side_effect = retire
        for _ in range(3):
            self.flow.tick()
        self.assertEqual(self.sends(), 1)
        self.assertEqual(self.flow.rows()[0]['state'], 'done')

    def test_native_timer_then_new_submission_never_sends(self):
        self.late_limit(native=True)
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("UPDATE journal_items SET payload_json=json_set(payload_json,"
                       "'$.body.failure.usageLimit.resetsAt',?) WHERE kind='status'", (int(time.time()*1000)+90000,))
        self.flow.tick()
        row = self.flow.rows()[0]
        self.assertIn('重置时间未到', row['note'])
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("""INSERT INTO journal_submission_attempts(session_id,epoch,dispatch_fence,codex_thread_id,codex_turn_id,current,dispatch_state,ordinal,message_id,item_id) VALUES
                (?, 'ep', 3, ?, ?, 1, 'accepted', 2, 'native', 'user2')""",
                (self.sid, self.item['thread_id'], self.turn))
        self.flow._change(row, wake_at=0)
        self.flow.tick()
        self.assertEqual(self.flow.rows()[0]['state'], 'blocked')
        self.assertEqual(self.sends(), 0)

    def cancel_native(self, offset=0):
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("""UPDATE agent_session_records SET record_json=json_set(record_json,
              '$.usageLimitContinueCancel',json_object('turnItemId','turn1','resetsAt',
              (SELECT json_extract(payload_json,'$.body.failure.usageLimit.resetsAt')
              FROM journal_items WHERE kind='status')+?))""", (offset,))

    def test_exact_cancel_requires_manual_retry(self):
        self.late_limit(native=True)
        self.lease['runtimeFence'] = 40
        self.save_lease()
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute('UPDATE journal_submission_attempts SET dispatch_fence=40')
            db.execute('UPDATE journal_items SET owner_fence=40')
        def replace_owner(*args):
            if args[1] == 'send':
                self.lease['runtimeFence'] = 42
                self.owner['processStartTimeMs'] = int(time.time()*1000)+100
                self.save_lease()
            return self.command(*args)
        self.client.run.side_effect = replace_owner
        self.cancel_native()
        self.flow.tick()
        row = self.flow.rows()[0]
        self.assertIn('已取消', row['note'])
        self.assertEqual(self.sends(), 0)
        self.assertTrue(self.flow.retry_task(row['revision'], row['thread_id'])['ok'])
        self.flow.tick()
        self.flow.tick()
        self.assertEqual(self.sends(), 1)
        self.assertEqual(self.flow.rows()[0]['state'], 'done')

    def test_cancel_wrong_deadline_cannot_take_over(self):
        self.late_limit(native=True)
        self.cancel_native(1)
        self.flow.tick()
        row = self.flow.rows()[0]
        self.assertIn('无法排除', row['note'])
        self.assertFalse(self.flow.retry_task(row['revision'], row['thread_id'])['ok'])
        self.assertEqual(self.sends(), 0)

    def test_native_rescheduled_before_retry_dispatch(self):
        self.late_limit(native=True)
        self.cancel_native()
        self.flow.tick()
        row = self.flow.rows()[0]
        self.assertTrue(self.flow.retry_task(row['revision'], row['thread_id'])['ok'])
        self.cancel_native(1)
        self.flow.tick()
        self.assertEqual(self.sends(), 0)

    def test_native_unknown_after_deadline_does_not_send(self):
        self.late_limit(native=True)
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("""UPDATE journal_items SET payload_json=json_set(payload_json,
                '$.body.failure.usageLimit.resetsAt',1) WHERE kind='status'""")
        self.flow.tick()
        row = self.flow.rows()[0]
        self.assertIn('限额记录', row['note'])
        self.flow._change(row, wake_at=0, recheck_until=1)
        self.flow.tick()
        self.assertEqual(self.flow.rows()[0]['state'], 'blocked')
        self.assertEqual(self.sends(), 0)

    def test_end_not_verified_is_temporary(self):
        self.late_limit()
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute('UPDATE journal_items SET unverified_end=1')
        self.flow.tick()
        row = self.flow.rows()[0]
        self.assertEqual(row['state'], 'queued')
        self.assertIn('尚未确认回合结束', row['note'])
        self.assertEqual(self.sends(), 0)

    def test_queue_card_is_not_idle_or_a_user_message(self):
        self.late_limit()
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("INSERT INTO journal_queue_cards(session_id,epoch,state) VALUES (?, 'ep', 'queued')", (self.sid,))
        self.flow.tick()
        self.assertIn('队列消息', self.flow.rows()[0]['note'])
        self.assertEqual(self.sends(), 0)

    def test_owner_older_than_two_switches_is_unverified(self):
        self.late_limit()
        self.flow._change(self.flow.rows()[0], prior_commit_fence=self.owner['processStartTimeMs'] + 1)
        self.flow.tick()
        self.assertIn('未确认 Orca 进程', self.flow.rows()[0]['note'])
        self.assertEqual(self.sends(), 0)

    def test_late_limit_wrong_fence_rejected(self):
        self.late_limit()
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("UPDATE journal_items SET owner_fence=1 WHERE kind='status'")
        self.flow.tick()
        self.assertIn('限额记录', self.flow.rows()[0]['note'])
        self.assertEqual(self.sends(), 0)

    def test_late_limit_lost_receipt_never_replayed(self):
        self.late_limit()
        def lost(*args):
            if args[1] == 'send':
                error = orca.ScopeUnavailable('fixture')
                error.request_id = 'lost'
                raise error
            return self.command(*args)
        self.client.run.side_effect = lost
        self.flow.tick()
        self.flow.tick()
        self.assertTrue(self.flow.rows()[0]['unresolved'])
        self.assertEqual(self.sends(), 1)

    def test_concurrent_input_during_show_prevents_send(self):
        self.late_limit()
        def concurrent(*args):
            if args[1] == 'show':
                with closing(sqlite3.connect(self.domain)) as db, db:
                    db.execute("""INSERT INTO journal_items(session_id,epoch,item_id,ordinal,message_role,live_work)
                                  VALUES (?,'ep','new',4,'user',0)""", (self.sid,))
            return self.command(*args)
        self.client.run.side_effect = concurrent
        self.flow.tick()
        self.assertIn('后续输入', self.flow.rows()[0]['note'])
        self.assertEqual(self.sends(), 0)

    def cross(self,delay):
        from nx.continuation import Continuation
        self.old_limit()
        self.prepare_flow(True)
        flow=self.service.resumer=Continuation(self.service)
        watcher=UsageLimitWatcher(self.home,flow.store)
        watcher.prime()
        flow.tick()
        self.assertEqual(self.sends(),0)
        self.assertFalse(flow.rows())
        switch=flow.store.data['switches'][-1]
        with closing(sqlite3.connect(self.hist)) as db,db:
            db.execute("UPDATE thread_turns SET status='failed', completed_at=?",(switch['switch_at']+delay,))
        def evict(*args):
            if args[1]=='send':
                self.lease['runtimeFence']+=1
                self.owner['processStartTimeMs']=int(time.time()*1000)+100
                self.save_lease()
            return self.command(*args)
        self.client.run.side_effect=evict
        watcher.poll(self.service._record_usage_limit_events)
        self.assertTrue(flow.rows()[0]['crossed'])
        flow.tick()
        self.assertEqual(flow.rows()[0]['state'],'sent',flow.rows()[0]['note'])
        flow.tick()
        watcher.poll(self.service._record_usage_limit_events)
        flow.tick()
        self.assertEqual(self.sends(),1)
        self.assertEqual(flow.rows()[0]['state'],'done')


for delay_ms in (0,1,64,65,66,1000,600000,1800000):
    setattr(ChatTests, f'test_cross_switch_{delay_ms}ms', lambda self,ms=delay_ms:self.cross(ms/1000))
