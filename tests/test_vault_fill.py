"""Batch e-mail matching that only fills the login material still missing."""
from pathlib import Path
import json
import tempfile
import threading
import unittest
from types import SimpleNamespace
from unittest.mock import Mock, patch

from nx.account_vault import Vault
from nx.core import Service
from nx.vault_fill import FillError, fill, read_records, review, totals
from nx.totp import normalize_secret

SECRET = normalize_secret('JBSWY3DPEHPK3PXP')
OTHER_SECRET = normalize_secret('GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ')


class VaultFillTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.path = Path(temp.name) / 'vault.json'
        self.vault = Vault(self.path)
        self.roster = ['a@example.com', 'b@example.com', 'c@example.com']

    def fill(self, text, **kwargs):
        return fill(text, accounts=self.roster, vault=self.vault, **kwargs)

    def write_service(self):
        service = Service.__new__(Service)
        service.vault = self.vault
        service.vault_error = ''
        service.lock = threading.RLock()
        service.notify = Mock()
        service.accounts = SimpleNamespace(all=lambda: list(self.roster))
        return service

    def test_every_separator_the_clipboard_parser_accepts_is_read_line_by_line(self):
        records, errors = read_records(
            'a@example.com----first-password----' + SECRET + '\n'
            '\n'
            ' b@example.com | pipe-password \n'
            'c@example.com\t2090-01-01T00:00:00Z\n')
        self.assertEqual(errors, [])
        self.assertEqual([record['password'] for record in records],
                         ['first-password', 'pipe-password', '2090-01-01T00:00:00Z'])
        self.assertEqual([record['line'] for record in records], [1, 3, 4])
        self.assertEqual(records[0]['secret'], SECRET)
        self.assertEqual(records[1]['secret'], '')

    def test_matching_is_case_insensitive_and_never_invents_an_account(self):
        self.vault.put('a@example.com', password='saved')
        result = self.fill('A@Example.com----new\nnobody@example.com----other')
        self.assertEqual([(row['email'], row['account']) for row in result['rows']],
                         [('a@example.com', True), ('nobody@example.com', False)])
        self.assertEqual((result['matched'], result['unmatched'], result['filling']), (1, 1, 0))
        self.assertIsNone(self.vault.get('nobody@example.com'))

    def test_saved_password_and_secret_are_preserved_unless_replacement_is_asked_for(self):
        self.vault.put('a@example.com', password='kept', secret=SECRET, label='主力')
        kept = self.fill('a@example.com----replacement----' + OTHER_SECRET)
        self.assertEqual(kept['rows'][0]['fills'], [])
        self.assertEqual(kept['rows'][0]['kept'], ['password', 'secret'])
        self.assertEqual(kept['complete'], 1)
        replaced = self.fill('a@example.com----replacement----' + OTHER_SECRET, replace=True)
        self.assertEqual(replaced['rows'][0]['fills'], ['password', 'secret'])
        self.assertEqual(replaced['rows'][0]['kept'], [])

    def test_only_missing_fields_are_written_and_the_rest_stays_intact(self):
        self.vault.put('a@example.com', secret=SECRET, label='主力', recovery_codes='R-1')
        self.vault.put('b@example.com', password='kept-password')
        service = self.write_service()
        result = service.vault_fill_apply({'text': '\n'.join((
            'a@example.com----only-password----' + OTHER_SECRET,
            'b@example.com----new-password----' + SECRET,
            'c@example.com----third-password',
        ))})
        self.assertTrue(result['ok'])
        self.assertEqual(result['written'], 3)
        a = Vault(self.path).get('a@example.com')
        self.assertEqual((a.password, a.secret, a.label, a.recovery_codes),
                         ('only-password', SECRET, '主力', 'R-1'))
        b = Vault(self.path).get('b@example.com')
        self.assertEqual((b.password, b.secret), ('kept-password', SECRET))
        c = Vault(self.path).get('c@example.com')
        self.assertEqual((c.password, c.secret), ('third-password', ''))
        service.notify.assert_called_once()

    def test_already_complete_accounts_write_nothing_and_are_not_announced(self):
        self.vault.put('a@example.com', password='kept', secret=SECRET)
        before = self.path.read_bytes()
        service = self.write_service()
        result = service.vault_fill_apply({'text': 'a@example.com----other----' + OTHER_SECRET})
        self.assertEqual(result, {'ok': False, 'error': '没有可以补全的资料'})
        self.assertEqual(self.path.read_bytes(), before)
        self.assertEqual(service.vault_fill_preview(
            {'text': 'a@example.com----other----' + OTHER_SECRET})['complete'], 1)
        service.notify.assert_not_called()

    def test_review_and_apply_never_return_a_value(self):
        self.vault.put('a@example.com', password='kept')
        service = self.write_service()
        for method in ('vault_fill_preview', 'vault_fill_apply'):
            text = getattr(service, method)({'text': 'a@example.com----kept----' + SECRET})['ok']
            self.assertTrue(text)
        preview = service.vault_fill_preview({'text': 'a@example.com----plain-password----' + SECRET})
        self.assertNotIn('plain-password', json.dumps(preview, ensure_ascii=False))
        self.assertNotIn(SECRET, json.dumps(preview, ensure_ascii=False))

    def test_a_failed_batch_keeps_the_previous_vault_bytes(self):
        self.vault.put('a@example.com', password='before')
        before = self.path.read_bytes()
        with patch.object(self.vault, '_save', side_effect=OSError('fixture')):
            with self.assertRaises(FillError):
                self.fill('a@example.com----after\nb@example.com----after', commit=True)
        self.assertEqual(self.path.read_bytes(), before)
        self.assertEqual(self.vault.get('a@example.com').password, 'before')
        self.assertIsNone(self.vault.get('b@example.com'))

    def test_duplicate_lines_keep_the_first_and_report_the_rest(self):
        rows, errors, writes = review('a@example.com----first\na@example.com----second',
                                      accounts=self.roster, vault=self.vault)
        self.assertEqual([row['email'] for row in rows], ['a@example.com'])
        self.assertEqual(errors, [{'line': 2, 'email': 'a@example.com', 'problem': '同一邮箱重复，保留第一行'}])
        self.assertEqual(writes, [{'email': 'a@example.com', 'password': 'first'}])

    def test_unreadable_lines_are_reported_without_losing_the_good_ones(self):
        result = self.fill('a@example.com----good\nno separator here\na@example.com----good----123456\n'
                           'b@example.com----good----' + SECRET)
        self.assertEqual([error['line'] for error in result['errors']], [2, 3])
        self.assertEqual(result['filling'], 2)
        self.assertEqual(result['password'], 2)
        self.assertEqual(result['secret'], 1)

    def test_a_redemption_column_is_not_written_as_a_2fa_seed(self):
        result = self.fill('a@example.com----good----https://example.com/redeem?code=1')
        row = result['rows'][0]
        self.assertEqual(row['fills'], ['password'])
        self.assertEqual(row['problem'], '第 3 项不是 2FA 密钥')
        self.assertFalse(row['has_secret'])

    def test_empty_or_oversized_input_is_rejected_by_the_service(self):
        service = self.write_service()
        self.assertFalse(service.vault_fill_preview({'text': '   \n '})['ok'])
        self.assertFalse(service.vault_fill_preview({'text': 'a' * (64 * 1024 + 1)})['ok'])
        self.assertFalse(service.vault_fill_apply({'text': 'nobody@example.com----only'})['ok'])
        service.notify.assert_not_called()

    def test_more_lines_than_the_vault_holds_is_refused_early(self):
        text = '\n'.join(f'a{index}@example.com----p' for index in range(201))
        with self.assertRaises(FillError):
            read_records(text)

    def test_totals_count_accounts_and_fields_separately(self):
        self.vault.put('a@example.com', secret=SECRET)
        rows, _, _ = review('a@example.com----p1\nb@example.com----p2----' + OTHER_SECRET,
                            accounts=self.roster, vault=self.vault)
        self.assertEqual(totals(rows), {'matched': 2, 'unmatched': 0, 'filling': 2, 'complete': 0,
                                        'password': 2, 'secret': 1})


if __name__ == '__main__':
    unittest.main()