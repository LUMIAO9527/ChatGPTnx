"""Synthetic JSON login credentials and real local snapshot transactions."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from test_backup import auth, service
from nx.backup import Backups, JOURNAL
from nx.credential_import import CredentialImport, read_files
from nx.credentials import read_credential_bytes, write_credential_bytes


class CredentialImportTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.service = service(self.root / 'nx')
        self.service.backups = Backups(self.service)
        self.flow = CredentialImport(self.service)

    def write(self, name, raw):
        path = self.root / name
        path.write_bytes(raw)
        return path

    def test_reads_native_single_account_and_same_user_protected_snapshot(self):
        email = 'single@example.com'
        regular = self.write('auth.json', b'\xef\xbb\xbf' + auth(email))
        protected = self.root / 'snapshot.json'
        write_credential_bytes(protected, auth(email))
        accounts, issues = read_files([regular, protected])
        self.assertEqual(issues, [])
        self.assertEqual([item.email for item in accounts], [email, email])
        self.assertEqual(json.loads(accounts[0].raw)['tokens'], json.loads(auth(email))['tokens'])

    def test_multiple_files_isolate_bad_json_and_invalid_array_items(self):
        broken = self.write('broken.json', b'{broken')
        flat = json.loads(auth('flat@example.com'))['tokens']
        wrapped = self.write('wrapped.JSON', json.dumps({'accounts': [
            {'OPENAI_API_KEY': 'synthetic-key'}, flat,
            {'email': 'wrong@example.com', **flat}, {'tokens': {'access_token': 'incomplete'}},
        ]}).encode())
        batch = self.write('batch.json', b'[' + auth('batch@example.com') + b']')
        accounts, issues = read_files([broken, wrapped, batch, self.root / 'missing.json'])
        self.assertEqual([item.email for item in accounts], ['flat@example.com', 'batch@example.com'])
        self.assertEqual([item['source'] for item in issues], [
            'broken.json', 'wrapped.JSON · 第 1 项', 'wrapped.JSON · 第 3 项',
            'wrapped.JSON · 第 4 项', 'missing.json',
        ])
        self.assertNotIn('synthetic-', str(issues))

    def test_duplicates_and_conflicts_preserve_first_and_existing_snapshots(self):
        existing = 'existing@example.com'
        self.service.accounts.write([existing])
        write_credential_bytes(self.service.paths.snapshot(existing), auth(existing))
        archive = self.service.paths.snapshots / 'removed' / 'archived.test.json'
        write_credential_bytes(archive, auth('archived@example.com'))
        source = self.write('batch.json', b'[' + b','.join([
            auth(existing.upper()), auth('archived@example.com'), auth('new@example.com'),
            auth('new@example.com'), auth('NEW@example.com', 'other-workspace'),
        ]) + b']')
        result = self.flow.review([source])
        self.assertEqual([item['email'] for item in result['accounts']], ['new@example.com'])
        self.assertEqual([item['problem'] for item in result['issues']], [
            '此设备已保存该账号或同邮箱凭据', '此设备已保存该账号或同邮箱凭据',
            '本批次重复账号', '本批次同邮箱凭据冲突，保留第一项',
        ])
        self.flow.save()
        self.assertEqual(self.service.accounts.all(), [existing, 'new@example.com'])
        self.assertEqual(read_credential_bytes(self.service.paths.snapshot(existing)), auth(existing))
        self.assertEqual(read_credential_bytes(archive), auth('archived@example.com'))

    def test_save_rechecks_conflicts_and_writes_other_accounts(self):
        first, second, third = ('first@example.com', 'second@example.com', 'third@example.com')
        paths = [self.write(f'{index}.json', auth(email)) for index, email in enumerate((first, second, third))]
        self.service.paths.home.mkdir()
        self.service.paths.auth.write_bytes(auth('current@example.com'))
        preview = self.flow.review(paths)
        self.assertEqual(len(preview['accounts']), 3)
        self.assertNotIn('synthetic-', str(preview))
        self.assertEqual(self.service.accounts.all(), [])
        self.service.accounts.write([first])
        result = self.flow.save()
        self.assertEqual(result['added'], 2)
        self.assertEqual(result['issues'][0]['email'], first)
        self.assertEqual(self.service.accounts.all(), [first, second, third])
        for email in (second, third):
            saved = self.service.paths.snapshot(email)
            self.assertNotIn(b'synthetic-refresh', saved.read_bytes())
            self.assertEqual(json.loads(read_credential_bytes(saved))['tokens'], json.loads(auth(email))['tokens'])
        self.assertEqual(self.service.paths.auth.read_bytes(), auth('current@example.com'))
        self.service.notify.assert_called_once()
        self.assertEqual(self.flow.pending, [])

    def test_failed_commit_rolls_back_snapshots_and_can_be_retried(self):
        from nx.backup import atomic_bytes

        email = 'retry@example.com'
        self.flow.review([self.write('retry.json', auth(email))])

        def fail_order(path, data, **kwargs):
            if path == self.service.paths.order:
                raise OSError('synthetic write failure')
            return atomic_bytes(path, data, **kwargs)

        with patch('nx.backup.atomic_bytes', side_effect=fail_order), self.assertRaises(OSError):
            self.flow.save()
        self.assertEqual(self.service.accounts.all(), [])
        self.assertFalse(self.service.paths.snapshot(email).exists())
        self.assertFalse((self.service.paths.data / JOURNAL).exists())
        self.assertEqual(self.flow.save()['added'], 1)
