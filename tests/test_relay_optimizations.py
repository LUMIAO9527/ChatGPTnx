"""Automatic relay: backend evidence, one same-round fallback and stage timings."""
import json
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
import test_core
from nx.quota import normalize_limits
from nx.resume_flow import ResumeCoordinator
from nx.storage import Paths, atomic_bytes

THREAD = '67cc833f-6330-5bae-a638-9232b5ddfa21'
TURN = '42d1e863-8084-556e-a03c-d7c800c7055b'
OTHER = 'ea10a953-d3a4-53b9-b010-6361794c2a22'


def payload(used=10, allowed=None, limit_reached=None, reason=None, balance=None,
            declared=None, reset_at=None):
    """A synthetic quota payload with optional backend availability evidence."""
    limits = {'limitId': 'codex', 'planType': 'plus',
              'primary': {'usedPercent': used, 'windowDurationMins': 300,
                          'resetsAt': reset_at or int(time.time()) + 7200},
              'secondary': None,
              'credits': {'hasCredits': declared, 'unlimited': False, 'balance': balance}}
    if allowed is not None:
        limits['allowed'] = allowed
    if limit_reached is not None:
        limits['limitReached'] = limit_reached
    if reason is not None:
        limits['rejectReason'] = reason
    return {'rateLimits': limits}


class VerdictQuery:
    """Per-account synthetic reads with an optional read failure."""

    def __init__(self):
        self.reads, self.errors, self.calls, self.preflights = {}, {}, [], []

    def set(self, email, **options):
        self.reads[email] = normalize_limits(payload(**options), email)

    def run(self, email, current, usage=False, subscription=False, cancel=None, preflight=False):
        self.calls.append((email, current))
        self.preflights.append(preflight)
        error = self.errors.get(email)
        if error is not None:
            return {'email': email, 'ok': False, 'err': 'fixture failure', 'error_code': error}
        result = dict(self.reads[email])
        if preflight:
            # A switch preflight reads only the primary endpoint.
            result.pop('banked_resets', None)
            result.pop('reset_details_fetched_at', None)
            result['reset_details_skipped'] = True
        return result


