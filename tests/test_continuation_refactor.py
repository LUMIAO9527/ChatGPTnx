"""Focused targeted tests for the modular continuation package.

Covers:
1. Single ownership rule (structworker -> native; local_bot_home, bot_thread,
   external_bot_thread without active dispatch, ordinary_chat, background,
   desktop, CLI -> NX).
2. 15:31 mailGap133 deadlock fix (_held_notice) and all guard rejections.
3. QueuePending vs orca_live_work / orca_end_pending, _invalid_detection,
   missed_operation direct review, and bounded exponential backoff.
4. Switch-fence, late-limit report, CLI completion proof, and fail-closed
   rollback rejection.
5. continuation.json / send_once.jsonl backward compatibility, nx.continuation
   facade exports, and presenter intended target vs verified executed account.
"""
from contextlib import closing
import io
import json
import os
import sqlite3
import time
import unittest
from unittest.mock import patch
from uuid import uuid4

import test_core
import test_orca_handoff as handoff
from test_resume_flow import FlowFixture, A, B
from nx import continuation as continuation_pkg
from nx.adapters import cli, desktop, orca
from nx.adapters.orca_contract import dispatch_ownership
from nx.continuation import (
    NATIVE_ROLES,
    NOTES,
    Blocked,
    Continuation,
    Ownership,
    ReasonCode,
    SourceChanged,
    SwitchFact,
    TaskRow,
    TransitionPending,
    _before,
    _invalid_detection,
    classify_ownership,
    is_native_role,
    is_nx_orca_role,
    split_client_owned_events,
    stage_timings,
)
from nx.continuation_store import Store, stamp
from nx.storage import fingerprint

CLI_SEND = cli.send_once


def advance(flow, delta=5):
    with patch('time.time', return_value=time.time() + delta), \
            patch('time.monotonic', return_value=time.monotonic() + delta):
        flow.tick()


def follow_switches(case, sources):
    accounts = [A, B] + [f'fixture{i}@example.com' for i in range(len(sources))]
    case.accounts.write(accounts)
    for i, source in enumerate(sources):
        origin, target = accounts[i + 1:i + 3]
        case.paths.snapshot(target).write_bytes(test_core.auth(target))
        before = fingerprint(case.paths.auth)
        time.sleep(0.015)
        began = time.time()
        time.sleep(0.015)
        case.runner('-To', target)
        case.flow.committed(
            origin, target, source, before, fingerprint(case.paths.auth),
            [], False, switch_started_at=began,
        )


class OrcaFlowBase(handoff.Handoff):
    def configure_role(self, role_name, *, active_dispatch=False, background=False, asleep=False):
        with closing(sqlite3.connect(self.orch)) as db, db:
            db.execute("DELETE FROM dispatch_contexts")
            db.execute("DELETE FROM bot_conversation_acts_for")
            if active_dispatch or role_name == 'structworker':
                db.execute("INSERT INTO dispatch_contexts VALUES (?,NULL,'dispatched',NULL,NULL)", (self.sid,))
            if role_name in ('local_bot_home', 'bot_thread', 'external_bot_thread'):
                db.execute("INSERT INTO bot_conversation_acts_for VALUES (?)", (self.sid,))
        with closing(sqlite3.connect(self.profile)) as db, db:
            bot = dict(id='bot', hostId='local', chatSessionId=self.sid)
            if role_name == 'local_bot_home':
                link = dict(sessionId=self.sid, bot=dict(kind='bot-chat', botId='bot'))
                folder = dict(id='folder', isSleeping=asleep, externalConversations=[link])
                db.execute("UPDATE profile_state_documents SET payload=? WHERE domain='bots'", (json.dumps([bot]),))
                db.execute("UPDATE profile_state_documents SET payload=? WHERE domain='folderWorkspaces'",
                           (json.dumps([folder]),))
                self.place.update(isBot=True, botId='bot')
            elif role_name == 'bot_thread':
                link = dict(sessionId=self.sid, bot=dict(kind='bot-chat', botId='bot'))
                folder = dict(id='folder', isSleeping=asleep, externalConversations=[link])
                db.execute("UPDATE profile_state_documents SET payload='[]' WHERE domain='bots'")
                db.execute("UPDATE profile_state_documents SET payload=? WHERE domain='folderWorkspaces'",
                           (json.dumps([folder]),))
                self.place.update(isBot=True, botId='bot')
            elif role_name == 'external_bot_thread':
                link = dict(sessionId=self.sid, bot=dict(kind='connector-chat', botId='bot'))
                folder = dict(id='folder', isSleeping=asleep, externalConversations=[link])
                db.execute("UPDATE profile_state_documents SET payload='[]' WHERE domain='bots'")
                db.execute("UPDATE profile_state_documents SET payload=? WHERE domain='folderWorkspaces'",
                           (json.dumps([folder]),))
                self.place.update(isBot=True, botId='bot')
            else:
                folder = dict(id='folder', isSleeping=asleep)
                db.execute("UPDATE profile_state_documents SET payload='[]' WHERE domain='bots'")
                db.execute("UPDATE profile_state_documents SET payload=? WHERE domain='folderWorkspaces'",
                           (json.dumps([folder]),))
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("UPDATE agent_session_records SET record_json=json_set(record_json,"
                       "'$.location.workspaceId','folder')")
            if background:
                db.execute("DELETE FROM agent_session_tabs WHERE session_id=?", (self.sid,))
                db.execute("INSERT INTO agent_session_background VALUES (?)", (self.sid,))
                self.place['background'] = True
        self.client.run.side_effect = lambda *a: (
            dict(chats=[dict(id=self.sid, home=True, closed=False)]) if a[0] == 'bot' else self.respond(*a)
        )


