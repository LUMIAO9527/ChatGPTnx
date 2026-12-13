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
        return [(item['state'], item['reason']) for session in self.service.resumer.sessions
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
        self.assertEqual(sorted(self.traces()), [('skipped', 'external_managed')] * 2)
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
        self.assertEqual(self.traces(), [('skipped', 'system_credential_shared')])

    def test_manual_switch_is_never_blocked_by_external_ownership(self):
        self.refresh()
        taken = Takeover('external_managed', SELF_MANAGING_NOTICE)
        with patch('nx.core.takeover', return_value=taken), \
             patch('nx.desktop.chatgpt_running', return_value=True):
            self.assertTrue(self.service.switch('b@example.com')['accepted'])
            self.wait()
        self.assertEqual(self.accounts.current(), 'b@example.com')
        # The switch itself is ordinary work; nothing was recorded as avoided.
        self.assertEqual([session['source'] for session in self.service.resumer.sessions], ['manual'])
        self.assertEqual([(item['state'], item['reason']) for session in self.service.resumer.sessions
                          for item in session['items']], [])

    def test_same_account_reset_recovery_still_continues_tasks(self):
        self.refresh()
        self.service.set_preferences({'auto_relay': True, 'task_continuation': True})
        event = self.event(refreshed=True, account_reset_at=int(time.time()) - 1)
        self.service.resumer.note_limit_events([event], 'a@example.com', True)
        self.assertEqual(len(self.service.resumer.pending), 1)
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
        sessions = [s for s in self.service.resumer.sessions if s.get('source') == 'auto-recovered']
        self.assertEqual(len(sessions), 1)
        self.assertEqual(sessions[0]['target'], 'a@example.com')

    def indexed_limit_event(self, originator='orca_desktop', source='vscode'):
        self.service._observe_desktop_account()
        stamp = int(time.time()) + 1
        event = {'thread_id': str(uuid4()), 'turn_id': str(uuid4()),
                 'started_at': stamp, 'completed_at': stamp}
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
        with patch('nx.relay_scope.OrcaProfiles', return_value=self.orca(selected='managed')):
            self.service._record_usage_limit_events([event])
        self.assertEqual(self.traces(), [('skipped', 'owned_by_orca_native')])
        self.assertEqual(self.service.resumer.pending, [])

    def test_orca_system_5h_limit_switches_for_an_orca_only_failure(self):
        event = self.indexed_limit_event()
        self.switch_for_system_limit([event], window=0)
        resumer = self.service.resumer
        with patch('nx.orca_resume.OrcaProfiles', return_value=OrcaProfiles(root=self.paths.root)), \
             patch('nx.cli_resume._run') as run, patch('nx.cli_resume.orca_worktrees') as worktrees:
            self.assertEqual(resumer._continue(event), ('skipped', 'orca_unavailable'))
            worktrees.assert_not_called()
            run.assert_not_called()

    def test_orca_system_weekly_limit_switches_and_only_continues_cli_and_desktop(self):
        orca_event = self.indexed_limit_event()
        cli_event = self.indexed_limit_event('codex_exec', 'exec')
        desktop_event = self.indexed_limit_event('Codex Desktop')
        self.switch_for_system_limit([orca_event, cli_event, desktop_event], window=1)
        resumer = self.service.resumer
        with patch('nx.orca_resume.OrcaProfiles', return_value=OrcaProfiles(root=self.paths.root)), \
             patch('nx.resume_flow.attempt_continuation', return_value=('done', 'native_turn_resumed')) as desktop, \
             patch('nx.cli_resume.orca_worktrees', return_value=[]) as worktrees, \
             patch('nx.cli_resume._run', return_value=CompletedProcess(
                 [], 0, stdout='{"type":"turn.completed"}\n', stderr='')) as run:
            resumer.start()
            try:
                deadline = time.monotonic() + 4
                while resumer.summary()['phase'] == 'resuming' and time.monotonic() < deadline:
                    time.sleep(.015)
            finally:
                resumer.stop.set()
                resumer.wake.set()
                resumer.worker.join(timeout=4)
            desktop.assert_called_once()
            self.assertEqual(desktop.call_args.args[2]['thread_id'], desktop_event['thread_id'])
            worktrees.assert_called_once()
            run.assert_called_once()
            self.assertEqual(run.call_args.args[0][:4],
                             ['codex', 'exec', 'resume', cli_event['thread_id']])
        session, = resumer.details()
        self.assertEqual(session['phase'], 'done')
        self.assertEqual({item['thread_id']: (item['state'], item['reason']) for item in session['items']}, {
            orca_event['thread_id']: ('skipped', 'orca_unavailable'),
            cli_event['thread_id']: ('done', 'cli_resume_started'),
            desktop_event['thread_id']: ('done', 'native_turn_resumed'),
        })
        self.assertEqual(resumer.summary()['failed'], 0)
        self.assertFalse(resumer.retry_task(session['id'], orca_event['thread_id'])['ok'])

    def switch_for_system_limit(self, events, window):
        target = 'b@example.com'
        test_core.atomic_bytes(self.paths.snapshot(target), test_core.auth(target, subject='fixture-b'))
        self.refresh()
        self.service.set_preferences({'auto_relay': True, 'task_continuation': True})
        self.exhaust_current(window)
        client = self.orca(selected='system')
        with patch('nx.relay_scope.OrcaProfiles', return_value=client), \
             patch('nx.core.takeover', side_effect=lambda: takeover(client)):
            self.service._record_usage_limit_events(events)
            queued = self.service.resumer.limit_groups()['a@example.com']['events']
            self.assertEqual({item['turn_id'] for item in queued}, {event['turn_id'] for event in events})
            self.assertTrue(self.service.auto_relay_on_usage_limit('a@example.com', queued)['accepted'])
            self.wait()
        self.assertEqual(test_core.identity(self.paths.auth)[0], target)
        self.assertLessEqual(self.service.auto_relay_retry_after, time.monotonic())


if __name__ == '__main__':
    unittest.main()
