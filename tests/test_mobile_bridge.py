"""The paired phone's ChatGPTnx endpoints answer with a strict whitelist.

These tests use a stand-in service: no account files, no PowerShell and no
network. They pin down what may cross the boundary (quota, plan, a masked
name) and what never may (addresses, tokens, passwords, 2FA material).
"""
from pathlib import Path
import json
import sys
import threading
import time
import unittest
from unittest.mock import Mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
from nx.remote_bridge import (MobileBridge, account_id, display_name, masked_name, plan_label,
                              redact, resume_activity)


class State(dict):
    def get(self, key, default=None):
        return super().get(key, default)


class Accounts:
    def __init__(self, current, *others):
        self._current = current
        self._all = [current, *others]

    def all(self):
        return list(self._all)

    def current(self):
        return self._current


class Service:
    def __init__(self, *, current='work-01@example.com', others=(), cache=(), meta=None,
                 settings=None, operation=None, resume=None, switch_result=None,
                 preferences_result=None, listening=False):
        self.accounts = Accounts(current, *others) if current else Accounts('', *others)
        self.state = State(cache={'accounts': list(cache)}, account_meta=meta or {},
                           settings=settings or {})
        self.lock = threading.RLock()
        self.operation = operation
        self.resumer = Mock()
        self.resumer.groups.return_value = [resume] if resume else []
        self.switch = Mock(return_value=switch_result if switch_result is not None else {'ok': True, 'accepted': True})
        self.set_preferences = Mock(return_value=preferences_result if preferences_result is not None else {'ok': True})
        self.listening = listening
        self.remote = Mock()
        self.remote.wifi_listening = Mock(side_effect=lambda: self.listening)


def quota(used, minutes, resets_in=3600, label=''):
    return {'label': label or ('5h' if minutes == 300 else '周'), 'duration_mins': minutes,
            'used': used, 'resets_at': time.time() + resets_in, 'token': 'secret-token',
            'password': 'password-value', 'secret': 'JBSWY3DPEHPK3PXP'}


def account(email, used=40, minutes=300):
    return {'email': email, 'plan': 'plus', 'ok': True, 'fetched_at': time.time(),
            'windows': [quota(used, minutes)], 'access_token': 'secret-token',
            'password': 'password-value', 'totp_secret': 'JBSWY3DPEHPK3PXP'}


