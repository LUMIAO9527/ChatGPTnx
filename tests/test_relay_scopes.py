"""Relay across clients with synthetic identities, profiles and quota reads."""
import json
import sqlite3
import threading
import time
import unittest
from unittest.mock import patch
from uuid import uuid4

import test_core
from nx.quota import normalize_limits
from nx.relay_scope import OrcaProfiles, ScopeUnavailable, TerminalProfiles, choose
from nx.storage import atomic_bytes


class RelayScopeTests(test_core.Fixture):
    def terminal_fixture(self):
        directory = self.paths.root / 'terminals'
        for profile, email in zip(('first', 'second'), self.accounts.all()):
            atomic_bytes(directory / 'profiles' / profile / 'auth.json', test_core.auth(email))
        atomic_bytes(directory / 'active-profile', b'first\n')
        return TerminalProfiles(directory, self.paths.auth)

    def orca_fixture(self, auto=False):
        root = self.paths.root / 'orca'
        atomic_bytes(root / 'orca-profile-index.json', b'{"activeProfileId":"local-default"}')
        folder = root / 'profiles' / 'local-default'
        folder.mkdir(parents=True)
        with sqlite3.connect(folder / 'profile-state.db') as db:
            db.execute('CREATE TABLE profile_state_documents (domain, payload)')
            db.execute('INSERT INTO profile_state_documents VALUES (?,?)', ('settings', json.dumps({
                'automaticAccountSwitching': auto, 'nativeChatAutoContinueAfterUsageLimit': True})))
        db.close()
        connector = OrcaProfiles(root, 'fixture')
        selected = ['first']
        calls = []

        def command(*args):
            calls.append(args)
            if args[1] == 'select':
                selected[0] = args[-1]
            return {'activeAccountIdsByRuntime': {'host': selected[0]}, 'accounts': [
                {'id': selector, 'email': email, 'workspaceAccountId': 'fixture-' + email,
                 'managedHomeRuntime': 'host'}
                for selector, email in zip(('first', 'second'), self.accounts.all())]}

        connector._command = command
        return connector, selected, calls

    def test_terminal_selects_independent_login_while_desktop_is_active(self):
        terminal = self.terminal_fixture()
        before = self.paths.auth.read_bytes()
        original_profile = terminal.root / 'profiles' / 'first' / 'auth.json'
        self.service.set_preferences({'auto_relay': True, 'terminal_profiles': str(terminal.root)})

        def query(email, current, **kwargs):
            result = normalize_limits(test_core.limits(), email)
            result['identity_verified'] = True
            if email == 'a@example.com':
                result['windows'][0]['used'] = 100
            return result

        with (patch.object(self.service, 'runner') as desktop,
              patch('nx.desktop.chatgpt_running', return_value=True),
              patch.object(self.query, 'run', side_effect=query)):
            self.refresh()
            self.service.poll_terminal_relays()
            self.wait()
            self.service.poll_terminal_relays()
            self.wait()
            desktop.assert_not_called()
        self.assertEqual(terminal.read().current.selector, 'second')
        self.assertEqual(original_profile.read_bytes(), before)
        self.assertEqual(self.paths.auth.read_bytes(), before)
        self.assertEqual(self.service.resumer.sessions, [])

    def test_orca_selects_once_and_verifies_the_active_host_account(self):
        connector, selected, calls = self.orca_fixture()
        self.service.set_preferences({'orca_relay': True})

        def query(email, current, **kwargs):
            result = normalize_limits(test_core.limits(), email)
            result['identity_verified'] = True
            if email == 'a@example.com':
                result['windows'][0]['used'] = 100
            return result

        with (patch.object(self.service, 'runner') as desktop,
              patch('nx.desktop.chatgpt_running', return_value=False),
              patch('nx.core.OrcaProfiles', return_value=connector),
              patch.object(self.query, 'run', side_effect=query)):
            self.refresh()
            for _ in range(3):
                self.service.poll_terminal_relays()
                self.wait()
            desktop.assert_not_called()
        self.assertEqual(selected, ['second'])
        self.assertEqual([call for call in calls if call[1] == 'select'],
                         [('account', 'select', '--agent', 'codex', '--account', 'second')])
        self.assertEqual(self.accounts.current(), 'a@example.com')

    def test_native_orca_switcher_keeps_selection_ownership(self):
        connector, _, calls = self.orca_fixture(auto=True)
        with self.assertRaisesRegex(ScopeUnavailable, 'Orca 正在自行选号'):
            connector.read()
        self.assertEqual(calls, [])

    def test_orca_system_selection_does_not_query_or_replace_shared_credentials(self):
        connector, selected, calls = self.orca_fixture()
        selected[0] = None
        self.service.set_preferences({'orca_relay': True})
        with (patch('nx.core.OrcaProfiles', return_value=connector),
              patch.object(self.query, 'run') as probe,
              patch.object(self.service, 'runner') as desktop):
            self.service.poll_terminal_relays()
            probe.assert_not_called()
            desktop.assert_not_called()
        self.assertEqual([call[1] for call in calls], ['list'])

    def test_two_terminal_clients_can_relay_without_cancelling_each_other(self):
        terminal = self.terminal_fixture()
        connector, selected, _ = self.orca_fixture()
        self.service.set_preferences({'terminal_profiles': str(terminal.root), 'orca_relay': True})
        started, release = threading.Event(), threading.Event()

        def query(email, current, **kwargs):
            result = normalize_limits(test_core.limits(), email)
            result['identity_verified'] = True
            if email == 'a@example.com':
                started.set()
                release.wait(5)
                result['windows'][0]['used'] = 100
            return result

        self.refresh()
        cache = self.service.state.get('cache')
        next(a for a in cache['accounts'] if a['email'] == 'a@example.com')['windows'][0]['used'] = 100
        self.service.state.update(cache=cache)
        with (patch('nx.core.OrcaProfiles', return_value=connector),
              patch.object(self.query, 'run', side_effect=query)):
            try:
                self.service.poll_terminal_relays()
                self.assertTrue(started.wait(2))
                self.assertFalse(self.service._cancel_event.is_set())
            finally:
                release.set()
            self.wait()
            self.service.poll_terminal_relays()
            self.wait()
        self.assertEqual(terminal.read().current.selector, 'second')
        self.assertEqual(selected, ['second'])
        self.assertEqual(self.accounts.current(), 'a@example.com')

    def test_external_selection_changed_before_commit(self):
        connector, selected, calls = self.orca_fixture()
        original = connector.read()
        selected[0] = 'second'
        self.assertFalse(choose(connector, original, original.accounts[1]))
        self.assertEqual([call for call in calls if call[1] == 'select'], [])

    def test_shared_failures_and_saved_queue_follow_client_provenance(self):
        self.service.set_preferences({'auto_relay': True})
        self.service._observe_desktop_account()
        stamp = int(time.time()) + 1
        origins = ['orca_desktop'] * 12 + ['other_codex_client', 'codex_work_desktop']
        events = [{'thread_id': str(uuid4()), 'turn_id': str(uuid4()),
                   'started_at': stamp, 'completed_at': stamp} for _ in origins]
        with sqlite3.connect(self.paths.home / 'state_5.sqlite') as db:
            db.execute('CREATE TABLE threads (id, originator, source)')
            db.executemany('INSERT INTO threads VALUES (?, ?, ?)',
                           [(event['thread_id'], origin, 'vscode') for event, origin in zip(events, origins)])
        db.close()
        self.service.resumer.pending.extend({**event, 'origin': 'a@example.com',
            'auto_enabled': True, 'next_try': 0} for event in events[:-1])
        self.service._record_usage_limit_events(events)
        queued = self.service.resumer.limit_groups()['a@example.com']['events']
        self.assertEqual([event['turn_id'] for event in queued], [events[-1]['turn_id']])

    def test_late_desktop_error_cannot_join_new_account_queue(self):
        self.service.set_preferences({'auto_relay': True})
        self.service._observe_desktop_account()
        event = {'thread_id': str(uuid4()), 'turn_id': str(uuid4()),
                 'started_at': int(time.time()) - 10, 'completed_at': int(time.time())}
        with sqlite3.connect(self.paths.home / 'state_5.sqlite') as db:
            db.execute('CREATE TABLE threads (id, originator)')
            db.execute('INSERT INTO threads VALUES (?, ?)', (event['thread_id'], 'Codex Desktop'))
        db.close()
        atomic_bytes(self.paths.auth, test_core.auth('b@example.com'))
        self.service._record_usage_limit_events([event])
        self.assertEqual(self.service.resumer.limit_groups(), {})


if __name__ == '__main__':
    unittest.main()
