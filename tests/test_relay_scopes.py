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
from nx.relay_scope import (SELF_MANAGING_NOTICE, OrcaProfiles, SelfManaging, TerminalProfiles,
                            choose, native_continuation)
from nx.storage import atomic_bytes, identity


class RelayScopeTests(test_core.Fixture):
    def terminal_fixture(self):
        directory = self.paths.root / 'terminals'
        for profile, email in zip(('first', 'second'), self.accounts.all()):
            atomic_bytes(directory / 'profiles' / profile / 'auth.json', test_core.auth(email))
        atomic_bytes(directory / 'active-profile', b'first\n')
        return TerminalProfiles(directory, self.paths.auth)

    def orca_fixture(self, auto=False, name='orca'):
        root = self.paths.root / name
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
              patch.object(OrcaProfiles, 'available', return_value=False),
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
        self.service.set_preferences({'auto_relay': True})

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
        with self.assertRaises(SelfManaging) as raised:
            connector.read()
        self.assertNotIn('Orca', str(raised.exception))
        self.assertEqual(calls, [])

    def test_native_continuation_needs_an_orca_managed_account(self):
        auto, _, calls = self.orca_fixture(auto=True, name='orca-auto')
        self.assertTrue(native_continuation(auto))
        self.assertEqual(calls, [])
        manual, selected, _ = self.orca_fixture()
        for selector, expected in (('first', True), ('system', False), (None, False)):
            with self.subTest(selector=selector):
                selected[0] = selector
                self.assertIs(native_continuation(manual), expected)
        with patch.object(auto, 'profile_settings', return_value={
                'automaticAccountSwitching': True, 'nativeChatAutoContinueAfterUsageLimit': False}):
            self.assertFalse(native_continuation(auto))

    def test_self_managed_external_tool_is_reported_generically_and_cleared(self):
        connector, _, calls = self.orca_fixture(auto=True)
        self.service.set_preferences({'auto_relay': True})
        with (patch('nx.core.OrcaProfiles', return_value=connector),
              patch.object(self.query, 'run') as probe):
            self.service.poll_terminal_relays()
            notice = self.service.get_data()['terminal_relay']
            probe.assert_not_called()
        self.assertEqual(notice, {'notice': SELF_MANAGING_NOTICE})
        self.assertNotIn('Orca', notice['notice'])
        self.assertNotIn('orca', notice['notice'].lower())
        self.assertEqual([call[1] for call in calls], [])
        quiet, _, _ = self.orca_fixture(auto=False, name='orca-quiet')
        with patch('nx.core.OrcaProfiles', return_value=quiet):
            self.service.poll_terminal_relays()
        self.assertEqual(self.service.get_data()['terminal_relay'], {})

    def test_absent_external_tool_stays_silent(self):
        self.service.set_preferences({'auto_relay': True})
        with patch.object(OrcaProfiles, 'available', return_value=False):
            self.service.poll_terminal_relays()
        self.assertEqual(self.service.get_data()['terminal_relay'], {})

    def test_auto_relay_covers_the_standard_codex_home_without_configuration(self):
        self.refresh()
        cache = self.service.state.get('cache')
        next(a for a in cache['accounts'] if a['email'] == 'a@example.com')['windows'][0]['used'] = 100
        self.service.state.update(cache=cache)
        self.service.set_preferences({'auto_relay': True})
        self.assertEqual(self.service.get_data()['settings']['terminal_profiles'], '')
        with (patch.object(OrcaProfiles, 'available', return_value=False),
              patch.object(self.service, 'runner', wraps=self.runner) as desktop,
              patch.object(self.query, 'run', side_effect=lambda email, current, **k: {
                  **normalize_limits(test_core.limits(), email), 'identity_verified': True})):
            self.service.poll_terminal_relays()
            self.assertEqual(self.service.get_data()['terminal_relay'], {})
            self.assertTrue(self.service.auto_relay_if_needed()['accepted'])
            self.wait()
        desktop.assert_called()
        self.assertEqual(identity(self.paths.auth)[0], 'b@example.com')

    def test_terminal_clients_follow_the_auto_relay_switch(self):
        terminal = self.terminal_fixture()
        self.service.set_preferences({'terminal_profiles': str(terminal.root)})
        with patch.object(self.query, 'run') as probe, patch.object(self.service, 'runner') as desktop:
            self.service.poll_terminal_relays()
            probe.assert_not_called()
            desktop.assert_not_called()
        self.assertEqual(terminal.read().current.selector, 'first')

    def test_custom_terminal_directory_is_optional_and_validated(self):
        self.assertTrue(self.service.set_preferences({'auto_relay': True, 'terminal_profiles': ''})['ok'])
        missing = self.paths.root / 'absent-profiles'
        self.assertTrue(self.service.set_preferences({'terminal_profiles': str(missing)})['ok'])
        with patch.object(OrcaProfiles, 'available', return_value=False):
            self.service.poll_terminal_relays()
        self.assertEqual(self.service.get_data()['terminal_relay'], {})
        self.assertFalse(self.service.set_preferences({'terminal_profiles': 'relative-profiles'})['ok'])
        self.assertFalse(self.service.set_preferences({'terminal_profiles': str(self.paths.home)})['ok'])
        self.assertFalse(self.service.set_preferences({'orca_relay': True})['ok'])

    def test_orca_system_selection_does_not_query_or_replace_shared_credentials(self):
        connector, selected, calls = self.orca_fixture()
        selected[0] = None
        self.service.set_preferences({'auto_relay': True})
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
        self.service.set_preferences({'auto_relay': True, 'terminal_profiles': str(terminal.root)})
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
        """Every top-level client reaches one queue; hidden work never does."""
        self.service.set_preferences({'auto_relay': True})
        self.service._observe_desktop_account()
        stamp = int(time.time()) + 1
        origins = ['orca_desktop'] * 12 + ['other_codex_client', 'codex_work_desktop',
                                           'guardian_review', None]
        threads = ['user'] * (len(origins) - 2) + ['guardian_review', 'subagent']
        events = [{'thread_id': str(uuid4()), 'turn_id': str(uuid4()),
                   'started_at': stamp, 'completed_at': stamp} for _ in origins]
        with sqlite3.connect(self.paths.home / 'state_5.sqlite') as db:
            db.execute('CREATE TABLE threads (id, originator, source, thread_source, archived)')
            db.executemany('INSERT INTO threads VALUES (?, ?, ?, ?, 0)',
                           [(event['thread_id'], origin, 'vscode', thread_source)
                            for event, origin, thread_source in zip(events, origins, threads)])
        db.close()
        with patch('nx.core.native_continuation', return_value=False):
            self.service._record_usage_limit_events(events)
        queued = self.service.resumer.limit_groups()['a@example.com']['events']
        # One queue for desktop, Orca and any other top-level Codex client.
        self.assertEqual([event['turn_id'] for event in queued],
                         [event['turn_id'] for event in events[:-2]])
        # A guardian review and a row without an owner never become work here.
        self.assertEqual(len(queued), 14)
        self.assertEqual(self.service.resumer.sessions, [])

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
