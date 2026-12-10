"""Switch preflight cost, in-flight sharing and backend availability evidence."""
import json
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest.mock import Mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
from nx.quota import RPCError, normalize_limits
from nx.quota_http import InFlight, Query, credential_fingerprint, limits_payload
from nx.quota_policy import (credits_available, exhausted_windows, merge_quota,
                             refused, sanitize_cached_account)
from nx.query_policy import account_key
from nx.storage import Paths, atomic_bytes
from test_core import auth

PRIMARY = '/wham/usage'
DETAIL = '/wham/rate-limit-reset-credits'


def response(email='a@example.com', used=25, allowed=None, limit_reached=None,
             reason=None, has_credits=None, balance='0', reset_at=1900000000):
    rate = {'primary_window': {'used_percent': used, 'limit_window_seconds': 18000,
                               'reset_at': reset_at}, 'secondary_window': None}
    if allowed is not None:
        rate['allowed'] = allowed
    if limit_reached is not None:
        rate['limit_reached'] = limit_reached
    if reason is not None:
        rate['reason'] = reason
    return {'account_id': 'fixture-' + email, 'email': email, 'plan_type': 'plus',
            'rate_limit': rate,
            'credits': {'has_credits': has_credits, 'unlimited': False, 'balance': balance},
            'rate_limit_reset_credits': {'available_count': 2}}


