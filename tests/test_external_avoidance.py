"""Automatic relay stands aside from a client that already owns the credential.

Synthetic accounts, quota caches and command results only: no real switch, no
online quota request, no Orca call and no credential write.
"""
import sqlite3
import time
import unittest
from contextlib import closing
from unittest.mock import patch
from uuid import uuid4

import test_core
from nx.core import TERMINAL_SYSTEM_BUSY, SystemCredentialBusy
from nx.relay_scope import SELF_MANAGING_NOTICE, SHARED_SERVERS_NOTICE, Takeover


class AvoidanceTests(test_core.Fixture):
    event = staticmethod(lambda **extra: {'thread_id': str(uuid4()), 'turn_id': str(uuid4()),
                                          'created_at': int(time.time()) - 5, **extra})

    def exhaust_current(self):
        cache = self.service.state.get('cache')
        current = next(a for a in cache['accounts'] if a['email'] == 'a@example.com')
        current['windows'][0]['used'] = 100
        current['fetched_at'] = int(time.time())
        self.service.state.update(cache=cache)
        return current

    def traces(self):
        return [(item['state'], item['reason']) for session in self.service.resumer.sessions
                for item in session['items']]

    def test_self_managing_client_is_recorded_once_and_never_switched(self):
        self.refresh()
        self.service.set_preferences({'auto_relay': True})
        self.exhaust_current()
        events = [self.event(), self.event()]
        taken = Takeover('external_managed', SELF_MANAGING_NOTICE)
        with patch('nx.core.takeover', return_value=taken), \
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
        taken = Takeover('system_credential_shared', SHARED_SERVERS_NOTICE)
        with patch('nx.core.takeover', return_value=taken), \
             patch.object(self.service, '_switch') as switch:
            result = self.service.auto_relay_on_usage_limit('a@example.com', [self.event()])
            self.assertEqual(result['reason'], 'system_credential_shared')
            switch.assert_not_called()
        data = self.service.get_data()
        self.assertEqual(data['terminal_relay']['notice'], SHARED_SERVERS_NOTICE)
        self.assertEqual(data['settings']['auto_relay'], True)
        self.assertEqual(self.traces(), [('skipped', 'system_credential_shared')])

    def test_exit_three_records_avoidance_and_stops_the_retry_storm(self):
        self.refresh()
        self.service.set_preferences({'auto_relay': True})
        self.exhaust_current()

        def runner(*args):
            raise SystemCredentialBusy()

        self.service.runner = runner
        events = [self.event()]
        with patch('nx.core.takeover', return_value=None):
            self.assertTrue(self.service.auto_relay_on_usage_limit('a@example.com', events)['accepted'])
            self.wait()
            self.assertEqual(self.traces(), [('skipped', 'system_credential_shared')])
            self.assertEqual(len(self.service.resumer.sessions), 1)
            self.assertNotIn('switch_failed', {item['reason'] for session in self.service.resumer.sessions
                                               for item in session['items']})
            # The next automatic attempt is minutes away, not fifteen seconds.
            self.assertGreater(self.service.auto_relay_retry_after - time.monotonic(), 600)
            self.assertEqual(self.service.auto_relay_on_usage_limit('a@example.com', events)['reason'],
                             'cooldown')
            self.assertEqual(len(self.service.resumer.sessions), 1)
        self.assertEqual(self.service.get_data()['terminal_relay']['notice'], TERMINAL_SYSTEM_BUSY)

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

    def test_owned_native_session_is_recorded_without_driving_it(self):
        self.service.set_preferences({'auto_relay': True})
        self.service._observe_desktop_account()
        stamp = int(time.time()) + 1
        event = {'thread_id': str(uuid4()), 'turn_id': str(uuid4()),
                 'started_at': stamp, 'completed_at': stamp}
        with closing(sqlite3.connect(self.paths.home / 'state_5.sqlite')) as db, db:
            db.execute('CREATE TABLE threads (id, name, title, source, thread_source, agent_path, '
                       'rollout_path, originator, cwd, archived)')
            db.execute('INSERT INTO threads VALUES (?,?,?,?,?,?,?,?,?,0)',
                       (event['thread_id'], '任务', '任务', 'vscode', 'user', None, None,
                        'orca_desktop', 'C:\\work'))
        with patch('nx.core.native_continuation', return_value=True), \
             patch('nx.core.takeover', return_value=None):
            self.service._record_usage_limit_events([event])
        self.assertEqual(self.traces(), [('skipped', 'owned_by_orca_native')])
        self.assertEqual(self.service.resumer.pending, [])


if __name__ == '__main__':
    unittest.main()