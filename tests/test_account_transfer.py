"""One account's own export and import: standard JSON, the shared line parser,
and the e-mail guard that keeps a page from writing into another account."""
import json
from pathlib import Path
import tempfile
import threading
import unittest
from types import SimpleNamespace
from unittest.mock import Mock

from nx.account_transfer import (TransferError, credential_text, filename, import_credential,
                                 import_login, login_line, parse_login)
from nx.account_vault import Vault
from nx.backup import Backups, JOURNAL
from nx.credential_import import read_files
from nx.credentials import read_credential_bytes, write_credential_bytes
from nx.storage import Accounts, Paths, State
from test_backup import auth

SECRET = 'JBSWY3DPEHPK3PXP'
OTHER_SECRET = 'GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ'
ACCOUNT = 'main@example.com'


def service(folder, emails=(ACCOUNT,)):
    paths = Paths(folder, folder / 'desktop')
    state = State(paths)
    value = SimpleNamespace(paths=paths, state=state, accounts=Accounts(paths),
                            gate=threading.RLock(), desktop_gate=threading.RLock(),
                            stop=threading.Event(), vault=None, vault_error='',
                            updater=SimpleNamespace(snapshot=lambda: {'status': 'idle'}),
                            notify=Mock())
    value.accounts.write(list(emails))
    value.backups = Backups(value)
    value.vault = Vault(paths.data / 'vault.json')
    return value


class AccountTransferTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.service = service(self.root / 'nx')
        write_credential_bytes(self.service.paths.snapshot(ACCOUNT), auth(ACCOUNT))
        self.service.vault.put(ACCOUNT, password='saved-password', secret=SECRET)

    def write_file(self, name, raw):
        path = self.root / name
        path.write_bytes(raw)
        return path

    # ---- export --------------------------------------------------------
    def test_exported_document_is_the_standard_file_the_importer_reads(self):
        text = credential_text(self.service, ACCOUNT)
        document = json.loads(text)
        self.assertEqual(document['auth_mode'], 'chatgpt')
        self.assertTrue({'id_token', 'access_token', 'refresh_token'} <= set(document['tokens']))
        restored = self.write_file('exported.json', text.encode('utf-8'))
        accounts, issues = read_files([restored])
        self.assertEqual(issues, [])
        self.assertEqual([item.email for item in accounts], [ACCOUNT])
        self.assertEqual(json.loads(accounts[0].raw), document)

    def test_an_account_without_a_readable_credential_is_never_exported(self):
        empty = service(self.root / 'empty')
        with self.assertRaises(TransferError):
            credential_text(empty, ACCOUNT)
        broken = self.service.paths.snapshot(ACCOUNT)
        broken.write_bytes(b'{not json')
        with self.assertRaises(TransferError):
            credential_text(self.service, ACCOUNT)
        incomplete = self.service.paths.snapshot(ACCOUNT)
        write_credential_bytes(incomplete, json.dumps({'tokens': {'access_token': 'x'}}).encode())
        with self.assertRaises(TransferError):
            credential_text(self.service, ACCOUNT)
        write_credential_bytes(incomplete, auth('other@example.com'))
        with self.assertRaises(TransferError):
            credential_text(self.service, ACCOUNT)

    def test_login_line_only_carries_the_material_that_is_saved(self):
        self.assertEqual(login_line(self.service, ACCOUNT),
                         f'{ACCOUNT}----saved-password----{SECRET}')
        self.service.vault.put(ACCOUNT, secret='')
        self.assertEqual(login_line(self.service, ACCOUNT), f'{ACCOUNT}----saved-password')
        self.service.vault.put(ACCOUNT, password='', secret=SECRET)
        # The empty password keeps its column, so the parser reads a 2FA seed.
        self.assertEqual(login_line(self.service, ACCOUNT), f'{ACCOUNT}||{SECRET}')
        self.assertEqual(parse_login(login_line(self.service, ACCOUNT), ACCOUNT),
                         {'password': '', 'secret': SECRET})
        self.service.vault.forget(ACCOUNT)
        with self.assertRaises(TransferError):
            login_line(self.service, ACCOUNT)

    def test_unknown_account_is_refused_everywhere(self):
        for action in (lambda: credential_text(self.service, 'nobody@example.com'),
                       lambda: login_line(self.service, 'nobody@example.com'),
                       lambda: import_login(self.service, 'nobody@example.com', 'password'),
                       lambda: import_credential(self.service, 'nobody@example.com', [])):
            with self.assertRaises(TransferError):
                action()

    def test_export_filename_stays_a_plain_file_name(self):
        name = filename(ACCOUNT, 'json')
        self.assertTrue(name.endswith('.json'))
        self.assertNotIn('@', name)
        self.assertNotIn('/', name)

    # ---- import: the shared line parser -------------------------------
    def test_parse_accepts_the_one_line_formats_the_page_offers(self):
        self.assertEqual(parse_login(f'{ACCOUNT}----p1----{SECRET}', ACCOUNT),
                         {'password': 'p1', 'secret': SECRET})
        self.assertEqual(parse_login(f'{ACCOUNT.upper()}----p1', ACCOUNT), {'password': 'p1', 'secret': ''})
        self.assertEqual(parse_login(f'p1----{SECRET}', ACCOUNT), {'password': 'p1', 'secret': SECRET})
        self.assertEqual(parse_login('only-a-password', ACCOUNT), {'password': 'only-a-password', 'secret': ''})
        self.assertEqual(parse_login(SECRET, ACCOUNT), {'password': '', 'secret': SECRET})
        self.assertEqual(parse_login(f'{ACCOUNT}|p1|{SECRET}', ACCOUNT), {'password': 'p1', 'secret': SECRET})

    def test_a_different_email_is_refused_instead_of_writing(self):
        before = self.service.paths.data.joinpath('vault.json').read_bytes()
        with self.assertRaises(TransferError) as caught:
            import_login(self.service, ACCOUNT, f'other@example.com----p1----{SECRET}')
        self.assertIn('邮箱与当前账号不一致', str(caught.exception))
        self.assertEqual(self.service.paths.data.joinpath('vault.json').read_bytes(), before)
        self.assertEqual(self.service.vault.get(ACCOUNT).password, 'saved-password')

    def test_unusable_input_is_refused_with_a_short_message(self):
        for text, message in (('', '请粘贴账号资料'),
                              ('   \n  ', '请粘贴账号资料'),
                              (f'{ACCOUNT}----p1----{SECRET}\n{ACCOUNT}----p2', '请只粘贴一行账号资料'),
                              (f'{ACCOUNT}----p1----https://example.com/redeem', '第 3 项不是 2FA 密钥'),
                              ('a----b----c----d', '请使用密码、2FA 资料和可选兑换链接')):
            with self.subTest(text=text):
                with self.assertRaises(TransferError) as caught:
                    parse_login(text, ACCOUNT)
                self.assertIn(message, str(caught.exception))

    def test_import_writes_only_this_account_and_keeps_the_unmentioned_field(self):
        self.assertEqual(import_login(self.service, ACCOUNT, f'----{OTHER_SECRET}'),
                         {'ok': True, 'password': False, 'secret': True})
        saved = Vault(self.service.paths.data / 'vault.json').get(ACCOUNT)
        self.assertEqual((saved.password, saved.secret), ('saved-password', OTHER_SECRET))
        self.assertEqual(import_login(self.service, ACCOUNT, 'updated-password'),
                         {'ok': True, 'password': True, 'secret': False})
        saved = Vault(self.service.paths.data / 'vault.json').get(ACCOUNT)
        self.assertEqual((saved.password, saved.secret), ('updated-password', OTHER_SECRET))

    def test_import_creates_the_entry_when_the_vault_has_none(self):
        self.service.vault.forget(ACCOUNT)
        import_login(self.service, ACCOUNT, f'{ACCOUNT}----fresh----{SECRET}')
        saved = Vault(self.service.paths.data / 'vault.json').get(ACCOUNT)
        self.assertEqual((saved.password, saved.secret), ('fresh', SECRET))

    # ---- import: the standard credential file -------------------------
    def test_credential_import_replaces_only_the_matching_snapshot(self):
        other = 'second@example.com'
        self.service.accounts.write([ACCOUNT, other])
        write_credential_bytes(self.service.paths.snapshot(other), auth(other))
        before = self.service.paths.snapshot(other).read_bytes()
        refreshed = self.write_file('refreshed.json', auth(ACCOUNT, 'new-workspace'))
        result = import_credential(self.service, ACCOUNT, [str(refreshed)])
        self.assertEqual(result, {'ok': True, 'email': ACCOUNT})
        stored = json.loads(read_credential_bytes(self.service.paths.snapshot(ACCOUNT)))
        self.assertEqual(stored['tokens']['account_id'], 'new-workspace')
        self.assertEqual(self.service.paths.snapshot(other).read_bytes(), before)
        self.assertEqual(self.service.accounts.all(), [ACCOUNT, other])
        self.assertFalse((self.service.paths.data / JOURNAL).exists())

    def test_a_credential_for_another_account_is_refused(self):
        before = read_credential_bytes(self.service.paths.snapshot(ACCOUNT))
        foreign = self.write_file('foreign.json', auth('other@example.com'))
        with self.assertRaises(TransferError) as caught:
            import_credential(self.service, ACCOUNT, [str(foreign)])
        self.assertIn('所选凭据与当前账号不一致', str(caught.exception))
        self.assertEqual(read_credential_bytes(self.service.paths.snapshot(ACCOUNT)), before)

    def test_only_one_file_with_one_account_is_accepted(self):
        first = self.write_file('first.json', auth(ACCOUNT))
        second = self.write_file('second.json', auth('other@example.com'))
        batch = self.write_file('batch.json', b'[' + auth(ACCOUNT) + b',' + auth('other@example.com') + b']')
        for paths, message in (([str(first), str(second)], '请选择一个 JSON 文件'),
                               ([str(batch)], '请选择单个账号的登录凭据'),
                               ([str(self.root / 'missing.json')], '无法读取文件或解密凭据')):
            with self.subTest(paths=paths):
                with self.assertRaises(TransferError) as caught:
                    import_credential(self.service, ACCOUNT, paths)
                self.assertIn(message, str(caught.exception))


if __name__ == '__main__':
    unittest.main()