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
from nx.remote_bridge import MobileBridge, account_id, masked_name, plan_label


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
                 preferences_result=None):
        self.accounts = Accounts(current, *others) if current else Accounts('', *others)
        self.state = State(cache={'accounts': list(cache)}, account_meta=meta or {},
                           settings=settings or {})
        self.lock = threading.RLock()
        self.operation = operation
        self.resumer = Mock()
        self.resumer.summary.return_value = resume
        self.switch = Mock(return_value=switch_result if switch_result is not None else {'ok': True, 'accepted': True})
        self.set_preferences = Mock(return_value=preferences_result if preferences_result is not None else {'ok': True})


def quota(used, minutes, resets_in=3600, label=''):
    return {'label': label or ('5h' if minutes == 300 else '周'), 'duration_mins': minutes,
            'used': used, 'resets_at': time.time() + resets_in, 'token': 'secret-token',
            'password': 'password-value', 'secret': 'JBSWY3DPEHPK3PXP'}


def account(email, used=40, minutes=300):
    return {'email': email, 'plan': 'plus', 'ok': True, 'fetched_at': time.time(),
            'windows': [quota(used, minutes)], 'access_token': 'secret-token',
            'password': 'password-value', 'totp_secret': 'JBSWY3DPEHPK3PXP'}


class StatusTests(unittest.TestCase):
    def test_status_reports_quota_plan_and_continuation_without_credentials(self):
        service = Service(others=['backup@example.com'], cache=[account('work-01@example.com', 38),
                                                              account('backup@example.com', 79, 10080)],
                          meta={'work-01@example.com': {'alias': '工作 01'}},
                          settings={'task_continuation': True, 'auto_relay': False},
                          resume={'id': 'r1', 'phase': 'resuming', 'done': 1, 'failed': 0, 'total': 2})
        status = MobileBridge(service).status()
        self.assertTrue(status['ok'])
        self.assertEqual(status['current']['name'], '工作 01')
        self.assertEqual(status['current']['plan'], 'Plus')
        self.assertEqual([window['label'] for window in status['current']['windows']], ['5h'])
        self.assertAlmostEqual(status['current']['windows'][0]['remaining'], 62.0, places=1)
        self.assertGreater(status['current']['windows'][0]['resetIn'], 3000)
        self.assertTrue(status['resume']['enabled'])
        self.assertFalse(status['resume']['autoRelay'])
        self.assertEqual(status['resume']['activity']['total'], 2)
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

    def test_switching_state_names_the_target_once(self):
        service = Service(others=['backup@example.com'],
                          cache=[account('work-01@example.com'), account('backup@example.com')],
                          operation={'kind': 'switch', 'target': 'backup@example.com',
                                     'phase': '正在保存当前快照'})
        status = MobileBridge(service).status()
        self.assertTrue(status['switching']['active'])
        self.assertEqual(status['switching']['target'], 'b***@example.com')
        self.assertEqual(status['switching']['phase'], '正在保存当前快照')
        self.assertNotIn('backup@example.com', json.dumps(status, ensure_ascii=False))

    def test_account_ids_are_stable_and_opaque(self):
        first = account_id('work-01@example.com')
        self.assertEqual(first, account_id('work-01@example.com'))
        self.assertNotEqual(first, account_id('backup@example.com'))
        self.assertEqual(len(first), 16)
        self.assertNotIn('@', first)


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