class TestOwnership(OrcaFlowBase):
    def test_single_ownership_matrix(self):
        self.assertEqual(NATIVE_ROLES, ('structworker',))
        self.assertTrue(is_native_role('structworker'))
        self.assertFalse(is_native_role('external_bot_thread'))
        self.assertFalse(is_native_role('local_bot_home'))
        self.assertFalse(is_native_role('bot_thread'))
        self.assertFalse(is_native_role('ordinary_chat'))

        self.assertEqual(classify_ownership('orca', 'structworker').ownership, Ownership.ORCA_NATIVE)
        for role_name in ('local_bot_home', 'bot_thread', 'external_bot_thread', 'ordinary_chat'):
            self.assertTrue(is_nx_orca_role(role_name))
            self.assertEqual(classify_ownership('orca', role_name).ownership, Ownership.NX)
        self.assertEqual(classify_ownership('desktop').ownership, Ownership.NX)
        self.assertEqual(classify_ownership('cli').ownership, Ownership.NX)
        for unknown_role in ('unknown', None, 'unexpected_role'):
            decision = classify_ownership('orca', unknown_role)
            self.assertEqual(decision.ownership, Ownership.UNKNOWN)
            self.assertTrue(decision.is_unknown)
            self.assertFalse(decision.is_native)
            self.assertEqual(decision.reason, ReasonCode.ORCA_DISPATCH_UNKNOWN.value)

    def test_nx_resumes_all_non_managed_orca_roles_and_background(self):
        for role_name, background in (
            ('ordinary_chat', False),
            ('ordinary_chat', True),
            ('local_bot_home', False),
            ('bot_thread', False),
            ('external_bot_thread', False),
        ):
            with self.subTest(role=role_name, background=background):
                self.tearDown()
                self.doCleanups()
                self.setUp()
                self.setup_chain(
                    {**handoff.OFF, handoff.NATIVE: True},
                    before_poll=lambda r=role_name, bg=background: self.configure_role(r, background=bg),
                )
                self.target()
                self.assertEqual(self.flow.rows()[0]['orca_role'], role_name)
                self.done()

    def test_structworker_stays_native_even_with_external_connector_link(self):
        self.setup_chain(
            {**handoff.OFF, handoff.NATIVE: True},
            before_poll=lambda: self.configure_role('external_bot_thread', active_dispatch=True),
        )
        self.target()
        row, = self.flow.rows()
        self.assertEqual((row['orca_role'], row['state']), ('structworker', 'delegated'))
        self.flow.tick()
        self.assertEqual(self.sends(), 0)

    def test_unknown_dispatch_status_fails_closed(self):
        def inject_unknown():
            with closing(sqlite3.connect(self.orch)) as db, db:
                db.execute("INSERT INTO dispatch_contexts VALUES (?,NULL,'future_state',NULL,NULL)", (self.sid,))
        self.setup_chain({**handoff.OFF, handoff.NATIVE: True}, before_poll=inject_unknown)
        self.flow.tick()
        row, = self.flow.rows()
        self.assertEqual((row['state'], row['reason']), ('blocked', 'orca_dispatch_unknown'))
        self.assertEqual(self.sends(), 0)

    def test_core_client_owned_events_uses_single_classifier(self):
        event = {'thread_id': self.item['thread_id'], 'turn_id': self.item['turn_id'],
                 'failure_kind': 'usage_limit'}
        with closing(sqlite3.connect(self.paths.home / 'state_5.sqlite')) as db, db:
            db.execute('CREATE TABLE IF NOT EXISTS threads (id, name, title, source, thread_source, agent_path, '
                       'rollout_path, originator, cwd, archived)')
            db.execute('INSERT INTO threads VALUES (?,?,?,?,?,?,?,?,?,0)',
                       (event['thread_id'], 't', 't', 'vscode', 'user', None, None, 'orca_desktop', 'C:\\w'))
        # System account mode leaves all events in nx_events.
        owned, unknown, rest = split_client_owned_events(
            self.paths.home, [event],
            has_takeover=lambda: False,
            get_selection_source=lambda: 'system',
        )
        self.assertEqual((owned, unknown, rest), ([], [], [event]))
        # External management (takeover or selection_source=='managed') must STILL
        # strictly follow the single ownership rule by role/dispatch status.
        for managed_kwargs in (
            dict(has_takeover=lambda: True, get_selection_source=lambda: 'system'),
            dict(has_takeover=lambda: False, get_selection_source=lambda: 'managed'),
        ):
            for nx_role in ('ordinary_chat', 'local_bot_home', 'bot_thread', 'external_bot_thread'):
                o, u, r = split_client_owned_events(
                    self.paths.home, [event],
                    resolve_role=lambda _e, role_name=nx_role: role_name,
                    **managed_kwargs,
                )
                self.assertEqual((o, u, r), ([], [], [event]), nx_role)
            o, u, r = split_client_owned_events(
                self.paths.home, [event],
                resolve_role=lambda _e: 'structworker',
                **managed_kwargs,
            )
            self.assertEqual((o, u, r), ([event], [], []))
            o, u, r = split_client_owned_events(
                self.paths.home, [event],
                resolve_role=lambda _e: 'unknown',
                **managed_kwargs,
            )
            self.assertEqual((o, u, r), ([], [event], []))

        # Default resolver reads real Orca SQLite DBs: inactive -> NX, managed -> owned,
        # unknown/unreadable -> unknown (fail-closed).
        with patch('nx.relay_scope.OrcaProfiles', return_value=self.client):
            o, u, r = split_client_owned_events(
                self.paths.home, [event],
                has_takeover=lambda: False,
                get_selection_source=lambda: 'managed',
            )
            self.assertEqual((o, u, r), ([], [], [event]))
            with closing(sqlite3.connect(self.orch)) as db, db:
                db.execute("INSERT INTO dispatch_contexts VALUES (?,NULL,'dispatched',NULL,NULL)", (self.sid,))
            o, u, r = split_client_owned_events(
                self.paths.home, [event],
                has_takeover=lambda: False,
                get_selection_source=lambda: 'managed',
            )
            self.assertEqual((o, u, r), ([event], [], []))
            with closing(sqlite3.connect(self.orch)) as db, db:
                db.execute("UPDATE dispatch_contexts SET status='future_state'")
            o, u, r = split_client_owned_events(
                self.paths.home, [event],
                has_takeover=lambda: False,
                get_selection_source=lambda: 'managed',
            )
            self.assertEqual((o, u, r), ([], [event], []))

    def test_model_failure_dispatch_db_read_error_fails_closed(self):
        # Finding 1: dispatch DB read errors on model failures must NOT fall back to NX,
        # even when list/show carry no worker flags.
        self.item['failure_kind'] = 'model_not_supported'
        self.orch.unlink()
        with self.assertRaisesRegex(orca.Excluded, '^orca_dispatch_unknown$'):
            orca.inspect(self.home, self.item)
        self.assertEqual(self.resume(), ('skipped', 'orca_dispatch_unknown'))
        self.assertEqual(self.sends(), 0)
        # Corrupt orchestration.db must also fail closed.
        self.orch.write_bytes(b'not-a-sqlite-db')
        with self.assertRaisesRegex(orca.Excluded, '^orca_dispatch_unknown$'):
            orca.inspect(self.home, self.item)
        self.assertEqual(self.resume(), ('skipped', 'orca_dispatch_unknown'))
        self.assertEqual(self.sends(), 0)

    def test_background_model_failure_allowed_for_nx_and_guarded_by_ownership(self):
        # Finding 4: unopened background session model failures follow the same
        # ownership & safety checks as foreground sessions.
        self.limit_profile()
        self.item['failure_kind'] = 'model_not_supported'
        for role_name in ('ordinary_chat', 'local_bot_home', 'bot_thread', 'external_bot_thread'):
            with self.subTest(role=role_name):
                self.tearDown()
                self.doCleanups()
                self.setUp()
                self.limit_profile()
                self.profile = self.paths.root / 'profiles' / 'test' / 'profile-state.db'
                self.item['failure_kind'] = 'model_not_supported'
                self.configure_role(role_name, background=True)
                self.client.run.side_effect = lambda *a: (
                    dict(chats=[dict(id=self.sid, home=True, closed=False)]) if a[0] == 'bot' else self.command(*a)
                )
                self.assertEqual(self.resume(), ('done', 'orca_chat_resumed'))
                self.assertEqual(self.sends(), 1)
        # Managed structworker in background still stays native.
        self.tearDown()
        self.doCleanups()
        self.setUp()
        self.limit_profile()
        self.profile = self.paths.root / 'profiles' / 'test' / 'profile-state.db'
        self.item['failure_kind'] = 'model_not_supported'
        self.configure_role('structworker', background=True)
        self.client.run.side_effect = lambda *a: (
            dict(chats=[dict(id=self.sid, home=True, closed=False)]) if a[0] == 'bot' else self.command(*a)
        )
        self.assertEqual(self.resume(), orca.SKIP)
        self.assertEqual(self.sends(), 0)
        # CLI/DB background disagreement still fails closed.
        self.tearDown()
        self.doCleanups()
        self.setUp()
        self.limit_profile()
        self.profile = self.paths.root / 'profiles' / 'test' / 'profile-state.db'
        self.item['failure_kind'] = 'model_not_supported'
        self.place['background'] = True
        self.assertEqual(self.resume(), ('skipped', 'orca_ambiguous_place'))
        self.assertEqual(self.sends(), 0)

    def test_post_reservation_recheck_aborts_model_failure_on_ownership_change(self):
        # Finding 2: post-reservation Orca ownership recheck runs for non-quota
        # (model_not_supported) continuations and cleanly aborts the ledger claim.
        for kind, expected_reason in (('managed', 'owned_by_orca_native'), ('unknown', 'orca_dispatch_unknown')):
            with self.subTest(kind=kind):
                self.tearDown()
                self.doCleanups()
                self.setUp()
                self.limit_profile()
                self.service.set_preferences(dict(task_continuation=True, resume_message='继续工作'))
                self.refresh()
                self.flow = self.service.resumer
                now = int(time.time())
                self.item.update(
                    failure_kind='model_not_supported',
                    started_at=now - 10,
                    completed_at=now,
                )
                with closing(sqlite3.connect(self.home / 'state_5.sqlite')) as db, db:
                    db.execute('CREATE TABLE threads(id,source,originator,archived)')
                    db.execute("INSERT INTO threads VALUES (?,'vscode','orca_desktop',0)",
                               (self.item['thread_id'],))
                hist = self.home / 'thread_history_1.sqlite'
                with handoff.base.database(hist) as db:
                    db.execute(
                        "INSERT INTO thread_turns VALUES (?,?,1,'failed',?,?,?)",
                        (self.item['thread_id'], self.item['turn_id'],
                         json.dumps(self.error), now - 10, now),
                    )
                self.owner['processStartTimeMs'] = int(time.time() * 1000) + 500
                self.save_lease()
                mutated = []
                with patch.object(orca, 'latest_turn', handoff.turns.latest_turn):
                    self.flow.note_limit_events([self.item], A, True)
                    before = fingerprint(self.paths.auth)
                    self.runner('-To', B)
                    self.flow.committed(
                        A, B, 'auto-limit', before, fingerprint(self.paths.auth),
                        self.flow.rows(), False,
                    )
                    self.owner['processStartTimeMs'] = int(time.time() * 1000) + 500
                    self.save_lease()
                    original = self.flow.store.append

                    def mutate_after_claim(row, **kw):
                        accepted = original(row, **kw)
                        if not kw:
                            mutated.append(kind)
                            if kind == 'managed':
                                with closing(sqlite3.connect(self.orch)) as db, db:
                                    db.execute(
                                        "INSERT INTO dispatch_contexts VALUES (?,NULL,'dispatched',NULL,NULL)",
                                        (self.sid,),
                                    )
                            else:
                                self.orch.unlink()
                        return accepted

                    with patch.object(self.flow.store, 'append', side_effect=mutate_after_claim):
                        self.flow.tick()
                self.assertEqual(mutated, [kind])
                row, = self.flow.rows()
                self.assertEqual((row['state'], row['reason'], row.get('claim'), row['chain'], self.sends()),
                                 ('blocked', expected_reason, None, [], 0))
                self.assertFalse(self.flow.store.consumed(row))

    def test_system_account_failure_keeps_nx_role_blocked_and_retryable_not_delegated(self):
        # Confirmed NX roles must never be delegated as owned_by_orca_native when
        # Orca leaves system-account mode; they stay blocked and retryable.
        self.setup_chain(
            {**handoff.OFF, handoff.NATIVE: True},
            before_poll=lambda: self.configure_role('local_bot_home'),
        )
        self.target()
        base_run = self.client.run.side_effect

        def flip_auto(*args):
            if args[1] == 'show':
                self.settings_doc({**handoff.OFF, handoff.NATIVE: True, handoff.AUTO: True})
            return base_run(*args)

        self.client.run.side_effect = flip_auto
        self.flow.tick()
        row, = self.flow.rows()
        self.assertEqual((row['state'], row['reason'], row['orca_role'], self.sends()),
                         ('blocked', 'external_managed', 'local_bot_home', 0))
        # Also verify shared-servers and managed host selection map to non-native blockers.
        self.client.run.side_effect = base_run
        self.settings_doc({**handoff.OFF, handoff.NATIVE: True, 'experimentalSharedCodexServers': True})
        with self.assertRaisesRegex(orca.Excluded, '^system_credential_shared$'):
            orca.inspect(self.home, dict(row, thread_id=row['history_id']), evict=True)
        self.settings_doc({**handoff.OFF, handoff.NATIVE: True})
        self.client.run.side_effect = lambda *a: (
            dict(activeAccountIdsByRuntime=dict(host='managed')) if a[0] == 'account' else base_run(*a)
        )
        with self.assertRaisesRegex(orca.Excluded, '^external_managed$'):
            orca.inspect(self.home, dict(row, thread_id=row['history_id']), evict=True)
        # Restoring system account allows NX to retry and complete the continuation.
        self.client.run.side_effect = base_run
        self.restart()
        item = self.retry_item()
        self.assertEqual(item['retry_action'], 'retry', item['note'])
        self.assertTrue(self.bridge.retry_resume_task(item['revision'], item['thread_id'])['ok'])
        self.done()

    def test_quota_source_unknown_ownership_fails_closed(self):
        # Unknown dispatch ownership must fail closed with orca_dispatch_unknown on
        # quota sources too (missing/corrupt orchestration.db or unknown role).
        self.old_limit()
        self.owner['processStartTimeMs'] = int(time.time() * 1000) + 500
        self.save_lease()
        self.orch.unlink()
        with self.assertRaisesRegex(orca.Excluded, '^orca_dispatch_unknown$'):
            orca.inspect(self.home, self.item, source=True)
        self.orch.write_bytes(b'not-a-sqlite-db')
        with self.assertRaisesRegex(orca.Excluded, '^orca_dispatch_unknown$'):
            orca.inspect(self.home, self.item, source=True)
        # Valid orchestration.db + valid settings, but unreadable profile role docs -> unknown fails closed.
        self.orch.unlink()
        with closing(sqlite3.connect(self.orch)) as db, db:
            db.execute("CREATE TABLE dispatch_contexts(assignee_orca_session_id, status, completed_at)")
            db.execute("CREATE TABLE bot_conversation_acts_for(session_id)")
        with closing(sqlite3.connect(self.paths.root / 'profiles' / 'test' / 'profile-state.db')) as db, db:
            db.execute("DELETE FROM profile_state_documents WHERE domain='bots'")
        with self.assertRaisesRegex(orca.Excluded, '^orca_dispatch_unknown$'):
            orca.inspect(self.home, self.item, source=True)


