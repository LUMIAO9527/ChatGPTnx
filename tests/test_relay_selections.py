"""Independent relay choices, verified switches and cancellations; offline only."""
import threading
import time
import unittest
from unittest.mock import patch

import test_core
from nx.storage import atomic_bytes


class SelectionTests(unittest.TestCase):
    tearDown = test_core.Fixture.tearDown
    runner = test_core.Fixture.runner
    wait = test_core.Fixture.wait
    refresh = test_core.Fixture.refresh

    def setUp(self):
        test_core.Fixture.setUp(self)
        self.accounts.append('c@example.com')
        atomic_bytes(self.paths.snapshot('c@example.com'), test_core.auth('c@example.com'))
        self.refresh()

    def test_refresh_does_not_block_pick_but_write_does(self):
        for op in (dict(kind='refresh'), dict(kind='monitor', background=True)):
            self.service.operation = op
            self.assertTrue(self.service.set_relay_pick('b@example.com')['ok'])
        self.service.operation = dict(kind='switch')
        self.assertFalse(self.service.set_relay_pick('c@example.com')['ok'])
        self.service.operation = None

    def exhaust(self, email='c@example.com'):
        cache = self.service.state.get('cache')
        next(a for a in cache['accounts'] if a['email'] == email)['windows'][0]['used'] = 100
        self.service.state.update(cache=cache)

    def choices(self):
        data = self.service.get_data()
        return data['settings']['relay_pick'], (data['relay_wait'] or {}).get('email')

    def select_both(self):
        self.exhaust()
        self.service.set_relay_pick('b@example.com')
        self.service.set_relay_pick('c@example.com')
        self.assertEqual(self.choices(), ('b@example.com', 'c@example.com'))

    def test_setting_either_choice_preserves_the_other(self):
        self.select_both()
        self.service.set_relay_pick('b@example.com')
        self.assertEqual(self.choices(), ('b@example.com', 'c@example.com'))

    def test_explicit_pick_controls_home_manual_and_automatic_relay(self):
        self.assertEqual(self.service.get_data()['relay_email'],'b@example.com')
        self.service.set_relay_pick('c@example.com')
        data=self.service.get_data()
        self.assertEqual((data['relay_email'],data['auto_relay_email']),('c@example.com','c@example.com'))
        with patch.object(self.service,'_switch',return_value={'ok':True}) as switch:
            self.service.relay()
            switch.assert_called_once_with('c@example.com','relay')
        self.service.state.setting(auto_relay=True)
        self.exhaust('a@example.com')
        with patch.object(self.service,'_switch',return_value={'ok':True,'accepted':True}) as switch:
            self.assertTrue(self.service.auto_relay_if_needed()['accepted'])
            self.assertEqual(switch.call_args.args[:2],('c@example.com','auto'))
        with patch.object(self.service,'_switch',return_value={'ok':True,'accepted':True}) as switch:
            self.assertTrue(self.service.auto_relay_on_usage_limit('a@example.com')['accepted'])
            self.assertEqual(switch.call_args.args[:2],('c@example.com','auto-limit'))

    def test_stale_or_excluded_pick_never_silently_selects_another_account(self):
        self.service.set_relay_pick('c@example.com')
        cache=self.service.state.get('cache')
        next(a for a in cache['accounts'] if a['email']=='c@example.com')['fetched_at']=int(time.time())-1000
        self.service.state.update(cache=cache)
        data=self.service.get_data()
        self.assertEqual(data['relay_email'],'c@example.com');self.assertIsNone(data['auto_relay_email'])
        self.refresh();self.service.set_auto_relay_account('c@example.com',False)
        data=self.service.get_data()
        self.assertEqual(data['relay_email'],'c@example.com');self.assertIsNone(data['auto_relay_email'])

    def test_quota_and_limit_triggers_respect_both_account_exclusions(self):
        origin, excluded, remaining = 'a@example.com', 'b@example.com', 'c@example.com'
        self.service.state.setting(auto_relay=True)
        self.exhaust(origin)
        self.service.set_auto_relay_account(excluded, False)
        with patch.object(self.service, '_switch', return_value={'ok': True, 'accepted': True}) as switch:
            self.service.auto_relay_if_needed()
            self.assertEqual(switch.call_args.args, (remaining, 'auto'))
            self.service.auto_relay_on_usage_limit(origin)
            self.assertEqual(switch.call_args.args, (remaining, 'auto-limit'))
            self.service.set_auto_relay_account(origin, False)
            switch.reset_mock()
            self.assertEqual(self.service.auto_relay_if_needed()['reason'], 'excluded')
            self.assertEqual(self.service.auto_relay_on_usage_limit(origin)['reason'], 'excluded')
            switch.assert_not_called()

    def test_quota_relay_stops_when_target_is_unchecked_during_switch_preflight(self):
        self._cancel_during_preflight(self.service.auto_relay_if_needed, 'b@example.com')

    def test_limit_relay_stops_when_origin_is_unchecked_during_switch_preflight(self):
        self._cancel_during_preflight(
            lambda: self.service.auto_relay_on_usage_limit('a@example.com'), 'a@example.com')

    def _cancel_during_preflight(self, start, disabled):
        self.service.state.setting(auto_relay=True, task_continuation=True)
        self.exhaust('a@example.com')
        self.service.set_relay_pick('b@example.com')
        entered, release = threading.Event(), threading.Event()

        preflight = self.service._preflight_target
        def prepare(*args, **kwargs):
            result = preflight(*args, **kwargs)
            entered.set()
            release.wait(3)
            return result

        with patch.object(self.service, '_preflight_target', side_effect=prepare), \
                patch.object(self.service, 'runner', wraps=self.runner) as runner:
            self.assertTrue(start()['accepted'])
            try:
                self.assertTrue(entered.wait(2))
                self.assertTrue(self.service.set_auto_relay_account(disabled, False)['ok'])
            finally:
                release.set()
            self.wait()
            runner.assert_not_called()
        self.assertFalse(self.service.last_result['ok'])
        self.assertEqual(self.accounts.current(), 'a@example.com')

    def test_stale_automatic_decision_cannot_switch_a_new_current_account(self):
        self.service.state.setting(auto_relay=True)
        self.exhaust('a@example.com')
        self.service.set_relay_pick('c@example.com')
        stale_data = self.service.get_data()
        self.runner('-To', 'b@example.com')
        with patch.object(self.service, 'get_data', return_value=stale_data):
            self.assertEqual(self.service.auto_relay_if_needed()['reason'], 'current_changed')
            self.assertEqual(self.service.auto_relay_on_usage_limit('a@example.com')['reason'],
                             'current_changed')
        self.assertEqual(self.accounts.current(), 'b@example.com')

    def test_same_email_relogin_invalidates_prior_exhaustion(self):
        origin = 'a@example.com'
        self.service.state.setting(auto_relay=True)
        self.exhaust(origin)
        atomic_bytes(self.paths.auth, test_core.auth(origin, {'user_id': 'new-login'}))
        with patch.object(self.service, '_switch') as switch:
            self.assertEqual(self.service.auto_relay_on_usage_limit(origin)['reason'], 'confirm_quota')
            self.assertEqual(self.service.auto_relay_if_needed()['reason'], 'refreshing_candidates')
            self.wait()
            switch.assert_not_called()

    def test_auto_relay_cannot_use_cached_target_quota_after_transient_error(self):
        origin, target = 'a@example.com', 'b@example.com'
        self.service.state.setting(auto_relay=True)
        self.exhaust(origin)
        self.query.codes[target] = 503
        with patch.object(self.service, 'runner') as runner:
            self.assertTrue(self.service.auto_relay_if_needed()['accepted'])
            self.wait()
            runner.assert_not_called()
        self.assertEqual(self.accounts.current(), origin)

    def test_source_query_failure_cannot_trigger_either_automatic_route(self):
        origin = 'a@example.com'
        self.service.state.setting(auto_relay=True)
        self.exhaust(origin)
        for code in ('network', 503):
            with self.subTest(code=code), patch.object(self.service, '_switch') as switch:
                self.query.codes[origin] = code
                self.service._refresh(origin)
                self.assertEqual(self.service.auto_relay_on_usage_limit(origin)['reason'], 'confirm_quota')
                self.service.auto_relay_if_needed()
                self.wait()
                switch.assert_not_called()

    def test_manual_recovery_request_overrides_per_account_automation_preferences(self):
        self.select_both()
        self.service.set_auto_relay_account('a@example.com', False)
        self.service.set_auto_relay_account('c@example.com', False)
        self.refresh()
        with patch('nx.desktop.chatgpt_running', return_value=True):
            result = self.service.relay_when_recovered()
        self.assertTrue(result['accepted'])
        self.assertEqual(result['source'], 'recovery')
        self.wait()
        self.assertEqual(self.accounts.current(), 'c@example.com')

    def test_recovery_request_carries_on_with_the_desktop_closed(self):
        self.select_both()
        self.refresh()
        with patch('nx.desktop.chatgpt_running', return_value=False):
            result = self.service.relay_when_recovered()
        self.assertTrue(result['accepted'])
        self.assertEqual(result['source'], 'recovery')
        self.wait()
        self.assertEqual(self.accounts.current(), 'c@example.com')

    def test_targeted_cancellation_leaves_the_other_choice(self):
        self.select_both()
        self.service.cancel_relay_pick('b@example.com')
        self.assertEqual(self.choices(), (None, 'c@example.com'))
        self.service.set_relay_pick('b@example.com')
        self.service.cancel_relay_pick('c@example.com')
        self.assertEqual(self.choices(), ('b@example.com', None))

    def test_failed_manual_switch_preserves_both_choices(self):
        self.select_both()
        with patch.object(self.service, 'runner', side_effect=RuntimeError('fixture failure')):
            self.assertTrue(self.service.switch('b@example.com')['accepted'])
            self.wait()
        self.assertFalse(self.service.last_result['ok'])
        self.assertEqual(self.choices(), ('b@example.com', 'c@example.com'))
        self.assertEqual(self.accounts.current(), 'a@example.com')

    def test_choice_is_consumed_only_after_verified_switch(self):
        self.select_both()
        entered, release = threading.Event(), threading.Event()
        def delayed(*args):
            entered.set()
            release.wait(3)
            self.runner(*args)
        with patch.object(self.service, 'runner', side_effect=delayed):
            self.assertTrue(self.service.switch('b@example.com')['accepted'])
            try:
                self.assertTrue(entered.wait(2))
                self.assertEqual(self.choices(), ('b@example.com', 'c@example.com'))
            finally:
                release.set()
            self.wait()
        self.assertEqual(self.choices(), (None, 'c@example.com'))
        self.assertEqual(self.service.state.get('relay_wait')['origin'], 'b@example.com')

    def test_recovery_consumes_its_choice_and_keeps_the_next_choice(self):
        self.select_both()
        self.refresh()
        with patch('nx.desktop.chatgpt_running', return_value=True):
            self.assertTrue(self.service.relay_when_recovered()['accepted'])
            self.wait()
        self.assertEqual(self.accounts.current(), 'c@example.com')
        self.assertEqual(self.choices(), ('b@example.com', None))

    def test_failed_recovery_keeps_both_choices(self):
        self.select_both()
        self.refresh()
        with patch('nx.desktop.chatgpt_running', return_value=True), \
             patch.object(self.service, 'runner', side_effect=RuntimeError('fixture failure')):
            self.assertTrue(self.service.relay_when_recovered()['accepted'])
            self.wait()
        self.assertFalse(self.service.last_result['ok'])
        self.assertEqual(self.choices(), ('b@example.com', 'c@example.com'))

    def test_external_change_to_another_current_account_keeps_recovery(self):
        self.exhaust()
        self.service.set_relay_pick('c@example.com')
        self.runner('-To', 'b@example.com')
        with patch('nx.desktop.chatgpt_running', return_value=True):
            self.assertEqual(self.service.relay_when_recovered()['reason'], 'waiting')
        self.assertEqual(self.choices(), (None, 'c@example.com'))
        self.assertEqual(self.service.state.get('relay_wait')['origin'], 'b@example.com')

    def test_archiving_one_selected_account_only_cancels_its_selection(self):
        self.select_both()
        self.assertTrue(self.service.remove('b@example.com')['accepted'])
        self.wait()
        self.assertEqual(self.choices(), (None, 'c@example.com'))


if __name__ == '__main__':
    unittest.main()