class QueryModeTests(unittest.TestCase):
    """One primary read proves a switch target; details keep their own path."""

    def setUp(self):
        scratch = Path(__file__).resolve().parents[1] / '_wip'
        scratch.mkdir(exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(dir=scratch)
        self.addCleanup(self.temp.cleanup)
        self.paths = Paths(Path(self.temp.name), Path(self.temp.name) / 'home')
        self.saved = json.loads(auth('a@example.com'))
        self.saved['tokens']['access_token'] = 'fixture-access'
        self.credential = credential_fingerprint(json.dumps(self.saved).encode())
        self.snapshot = self.paths.snapshot('a@example.com')
        atomic_bytes(self.snapshot, json.dumps(self.saved).encode())
        self.now = 1800000000
        self.client = Mock()
        self.client.get.side_effect = self.answer
        self.q = self.new_query()

    def answer(self, endpoint, *args):
        return response() if endpoint == PRIMARY else {'available_count': 2, 'credits': []}

    def new_query(self):
        return Query(self.paths, lambda: {'query_timeout': 45}, client=self.client,
                     clock=lambda: self.now)

    def endpoints(self):
        return [call.args[0] for call in self.client.get.call_args_list]

    # ---- 1. preflight cost ------------------------------------------------

    def test_preflight_waits_for_one_primary_read_only(self):
        result = self.q.run('a@example.com', False, preflight=True)
        self.assertTrue(result['ok'])
        self.assertEqual(self.endpoints(), [PRIMARY])
        self.assertTrue(result['reset_details_skipped'])
        self.assertNotIn('reset_details_fetched_at', result)
        self.assertEqual(result['windows'][0]['duration_mins'], 300)
        self.assertEqual(result['fetched_at'], self.now)

    def test_detail_refresh_reads_both_endpoints_in_order(self):
        result = self.q.run('a@example.com', False)
        self.assertTrue(result['ok'])
        self.assertEqual(self.endpoints(), [PRIMARY, DETAIL])
        self.assertEqual(result['banked_resets']['available_count'], 2)
        self.assertNotIn('reset_details_skipped', result)
        self.assertEqual(result['reset_details_fetched_at'], self.now)

    def test_the_detail_stamp_is_the_detail_read_time_only(self):
        """The entitlement is stamped when it returned, not with the primary read."""
        self.now = 1800000000

        def answer(endpoint, *args):
            if endpoint == DETAIL:
                self.now += 40
                return {'available_count': 2, 'credits': []}
            return response()

        self.client.get.side_effect = answer
        result = self.q.run('a@example.com', False)
        self.assertTrue(result['ok'])
        self.assertEqual(result['fetched_at'], 1800000000)
        self.assertEqual(result['reset_details_fetched_at'], 1800000040)
        self.assertNotIn('reset_details_skipped', result)

    def test_a_failed_detail_read_never_stamps_or_replaces_confirmed_details(self):
        for code in (403, 429, 'timeout'):
            with self.subTest(code=code):
                self.setUp()
                confirmed = self.q.run('a@example.com', False)
                stamp = confirmed['reset_details_fetched_at']
                banked = confirmed['banked_resets']
                self.assertIsNotNone(stamp)

                def answer(endpoint, *args, code=code):
                    if endpoint == DETAIL:
                        raise RPCError('detail unavailable', code)
                    return response()

                self.client.get.side_effect = answer
                self.now += 60
                failed = self.q.run('a@example.com', False)
                self.assertTrue(failed['ok'])
                self.assertEqual(failed['query_warning']['scope'], 'reset_credits')
                self.assertNotIn('reset_details_fetched_at', failed)
                self.assertTrue(failed['reset_details_skipped'])
                merged = merge_quota(confirmed, failed)
                self.assertEqual(merged['fetched_at'], failed['fetched_at'])
                self.assertEqual(merged['banked_resets'], banked)
                self.assertEqual(merged['reset_details_fetched_at'], stamp)

    def test_injected_detail_delay_is_never_paid_by_the_preflight(self):
        delay = .4

        def answer(endpoint, *args):
            if endpoint == DETAIL:
                time.sleep(delay)
                return {'available_count': 2, 'credits': []}
            return response()

        self.client.get.side_effect = answer
        started = time.monotonic()
        self.assertTrue(self.q.run('a@example.com', False)['ok'])
        detail_elapsed = time.monotonic() - started
        self.assertEqual(len(self.endpoints()), 2)
        self.client.get.reset_mock()
        started = time.monotonic()
        self.assertTrue(self.q.run('a@example.com', False, preflight=True)['ok'])
        preflight_elapsed = time.monotonic() - started
        self.assertEqual(self.endpoints(), [PRIMARY])
        self.assertGreaterEqual(detail_elapsed, delay)
        self.assertGreaterEqual(detail_elapsed - preflight_elapsed, delay * .75)

    def test_detail_failures_never_touch_the_primary_result_or_its_cooldown(self):
        for code in (403, 429, 'timeout', 'network', 500):
            with self.subTest(code=code):
                # A fresh credential store keeps each failure isolated.
                self.setUp()
                def answer(endpoint, *args, code=code):
                    if endpoint == DETAIL:
                        raise RPCError('detail unavailable', code)
                    return response()

                self.client.get.side_effect = answer
                result = self.q.run('a@example.com', False)
                self.assertTrue(result['ok'])
                self.assertEqual(result['query_warning']['scope'], 'reset_credits')
                self.assertEqual(result['query_warning']['error_code'], code)
                self.assertFalse(result['paused'])
                self.assertTrue(self.q.ready('a@example.com', False))
                self.assertFalse(self.q.policy.status(
                    'a@example.com', self.credential, scope='reset_credits')['ready'])
                self.client.get.reset_mock()
                self.assertTrue(self.q.run('a@example.com', False, preflight=True)['ok'])
                self.assertEqual(self.endpoints(), [PRIMARY])

    def test_primary_cooldown_leaves_the_detail_scope_independent(self):
        self.client.get.side_effect = RPCError('limited', 429)
        result = self.q.run('a@example.com', False)
        self.assertEqual(result['error_code'], 429)
        self.assertTrue(self.q.policy.status(
            'a@example.com', self.credential, scope='reset_credits')['ready'])
        self.assertFalse(self.q.policy.status('a@example.com', self.credential)['ready'])

    def test_detail_403_never_revokes_the_verified_login_proof(self):
        def answer(endpoint, *args):
            if endpoint == DETAIL:
                raise RPCError('denied', 403)
            return response()

        self.client.get.side_effect = answer
        result = self.q.run('a@example.com', False)
        self.assertTrue(result['identity_verified'])
        self.assertTrue(result['ok'])

    # ---- in-flight sharing ------------------------------------------------

    def _two_readers(self, work, settle=.2):
        results, errors = [], []

        def guard(fn):
            try:
                results.append(fn())
            except Exception as error:  # pragma: no cover - diagnostic only
                errors.append(error)

        entered, release = threading.Event(), threading.Event()
        calls = []

        def answer(endpoint, *args):
            calls.append(endpoint)
            if len(calls) == 1:
                entered.set()
                release.wait(3)
            return work(endpoint)

        self.client.get.side_effect = answer
        first = threading.Thread(target=guard, args=(
            lambda: self.q.run('a@example.com', False, preflight=True),))
        first.start()
        self.assertTrue(entered.wait(2))
        second = threading.Thread(target=guard, args=(
            lambda: self.q.run('a@example.com', False, preflight=True),))
        second.start()
        time.sleep(settle)
        release.set()
        first.join(5)
        second.join(5)
        self.assertEqual(errors, [])
        self.assertEqual(len(results), 2)
        return results, calls

    def test_in_flight_primary_reads_share_one_request(self):
        results, calls = self._two_readers(lambda endpoint: response())
        self.assertEqual(calls, [PRIMARY])
        self.assertTrue(all(result['ok'] for result in results))
        self.assertEqual([result['windows'][0]['used'] for result in results], [25, 25])

    def test_shared_primary_failure_is_recorded_once(self):
        def work(endpoint):
            raise RPCError('limited', 429)

        results, calls = self._two_readers(work)
        self.assertEqual(calls, [PRIMARY])
        self.assertEqual([result['error_code'] for result in results], [429, 429])
        entry = self.q.policy._read()['accounts'][account_key('a@example.com')]
        self.assertEqual(entry['attempts'], 1)

    def _slow_recording(self, result_factory):
        """A leader that is still writing its cooldown while the caller waits."""
        original = self.q._record_failure
        def slow(*args, **kwargs):
            time.sleep(.25)
            return original(*args, **kwargs)
        self.q._record_failure = slow
        return self._two_readers(result_factory)

    def test_a_shared_failure_publishes_the_cooldown_it_wrote(self):
        """Both callers must report the retry_at of the one real request."""

        def work(endpoint):
            raise RPCError('limited', 429)

        results, calls = self._slow_recording(work)
        self.assertEqual(calls, [PRIMARY])
        self.assertEqual([result['error_code'] for result in results], [429, 429])
        self.assertIsNotNone(results[0]['retry_at'])
        self.assertEqual([result['retry_at'] for result in results][1:],
                         [results[0]['retry_at']])
        entry = self.q.policy._read()['accounts'][account_key('a@example.com')]
        self.assertEqual(entry['attempts'], 1)
        self.assertEqual(entry['retry_at'], results[0]['retry_at'])

    def test_a_shared_pause_is_published_to_both_callers(self):
        def work(endpoint):
            raise RPCError('denied', 403)

        results, calls = self._slow_recording(work)
        self.assertEqual(calls, [PRIMARY])
        for result in results:
            self.assertEqual(result['error_code'], 403)
            self.assertTrue(result['paused'])
            self.assertIsNone(result['retry_at'])

    def test_a_cancelled_leader_never_cancels_a_waiting_caller(self):
        entered, release = threading.Event(), threading.Event()
        calls, leader_cancel = [], threading.Event()

        def answer(endpoint, *args):
            calls.append(endpoint)
            if len(calls) == 1:
                entered.set()
                release.wait(3)
                raise RPCError('后台查询已暂停', 'cancelled')
            return response()

        self.client.get.side_effect = answer
        results = []
        first = threading.Thread(target=lambda: results.append(
            self.q.run('a@example.com', False, preflight=True, cancel=leader_cancel)))
        first.start()
        self.assertTrue(entered.wait(2))
        second = threading.Thread(target=lambda: results.append(
            self.q.run('a@example.com', False, preflight=True)))
        second.start()
        time.sleep(.2)
        release.set()
        first.join(5)
        second.join(5)
        self.assertEqual(calls, [PRIMARY, PRIMARY])
        self.assertEqual(sorted(result['ok'] for result in results), [False, True])
        self.assertEqual([result['error_code'] for result in results if not result['ok']],
                         ['cancelled'])
        self.assertEqual([result['windows'] for result in results if result['ok']],
                         [[{'label': '5h', 'duration_mins': 300, 'used': 25,
                            'resets_at': 1900000000}]])

    def test_a_cancelled_leader_leaves_one_new_leader_for_every_waiter(self):
        """Waiters share the one replacement instead of each reading on its own."""
        entered, release = threading.Event(), threading.Event()
        calls = []

        def answer(endpoint, *args):
            calls.append(endpoint)
            if len(calls) == 1:
                entered.set()
                release.wait(4)
                raise RPCError('后台查询已暂停', 'cancelled')
            return response()

        self.client.get.side_effect = answer
        results, errors = [], []

        def guard():
            try:
                results.append(self.q.run('a@example.com', False, preflight=True))
            except Exception as error:  # pragma: no cover - diagnostic only
                errors.append(error)

        first = threading.Thread(target=guard)
        first.start()
        self.assertTrue(entered.wait(2))
        waiting = [threading.Thread(target=guard) for _ in range(2)]
        for thread in waiting:
            thread.start()
        time.sleep(.25)
        release.set()
        for thread in [first] + waiting:
            thread.join(6)
        self.assertEqual(errors, [])
        self.assertEqual(len(results), 3)
        self.assertEqual(calls, [PRIMARY, PRIMARY])
        self.assertEqual(sorted(result['ok'] for result in results), [False, True, True])
        self.assertEqual(self.q.flight._entries, {})

    def test_a_cancelled_leader_without_waiters_leaves_no_entry(self):
        self.client.get.side_effect = RPCError('后台查询已暂停', 'cancelled')
        result = self.q.run('a@example.com', False, preflight=True)
        self.assertEqual(result['error_code'], 'cancelled')
        self.assertEqual(self.q.flight._entries, {})

    def test_a_follower_waking_after_the_replacement_finished_reuses_it(self):
        """The replacement result is reached through the old entry, not the key."""
        flight = InFlight()
        key = ('fixture', 'credential', 'quota')
        calls = []
        leader_entered, leader_release = threading.Event(), threading.Event()
        replaced, gate = threading.Event(), threading.Event()
        created = []
        original_attempt = flight._attempt
        original_replace = flight._replace

        def recording_attempt(attempt_key):
            entry = original_attempt(attempt_key)
            created.append(entry)
            return entry

        def gated_replace(attempt_key, old):
            if threading.current_thread().name == 'late-follower':
                # The replacement has already finished by the time this caller
                # wakes, and it still must not read again.
                gate.wait(4)
            return original_replace(attempt_key, old)

        flight._attempt = recording_attempt
        flight._replace = gated_replace
        results, errors = [], []

        def run_as(tag, name=None):
            def work():
                calls.append(tag)
                if tag == 'leader':
                    leader_entered.set()
                    leader_release.wait(4)
                    raise RPCError('后台查询已暂停', 'cancelled')
                replaced.set()
                return {'tag': tag}

            def start():
                try:
                    results.append(flight.run(key, work, time.monotonic() + 8))
                except RPCError as error:
                    # Only the leader is expected to surface its own cancellation.
                    if tag != 'leader' or error.code != 'cancelled':
                        errors.append(error)
                except Exception as error:  # pragma: no cover - diagnostic only
                    errors.append(error)

            return threading.Thread(target=start, name=name or tag)

        leader = run_as('leader')
        early = run_as('early-follower')
        late = run_as('late-follower', 'late-follower')
        leader.start()
        self.assertTrue(leader_entered.wait(2))
        early.start()
        late.start()
        time.sleep(.25)
        leader_release.set()
        self.assertTrue(replaced.wait(3))
        self.assertEqual(flight._entries, {})
        gate.set()
        for thread in (leader, early, late):
            thread.join(6)
        self.assertEqual(errors, [])
        # The early follower led the one replacement request; the late one only
        # reused its published result, so both report the same read.
        self.assertEqual(calls, ['leader', 'early-follower'])
        self.assertEqual([result[0]['tag'] for result in results],
                         ['early-follower', 'early-follower'])
        # Two attempts in total, both released, and nothing left in the table.
        self.assertEqual([entry['waiters'] for entry in created], [0, 0])
        self.assertEqual(flight._entries, {})

    def test_distinct_files_are_never_shared(self):
        atomic_bytes(self.paths.auth, json.dumps(self.saved).encode())
        entered, release = threading.Event(), threading.Event()
        calls = []

        def answer(endpoint, *args):
            calls.append(endpoint)
            if len(calls) == 1:
                entered.set()
                release.wait(3)
            return response()

        self.client.get.side_effect = answer
        results = []
        first = threading.Thread(target=lambda: results.append(
            self.q.run('a@example.com', True, preflight=True)))
        first.start()
        self.assertTrue(entered.wait(2))
        second = threading.Thread(target=lambda: results.append(
            self.q.run('a@example.com', False, preflight=True)))
        second.start()
        time.sleep(.2)
        release.set()
        first.join(5)
        second.join(5)
        self.assertEqual(calls, [PRIMARY, PRIMARY])
        self.assertTrue(all(result['ok'] for result in results))


class AvailabilityEvidenceTests(unittest.TestCase):
    """Three-state backend evidence, safe degradation and the shared merge."""

    def account(self, **extra):
        base = {'email': 'b@example.com', 'ok': True,
                'windows': [{'label': '5h', 'duration_mins': 300, 'used': 100,
                             'resets_at': time.time() + 3600}]}
        return {**base, **extra}

    def test_missing_evidence_stays_unknown_in_the_quota_model(self):
        account = normalize_limits(limits_payload(response()), 'a@example.com')
        for key in ('allowed', 'limit_reached', 'reject_reason', 'credits_declared'):
            self.assertIsNone(account[key], key)

    def test_explicit_verdict_and_reason_are_kept_and_sanitised(self):
        raw = response(allowed=False, limit_reached=True, reason='  Spend Limit Reached! ',
                       has_credits=False, balance='0')
        account = normalize_limits(limits_payload(raw), 'a@example.com')
        self.assertIs(account['allowed'], False)
        self.assertIs(account['limit_reached'], True)
        self.assertEqual(account['reject_reason'], 'spend_limit_reached')
        self.assertIs(account['credits_declared'], False)

    def test_malformed_verdict_degrades_to_unknown(self):
        raw = response()
        raw['rate_limit'].update(allowed='yes', limit_reached=1, reason={'text': 'x'})
        raw['credits'] = {'has_credits': 'true', 'balance': '0'}
        account = normalize_limits(limits_payload(raw), 'a@example.com')
        for key in ('allowed', 'limit_reached', 'reject_reason', 'credits_declared'):
            self.assertIsNone(account[key], key)

    def test_full_percentage_is_not_exhaustion_when_the_backend_still_allows(self):
        self.assertEqual(len(exhausted_windows(self.account())), 1)
        self.assertEqual(exhausted_windows(self.account(allowed=True)), [])
        self.assertEqual(exhausted_windows(self.account(
            credits_declared=True, credit_info={'status': 'available', 'balance': '5.00'})), [])
        self.assertEqual(len(exhausted_windows(self.account(
            credits_declared=False, credit_info={'status': 'available', 'balance': '5.00'}))), 1)
        self.assertEqual(len(exhausted_windows(self.account(
            credits_declared=True, credit_info={'status': 'available', 'balance': '0.00'}))), 1)

    def test_explicit_refusal_outranks_a_partial_percentage(self):
        account = self.account(allowed=False)
        account['windows'][0]['used'] = 42
        self.assertTrue(refused(account))
        self.assertEqual(exhausted_windows(account), [])
        self.assertFalse(refused(self.account(allowed=True)))
        self.assertFalse(refused(self.account()))

    def test_credits_need_a_declared_available_balance(self):
        self.assertTrue(credits_available({'credit_info': {'status': 'unlimited'}}))
        self.assertTrue(credits_available({'credits_declared': True,
                                           'credit_info': {'status': 'available', 'balance': '1.25'}}))
        self.assertFalse(credits_available({'credits_declared': True,
                                            'credit_info': {'status': 'available', 'balance': '0'}}))
        self.assertFalse(credits_available({'credit_info': {'status': 'available', 'balance': '9'}}))
        self.assertFalse(credits_available({'credits_declared': True,
                                            'credit_info': {'status': 'invalid', 'balance': None}}))
        self.assertFalse(credits_available({}))

    def test_legacy_persisted_account_loads_without_evidence(self):
        legacy = {'email': 'b@example.com', 'ok': True, 'plan': 'plus', 'fetched_at': 1,
                  'windows': self.account()['windows']}
        restored = sanitize_cached_account(legacy)
        self.assertNotIn('allowed', restored)
        self.assertNotIn('credits_declared', restored)
        self.assertEqual(exhausted_windows(restored), restored['windows'])

    def test_damaged_evidence_degrades_to_unknown(self):
        for value in (None, 'yes', 1, [], {}):
            with self.subTest(value=value):
                restored = sanitize_cached_account(self.account(
                    allowed=value, limit_reached=value, credits_declared=value))
                self.assertIsNone(restored['allowed'])
                self.assertIsNone(restored['limit_reached'])
                self.assertIsNone(restored['credits_declared'])
        for reason in (None, 1, [], {}):
            with self.subTest(reason=reason):
                self.assertIsNone(sanitize_cached_account(
                    self.account(reject_reason=reason))['reject_reason'])
        long_reason = sanitize_cached_account(self.account(reject_reason='x' * 65))
        self.assertIsNone(long_reason['reject_reason'])

    def test_a_newer_primary_read_never_rolls_back_a_newer_detail(self):
        previous = normalize_limits(limits_payload(response()), 'a@example.com')
        previous.update(fetched_at=100, reset_details_fetched_at=300,
                        banked_resets={'available_count': 7, 'items': []})
        incoming = normalize_limits(limits_payload(response(used=20)), 'a@example.com')
        incoming.update(fetched_at=200, reset_details_fetched_at=250,
                        banked_resets={'available_count': 1, 'items': None})
        merged = merge_quota(previous, incoming)
        self.assertEqual(merged['fetched_at'], 200)
        self.assertEqual(merged['windows'][0]['used'], 20)
        self.assertEqual(merged['banked_resets'], {'available_count': 7, 'items': []})
        self.assertEqual(merged['reset_details_fetched_at'], 300)

    def test_a_late_full_refresh_still_delivers_its_newer_reset_detail(self):
        """A slow detail read finishes after a newer preflight; keep the detail."""
        preflight = normalize_limits(limits_payload(response(used=10)), 'a@example.com')
        preflight.update(fetched_at=300, reset_details_skipped=True)
        preflight.pop('banked_resets', None)
        preflight.pop('reset_details_fetched_at', None)
        stale_full = normalize_limits(limits_payload(response(used=20)), 'a@example.com')
        stale_full.update(fetched_at=200, reset_details_fetched_at=250,
                          banked_resets={'available_count': 6, 'items': None})
        merged = merge_quota(preflight, stale_full)
        self.assertEqual(merged['fetched_at'], 300)
        self.assertEqual(merged['windows'][0]['used'], 10)
        self.assertEqual(merged['banked_resets'], {'available_count': 6, 'items': None})
        self.assertEqual(merged['reset_details_fetched_at'], 250)
        # Nothing about the newer primary read is disturbed by the detail merge.
        self.assertNotIn('reset_details_skipped', merged)

    def test_an_older_detail_never_replaces_a_confirmed_one(self):
        previous = normalize_limits(limits_payload(response()), 'a@example.com')
        previous.update(fetched_at=300, reset_details_fetched_at=250,
                        banked_resets={'available_count': 4, 'items': None})
        stale = normalize_limits(limits_payload(response()), 'a@example.com')
        stale.update(fetched_at=200, reset_details_fetched_at=150,
                     banked_resets={'available_count': 1, 'items': None})
        merged = merge_quota(previous, stale)
        self.assertEqual(merged['fetched_at'], 300)
        self.assertEqual(merged['banked_resets'], {'available_count': 4, 'items': None})
        self.assertEqual(merged['reset_details_fetched_at'], 250)

    def test_a_stale_read_without_details_never_touches_the_confirmed_ones(self):
        previous = normalize_limits(limits_payload(response()), 'a@example.com')
        previous.update(fetched_at=300, reset_details_fetched_at=250,
                        banked_resets={'available_count': 4, 'items': None})
        stale = normalize_limits(limits_payload(response()), 'a@example.com')
        stale.update(fetched_at=200)
        stale.pop('reset_details_fetched_at', None)
        merged = merge_quota(previous, stale)
        self.assertEqual(merged['reset_details_fetched_at'], 250)
        self.assertEqual(merged['banked_resets'], {'available_count': 4, 'items': None})

    def test_a_preflight_merge_never_clears_a_confirmed_detail(self):
        previous = normalize_limits(limits_payload(response()), 'a@example.com')
        previous.update(fetched_at=100, reset_details_fetched_at=100,
                        banked_resets={'available_count': 4, 'items': []})
        preflight = normalize_limits(limits_payload(response(used=5)), 'a@example.com')
        preflight.update(fetched_at=200, reset_details_skipped=True)
        # The usage read still carries a count, but never the confirmed items.
        self.assertIsNone(preflight['banked_resets']['items'])
        merged = merge_quota(previous, preflight)
        self.assertEqual(merged['fetched_at'], 200)
        self.assertEqual(merged['windows'][0]['used'], 5)
        self.assertEqual(merged['banked_resets'], {'available_count': 4, 'items': []})
        self.assertEqual(merged['reset_details_fetched_at'], 100)

    def test_merge_keeps_evidence_and_clears_a_deferred_detail_marker(self):
        previous = normalize_limits(limits_payload(response()), 'a@example.com')
        previous.update(banked_resets={'available_count': 2, 'items': None},
                        reset_details_fetched_at=100, fetched_at=100)
        preflight = normalize_limits(limits_payload(response(used=10, allowed=False)),
                                     'a@example.com')
        preflight.update(fetched_at=200, reset_details_skipped=True)
        incoming = {key: value for key, value in preflight.items()
                    if key not in ('banked_resets', 'reset_details_fetched_at')}
        merged = merge_quota(previous, incoming)
        self.assertEqual(merged['banked_resets'], {'available_count': 2, 'items': None})
        self.assertEqual(merged['reset_details_fetched_at'], 100)
        self.assertEqual(merged['fetched_at'], 200)
        self.assertIs(merged['allowed'], False)
        full = normalize_limits(limits_payload(response()), 'a@example.com')
        full.update(fetched_at=300, reset_details_fetched_at=300)
        cleared = merge_quota(merged, full)
        self.assertNotIn('reset_details_skipped', cleared)
        self.assertEqual(cleared['reset_details_fetched_at'], 300)


if __name__ == '__main__':
    unittest.main()