class TestMailGapDeadlock(OrcaFlowBase):
    def prepare_mail_card(self, role_name='local_bot_home', *, manual=False, change=None):
        def before_poll():
            self.configure_role(role_name)
            now_ms = int(time.time() * 1000)
            card = dict(
                queuedAt=dict(epoch='ep', sequence=35861),
                unattended=True,
                deliveryMode='queue',
                optionsAgent='codex',
                holdReason=None,
                returnedReason=None,
                returnedRejection=None,
                consumedAs=None,
            )
            with closing(sqlite3.connect(self.domain)) as db, db:
                db.executescript("""
                  ALTER TABLE journal_items ADD COLUMN sequence;
                  UPDATE journal_items SET sequence=35860 WHERE kind='status';
                  ALTER TABLE journal_queue_cards ADD COLUMN payload_json;
                  ALTER TABLE journal_queue_cards ADD COLUMN revision;
                  ALTER TABLE agent_session_command_receipts ADD COLUMN method;
                  ALTER TABLE agent_session_command_receipts ADD COLUMN accepted_at;
                """)
                db.execute("INSERT INTO journal_queue_cards VALUES (?, 'ep','waiting','notice',?,1)",
                           (self.sid, json.dumps(card)))
                db.execute(
                    "INSERT INTO agent_session_command_receipts VALUES (?, 'notice',?,'accepted','agentSession.send',?)",
                    (self.sid, 'trusted-local:orchestration:session:' + self.sid, now_ms - 10),
                )
                if change:
                    db.execute(change)
        self.setup_chain({**handoff.OFF, handoff.NATIVE: True}, manual=manual, before_poll=before_poll)

    def run_to_settle(self, expected_sends):
        for _ in range(3):
            self.flow.tick()
        self.restart()
        self.flow.tick()
        row, = self.flow.rows()
        self.assertEqual(self.sends(), expected_sends, row['note'])
        if expected_sends:
            self.assertEqual(row['state'], 'done')

    def test_mail_gap_resumes_home_bot_external_project_and_manual(self):
        for role_name, manual in (
            ('local_bot_home', False),
            ('local_bot_home', True),
            ('bot_thread', False),
            ('external_bot_thread', False),
            ('ordinary_chat', False),
        ):
            with self.subTest(role=role_name, manual=manual):
                self.tearDown()
                self.doCleanups()
                self.setUp()
                self.prepare_mail_card(role_name, manual=manual)
                self.run_to_settle(1)

    def test_mail_gap_keeps_structworker_native(self):
        self.prepare_mail_card('structworker')
        self.run_to_settle(0)
        self.assertEqual(self.flow.rows()[0]['state'], 'delegated')

    def test_mail_gap_keeps_cancelled_native_blocked(self):
        self.prepare_mail_card('local_bot_home')
        self.cancel_native()
        self.run_to_settle(0)
        self.assertEqual(self.flow.rows()[0]['reason'], 'orca_cancelled')

    def test_mail_gap_recheck_aborts_if_card_withdrawn(self):
        self.prepare_mail_card('local_bot_home')
        real = orca.recheck_limit

        def withdraw(*args):
            with closing(sqlite3.connect(self.domain)) as db, db:
                db.execute("UPDATE journal_queue_cards SET state='withdrawn'")
            return real(*args)

        with patch.object(orca, 'recheck_limit', withdraw):
            self.run_to_settle(0)
        self.assertEqual(self.flow.rows()[0]['reason'], 'orca_queue_review')

    def test_mail_gap_guards_block_all_unsafe_cards(self):
        self.prepare_mail_card('local_bot_home')
        row, = self.flow.rows()
        self.flow.inspect(row)
        pristine = self.paths.root / 'pristine.db'
        with closing(sqlite3.connect(self.domain)) as db, closing(sqlite3.connect(pristine)) as saved:
            db.backup(saved)
        for query in [
            "UPDATE journal_queue_cards SET state='paused'",
            "UPDATE journal_queue_cards SET revision=2",
            "UPDATE journal_queue_cards SET payload_json='broken'",
            "UPDATE agent_session_command_receipts SET caller_key='unknown'",
            "UPDATE agent_session_command_receipts SET status='rejected'",
            "UPDATE agent_session_command_receipts SET accepted_at=9999999999999",
            "INSERT INTO journal_queue_cards SELECT * FROM journal_queue_cards",
            "UPDATE journal_items SET sequence=35859 WHERE kind='status'",
            "UPDATE journal_queue_cards SET payload_json=json_set(payload_json,'$.unattended',json('false'))",
            "UPDATE journal_queue_cards SET payload_json=json_set(payload_json,'$.holdReason','manual')",
            "UPDATE journal_queue_cards SET payload_json=json_set(payload_json,'$.deliveryMode','steer')",
            "UPDATE journal_queue_cards SET payload_json=json_set(payload_json,'$.queuedAt.epoch','other')",
            "UPDATE journal_chat_state SET queue_manual_stop_json='{\"event\":{\"reason\":\"user-stop\"},\"sequence\":35862}'",
            "INSERT INTO journal_items(session_id,epoch,item_id,ordinal,message_role,live_work) "
            "SELECT session_id,epoch,'extra',10,'user',0 FROM journal_queue_cards",
        ]:
            with self.subTest(query=query), closing(sqlite3.connect(self.domain)) as db, db:
                db.execute(query)
                db.commit()
                try:
                    with self.assertRaises(orca.Excluded):
                        self.flow.inspect(row)
                finally:
                    with closing(sqlite3.connect(pristine)) as saved:
                        saved.backup(db)
        self.assertEqual(self.sends(), 0)


