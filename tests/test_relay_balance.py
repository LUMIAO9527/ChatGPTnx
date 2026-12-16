"""Offline policy and verified switching with synthetic credentials."""
import sqlite3
import time
import unittest
from contextlib import closing
from unittest.mock import patch

import test_core
import test_relay_scopes
from nx.turns import relay_idle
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

    def test_model_switch_does_not_balance_back(self):
        from test_orca_chat_resume import event, MODEL, ModelRelay
        self.quota(A, 'plus', 100)
        self.quota(B, 'plus', 40)
        self.refresh()
        from test_orca_chat_resume import register
        self.assertTrue(self.service.auto_relay_on_usage_limit(A, [register(self.service,dict(event(), completed_at=self.now))])['accepted'])
        self.wait()
        self.assertEqual(self.accounts.current(), B)
        self.assertGreater(self.service._balance_after['desktop'], time.monotonic() + 590)
        self.stays()
        self.service._balance_after.clear()
        self.refresh()
        self.stays()
        policy = ModelRelay(self.service.state)
        self.assertFalse(policy.available(self.reads[A], [MODEL]))
        self.assertTrue(policy.available(dict(self.reads[A], plan='pro'), [MODEL]))
        self.assertTrue(policy.available(self.reads[A], [MODEL]))

    def test_global_switch_cap_and_invalid_reset(self):
        from test_orca_chat_resume import event
        from nx.quota_policy import balance_target
        policy = self.service.model_relay
        with patch('nx.quota_policy.time.time', return_value=1) as clock:
            for start in (1, 602):
                clock.return_value = start
                self.assertFalse(policy.global_capped())
                for _ in range(3):
                    policy.switched([event()])
                self.assertTrue(policy.global_capped())
            clock.return_value = 1203
            self.assertTrue(policy.global_capped())
            clock.return_value = 4203
            self.assertFalse(policy.global_capped())
        for reset in (self.now, self.now - 1, None, '123', True, 10**18):
            self.reads[B]['windows'][1]['resets_at'] = reset
            self.assertFalse(balance_target(self.reads[A], self.reads[B], self.now))

    def test_exhausted_reservation_does_not_force_a_switch(self):
        self.quota(C, 'plus', 99)
        self.refresh()
        self.service.set_relay_pick(B)
        self.quota(B, 'plus', 0)
        self.refresh()
        self.stays()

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

    def test_stale_and_superseded_turns_allow_balance(self):
        self.refresh()
        old = self.now - 30 * 86400
        with closing(sqlite3.connect(self.paths.home / 'thread_history_1.sqlite')) as db, db:
            db.execute('CREATE TABLE thread_turns (thread_id, rollout_ordinal, started_at, completed_at, status)')
            db.executemany('INSERT INTO thread_turns VALUES (?, ?, ?, ?, ?)', [
                ('orphan', 1, old, None, 'inProgress'),
                ('task', 1, old, None, 'inProgress'),
                ('task', 2, self.now - 90000.5, None, 'inProgress'),
                ('task', 3, self.now - 600, self.now - 300, 'completed'),
            ])
        self.assertTrue(relay_idle(self.paths.home))
        self.switched(B)

    def test_active_turn_recent_write_and_activity_during_preflight(self):
        self.refresh()
        with closing(sqlite3.connect(self.paths.home / 'thread_history_1.sqlite')) as db:
            db.execute('CREATE TABLE thread_turns (thread_id, rollout_ordinal, started_at, completed_at, status)')
            db.execute("INSERT INTO thread_turns VALUES ('task', 1, ?, NULL, 'inProgress')", (self.now - 90000,))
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
        rollout = self.paths.home / 'sessions' / time.strftime('%Y/%m/%d', time.localtime(self.now - 259200)) / 'rollout-task.jsonl'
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

    def test_week_only_prolite_is_paid_but_never_balanced(self):
        from nx.core import automatic_targets
        from nx.quota_policy import balance_target, paid_target
        self.quota(B, 'prolite', 55)
        target = self.reads[B]
        target['windows'] = target['windows'][1:]
        self.assertTrue(paid_target(target, self.now))
        for plan in ('plus', 'free', 'pro'):
            self.quota(A, plan, 10)
            self.assertEqual(automatic_targets(list(self.reads.values()), A, {}), [B])
            self.assertFalse(automatic_targets(list(self.reads.values()), A, {'auto_relay_excluded': [B]}))
            self.assertFalse(balance_target(self.reads[A], target, self.now))
            self.assertFalse(balance_target(target, self.reads[A], self.now))
        target['windows'][0]['used'] = 100
        self.assertFalse(paid_target(target, self.now))

    def test_preflight_reentry_and_refresh_do_not_revoke_source(self):
        from threading import Event
        from test_orca_chat_resume import event, register
        svc = self.service
        self.quota(A, 'plus', 0)
        self.refresh()
        row = register(svc, dict(event(), completed_at=self.now, failure_kind='usage_limit'))
        entered, release = Event(), Event()
        preflight = svc._preflight_target

        def barrier(*args):
            entered.set()
            release.wait(5)
            return preflight(*args)

        with patch.object(svc, '_preflight_target', barrier), patch.object(svc, 'runner', wraps=svc.runner) as run:
            self.assertTrue(svc.auto_relay_on_usage_limit(A, [row])['accepted'])
            try:
                self.assertTrue(entered.wait(3))
                time.sleep(1)
                svc.resumer.relay_due()
                svc.resumer.update_wait(A, wake_at=0, refreshed=True)
                self.assertEqual(svc.resumer.rows()[0]['revision'], row['revision'])
                self.assertIsNone(svc.get_data()['resume'])
            finally:
                release.set()
            self.wait()
            self.assertEqual(self.accounts.current(), B, svc.last_error)
            self.assertEqual(sum('-To' in c.args for c in run.call_args_list), 1)

    def test_retired_source_only_switches_on_independent_exhaustion(self):
        from test_orca_chat_resume import event, register
        svc = self.service
        self.quota(A, 'plus', 0)
        self.refresh()
        row = register(svc, dict(event(), completed_at=self.now, failure_kind='usage_limit'))
        svc.resumer.discard_origin(A)
        self.assertEqual(svc.resumer.validate_sources([row]), [])
        self.assertTrue(svc.auto_relay_on_usage_limit(A, [row])['accepted'])
        self.wait()
        self.assertEqual(self.accounts.current(), B, svc.last_error)
        self.assertFalse(svc.resumer.rows()[0].get('target'))

    def test_roster_clock_skips_paused_and_backs_off(self):
        svc = self.service
        for i in range(8):
            self.quota(f'extra{i}@example.com', 'plus', 90)
        with patch.object(svc, '_query_ready', side_effect=lambda email, current: email != B):
            self.assertTrue(svc.refresh(background=True)['accepted'])
            self.wait()
            cache = svc.state.get('cache')
            self.assertTrue(cache['updated'])
            self.assertEqual(len(cache['accounts']), 9)
            interval, due = svc._roster_schedule
            self.assertEqual(interval, 600)
            with patch('nx.core.time.monotonic', return_value=due-1):
                self.assertFalse(svc._roster_due(interval, 0))
            with patch('nx.core.time.monotonic', return_value=due):
                self.assertTrue(svc._roster_due(interval, 0))
            svc.state.change('cache', lambda old: dict(old, updated=123))
            svc._refresh(list(self.reads))
            self.assertEqual(svc.state.get('cache')['updated'], 123)
            self.query.run = lambda email, *args, **kw: dict(email=email, ok=False)
            self.assertTrue(svc.refresh(background=True)['accepted'])
            self.wait()
            self.assertEqual(svc.state.get('cache')['updated'], 123)
            self.assertGreater(svc._roster_schedule[1], time.monotonic()+60)

    def test_wait_notice_requires_verified_empty_pool_and_clears_on_recovery(self):
        from test_orca_chat_resume import event, register
        svc = self.service
        self.quota(A, 'plus', 0)
        self.quota(B, 'plus', 0)
        self.refresh()
        register(svc, dict(event(), completed_at=self.now, failure_kind='usage_limit'))
        self.assertEqual(svc.get_data()['resume']['phase'], 'waiting_account')
        self.quota(B, 'plus', 65)
        svc._refresh(B)
        self.assertIsNone(svc.get_data()['resume'])
        self.quota(B, 'plus', 0)
        self.quota(A, 'plus', 0, allowed=True)
        self.refresh()
        self.assertIsNone(svc.get_data()['resume'])

    def test_recent_pro_event_cannot_downgrade_to_plus(self):
        from test_orca_chat_resume import event, register
        self.quota(A, 'pro', 72)
        self.refresh()
        row = register(self.service, dict(event(), completed_at=self.now, failure_kind='usage_limit'))
        self.assertFalse(self.service.auto_relay_on_usage_limit(A, [row])['accepted'])
        self.assertFalse(self.service._relay_still_needed(self.reads[A], self.reads[B], False, [row]))

    def test_mixed_sources_only_bind_valid_revisions(self):
        from test_orca_chat_resume import event, register
        from nx.continuation_store import stamp
        svc = self.service
        self.quota(A, 'plus', 0)
        self.refresh()
        valid = register(svc, dict(event(), completed_at=self.now, failure_kind='usage_limit'))
        stale = dict(valid, thread_id=event()['thread_id'])
        stamp(stale, state='queued')
        with svc.resumer.store.transaction() as data:
            data['work'][stale['thread_id']] = stale
        self.assertEqual(svc.resumer.validate_sources([stale, valid]), [valid])
        self.assertTrue(svc.auto_relay_on_usage_limit(A, [stale, valid])['accepted'])
        self.wait()
        rows = {row['thread_id']: row for row in svc.resumer.rows()}
        self.assertEqual(rows[valid['thread_id']]['target'], B)
        self.assertEqual(rows[stale['thread_id']]['state'], 'blocked')
        self.assertFalse(rows[stale['thread_id']].get('target'))

    def test_recent_pro_limit_can_precede_percentages(self):
        self.quota(A, 'pro', 72)
        self.quota(B, 'pro', 100)
        self.refresh()
        event = {'thread_id': '67cc833f-6330-5bae-a638-9232b5ddfa21',
                 'turn_id': '42d1e863-8084-556e-a03c-d7c800c7055b', 'completed_at': self.now - 900}
        self.assertFalse(self.service.auto_relay_on_usage_limit(A, [event])['accepted'])
        from test_orca_chat_resume import register
        event.update(completed_at=self.now, failure_kind='usage_limit')
        event = register(self.service,event)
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