class RelayOptimizationTests(unittest.TestCase):
    tearDown = test_core.Fixture.tearDown
    runner = test_core.Fixture.runner
    wait = test_core.Fixture.wait
    refresh = test_core.Fixture.refresh

    def setUp(self):
        test_core.Fixture.setUp(self)
        self.accounts.append('c@example.com')
        atomic_bytes(self.paths.snapshot('c@example.com'), test_core.auth('c@example.com'))
        self.query = VerdictQuery()
        self.query.set('a@example.com', used=10)
        self.query.set('b@example.com', used=10)
        self.query.set('c@example.com', used=20)
        self.service.query = self.query
        self.service.set_preferences({'auto_relay': True})
        self.refresh()
        self.query.calls.clear()
        self.query.preflights.clear()

    def exhaust(self, email='a@example.com'):
        cache = self.service.state.get('cache')
        account = next(a for a in cache['accounts'] if a['email'] == email)
        account['windows'][0]['used'] = 100
        account['fetched_at'] = int(time.time())
        self.service.state.update(cache=cache)

    def cached(self, email):
        return next(a for a in self.service.state.get('cache')['accounts']
                    if a['email'] == email)

    def preflights(self):
        return [call[0] for call in self.query.calls]

    def reset_calls(self):
        self.query.calls.clear()
        self.query.preflights.clear()

    def test_target_refused_below_full_usage_is_never_a_candidate(self):
        self.query.set('b@example.com', used=5, allowed=False, reason='spend limit reached')
        self.refresh()
        data = self.service.get_data()
        self.assertNotIn('b@example.com', data['relay_order'])
        self.assertEqual(data['auto_relay_email'], 'c@example.com')
        self.exhaust()
        self.reset_calls()
        with patch.object(self.service, 'runner', wraps=self.runner) as runner:
            self.assertTrue(self.service.auto_relay_if_needed()['accepted'])
            self.wait()
            self.assertEqual(runner.call_args.args[-1], 'c@example.com')
        self.assertEqual(self.accounts.current(), 'c@example.com')
        self.assertEqual(self.preflights(), ['c@example.com'])

    def test_full_percentage_with_a_backend_allowance_is_not_exhaustion(self):
        for options in ({'allowed': True}, {'balance': '5.00', 'declared': True}):
            with self.subTest(options=options):
                self.query.set('a@example.com', used=100, **options)
                self.refresh()
                self.reset_calls()
                event = {'thread_id': THREAD, 'turn_id': TURN}
                with patch.object(self.service, 'runner', wraps=self.runner) as runner:
                    self.assertEqual(self.service.auto_relay_if_needed()['reason'],
                                     'not_exhausted')
                    self.assertEqual(
                        self.service.auto_relay_on_usage_limit('a@example.com', [event])['reason'],
                        'quota_available')
                    self.wait()
                    runner.assert_not_called()
                self.assertEqual(self.accounts.current(), 'a@example.com')
                self.assertNotIn('denial', self.cached('a@example.com'))

    def test_source_rejected_below_full_usage_is_recorded_not_switched(self):
        self.query.set('a@example.com', used=70, allowed=False, reason='Workspace Spend Limit')
        self.refresh()
        self.reset_calls()
        event = {'thread_id': THREAD, 'turn_id': TURN}
        with patch.object(self.service, 'runner', wraps=self.runner) as runner:
            self.assertEqual(self.service.auto_relay_if_needed()['reason'], 'source_rejected')
            self.assertEqual(
                self.service.auto_relay_on_usage_limit('a@example.com', [event])['reason'],
                'source_rejected')
            self.wait()
            runner.assert_not_called()
        self.assertEqual(self.accounts.current(), 'a@example.com')
        denial = self.cached('a@example.com')['denial']
        self.assertEqual(denial['reason'], 'workspace_spend_limit')
        self.assertIs(denial['allowed'], False)
        self.assertIs(denial['window_exhausted'], False)

    def test_transient_read_failure_with_a_limit_event_never_becomes_exhaustion(self):
        event = {'thread_id': THREAD, 'turn_id': TURN}
        for code in (429, 'network', 'timeout', 503):
            with self.subTest(code=code):
                self.service.auto_relay_retry_after = 0
                self.service._relay_refresh_after = 0
                self.query.errors['a@example.com'] = code
                self.refresh()
                self.reset_calls()
                with patch.object(self.service, 'runner', wraps=self.runner) as runner:
                    self.assertEqual(
                        self.service.auto_relay_on_usage_limit('a@example.com', [event])['reason'],
                        'confirm_quota')
                    self.assertEqual(self.service.auto_relay_if_needed()['reason'],
                                     'refreshing_candidates')
                    self.wait()
                    runner.assert_not_called()
                self.assertEqual(self.accounts.current(), 'a@example.com')
                self.assertNotIn('denial', self.cached('a@example.com'))

    def test_first_target_failing_its_own_preflight_yields_to_the_next_one(self):
        self.exhaust()
        self.query.errors['b@example.com'] = 'reauth_required'
        data = self.service.get_data()
        self.assertEqual((data['auto_relay_email'], data['relay_order'][:2]),
                         ('b@example.com', ['b@example.com', 'c@example.com']))
        self.assertEqual(self.preflights(), [])
        with patch.object(self.service, 'runner', wraps=self.runner) as runner:
            result = self.service.auto_relay_if_needed()
            self.assertTrue(result['accepted'])
            self.wait()
            self.assertEqual(runner.call_count, 1)
            self.assertEqual(runner.call_args.args[-1], 'c@example.com')
            self.assertEqual(runner.call_args.args[1], 'a@example.com')
        self.assertEqual(self.accounts.current(), 'c@example.com')
        self.assertEqual(self.preflights(), ['b@example.com', 'c@example.com'])
        self.assertTrue(all(self.query.preflights))
        self.assertEqual(self.service.last_result['target'], 'c@example.com')
        # The skipped target's re-login prompt never outlives the round.
        self.assertIsNone(self.service.state.get('reauth'))

    def test_skipped_target_leaves_no_re_login_parked_on_the_old_source(self):
        self.exhaust()
        self.query.errors['b@example.com'] = 'reauth_required'
        with patch.object(self.service, 'runner', wraps=self.runner):
            self.assertTrue(self.service.auto_relay_if_needed()['accepted'])
            self.wait()
        self.assertEqual(self.accounts.current(), 'c@example.com')
        self.assertIsNone(self.service.state.get('reauth'))
        # A re-login for b starts from the account that is current now, so
        # cancelling it can never restore the previous source.
        self.assertTrue(self.service.reauth_start('b@example.com')['accepted'])
        self.wait()
        self.assertEqual(self.service.state.get('reauth')['previous'], 'c@example.com')
        self.assertTrue(self.service.reauth_cancel()['accepted'])
        self.wait()
        self.assertEqual(self.accounts.current(), 'c@example.com')

    def test_shared_failure_stops_the_round_before_a_second_preflight(self):
        self.exhaust()
        for code in ('network', 'timeout'):
            with self.subTest(code=code):
                self.query.errors.pop('b@example.com', None)
                self.service.auto_relay_retry_after = 0
                self.service._relay_refresh_after = 0
                self.refresh()
                self.exhaust()
                self.reset_calls()
                self.query.errors['b@example.com'] = code
                with patch.object(self.service, 'runner', wraps=self.runner) as runner:
                    self.assertTrue(self.service.auto_relay_if_needed()['accepted'])
                    self.wait()
                    runner.assert_not_called()
                self.assertFalse(self.service.last_result['ok'])
                self.assertEqual(self.accounts.current(), 'a@example.com')
                self.assertEqual(self.preflights(), ['b@example.com'])

    def test_external_takeover_stops_the_round_before_a_second_preflight(self):
        self.exhaust()
        self.query.errors['b@example.com'] = 403
        decision = SimpleNamespace(reason='external_managed', notice='外部客户端正在管理账号')
        self.reset_calls()
        # The decision arrives after this round is already under way.
        with patch('nx.core.takeover', side_effect=[None, decision]), \
                patch.object(self.service, 'runner', wraps=self.runner) as runner:
            self.assertTrue(self.service.auto_relay_if_needed()['accepted'])
            self.wait()
            runner.assert_not_called()
        self.assertEqual(self.accounts.current(), 'a@example.com')
        self.assertEqual(self.preflights(), ['b@example.com'])
        self.assertEqual(self.service.get_data()['terminal_relay']['notice'], decision.notice)

    def test_only_two_candidates_are_checked_in_one_round(self):
        self.accounts.append('d@example.com')
        atomic_bytes(self.paths.snapshot('d@example.com'), test_core.auth('d@example.com'))
        self.query.set('d@example.com', used=30)
        self.refresh()
        self.exhaust()
        self.reset_calls()
        self.query.errors['b@example.com'] = 403
        self.query.errors['c@example.com'] = 403
        with patch.object(self.service, 'runner', wraps=self.runner) as runner:
            self.assertTrue(self.service.auto_relay_if_needed()['accepted'])
            self.wait()
            runner.assert_not_called()
        self.assertEqual(self.accounts.current(), 'a@example.com')
        self.assertEqual(self.preflights(), ['b@example.com', 'c@example.com'])

    def test_explicit_pick_keeps_its_single_target(self):
        self.service.set_relay_pick('b@example.com')
        self.exhaust()
        self.query.errors['b@example.com'] = 403
        self.reset_calls()
        with patch.object(self.service, 'runner', wraps=self.runner) as runner:
            self.assertTrue(self.service.auto_relay_if_needed()['accepted'])
            self.wait()
            runner.assert_not_called()
        self.assertEqual(self.accounts.current(), 'a@example.com')
        self.assertEqual(self.preflights(), ['b@example.com'])

    def test_recovery_request_keeps_its_single_target(self):
        # The user arranged a recovery for b while it was exhausted.
        self.exhaust('b@example.com')
        self.assertEqual(self.service.set_relay_pick('b@example.com')['mode'], 'waiting')
        self.assertEqual(self.service.state.get('relay_wait')['email'], 'b@example.com')
        self.query.set('b@example.com', used=30)
        self.refresh()
        self.query.errors['b@example.com'] = 403
        self.reset_calls()
        with patch('nx.desktop.chatgpt_running', return_value=True), \
                patch.object(self.service, 'runner', wraps=self.runner) as runner:
            self.assertTrue(self.service.relay_when_recovered()['accepted'])
            self.wait()
            runner.assert_not_called()
        self.assertEqual(self.accounts.current(), 'a@example.com')
        self.assertEqual(self.preflights(), ['b@example.com'])

    def test_same_exhaustion_window_is_attempted_once_even_after_a_fallback(self):
        self.exhaust()
        self.query.errors['b@example.com'] = 'reauth_required'
        with patch.object(self.service, 'runner', wraps=self.runner) as runner:
            self.assertTrue(self.service.auto_relay_if_needed()['accepted'])
            self.wait()
            self.assertEqual(runner.call_count, 1)
        self.assertEqual(self.accounts.current(), 'c@example.com')
        self.assertIsNotNone(self.service.auto_relay_attempt)
        # Back on the same source with the same exhausted window: one round only.
        # The pending re-login prompt for b is resolved by the user first.
        self.service.state.update(reauth=None)
        atomic_bytes(self.paths.auth, self.paths.snapshot('a@example.com').read_bytes())
        self.query.errors.pop('b@example.com', None)
        self.refresh()
        self.exhaust()
        self.service._relay_refresh_after = 0
        self.reset_calls()
        with patch.object(self.service, 'runner', wraps=self.runner) as runner:
            self.assertEqual(self.service.auto_relay_if_needed()['reason'], 'already_attempted')
            self.wait()
            runner.assert_not_called()
        self.assertEqual(self.accounts.current(), 'a@example.com')
        self.assertEqual(self.preflights(), [])

    def test_source_identity_change_stops_the_round(self):
        self.exhaust()
        self.query.errors['b@example.com'] = 'reauth_required'
        original = self.query.run

        def run(email, current, **options):
            if email == 'b@example.com':
                # Another client replaced the live credential mid-round.
                atomic_bytes(self.paths.auth, self.paths.snapshot('c@example.com').read_bytes())
            return original(email, current, **options)

        self.query.run = run
        with patch.object(self.service, 'runner', wraps=self.runner) as runner:
            self.assertTrue(self.service.auto_relay_if_needed()['accepted'])
            self.wait()
            runner.assert_not_called()
        self.assertFalse(self.service.last_result['ok'])
        self.assertEqual(self.accounts.current(), 'c@example.com')
        self.assertEqual(self.preflights(), ['b@example.com'])

    def test_full_percentage_that_the_backend_allows_stays_a_candidate(self):
        """A refused target is disqualified; one the service still allows is not."""
        for options in ({'allowed': True}, {'balance': '3.00', 'declared': True}):
            with self.subTest(options=options):
                self.reset_round()
                self.query.set('b@example.com', used=100, **options)
                self.query.set('c@example.com', used=20)
                self.refresh()
                self.assertIn('b@example.com', self.service.get_data()['relay_order'])
                self.assertTrue(self.service.set_auto_relay_account('c@example.com', False)['ok'])
                self.exhaust()
                self.assertEqual(self.service.get_data()['auto_relay_email'], 'b@example.com')
                self.reset_calls()
                with patch.object(self.service, 'runner', wraps=self.runner) as runner:
                    self.assertTrue(self.service.auto_relay_if_needed()['accepted'])
                    self.wait()
                    self.assertEqual(runner.call_args.args[-1], 'b@example.com')
                self.assertEqual(self.accounts.current(), 'b@example.com')
                self.assertEqual(self.preflights(), ['b@example.com'])

    def reset_round(self, email='a@example.com'):
        """Put the fixture back on one source with no leftover round state."""
        self.runner('-To', email)
        self.service.auto_relay_attempt = None
        self.service.auto_relay_retry_after = 0
        self.service._relay_refresh_after = 0
        self.service.set_auto_relay_account('c@example.com', True)

    def test_a_refused_first_target_yields_to_the_second_candidate(self):
        """The availability verdict belongs inside the candidate check."""
        self.exhaust()
        # The cached ranking still expects b; its fresh read is the refusal.
        self.query.set('b@example.com', used=5, allowed=False, reason='spend limit reached')
        self.assertEqual(self.service.get_data()['auto_relay_email'], 'b@example.com')
        self.reset_calls()
        with patch.object(self.service, 'runner', wraps=self.runner) as runner:
            self.assertTrue(self.service.auto_relay_if_needed()['accepted'])
            self.wait()
            self.assertEqual(runner.call_count, 1)
            self.assertEqual(runner.call_args.args[-1], 'c@example.com')
        self.assertEqual(self.accounts.current(), 'c@example.com')
        self.assertEqual(self.preflights(), ['b@example.com', 'c@example.com'])
        self.assertIsNone(self.service.state.get('reauth'))

    def test_local_stage_timings_never_reach_the_serialized_operation(self):
        with self.service.lock:
            self.service.operation = {'id': 'fixture', 'kind': 'switch',
                                      'target': 'b@example.com', 'phase': '准备中',
                                      'started_at': time.time(),
                                      'timings': {'event_to_preflight_ms': 5,
                                                  'preflight_to_cred_ms': 7}}
        try:
            operation = self.service.get_data()['operation']
            self.assertEqual(operation['target'], 'b@example.com')
            self.assertNotIn('timings', operation)
            # The panel bridge returns exactly this payload, so it cannot leak
            # the numbers either; they stay in run.log and the journal only.
            self.assertEqual(operation, {key: value for key, value in operation.items()
                                         if key != 'timings'})
        finally:
            with self.service.lock:
                self.service.operation = None

    def test_manual_switch_never_reads_quota_or_consults_the_ranking(self):
        self.query.set('b@example.com', used=100, allowed=False, reason='spend limit reached')
        self.query.errors['b@example.com'] = 'reauth_required'
        with patch.object(self.service, 'runner', wraps=self.runner) as runner:
            self.assertTrue(self.service.switch('b@example.com')['accepted'])
            self.wait()
            runner.assert_called_once_with('-To', 'b@example.com')
        self.assertEqual(self.accounts.current(), 'b@example.com')
        self.assertEqual(self.query.calls, [])

    def test_preflight_keeps_the_last_confirmed_reset_details(self):
        # A full detail refresh stores the independent reset entitlement.
        self.service._refresh(['b@example.com'])
        stored = self.cached('b@example.com')
        stored['banked_resets'] = {'available_count': 3, 'items': None}
        stored['reset_details_fetched_at'] = 123
        cache = self.service.state.get('cache')
        cache['accounts'] = [stored if a['email'] == 'b@example.com' else a
                             for a in cache['accounts']]
        self.service.state.update(cache=cache)
        earlier = self.cached('b@example.com')['fetched_at']
        # A switch preflight reads only the primary endpoint and never erases it.
        self.service._refresh(['b@example.com'], preflight=True)
        refreshed = self.cached('b@example.com')
        self.assertEqual(refreshed['banked_resets'], {'available_count': 3, 'items': None})
        self.assertEqual(refreshed['reset_details_fetched_at'], 123)
        self.assertGreaterEqual(refreshed['fetched_at'], earlier)
        self.assertTrue(self.query.preflights[-1])

    def test_switch_writes_both_stage_durations_locally(self):
        self.exhaust()
        self.service.set_preferences({'auto_relay': True})
        with patch('nx.desktop_resume.active_turns', return_value=[]):
            self.assertTrue(self.service.auto_relay_if_needed()['accepted'])
            self.wait()
        self.assertEqual(self.accounts.current(), 'b@example.com')
        session = self.service.resumer.sessions[-1]
        self.assertIn('event_at', session['marks'])
        self.assertIn('preflight_at', session['marks'])
        self.assertIn('cred_ready_at', session['marks'])
        timings = session['timings']
        for key in ('event_to_preflight_ms', 'preflight_to_cred_ms'):
            self.assertIsInstance(timings[key], int)
            self.assertGreaterEqual(timings[key], 0)
        log = (self.paths.data / 'run.log').read_text(encoding='utf-8')
        self.assertIn('switch_timing source=auto event_to_preflight_ms=', log)
        self.assertIn('preflight_to_cred_ms=', log)
        for session in self.service.resumer.details():
            self.assertNotIn('timings', session)
            self.assertNotIn('marks', session)