class TestReviewAndLongPause(OrcaFlowBase):
    def sql(self, query):
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute(query)

    def set_sleep(self, asleep):
        with closing(sqlite3.connect(self.profile)) as db, db:
            db.execute(
                "UPDATE profile_state_documents SET payload=json_set(payload,'$[0].isSleeping',?) "
                "WHERE domain='folderWorkspaces'",
                (int(asleep),),
            )

    def init_sleeping(self, *, asleep=True, managed=False, native=False, manual=False):
        def prepare():
            self.configure_role('structworker' if managed else 'local_bot_home', asleep=asleep)

        def install(*args):
            time.sleep(0.015)
            self.runner(*args)

        with patch.object(self.service, 'runner', install):
            self.setup_chain({**handoff.OFF, handoff.NATIVE: native}, manual=manual, before_poll=prepare)
        self.assertEqual(self.accounts.current(), B)

    def add_paused_card(self):
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("INSERT INTO journal_queue_cards VALUES (?, 'ep','paused','user')", (self.sid,))

    def test_queue_pending_separated_from_live_work_and_end_pending(self):
        for obstacle in ('live', 'unverified', 'count'):
            with self.subTest(obstacle=obstacle):
                self.tearDown()
                self.doCleanups()
                self.setUp()
                self.init_sleeping(asleep=False, manual=(obstacle == 'live'))
                self.add_paused_card()
                if obstacle == 'live':
                    self.sql("UPDATE journal_items SET live_work=1 WHERE item_id='turn1'")
                    clear = "UPDATE journal_items SET live_work=0"
                elif obstacle == 'unverified':
                    self.sql("UPDATE journal_items SET unverified_end=1 WHERE item_id='user1'")
                    clear = "UPDATE journal_items SET unverified_end=0"
                else:
                    self.sql("CREATE TABLE journal_ended_turn_counts(session_id,epoch,count)")
                    self.sql("INSERT INTO journal_ended_turn_counts SELECT session_id,epoch,0 FROM journal_chat_state")
                    clear = "UPDATE journal_ended_turn_counts SET count=1"
                self.flow.tick()
                self.assertTrue(self.flow.rows()[0].get('queue_watch'))
                self.sql("UPDATE journal_queue_cards SET state='withdrawn'")
                self.restart()
                advance(self.flow, 100)
                self.assertTrue(self.flow.rows()[0].get('queue_watch'))
                self.sql(clear)
                self.restart()
                advance(self.flow, 90000)
                self.assertEqual(self.flow.rows()[0]['reason'], 'orca_queue_review')
                self.assertEqual(self.sends(), 0)

    def test_no_card_live_work_recovers_and_resumes(self):
        self.init_sleeping(asleep=False)
        self.sql("UPDATE journal_items SET live_work=1 WHERE item_id='turn1'")
        self.flow.tick()
        self.assertEqual(self.flow.rows()[0]['reason'], 'orca_live_work')
        advance(self.flow, 100)
        self.assertEqual(self.sends(), 0)
        self.sql("UPDATE journal_items SET live_work=0")
        self.restart()
        advance(self.flow, 90000)
        self.flow.tick()
        self.restart()
        advance(self.flow, 90300)
        self.assertEqual((self.sends(), self.flow.rows()[0]['state']), (1, 'done'))

    def test_invalid_detection_allows_over_24h_and_stale_old_reset_but_blocks_missing_detected_at(self):
        self.assertTrue(_invalid_detection({}))
        self.assertTrue(_invalid_detection({'detected_at': time.time() + 60}))
        self.assertFalse(_invalid_detection({'detected_at': time.time() - 100000}))

        self.init_sleeping(asleep=True)
        with self.flow.store.transaction() as data:
            next(iter(data['work'].values()))['account_reset_at'] = time.time() - 100
        advance(self.flow, 86401)
        self.assertEqual(self.sends(), 0)
        self.set_sleep(False)
        self.restart()
        advance(self.flow, 100000)
        self.flow.tick()
        self.restart()
        advance(self.flow, 100300)
        self.assertEqual((self.sends(), self.flow.rows()[0]['state']), (1, 'done'))

    def test_direct_review_bounded_exponential_backoff_and_resleep(self):
        self.init_sleeping(asleep=True)
        with patch.object(self.flow, 'inspect', wraps=self.flow.inspect) as calls:
            for t in range(5, 155):
                advance(self.flow, t)
            self.assertLessEqual(calls.call_count, 8)
            self.assertGreater(calls.call_count, 4)
        self.set_sleep(False)
        advance(self.flow, 250)
        self.assertEqual(self.sends(), 1)

    def test_card_at_reservation_aborts_and_watches_only(self):
        self.init_sleeping(asleep=False)
        original = self.flow.store.append

        def inject_card(*args, **kwargs):
            ok = original(*args, **kwargs)
            if not kwargs:
                self.add_paused_card()
            return ok

        with patch.object(self.flow.store, 'append', inject_card):
            self.flow.tick()
        self.assertEqual(self.sends(), 0)
        self.assertTrue(self.flow.rows()[0].get('queue_watch'))
        self.sql("DELETE FROM journal_queue_cards")
        self.restart()
        advance(self.flow, 90000)
        self.assertEqual((self.sends(), self.flow.rows()[0]['reason']), (0, 'orca_queue_review'))


