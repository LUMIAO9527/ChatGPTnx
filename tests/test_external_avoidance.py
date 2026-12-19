"""Automatic relay stands aside from a client that already owns the credential.

Synthetic accounts, quota caches and command results only: no real switch, no
online quota request, no Orca call and no credential write.
"""
import sqlite3
import time
import unittest
from contextlib import closing
from subprocess import CompletedProcess
from unittest.mock import Mock, patch
from uuid import uuid4

import test_core
from nx.relay_scope import (SELF_MANAGING_NOTICE, SHARED_SERVERS_NOTICE, OrcaProfiles,
                            Takeover, takeover)


class AvoidanceTests(test_core.Fixture):
    event = staticmethod(lambda **extra: {'thread_id': str(uuid4()), 'turn_id': str(uuid4()),
                                          'created_at': int(time.time()) - 5, **extra})

    def exhaust_current(self, window=0):
        cache = self.service.state.get('cache')
        current = next(a for a in cache['accounts'] if a['email'] == 'a@example.com')
        current['windows'][window]['used'] = 100
        current['fetched_at'] = int(time.time())
        self.service.state.update(cache=cache)
        return current

    def traces(self):
        return [(item['state'], item['note']) for session in self.service.resumer.details()
                for item in session['items']]

    def orca(self, selected=None, **settings):
        client = OrcaProfiles(self.paths.root, 'fixture')
        client._profile_settings = Mock(return_value=('fixture', {
            'automaticAccountSwitching': False,
            'experimentalSharedCodexServers': False,
            'nativeChatAutoContinueAfterUsageLimit': True,
            **settings,
        }))
        client._command = Mock(return_value={
            'activeAccountIdsByRuntime': {'host': selected},
            'accounts': [{'id': 'managed', 'email': 'a@example.com',
                          'workspaceAccountId': 'fixture', 'managedHomeRuntime': 'host'}],
        })
        return client

    def test_self_managing_client_is_recorded_once_and_never_switched(self):
        self.refresh()
        self.service.set_preferences({'auto_relay': True})
        self.exhaust_current()
        events = [self.event(), self.event()]
        client = self.orca(automaticAccountSwitching=True)
        with patch('nx.core.takeover', side_effect=lambda: takeover(client)), \
             patch.object(self.service, '_switch') as switch, \
             patch.object(self.service, '_refresh') as refresh:
            result = self.service.auto_relay_on_usage_limit('a@example.com', events)
            self.assertEqual(result, {'ok': True, 'accepted': False, 'reason': 'external_managed'})
            switch.assert_not_called()
            refresh.assert_not_called()  # no online quota request on the avoid path
            # A repeated poll of the same turns adds nothing.
            self.service.auto_relay_on_usage_limit('a@example.com', events)
        self.assertEqual(sorted(self.traces()), [('blocked', '由外部工具管理')] * 2)
        self.assertEqual(self.accounts.current(), 'a@example.com')
        self.assertEqual(self.service.get_data()['terminal_relay']['notice'], SELF_MANAGING_NOTICE)

    def test_shared_servers_is_a_hint_that_never_hard_switches(self):
        self.refresh()
        self.service.set_preferences({'auto_relay': True})
        self.exhaust_current()
        client = self.orca(experimentalSharedCodexServers=True)
        with patch('nx.core.takeover', side_effect=lambda: takeover(client)), \
             patch.object(self.service, '_switch') as switch, \
             patch.object(self.service, '_refresh') as refresh:
            result = self.service.auto_relay_on_usage_limit('a@example.com', [self.event()])
            self.assertEqual(result['reason'], 'system_credential_shared')
            switch.assert_not_called()
            refresh.assert_not_called()
        data = self.service.get_data()
        self.assertEqual(data['terminal_relay']['notice'], SHARED_SERVERS_NOTICE)
        self.assertEqual(data['settings']['auto_relay'], True)
        self.assertEqual(self.traces(), [('blocked', '系统凭据由其他工具管理')])

    def test_manual_switch_is_never_blocked_by_external_ownership(self):
        self.refresh()
        taken = Takeover('external_managed', SELF_MANAGING_NOTICE)
        with patch('nx.core.takeover', return_value=taken), \
             patch('nx.desktop.chatgpt_running', return_value=True):
            self.assertTrue(self.service.switch('b@example.com')['accepted'])
            self.wait()
        self.assertEqual(self.accounts.current(), 'b@example.com')
        # The switch itself is ordinary work; nothing was recorded as avoided.
        self.assertEqual([session['source'] for session in self.service.resumer.store.data['switches']], ['manual'])
        self.assertEqual([(item['state'], item['note']) for session in self.service.resumer.details()
                          for item in session['items']], [])

    def test_same_account_reset_recovery_still_continues_tasks(self):
        self.refresh()
        self.service.set_preferences({'auto_relay': True, 'task_continuation': True})
        event = self.event(failure_kind="usage_limit",refreshed=True, account_reset_at=int(time.time()) - 1)
        with patch.object(self.service.resumer, '_source', return_value='desktop'):
            self.service.resumer.note_limit_events([event], 'a@example.com', True)
        self.assertEqual(len(self.service.resumer.rows()), 1)
        cache = self.service.state.get('cache')
        current = next(a for a in cache['accounts'] if a['email'] == 'a@example.com')
        current['windows'][0]['used'] = 0
        current['fetched_at'] = int(time.time())
        self.service.state.update(cache=cache)
        taken = Takeover('external_managed', SELF_MANAGING_NOTICE)
        with patch('nx.core.takeover', return_value=taken), \
             patch.object(self.service, '_switch') as switch:
            result = self.service.auto_relay_on_usage_limit('a@example.com', [event])
            self.assertTrue(result.get('recovered_current'))
            switch.assert_not_called()
        sessions = [s for s in self.service.resumer.rows() if s.get('source') == 'reset']
        self.assertEqual(len(sessions), 1)
        self.assertEqual(sessions[0]['target'], 'a@example.com')

    def indexed_limit_event(self, originator='orca_desktop', source='vscode'):
        self.service._observe_desktop_account()
        stamp = int(time.time()) + 1
        event = {'thread_id': str(uuid4()), 'turn_id': str(uuid4()),
                 'failure_kind':'usage_limit', 'started_at': stamp, 'completed_at': stamp}
        with closing(sqlite3.connect(self.paths.home / 'state_5.sqlite')) as db, db:
            db.execute('CREATE TABLE IF NOT EXISTS threads (id, name, title, source, thread_source, agent_path, '
                       'rollout_path, originator, cwd, archived)')
            db.execute('INSERT INTO threads VALUES (?,?,?,?,?,?,?,?,?,0)',
                       (event['thread_id'], '任务', '任务', source, 'user', None, None,
                        originator, 'C:\\work'))
        return event

    def test_owned_native_session_is_recorded_without_driving_it(self):
        self.service.set_preferences({'auto_relay': True})
        event = self.indexed_limit_event()
        sid = str(uuid4())
        with closing(sqlite3.connect(self.paths.root / 'agent-session-domain.db')) as db, db:
            db.executescript("""
                CREATE TABLE agent_session_records(session_id, record_json);
                CREATE TABLE journal_chat_state(session_id, epoch);
                CREATE TABLE journal_submission_attempts(session_id, epoch, codex_thread_id,
                    codex_turn_id, current, dispatch_state);
            """)
            db.execute("INSERT INTO agent_session_records VALUES (?, '{}')", (sid,))
            db.execute("INSERT INTO journal_chat_state VALUES (?, 'ep')", (sid,))
            db.execute("INSERT INTO journal_submission_attempts VALUES (?, 'ep', ?, ?, 1, 'accepted')",
                       (sid, event['thread_id'], event['turn_id']))
        with closing(sqlite3.connect(self.paths.root / 'orchestration.db')) as db, db:
            db.execute("CREATE TABLE dispatch_contexts(assignee_orca_session_id, status, completed_at)")
            db.execute("INSERT INTO dispatch_contexts VALUES (?, 'dispatched', NULL)", (sid,))
        with patch('nx.relay_scope.OrcaProfiles', return_value=self.orca(selected='managed')):
            self.service._record_usage_limit_events([event])
        self.assertEqual(self.traces(), [('blocked', '由 Orca 管理')])
        self.assertFalse(self.service.resumer.has_limit_origin('a@example.com'))

    def test_unknown_dispatch_ownership_fails_closed_under_managed_selection(self):
        self.service.set_preferences({'auto_relay': True})
        event = self.indexed_limit_event()
        with patch('nx.relay_scope.OrcaProfiles', return_value=self.orca(selected='managed')):
            self.service._record_usage_limit_events([event])
        self.assertEqual(self.traces(), [('blocked', '未确认 Orca 派工结构')])
        self.assertFalse(self.service.resumer.has_limit_origin('a@example.com'))