class StatusTests(unittest.TestCase):
    def test_switch_completion_between_credential_read_and_status_publication(self):
        service = Service(others=['backup@example.com'])
        service.remote.lock = threading.RLock()
        bridge = MobileBridge(service)
        bridge.status()
        service.recent_results = [dict(id='completed', kind='switch', ok=True,
                                       previous=service.accounts.current(), target='backup@example.com')]
        bridge.status()
        service.accounts._current = 'backup@example.com'
        bridge.status()
        service.remote.stop_window.assert_not_called()

    def test_expected_switch_survives_polling_but_external_changes_stop_sharing(self):
        service = Service(others=['backup@example.com'])
        service.remote.lock = threading.RLock()
        bridge = MobileBridge(service)
        bridge.status()
        service.operation = dict(id='work', kind='switch', previous=service.accounts.current(),
                                 target='backup@example.com')
        service.accounts._current = service.operation['target']
        bridge.status()
        service.recent_results = [dict(service.operation, ok=True)]
        service.operation = None
        bridge.status()
        service.remote.stop_window.assert_not_called()
        service.accounts._current = 'work-01@example.com'
        bridge.status()
        service.remote.stop_window.assert_called_once()
        service.accounts._current = 'backup@example.com'
        bridge.status()
        self.assertEqual(service.remote.stop_window.call_count, 2)

    def test_usage_unavailable_when_cache_property_raises(self):
        class UnavailableCache:
            @property
            def reports(self):
                raise RuntimeError('cache unavailable')

        service = Service()
        service.multi_agent_usage = UnavailableCache()
        self.assertIsNone(MobileBridge(service).status()['usage'])

    def test_usage_projects_only_published_weekly_totals(self):
        service = Service()
        bridge = MobileBridge(service)
        self.assertIsNone(bridge.status()['usage'])
        cache = service.multi_agent_usage = Mock()
        cache.reports.result = {'7': {
            'stats': {'codex': {'tokens': '123', 'daily': [
                {'date': time.strftime('%Y-%m-%d'), 'tokens': '23'}]}, 'codex_accounts': {'private': {}}},
            'rows': [{'platform': 'claude', 'tokens': '42', 'name': 'private/path'},
                     {'platform': 'private', 'tokens': '500'}],
            'costs': [{'currency': 'USD', 'amount_min': '1.00', 'amount_max': '2.00',
                       'pricing_status': 'partial', 'unpriced_models': ['private']}]}}
        self.assertEqual(bridge.status()['usage'], {
            'today': 23, 'week': 165, 'agents': {'codex': 123, 'claude': 42},
            'costs': [{'currency': 'USD', 'min': '1.00', 'max': '2.00', 'partial': True}]})
        cache.reports.read.assert_not_called()
        cache.cached_report.assert_not_called()

    def test_status_reports_quota_plan_and_continuation_without_credentials(self):
        service = Service(others=['backup@example.com'], cache=[account('work-01@example.com', 38),
                                                              account('backup@example.com', 79, 10080)],
                          meta={'work-01@example.com': {'alias': '工作 01'}},
                          settings={'task_continuation': True, 'auto_relay': False},
                          resume={'id': 'r1', 'phase': 'resuming', 'done': 1, 'failed': 0, 'blocked': 0, 'waiting': 1, 'total': 2})
        status = MobileBridge(service).status()
        self.assertTrue(status['ok'])
        self.assertEqual(status['current']['name'], '工作 01')
        self.assertEqual(status['current']['plan'], 'Plus')
        self.assertEqual([window['label'] for window in status['current']['windows']], ['5h'])
        self.assertAlmostEqual(status['current']['windows'][0]['remaining'], 62.0, places=1)
        self.assertGreater(status['current']['windows'][0]['resetIn'], 3000)
        self.assertTrue(status['resume']['enabled'])
        self.assertFalse(status['resume']['autoRelay'])
        self.assertEqual(status['resume']['latest']['total'], 2)
        self.assertEqual(len(status['accounts']), 2)
        self.assertFalse(status['switching']['active'])
        text = json.dumps(status, ensure_ascii=False)
        for secret in ('work-01@example.com', 'backup@example.com', 'secret-token',
                       'password-value', 'JBSWY3DPEHPK3PXP'):
            self.assertNotIn(secret, text)

    def test_masked_names_and_plan_labels_cover_unknown_values(self):
        self.assertEqual(masked_name('someone@example.com'), 's***@example.com')
        self.assertEqual(masked_name('local-only'), 'l***')
        self.assertEqual(masked_name(''), '****')
        self.assertEqual(plan_label('prolite'), 'Pro')
        self.assertEqual(plan_label('mystery'), '其他')
        self.assertEqual(plan_label(None), '待查询')
        service = Service(current='someone@example.com', cache=[account('someone@example.com')])
        status = MobileBridge(service).status()
        self.assertEqual(status['current']['name'], 's***@example.com')
        self.assertNotIn('someone@example.com', json.dumps(status))

    def test_unreadable_quota_is_missing_not_zero(self):
        broken = {'email': 'work-01@example.com', 'plan': 'unknown', 'ok': False,
                  'windows': [{'label': '5h', 'used': 'n/a', 'resets_at': 'later'}]}
        service = Service(cache=[broken])
        status = MobileBridge(service).status()
        self.assertEqual(status['current']['windows'], [])
        self.assertEqual(status['current']['plan'], '待查询')

    def test_stale_and_reset_quota_is_never_current(self):
        for field in ('stale','reset'):
            row = account('work-01@example.com')
            if field=='stale':
                row['fetched_at'] -= 900
            else:
                row['windows'][0]['resets_at'] -= 7200
            status = MobileBridge(Service(cache=[row])).status()
            self.assertFalse(status['current']['available'])
            self.assertEqual(status['current']['windows'], [])

    def test_switching_state_names_the_target_once(self):
        service = Service(others=['backup@example.com'],
                          cache=[account('work-01@example.com'), account('backup@example.com')],
                          operation={'kind': 'switch', 'target': 'backup@example.com',
                                     'phase': '正在切号'})
        status = MobileBridge(service).status()
        self.assertTrue(status['switching']['active'])
        self.assertEqual(status['switching']['target'], 'b***@example.com')
        self.assertEqual(status['switching']['phase'], '正在切号')
        self.assertNotIn('backup@example.com', json.dumps(status, ensure_ascii=False))

    def test_account_ids_are_stable_and_opaque(self):
        first = account_id('work-01@example.com')
        self.assertEqual(first, account_id('work-01@example.com'))
        self.assertNotEqual(first, account_id('backup@example.com'))
        self.assertEqual(len(first), 16)
        self.assertNotIn('@', first)

    def test_an_alias_that_holds_a_mailbox_is_still_masked(self):
        service = Service(others=['backup@example.com'],
                          meta={'work-01@example.com': {'alias': '工作 work-01@example.com'},
                                'backup@example.com': {'alias': 'backup@example.com'}},
                          cache=[account('work-01@example.com'), account('backup@example.com')])
        status = MobileBridge(service).status()
        names = [row['name'] for row in status['accounts']]
        self.assertEqual(names, ['工作 w***@example.com', 'b***@example.com'])
        text = json.dumps(status, ensure_ascii=False)
        self.assertNotIn('work-01@example.com', text)
        self.assertNotIn('backup@example.com', text)
        self.assertEqual(display_name('', 'work-01@example.com'), 'w***@example.com')
        self.assertEqual(display_name('普通别名', 'work-01@example.com'), '普通别名')
        self.assertEqual(display_name('a@b.c 与 d@e.f', ''), 'a***@b.c 与 d***@e.f')
        self.assertEqual(redact('联系 backup@example.com 或 local-only'), '联系 b***@example.com 或 local-only')

    def test_an_address_with_slash_or_quotes_in_its_local_part_is_masked(self):
        # '/' is legal in an address local part; a narrowing character class
        # used to let such an address through untouched.
        for address, expected in (('a/@example.invalid', 'a***@example.invalid'),
                                  ('/a@example.invalid', 'a***@example.invalid'),
                                  ("o'brien@example.invalid", 'o***@example.invalid'),
                                  ('first.last+tag@example.invalid', 'f***@example.invalid'),
                                  ('x=y@example.invalid', 'x***@example.invalid')):
            with self.subTest(address=address):
                self.assertEqual(redact(address), expected)
                self.assertNotIn(address.split('@')[0], expected.replace('***', ''))
        service = Service(meta={'work-01@example.com': {'alias': '工作 a/@example.invalid'}},
                          cache=[account('work-01@example.com')])
        status = MobileBridge(service).status()
        self.assertEqual(status['current']['name'], '工作 a***@example.invalid')
        self.assertNotIn('a/@example.invalid', json.dumps(status, ensure_ascii=False))

    def test_resume_activity_never_carries_an_address_or_internal_id(self):
        service = Service(others=['backup@example.com'],
                          cache=[account('work-01@example.com'), account('backup@example.com')],
                          resume={'id': 'waiting:backup@example.com', 'phase': 'waiting_account',
                                  'done': 0, 'failed': 0, 'blocked': 0, 'waiting': 2, 'total': 2})
        status = MobileBridge(service).status()
        activity = status['resume']['latest']
        self.assertEqual(activity, {'phase': 'waiting_account', 'label': '等待账号',
                                    'done': 0, 'failed': 0, 'blocked': 0, 'waiting': 2, 'updatedAt': 0, 'total': 2})
        text = json.dumps(status, ensure_ascii=False)
        self.assertNotIn('backup@example.com', text)
        self.assertNotIn('waiting:', text)
        self.assertEqual(resume_activity({'id': 'r1', 'phase': 'resuming', 'done': 3,
                                          'failed': 1, 'blocked': 1, 'waiting': 0, 'updatedAt': 0, 'total': 5}),
                         {'phase': 'resuming', 'label': '正在接续', 'done': 3, 'failed': 1,
                          'blocked': 1, 'waiting': 0, 'updatedAt': 0, 'total': 5})
        self.assertIsNone(resume_activity({'phase': 'unknown_phase'}))
        self.assertIsNone(resume_activity(None))
        self.assertIsNone(resume_activity('waiting:backup@example.com'))

    def test_latest_blocked_and_older_active_are_distinct(self):
        service = Service()
        service.resumer.groups.return_value = [
            dict(phase='failed', blocked=2, waiting=0, done=0, failed=0, total=2, updated_at=1),
            dict(phase='resuming', blocked=1, waiting=1, done=1, failed=1, total=4)]
        resume = MobileBridge(service).status()['resume']
        service.resumer.groups.assert_called_once_with(False)
        self.assertEqual(resume['latest']['label'], '需处理')
        self.assertEqual(resume['active']['waiting'], 1)

    def test_status_reports_whether_a_lan_listener_is_open(self):
        for listening in (True, False):
            service = Service(cache=[account('work-01@example.com')], listening=listening)
            status = MobileBridge(service).status()
            self.assertIs(status['wifiListening'], listening)
            service.remote.wifi_listening.assert_called_with()
        service = Service(cache=[account('work-01@example.com')])
        service.remote.wifi_listening.side_effect = OSError('gone')
        self.assertIs(MobileBridge(service).status()['wifiListening'], False)
        del service.remote
        self.assertIs(MobileBridge(service).status()['wifiListening'], False)