class TestSwitchFenceAndRollback(OrcaFlowBase):
    def run_unconfirmed_source(self, role, *, legacy=False):
        def before_poll():
            self.configure_role(role)
            self.owner['processStartTimeMs'] = self.paths.auth.stat().st_mtime_ns // 1000000
            self.save_lease()

        relay = Continuation._relay

        def assert_pre_switch(flow, origin, events):
            self.assertEqual(origin, A)
            self.assertEqual(self.accounts.current(), A)
            details, = flow.details()
            self.assertEqual(details['blocked'], 0)
            item, = details['items']
            expected = 'delegated' if role == 'structworker' else 'queued'
            self.assertEqual(item['state'], expected)
            self.assertEqual(details['waiting'], int(expected == 'queued'))
            self.assertEqual(self.sends(), 0)
            if legacy:
                row, = flow.rows()
                flow._change(row, state='blocked', orca_role=None)
                events = flow.rows()
            return relay(flow, origin, events)

        with patch.object(Continuation, '_relay', autospec=True, side_effect=assert_pre_switch) as called:
            self.setup_chain({**handoff.OFF, handoff.NATIVE: True}, before_poll=before_poll)
            called.assert_called_once()
        self.target()

    def test_unconfirmed_structworker_switches_and_stays_native(self):
        self.run_unconfirmed_source('structworker')
        self.flow.tick()
        self.assertEqual((self.flow.rows()[0]['state'], self.sends()), ('delegated', 0))

    def test_unconfirmed_home_switches_and_sends_with_fresh_target_owner(self):
        self.run_unconfirmed_source('local_bot_home', legacy=True)
        self.owner['processStartTimeMs'] = self.paths.auth.stat().st_mtime_ns // 1000000 + 1
        self.save_lease()
        self.done()

    def test_recovered_home_observes_turn_after_target_owner_releases(self):
        self.run_unconfirmed_source('local_bot_home')
        self.owner['processStartTimeMs'] = self.paths.auth.stat().st_mtime_ns // 1000000 + 1
        self.save_lease()
        self.flow.tick()
        row, = self.flow.rows()
        self.assertTrue(row['require_target_owner'])
        self.assertEqual((row['state'], self.sends()), ('sent', 1))

        self.lease.update(claimStatus='released', runtimeFence=5, ownerProcess=None,
                          deathEvidence=dict(kind='exit-observed', ownerFence=4))
        self.save_lease()
        self.restart()
        self.flow.tick()
        row, = self.flow.rows()
        self.assertEqual((row['state'], row.get('linked'), self.sends()), ('done', self.turn, 1))

    def test_pending_credentials_reach_confirmed_reset_recovery(self):
        def before_poll():
            self.configure_role('local_bot_home')
            self.owner['processStartTimeMs'] = self.paths.auth.stat().st_mtime_ns // 1000000
            self.save_lease()

        query = self.query.run
        with patch.object(Continuation, 'relay_due'):
            self.setup_chain({**handoff.OFF, handoff.NATIVE: True}, before_poll=before_poll)
        row, = self.flow.rows()
        self.assertTrue(self.flow._pending_credentials(row))
        reset_at = time.time() + 601
        self.flow._change(row, account_reset_at=reset_at)

        self.query.run = query
        with patch.object(time, 'time', return_value=reset_at):
            self.refresh()
            self.flow.relay_due()
            self.wait()
        with patch.object(time, 'time', return_value=reset_at + 60):
            self.flow.relay_due()
        row, = self.flow.rows()
        self.assertEqual((row['state'], row['reason']), ('blocked', 'orca_reset_pending'))
        self.assertFalse(self.flow.waiting(row, A))
        self.assertEqual((self.accounts.current(), self.sends()), (A, 0))

    def test_unconfirmed_home_switches_but_old_owner_cannot_send(self):
        self.run_unconfirmed_source('local_bot_home')
        self.flow.tick()
        row, = self.flow.rows()
        self.assertEqual((row['state'], row['reason'], self.sends()),
                         ('blocked', 'orca_credentials_unconfirmed', 0))

    def test_unconfirmed_home_switches_but_newer_turn_cannot_send(self):
        self.run_unconfirmed_source('local_bot_home')
        self.owner['processStartTimeMs'] = self.paths.auth.stat().st_mtime_ns // 1000000 + 1
        self.save_lease()
        with closing(sqlite3.connect(self.hist)) as db, db:
            db.execute("INSERT INTO thread_turns VALUES (?,?,2,'inProgress',NULL,?,NULL)",
                       (self.item['thread_id'], self.turn, time.time()))
        self.flow.tick()
        self.assertEqual((self.flow.rows()[0]['state'], self.sends()), ('blocked', 0))

    def test_unconfirmed_home_respects_existing_send_claim(self):
        self.run_unconfirmed_source('local_bot_home')
        self.owner['processStartTimeMs'] = self.paths.auth.stat().st_mtime_ns // 1000000 + 1
        self.save_lease()
        row, = self.flow.rows()
        with self.flow.store.transaction():
            self.assertTrue(self.flow.store.append(row))
        self.flow.tick()
        self.assertEqual((self.flow.rows()[0]['state'], self.sends()), ('blocked', 0))

    def test_open_orca_record_uses_orca_message_without_desktop_navigation(self):
        self.run_unconfirmed_source('local_bot_home')
        with patch.object(desktop, 'navigate_existing_task') as navigate:
            result = self.bridge.open_resume_task(self.item['thread_id'])
        self.assertEqual(result, {'ok': False, 'error': '这是 Orca 会话，请在 Orca 中打开原会话'})
        navigate.assert_not_called()

    def test_fail_closed_when_rollback_rewrites_auth_mtime_after_old_owner(self):
        # Switch A -> B commits cleanly, then simulate failed switch to C that
        # rolls back auth.json bytes to B (newer mtime than original owner).
        self.setup_chain()
        self.target()
        now = time.time()
        self.owner['processStartTimeMs'] = int((now - 10) * 1000)
        self.save_lease()
        # Simulate rollback writing B's bytes back with newer mtime while
        # setting owner_before / commit_fence mismatch.
        os.utime(self.paths.auth, (now + 5, now + 5))
        with self.flow.store.transaction() as data:
            data['switches'][-1]['commit_fence'] = int((now - 20) * 1000)
            data['switches'][-1]['switch_at'] = data['switches'][-1]['commit_fence'] / 1000
            row = data['work'][self.item['thread_id']]
            row['commit_fence'] = data['switches'][-1]['commit_fence']
            row['switch_at'] = data['switches'][-1]['switch_at']
        self.restart()
        self.flow.tick()
        row, = self.flow.rows()
        self.assertEqual((row['state'], row['reason'], self.sends()),
                         ('blocked', 'orca_credentials_unconfirmed', 0))

    def test_fail_closed_when_rollback_rewrites_unchanged_target_bytes_for_predating_owner(self):
        # Finding 5: owner started BEFORE saved commit_fence, and auth.json is
        # rewritten AFTER saved commit_fence with unchanged target B bytes
        # (rollback edge). Both _prove_old_process and dispatch must fail closed.
        self.setup_chain()
        self.target()
        row, = self.flow.rows()
        switches = self.flow.store.data['switches']
        last = switches[-1]
        # Confirm owner strictly predates saved commit_fence and bytes match B.
        self.assertLess(self.owner['processStartTimeMs'], last['commit_fence'])
        self.assertEqual(fingerprint(self.paths.auth), row['target_auth_sha'])
        self.assertTrue(self.flow._prove_old_process(row, last, switches))
        # Simulate rollback rewriting the exact same target B bytes at a newer mtime.
        later = last['commit_fence'] / 1000 + 5
        self.paths.auth.write_bytes(self.paths.auth.read_bytes())
        os.utime(self.paths.auth, (later, later))
        self.assertEqual(fingerprint(self.paths.auth), row['target_auth_sha'])
        self.assertLess(self.owner['processStartTimeMs'], last['commit_fence'])
        self.assertFalse(self.flow._prove_old_process(row, last, switches))
        self.restart()
        self.flow.tick()
        row, = self.flow.rows()
        self.assertEqual((row['state'], row['reason'], self.sends()),
                         ('blocked', 'orca_credentials_unconfirmed', 0))

    def test_same_byte_rollback_during_orca_recheck_aborts_before_send(self):
        # Same-byte rollback occurring between _limit_switch and the final post-recheck
        # guard must abort cleanly before send_once is invoked.
        self.setup_chain()
        self.target()
        row, = self.flow.rows()
        last = self.flow.store.data['switches'][-1]
        real_recheck = orca.recheck_limit
        rolled_back = []

        def recheck_then_rollback(*args):
            result = real_recheck(*args)
            later = last['commit_fence'] / 1000 + 5
            self.paths.auth.write_bytes(self.paths.auth.read_bytes())
            os.utime(self.paths.auth, (later, later))
            rolled_back.append(True)
            return result

        with patch.object(orca, 'recheck_limit', side_effect=recheck_then_rollback):
            self.flow.tick()
        self.assertEqual(rolled_back, [True])
        self.assertEqual(fingerprint(self.paths.auth), row['target_auth_sha'])
        row, = self.flow.rows()
        self.assertEqual((row['state'], row['reason'], row.get('claim'), row['chain'], self.sends()),
                         ('blocked', 'orca_credentials_unconfirmed', None, [], 0))
        self.assertFalse(self.flow.store.consumed(row))

    def test_late_limit_row_during_switch_commit_is_not_quarantined(self):
        self.setup_chain()
        # Already validated switch; add a second late-arriving row observed inside [switch_started_at, switch_at]
        fact = self.flow.store.data['switches'][-1]
        began = fact['switch_at'] - 0.5
        fact['switch_started_at'] = began
        self.assertTrue(Continuation._late_switch_row({'detected_at': began + 0.1}, fact))
        self.assertFalse(Continuation._late_switch_row({'detected_at': began - 0.1}, fact))