class StageTimingTests(unittest.TestCase):
    """Four local stage durations are journalled; no panel field is added."""

    def setUp(self):
        temp_root = Path(__file__).resolve().parents[1] / '_wip' / 'temp'
        temp_root.mkdir(parents=True, exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(dir=temp_root)
        self.addCleanup(self.temp.cleanup)
        self.paths = Paths(Path(self.temp.name), Path(self.temp.name) / 'codex')
        self.current = 'a@example.com'
        self.stop = threading.Event()
        self.settings = {'task_continuation': True, 'resume_message': '继续'}
        self.log = Mock()
        self.coordinator = ResumeCoordinator(self.paths, lambda: self.current, self.stop,
                                             self.log, Mock(), threading.Lock(),
                                             lambda: self.settings)

    def tearDown(self):
        self.stop.set()
        self.coordinator.wake.set()
        if self.coordinator.worker:
            self.coordinator.worker.join(timeout=3)

    def event(self, **extra):
        return {'thread_id': THREAD, 'turn_id': TURN, **extra}

    def test_four_stage_timings_reach_the_journal_and_the_log(self):
        c = self.coordinator
        now = time.time()
        marks = {'event_at': now - .5, 'preflight_at': now - .25}
        ident = c.prepare('a@example.com', 'b@example.com', 'auto', [self.event()], marks=marks)
        self.current = 'b@example.com'
        c.switched(ident)
        session = c.sessions[-1]
        self.assertIn('cred_ready_at', session['marks'])
        self.assertGreaterEqual(session['timings']['event_to_preflight_ms'], 200)
        self.assertGreaterEqual(session['timings']['preflight_to_cred_ms'], 200)
        self.assertNotIn('cred_to_ready_ms', session['timings'])

        def continue_(home, script, item, stop, log):
            item['observed_turn_id'] = OTHER
            return 'done', 'new_turn_observed'

        with patch('nx.resume_flow.attempt_continuation', side_effect=continue_):
            c.start()
            deadline = time.monotonic() + 3
            while c.sessions[-1]['phase'] != 'done' and time.monotonic() < deadline:
                time.sleep(.02)
        session = c.sessions[-1]
        self.assertEqual(session['phase'], 'done')
        timings = session['timings']
        for key in ('event_to_preflight_ms', 'preflight_to_cred_ms',
                    'cred_to_ready_ms', 'ready_to_turn_ms'):
            self.assertIsInstance(timings[key], int)
            self.assertGreaterEqual(timings[key], 0)
        self.assertIn('client_ready_at', session['marks'])
        self.assertIn('turn_started_at', session['marks'])
        saved = json.loads((self.paths.data / 'resume.json').read_text(encoding='utf-8'))
        self.assertEqual(saved['sessions'][-1]['timings'], timings)
        self.assertTrue(any('resume_timing' in str(call.args[0]) for call in
                            self.log.info.call_args_list))
        for session in c.details():
            self.assertNotIn('timings', session)
            self.assertNotIn('marks', session)

    def test_damaged_marks_are_dropped_instead_of_breaking_a_switch(self):
        c = self.coordinator
        ident = c.prepare('a@example.com', 'b@example.com', 'manual', [],
                          marks={'event_at': 'yesterday', 'preflight_at': float('nan'),
                                 'cred_ready_at': -5, 'client_ready_at': 9e99})
        session = c.sessions[-1]
        self.assertEqual(session['marks'], {})
        self.assertEqual(session['timings'], {})
        self.current = 'b@example.com'
        c.switched(ident)
        self.assertIn('cred_ready_at', c.sessions[-1]['marks'])
        replacement = ResumeCoordinator(self.paths, lambda: self.current, self.stop,
                                        Mock(), Mock(), threading.Lock(),
                                        lambda: self.settings)
        self.assertEqual(replacement.sessions[-1]['timings'].get('event_to_preflight_ms'),
                         None)


if __name__ == '__main__':
    unittest.main()