class WriteTests(unittest.TestCase):
    def setUp(self):
        self.service = Service(others=['backup@example.com'],
                               cache=[account('work-01@example.com'), account('backup@example.com')])
        self.bridge = MobileBridge(self.service)

    def test_switch_uses_the_safe_gate_and_rejects_unknown_ids(self):
        wanted = account_id('backup@example.com')
        result = self.bridge.switch({'id': wanted})
        self.service.switch.assert_called_once_with('backup@example.com')
        self.assertEqual(result['target'], 'b***@example.com')
        self.assertTrue(result['accepted'])
        self.assertNotIn('backup@example.com', json.dumps(result, ensure_ascii=False))
        for payload in ({'id': 'nope'}, {'id': ''}, {}, {'id': 7}, {'id': wanted.upper() + '00'}):
            self.assertFalse(self.bridge.switch(payload)['ok'])

    def test_refused_switch_never_leaks_the_address_in_its_reason(self):
        self.service.switch.return_value = {'ok': False,
                                            'error': '目标账号 backup@example.com 的凭据不匹配'}
        result = self.bridge.switch({'id': account_id('backup@example.com')})
        self.assertTrue(result['ok'])
        self.assertFalse(result['accepted'])
        self.assertEqual(result['reason'], 'refused')
        self.assertNotIn('backup@example.com', json.dumps(result, ensure_ascii=False))

    def test_resume_toggle_requires_a_boolean(self):
        self.assertTrue(self.bridge.resume({'enabled': True})['ok'])
        self.service.set_preferences.assert_called_once_with({'task_continuation': True})
        self.assertTrue(self.bridge.resume({'enabled': False})['ok'])
        self.assertEqual(self.service.set_preferences.call_args[0][0], {'task_continuation': False})
        for payload in ({'enabled': 'yes'}, {'enabled': 1}, {}, None):
            self.assertFalse(self.bridge.resume(payload)['ok'])
        self.assertEqual(self.service.set_preferences.call_count, 2)

    def test_resume_reports_a_refused_write(self):
        self.service.set_preferences.return_value = {'ok': False, 'error': '设置项或值不合法'}
        result = self.bridge.resume({'enabled': True})
        self.assertFalse(result['ok'])
        self.assertIn('续跑', result['error'])


if __name__ == '__main__':
    unittest.main()