class TestCliCompletionAndErrorTaxonomy(FlowFixture):
    def test_cli_verified_start_with_warnings_marks_done(self):
        self.switch()
        self.send.side_effect = CLI_SEND
        stream = io.BytesIO(
            (json.dumps({'type': 'thread.started', 'thread_id': self.thread}) + '\n'
             + json.dumps({'type': 'item.completed', 'item': {'type': 'error', 'severity': 'warning'}}) + '\n'
             + '{"type":"turn.started"}\n').encode()
        )
        with patch.object(cli.subprocess, 'Popen') as launch:
            launch.return_value.stdout = stream
            self.flow.tick()
        row, = self.flow.rows()
        self.assertEqual((row['state'], row['unresolved']), ('done', False))

    def test_cli_preflight_busy_recovers_after_followup_switch(self):
        with closing(sqlite3.connect(self.history)) as db:
            start, = db.execute('SELECT started_at FROM thread_turns').fetchone()
        with self.flow.store.transaction() as data:
            stamp(data['work'][self.thread], started_at=start, route='cli')
        with patch.object(self.flow, '_source', side_effect=TimeoutError()):
            _, valid, observed = self.flow.validate_batch(A, 'auto-limit', self.flow.rows())
        before = fingerprint(self.paths.auth)
        began = time.time()
        time.sleep(0.015)
        self.runner('-To', B)
        self.flow.committed(
            A, B, 'auto-limit', before, fingerprint(self.paths.auth),
            valid, False, source_events=observed, switch_started_at=began,
        )
        self.assertEqual(self.flow.rows()[0]['reason'], 'source_unavailable')
        follow_switches(self, ['manual'])
        self.flow = self.service.resumer = Continuation(self.service)
        advance(self.flow)
        self.flow.tick()
        self.assertEqual(self.send.call_count, 1)


