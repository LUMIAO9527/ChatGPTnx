"""Offline policy and verified switching with synthetic credentials."""
import sqlite3
import time
import unittest
from contextlib import closing
from unittest.mock import patch

import test_core
import test_relay_scopes
from nx.limit_watch import relay_idle
from nx.relay_scope import OrcaProfiles, Takeover
from nx.storage import atomic_bytes

A, B, C = ('a@example.com', 'b@example.com', 'c@example.com')


class RelayBalanceTests(unittest.TestCase):
    tearDown = test_core.Fixture.tearDown
    runner = test_core.Fixture.runner
    wait = test_core.Fixture.wait
    refresh = test_core.Fixture.refresh
    terminal_fixture = test_relay_scopes.RelayScopeTests.terminal_fixture

    def setUp(self):
        test_core.Fixture.setUp(self)
        self.now = int(time.time())
        self.reads = {}
        self.quota(A, 'plus', 84)
        self.quota(B, 'plus', 100)
        self.query.run = lambda email, current, **kw: self.reads[email].copy()
        self.service.set_preferences({'auto_relay': True})

    def quota(self, email, plan, week, hours=144, five=90, allowed=None):
        if email not in self.accounts.all():
            self.accounts.append(email)
            atomic_bytes(self.paths.snapshot(email), test_core.auth(email))
        windows = [{'duration_mins': 300, 'used': 100 - five, 'resets_at': self.now + 3600},
                   {'duration_mins': 10080, 'used': 100 - week, 'resets_at': self.now + hours * 3600}]
        if plan.lower() == 'free':
            windows = [{'duration_mins': 43200, 'used': 0, 'resets_at': self.now + 86400}]
        self.reads[email] = dict(email=email, plan=plan, windows=windows, ok=True,
                                 identity_verified=True, fetched_at=self.now, allowed=allowed)

    def switched(self, expected):
        result = self.service.auto_relay_if_needed()
        self.assertTrue(result.get('accepted'), result)
        self.wait()
        self.assertEqual(self.accounts.current(), expected, self.service.last_error)

    def stays(self):
        with patch.object(self.service, '_switch') as switch:
            result = self.service.auto_relay_if_needed()
            switch.assert_not_called()
            self.assertFalse(result.get('accepted'))
            return result['reason']

    def test_free_exit_and_expired_pick(self):
        self.quota(A, 'FrEe', 100)
        self.quota(C, 'PRO', 40)
        self.refresh()
        self.service.set_relay_pick(B)
        self.quota(B, 'Free', 100)
        self.refresh()
        data = self.service.get_data()
        self.assertEqual(data['relay_order'], [C])
        self.assertEqual((data['relay_email'], data['auto_relay_email']), (C, C))
        self.assertFalse(self.service.set_relay_pick(B)['ok'])
        self.switched(C)
        self.assertIsNone(self.service.get_data()['relay_email'])

    def test_free_needs_both_paid_windows_and_respects_exclusion(self):
        self.quota(A, 'free', 100)
        for options in ({'five': 0}, {'allowed': False}):
            self.quota(B, 'plus', 100, **options)
            self.refresh()
            self.stays()
        self.quota(B, 'pro', 100)
        self.refresh()
        cache = self.service.state.get('cache')
        next(a for a in cache['accounts'] if a['email'] == B)['retry_at'] = self.now + 60
        self.service.state.update(cache=cache)
        self.stays()
        self.reads[B]['windows'].pop()
        self.refresh()
        self.stays()
        self.quota(B, 'plus', 100)
        self.refresh()
        self.service.set_auto_relay_account(B, False)
        self.stays()
        self.service.set_auto_relay_account(B, True)
        self.switched(B)

    def test_plus_boundary_and_success_cooldown_only_for_balance(self):
        self.quota(A, 'Plus', 85)
        self.refresh()
        self.stays()
        self.quota(A, 'Plus', 84)
        self.quota(B, 'plus', 100, five=20)
        self.refresh()
        self.switched(B)
        self.quota(B, 'plus', 60)
        self.refresh()
        self.assertEqual(self.stays(), 'cooldown')
        self.quota(B, 'plus', 0)
        self.refresh()
        self.switched(A)

    def test_pro_boundary_and_no_plus_preemption(self):
        self.quota(A, 'Pro', 91)
        self.quota(B, 'PRO', 100)
        self.quota(C, 'plus', 100, five=100)
        self.refresh()
        self.stays()
        self.quota(A, 'Pro', 90)
        self.refresh()
        self.switched(B)

    def test_recovered_pro_does_not_preempt_plus(self):
        self.quota(A, 'plus', 10)
        self.quota(B, 'pro', 100)
        self.refresh()
        self.stays()

    def test_fast_reset_daily_rate_and_five_hour_reserve(self):
        for hours, week, five in [(12, 60, 90), (48, 60, 90), (144, 60, 19)]:
            self.quota(A, 'plus', week, hours)
            self.quota(B, 'plus', 100, 167, five)
            self.refresh()
            self.stays()

    def test_active_turn_recent_write_and_activity_during_preflight(self):
        self.refresh()
        with closing(sqlite3.connect(self.paths.home / 'thread_history_1.sqlite')) as db:
            db.execute('CREATE TABLE thread_turns (started_at, completed_at, status)')
            db.execute("INSERT INTO thread_turns VALUES (?, NULL, 'inProgress')", (self.now - 900,))
            db.commit()
            self.assertEqual(self.stays(), 'active')
            db.execute("UPDATE thread_turns SET status='completed', completed_at=?", (self.now,))
            db.commit()
            self.assertEqual(self.stays(), 'active')
            db.execute('DELETE FROM thread_turns')
            db.commit()
        self.assertTrue(relay_idle(self.paths.home))
        with patch('nx.core.relay_idle', side_effect=[True, False]), patch.object(self.service, 'runner') as runner:
            self.service.auto_relay_if_needed()
            self.wait()
            runner.assert_not_called()
        rollout = self.paths.home / 'sessions' / time.strftime('%Y/%m/%d') / 'rollout-task.jsonl'
        atomic_bytes(rollout, b'{}')
        self.assertFalse(relay_idle(self.paths.home))

    def test_external_owner_and_disabled_never_probe(self):
        self.refresh()
        with patch('nx.core.takeover', return_value=Takeover('external_managed', 'busy')):
            self.assertEqual(self.stays(), 'external_managed')
        self.service.set_preferences({'auto_relay': False})
        self.assertEqual(self.stays(), 'disabled_or_busy')

    def test_pro_requires_exhaustion_and_prefers_even_a_tight_pro(self):
        self.quota(A, 'pro', 72)
        self.quota(B, 'plus', 100)
        self.refresh()
        self.stays()
        self.quota(C, 'pro', 3, five=1)
        self.quota(A, 'pro', 72, five=0)
        self.refresh()
        self.service.set_relay_pick(B)
        self.switched(C)
        self.quota(C, 'pro', 0)
        self.refresh()
        self.switched(B)

    def test_pro_unrelated_window_and_recovery_do_not_downgrade(self):
        self.quota(A, 'pro', 72)
        self.quota(B, 'plus', 0)
        self.refresh()
        self.assertEqual(self.service.set_relay_pick(B)['mode'], 'waiting')
        self.quota(B, 'plus', 100)
        self.reads[A]['windows'].append({'duration_mins': 43200, 'used': 100,
                                         'resets_at': self.now + 86400})
        self.refresh()
        self.stays()
        self.assertFalse(self.service.relay_when_recovered()['accepted'])
        self.quota(A, 'pro', 0)
        self.refresh()
        self.assertTrue(self.service.relay_when_recovered()['accepted'])
        self.wait()
        self.assertEqual(self.accounts.current(), B)

    def test_recent_pro_limit_can_precede_percentages(self):
        self.quota(A, 'pro', 72)
        self.refresh()
        event = {'thread_id': '67cc833f-6330-5bae-a638-9232b5ddfa21',
                 'turn_id': '42d1e863-8084-556e-a03c-d7c800c7055b', 'completed_at': self.now - 900}
        self.assertFalse(self.service.auto_relay_on_usage_limit(A, [event])['accepted'])
        event['completed_at'] = self.now
        self.assertTrue(self.service.auto_relay_on_usage_limit(A, [event])['accepted'])
        self.wait()
        self.assertEqual(self.accounts.current(), B)

    def test_preflight_downgrade_falls_back_only_to_eligible_peer(self):
        self.quota(A, 'pro', 72)
        self.quota(B, 'pro', 100)
        self.quota(C, 'pro', 95)
        self.refresh()
        self.quota(B, 'plus', 100)
        self.switched(C)

    def test_preflight_rechecks_gap_and_rejects_free(self):
        for plan in ('plus', 'free'):
            self.quota(B, 'plus', 100)
            self.refresh()
            self.quota(B, plan, 90)
            self.service.auto_relay_retry_after = 0
            with patch.object(self.service, 'runner') as runner:
                self.assertTrue(self.service.auto_relay_if_needed()['accepted'])
                self.wait()
                runner.assert_not_called()

    def test_independent_terminal_balance_waits_for_idle(self):
        terminal = self.terminal_fixture()
        self.service.set_preferences({'terminal_profiles': str(terminal.root)})
        self.refresh()
        with patch.object(OrcaProfiles, 'available', return_value=False):
            with patch('nx.core.relay_idle', return_value=False):
                self.service.poll_terminal_relays()
                self.wait()
                self.assertEqual(terminal.read().current.email, A)
            self.service.poll_terminal_relays()
            self.wait()
        self.assertEqual(terminal.read().current.email, B)
        self.assertEqual(self.accounts.current(), A)

    def test_free_preflight_falls_past_a_newly_downgraded_target(self):
        self.quota(A, 'Free', 100)
        self.quota(B, 'plus', 95)
        self.quota(C, 'plus', 40)
        self.refresh()
        self.quota(B, 'free', 100)
        self.switched(C)
        self.assertNotIn(B, self.service.get_data()['relay_order'])

    def test_independent_terminal_free_exit(self):
        terminal = self.terminal_fixture()
        self.service.set_preferences({'terminal_profiles': str(terminal.root)})
        self.quota(A, 'Free', 100)
        self.refresh()
        with patch.object(OrcaProfiles, 'available', return_value=False):
            self.service.poll_terminal_relays()
            self.wait()
        self.assertEqual(terminal.read().current.email, B)
        self.assertEqual(self.accounts.current(), A)