class TestCompatibilityAndPresenter(OrcaFlowBase):
    def test_facade_exports_and_model_types(self):
        for symbol in ('Continuation', 'NOTES', 'NATIVE_ROLES', 'Ownership', 'ReasonCode',
                       'SwitchFact', 'TaskRow', 'Blocked', 'SourceChanged', 'TransitionPending',
                       'stage_timings', '_before', 'latest_turn'):
            self.assertTrue(hasattr(continuation_pkg, symbol), symbol)
        self.assertEqual(ReasonCode.ORCA_QUEUE_PENDING.value, 'orca_queue_pending')
        self.assertIn('orca_queue_review', NOTES)
        self.assertEqual(stage_timings({'event_at': 1.0, 'preflight_at': 1.25}), {'event_to_preflight_ms': 250})

    def test_presenter_separates_intended_target_from_verified_account(self):
        self.setup_chain()
        self.target()
        self.done()
        # Verified single-switch execution: intended_target == verified_account == B.
        group = self.flow.details()[0]
        item = group['items'][0]
        self.assertEqual(group['target'], B)
        self.assertEqual(group['intended_target'], B)
        self.assertEqual(group['verified_account'], B)
        self.assertEqual(item['intended_target'], B)
        self.assertEqual(item['verified_account'], B)
        self.assertFalse(item.get('account_unverified'))

        # If a subsequent switch started BEFORE the row's updated_at, the
        # executed account cannot be verified even though intended_target is B.
        with self.flow.store.transaction() as data:
            row = data['work'][self.item['thread_id']]
            data['switches'].append(dict(
                operation_id='later-op',
                origin=B,
                target=A,
                source='manual',
                origin_auth_sha=row['target_auth_sha'],
                target_auth_sha='other-sha',
                switch_at=row['updated_at'] - 1,
                switch_started_at=row['updated_at'] - 2,
                commit_fence=int((row['updated_at'] - 1) * 1000),
                expected_account_key='acct-a',
                balance=False,
                models=[],
                enabled=True,
            ))
        self.restart()
        group2 = self.flow.details()[0]
        item2 = group2['items'][0]
        self.assertEqual(group2['target'], B)
        self.assertEqual(group2['intended_target'], B)
        self.assertIsNone(group2['verified_account'])
        self.assertIsNone(item2['verified_account'])
        self.assertTrue(item2['account_unverified'])
        self.assertIn('账号未核实', item2['note'])

    def test_continuation_json_and_ledger_backward_compatibility(self):
        self.setup_chain()
        self.target()
        self.done()
        store = Store(self.paths.data)
        self.assertFalse(store.blocked)
        self.assertTrue((self.paths.data / 'continuation.json').is_file())
        self.assertTrue((self.paths.data / 'send_once.jsonl').is_file())
        row = TaskRow.from_dict(self.flow.rows()[0])
        self.assertEqual((row.state, row.target), ('done', B))
        fact = SwitchFact.from_dict(store.data['switches'][0])
        self.assertEqual((fact.origin, fact.target), (A, B))


def load_tests(loader, tests, pattern):
    suite = unittest.TestSuite()
    for cls in (
        TestOwnership,
        TestMailGapDeadlock,
        TestReviewAndLongPause,
        TestSwitchFenceAndRollback,
        TestCliCompletionAndErrorTaxonomy,
        TestCompatibilityAndPresenter,
    ):
        for name in loader.getTestCaseNames(cls):
            if name in cls.__dict__:
                suite.addTest(cls(name))
    return suite


if __name__ == '__main__':
    unittest.main()
