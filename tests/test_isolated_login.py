"""No external processes, OAuth or live credentials."""
import io
import json
import os
from pathlib import Path
import threading
import time
import unittest
from unittest.mock import MagicMock, Mock, patch

import test_core
from nx.core import Service
from nx.credentials import read_credential_bytes
from nx.isolated_login import Session, locate_browser, open_default_browser
from nx.quota import Query, RPCError
from nx.storage import atomic_bytes, fingerprint, identity, strict_login_identity

A, B, C = 'a@example.com', 'b@example.com', 'new@example.com'


@unittest.skipUnless(os.name == 'nt', 'Windows browser associations')
class BrowserSelectionTests(unittest.TestCase):
    chrome = r'C:\Apps With Spaces\Chrome\chrome.exe'
    edge = r'C:\Apps With Spaces\Edge\msedge.exe'
    fallback = r'C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe'

    def selection(self, command, *, protocol='https', installed=None):
        import winreg

        def registry_key(hive, key):
            if key.endswith(fr'\{protocol}\UserChoice'):
                value = ('TestBrowser', winreg.REG_SZ)
            elif key == r'TestBrowser\shell\open\command':
                value = (command, winreg.REG_SZ)
            else:
                raise FileNotFoundError(key)
            return MagicMock(__enter__=Mock(return_value=value))

        installed = installed if installed is not None else [self.chrome, self.edge, self.fallback]
        with patch.dict(os.environ, {'ProgramFiles(x86)': r'C:\Program Files (x86)'}), \
                patch.object(winreg, 'OpenKey', side_effect=registry_key), \
                patch.object(winreg, 'QueryValueEx', side_effect=lambda key, _: key), \
                patch('pathlib.Path.is_file', autospec=True, side_effect=lambda path: str(path) in installed):
            return locate_browser()

    def test_default_chrome_wins_even_with_edge_installed(self):
        self.assertEqual(self.selection(f'"{self.chrome}" --single-argument %1'), self.chrome)

    def test_default_edge_wins_over_fallback_path(self):
        self.assertEqual(self.selection(f'"{self.edge}" "%1"'), self.edge)

    def test_http_association_when_https_is_missing(self):
        self.assertEqual(self.selection(f'"{self.chrome}" "%1"', protocol='http'), self.chrome)

    def test_unsupported_or_ambiguous_commands_use_known_fallback(self):
        for command in (r'"C:\Apps\firefox.exe" "%1"', f'{self.chrome} "%1"',
                        r'cmd.exe /c "C:\Apps\chrome.exe" "%1"',
                        r'"\\untrusted\share\chrome.exe" "%1"'):
            with self.subTest(command=command):
                self.assertEqual(self.selection(command), self.fallback)

    def test_missing_default_executable_uses_known_fallback(self):
        self.assertEqual(self.selection(f'"{self.chrome}" "%1"', installed=[self.fallback]), self.fallback)


class IsolationTests(unittest.TestCase):
    def setUp(self):
        f = test_core.Fixture()
        f.setUp()
        self.addCleanup(f.doCleanups)
        self.addCleanup(f.tearDown)
        self.s, self.paths, self.wait = f.service, f.paths, f.wait
        self.client = Mock()
        self.s.query = Query(self.paths, lambda: {}, client=self.client)
        self.s.runner = Mock(wraps=f.runner)
        mock = patch('nx.core.Session')
        self.session_cls = mock.start()
        self.session = self.session_cls.return_value
        self.addCleanup(mock.stop)

    def response(self, email):
        def window(seconds):
            return dict(used_percent=5, limit_window_seconds=seconds, reset_at=int(time.time()) + seconds)
        return dict(email=email.upper(), account_id='fixture-' + email, plan_type='plus',
                    rate_limit=dict(primary_window=window(18000), secondary_window=window(604800)))

    def start(self, email, reauth=False):
        self.raw = test_core.auth(email, {'chatgpt_plan_type': 'plus'})
        self.session.poll.return_value = self.raw
        self.client.get.return_value = self.response(email)
        result = self.s.reauth_start(B) if reauth else self.s.add_start()
        self.assertTrue(result.get('accepted'))
        self.wait()
        self.assertTrue(self.s._isolated_login_active(), self.s.last_error)

    def finish(self):
        self.assertTrue(self.s.tick_login())
        self.wait()

    def test_add_and_existing_update_keep_current(self):
        before = self.paths.auth.read_bytes()
        for email in (C, B):
            self.start(email)
            self.finish()
            self.assertIsNone(self.s.last_error)
            self.assertEqual(self.s.login_result['created'], email == C)
            self.assertTrue(self.s.login_result['quota_ok'])
            self.assertEqual(read_credential_bytes(self.paths.snapshot(email)), self.raw)
            self.assertEqual(self.paths.auth.read_bytes(), before)
            self.assertEqual(self.s.accounts.all().count(email), 1)
        self.assertEqual(self.s.state.get('settings')['early_anchor_accounts'], [C])
        self.s.runner.assert_not_called()

    def test_no_current_then_explicit_switch(self):
        self.paths.auth.unlink()
        self.start(C)
        self.finish()
        self.assertFalse(self.paths.auth.exists())
        self.assertIsNone(self.s.accounts.current())
        self.s.runner.assert_not_called()
        self.assertTrue(self.s.switch(C)['accepted'])
        self.wait()
        self.assertEqual(self.s.accounts.current(), C)

    def test_wrong_account_and_current_are_rejected(self):
        for email, reauth in ((A, False), (C, True)):
            self.start(email, reauth)
            self.finish()
            self.assertIsNone(self.s.login_result)
            self.assertIsNone(self.s.state.get('login'))
        self.client.get.assert_not_called()
        self.s.runner.assert_not_called()

    def test_denied_or_wrong_server_identity_never_published(self):
        for error in (401, 403, None):
            self.start(C)
            self.client.get.side_effect = RPCError('denied', error) if error else None
            self.client.get.return_value = self.response(B)
            self.finish()
            self.assertIsNone(self.s.state.get('login'))
            self.assertFalse(self.paths.snapshot(C).exists())
            self.assertFalse((self.paths.data / 'query-policy.json').exists())

    def test_retry_then_reauth_clears_old_policy_and_quota(self):
        self.s.query.policy.failed(B, 'old', 'reauth_required', {})
        self.s._store_quota(dict(email=B, ok=False, paused=True, error_code='reauth_required'))
        self.start(B, True)
        for index, code in enumerate((429, 'network', 'timeout')):
            self.client.get.side_effect = RPCError('retry', code)
            if not index:
                self.finish()
            else:
                self.s.reauth_finish()
                self.wait()
            self.assertEqual(self.s.login_progress['status'], 'retry')
            self.assertFalse(self.s.tick_login())
        self.client.get.side_effect = None
        self.s.reauth_finish()
        self.wait()
        row = next(a for a in self.s.state.get('cache')['accounts'] if a['email'] == B)
        self.assertTrue(row['ok'])
        self.assertFalse(row['paused'])
        self.assertIsNone(row['error_code'])
        self.assertEqual(row['quota_credential'], fingerprint(self.paths.snapshot(B)))
        self.assertTrue(self.s.query.policy.status(B, 'old')['ready'])
        self.assertEqual(self.s.accounts.current(), A)

    def test_reject_external_changes(self):
        for change in ('current', 'snapshot', 'roster'):
            self.start(B, True)
            if change == 'current':
                atomic_bytes(self.paths.auth, test_core.auth(B))
            elif change == 'snapshot':
                atomic_bytes(self.paths.snapshot(B), test_core.auth(B, {'revision': 2}))
            else:
                self.s.accounts.write([A])
            before = self.paths.snapshot(B).read_bytes()
            self.finish()
            self.assertEqual(before, self.paths.snapshot(B).read_bytes())
            self.assertIsNone(self.s.login_result)
            atomic_bytes(self.paths.auth, test_core.auth(A))

    def test_late_failed_refresh_is_discarded(self):
        def stale(*args, **kwargs):
            atomic_bytes(self.paths.snapshot(B), test_core.auth(B, {'revision': 3}))
            self.s._store_quota(test_core.normalize_limits(test_core.limits(), B))
            return dict(email=B, ok=False, error_code='reauth_required')
        self.s.query.run = stale
        self.s._refresh([B])
        self.assertTrue(self.s.state.get('cache')['accounts'][0]['ok'])

    def test_cancel_interrupts_checking_before_publish(self):
        entered = threading.Event()
        def checking(endpoint, token, workspace, timeout, cancel):
            entered.set()
            cancel.wait(2)
            return self.response(C)
        self.start(C)
        self.client.get.side_effect = checking
        self.s.tick_login()
        self.assertTrue(entered.wait(2))
        self.s.add_cancel()
        self.wait()
        self.assertFalse(self.paths.snapshot(C).exists())
        self.assertIsNone(self.s.state.get('login'))
        self.s.runner.assert_not_called()

    def test_current_reauth_updates_live_and_snapshot_without_cutting_session(self):
        before = self.paths.auth.read_bytes()
        raw = test_core.auth(A, {'chatgpt_plan_type': 'plus'})
        self.session.poll.return_value = raw
        self.client.get.return_value = self.response(A)
        result = self.s.reauth_start(A)
        self.assertTrue(result.get('accepted'), result)
        self.wait()
        self.assertTrue(self.s._isolated_login_active(), self.s.last_error)
        self.assertEqual(self.paths.auth.read_bytes(), before)
        self.assertEqual(self.s.accounts.current(), A)
        self.assertIsNone(self.s.state.get('reauth'))
        self.s.runner.assert_not_called()
        self.assertTrue(self.s.tick_login())
        self.wait()
        self.assertIsNone(self.s.last_error)
        self.assertEqual(read_credential_bytes(self.paths.snapshot(A)), raw)
        self.assertEqual(self.paths.auth.read_bytes(), raw)
        self.assertEqual(self.s.accounts.current(), A)
        self.assertEqual(self.s.login_result['email'], A)
        self.assertEqual(self.s.login_result['kind'], 'reauth')
        self.assertEqual(self.s.login_result['message'], '登录已验证并保存')

    def test_current_reauth_credential_survives_switch_roundtrip(self):
        raw = test_core.auth(A, {'chatgpt_plan_type': 'plus', 'revision': 2})
        self.session.poll.return_value = raw
        self.client.get.return_value = self.response(A)
        self.assertTrue(self.s.reauth_start(A).get('accepted'))
        self.wait()
        self.assertTrue(self.s.tick_login())
        self.wait()
        self.assertIsNone(self.s.last_error)
        self.assertEqual(read_credential_bytes(self.paths.snapshot(A)), raw)
        self.assertEqual(self.paths.auth.read_bytes(), raw)
        self.assertTrue(self.s.switch(B)['accepted'])
        self.wait(15)
        self.assertIsNone(self.s.last_error)
        self.assertEqual(self.s.accounts.current(), B)
        self.assertEqual(read_credential_bytes(self.paths.snapshot(A)), raw)
        self.assertTrue(self.s.switch(A)['accepted'])
        self.wait(15)
        self.assertIsNone(self.s.last_error)
        self.assertEqual(self.s.accounts.current(), A)
        self.assertEqual(self.paths.auth.read_bytes(), raw)

    def test_current_reauth_consecutive_updates_keep_latest_credential(self):
        for revision in (2, 3):
            raw = test_core.auth(A, {'chatgpt_plan_type': 'plus', 'revision': revision})
            self.session.poll.return_value = raw
            self.client.get.return_value = self.response(A)
            self.assertTrue(self.s.reauth_start(A).get('accepted'))
            self.wait()
            self.assertTrue(self.s.tick_login())
            self.wait()
            self.assertIsNone(self.s.last_error)
            self.assertEqual(read_credential_bytes(self.paths.snapshot(A)), raw)
            self.assertEqual(self.paths.auth.read_bytes(), raw)
            self.assertEqual(self.s.accounts.current(), A)

    def test_current_reauth_live_write_failure_rolls_back_snapshot_and_current(self):
        before_snapshot = self.paths.snapshot(A).read_bytes()
        before_live = self.paths.auth.read_bytes()
        raw = test_core.auth(A, {'chatgpt_plan_type': 'plus', 'revision': 2})
        self.session.poll.return_value = raw
        self.client.get.return_value = self.response(A)
        self.assertTrue(self.s.reauth_start(A).get('accepted'))
        self.wait()
        real_atomic = atomic_bytes

        def fail_live(path, data, **kwargs):
            if Path(path) == self.paths.auth:
                raise OSError('fixture live write failure')
            return real_atomic(path, data, **kwargs)

        with patch('nx.core.atomic_bytes', side_effect=fail_live):
            self.assertTrue(self.s.tick_login())
            self.wait()
        self.assertEqual(self.paths.auth.read_bytes(), before_live)
        self.assertEqual(self.paths.snapshot(A).read_bytes(), before_snapshot)
        self.assertEqual(self.s.accounts.current(), A)
        self.assertIsNone(self.s.login_result)
        self.assertIsNone(self.s.state.get('login'))
        self.assertIn('保存当前账号新凭据失败', self.s.last_error['message'])

    def test_current_reauth_wrong_identity_does_not_overwrite_current_or_snapshot(self):
        before_auth = self.paths.auth.read_bytes()
        before_snapshot = self.paths.snapshot(A).read_bytes()
        self.session.poll.return_value = test_core.auth(B)
        result = self.s.reauth_start(A)
        self.assertTrue(result.get('accepted'), result)
        self.wait()
        self.assertTrue(self.s._isolated_login_active(), self.s.last_error)
        self.assertTrue(self.s.tick_login())
        self.wait()
        self.assertEqual(self.paths.auth.read_bytes(), before_auth)
        self.assertEqual(self.paths.snapshot(A).read_bytes(), before_snapshot)
        self.assertEqual(self.s.accounts.current(), A)
        self.assertIsNone(self.s.login_result)
        self.assertIsNone(self.s.state.get('login'))

    def test_current_reauth_rejects_changed_current_without_overwrite(self):
        before_snapshot = self.paths.snapshot(A).read_bytes()
        self.session.poll.return_value = test_core.auth(A, {'chatgpt_plan_type': 'plus'})
        self.client.get.return_value = self.response(A)
        result = self.s.reauth_start(A)
        self.assertTrue(result.get('accepted'), result)
        self.wait()
        self.assertTrue(self.s._isolated_login_active(), self.s.last_error)
        atomic_bytes(self.paths.auth, test_core.auth(B))
        before_auth = self.paths.auth.read_bytes()
        self.assertTrue(self.s.tick_login())
        self.wait()
        self.assertEqual(self.paths.auth.read_bytes(), before_auth)
        self.assertEqual(self.paths.snapshot(A).read_bytes(), before_snapshot)
        self.assertEqual(self.s.accounts.current(), B)
        self.assertIsNone(self.s.login_result)
        self.assertIsNone(self.s.state.get('login'))

    def test_default_add_keeps_original_session_call_shape(self):
        self.session_cls.reset_mock()
        result = self.s.add_start()
        self.assertTrue(result.get('accepted'), result)
        self.wait()
        self.session_cls.assert_called_once_with(self.paths.data)
        self.assertTrue(self.s._isolated_login_active(), self.s.last_error)
        self.assertTrue(self.s.add_cancel().get('accepted'))
        self.wait()

    def test_explicit_external_browser_is_not_owned_or_cleaned(self):
        server = Mock()
        server.stdin = io.BytesIO()
        result = dict(type='chatgpt', loginId='test', authUrl='https://auth.openai.com/example')
        messages = [dict(id=1, result={}), dict(id=2, result=result),
                    dict(method='account/login/completed', params=dict(loginId='test', success=True))]
        server.stdout = io.BytesIO(b''.join(json.dumps(m).encode()+b'\n' for m in messages))
        opened = Mock(return_value=True)
        session = Session(self.paths.data, browser_mode='external', browser_opener=opened)
        with patch('nx.isolated_login.locate_codex', return_value='codex.cmd'), \
                patch('nx.isolated_login.locate_browser', side_effect=AssertionError('browser lookup must not run')), \
                patch('nx.isolated_login.start_child', return_value=(server, None)) as start, \
                patch('nx.isolated_login.stop_child') as stop, \
                patch.dict(os.environ, OPENAI_API_KEY='fixture'):
            session.start()
            self.assertEqual(start.call_count, 1)
            opened.assert_called_once_with(result['authUrl'])
            self.assertIsNone(session.browser)
            self.assertFalse((session.root / 'browser').exists())
            self.assertTrue((session.root / 'home').exists())
            env = start.call_args.kwargs['env']
            self.assertNotIn('OPENAI_API_KEY', env)
            self.assertEqual(env['CODEX_HOME'], str(session.root / 'home'))
            (session.root / 'home' / 'auth.json').write_bytes(test_core.auth(B))
            self.assertEqual(session.poll(), test_core.auth(B))
            session.close()
            stop.assert_called_once()
            self.assertIs(stop.call_args.args[0][0], server)
            opened.assert_called_once()
            self.assertFalse(session.root.exists())

    def test_explicit_external_browser_failure_leaves_current_and_cleans_private_identity(self):
        server = Mock()
        server.stdin = io.BytesIO()
        result = dict(type='chatgpt', loginId='test', authUrl='https://auth.openai.com/example')
        server.stdout = io.BytesIO(b''.join(
            json.dumps(m).encode() + b'\n' for m in [dict(id=1, result={}), dict(id=2, result=result)]
        ))
        before = self.paths.auth.read_bytes()
        opened = Mock(side_effect=OSError('browser unavailable'))
        session = Session(self.paths.data, browser_mode='external', browser_opener=opened)
        with patch('nx.isolated_login.locate_codex', return_value='codex.cmd'), \
                patch('nx.isolated_login.start_child', return_value=(server, None)) as start, \
                patch('nx.isolated_login.stop_child') as stop, \
                patch.dict(os.environ, OPENAI_API_KEY='fixture'):
            with self.assertRaises(RuntimeError):
                session.start()
            session.close()
            self.assertEqual(start.call_count, 1)
            stop.assert_called_once()
            self.assertFalse((session.root / 'browser').exists())
            self.assertFalse(session.root.exists())
        self.assertEqual(self.paths.auth.read_bytes(), before)
        self.assertEqual(self.s.accounts.current(), A)
        with self.assertRaises(ValueError):
            Session(self.paths.data, browser_mode='invalid')

    def test_external_browser_mode_uses_default_browser_without_profile_choice(self):
        self.assertFalse(self.s.reauth_start(A, browser_mode='invalid')['ok'])
        opener = Mock(return_value=True)
        result = self.s.add_start(browser_mode='external', browser_opener=opener)
        self.assertTrue(result.get('accepted'), result)
        self.wait()
        self.session_cls.assert_called_once_with(self.paths.data, browser_mode='external',
                                                 browser_opener=opener)
        self.assertTrue(self.s._isolated_login_active(), self.s.last_error)
        self.assertTrue(self.s.add_cancel().get('accepted'))
        self.wait()
        self.session_cls.reset_mock()
        with patch('nx.core.open_default_browser', return_value=True) as default_opener:
            result = self.s.add_start(browser_mode='external')
            self.assertTrue(result.get('accepted'), result)
            self.wait()
            self.session_cls.assert_called_once_with(self.paths.data, browser_mode='external',
                                                     browser_opener=default_opener)
            self.assertTrue(self.s.add_cancel().get('accepted'))
            self.wait()

    @unittest.skipUnless(os.name == 'nt', 'Windows default browser shell')
    def test_default_browser_opener_uses_shell_without_profile_job_or_url_leak(self):
        with patch('nx.isolated_login.os.startfile') as start, \
                patch('nx.isolated_login.start_child') as child, \
                patch('nx.isolated_login.stop_child') as stop:
            self.assertTrue(open_default_browser('https://auth.openai.com/example'))
            start.assert_called_once_with('https://auth.openai.com/example')
            child.assert_not_called()
            stop.assert_not_called()
        with patch('nx.isolated_login.os.startfile', side_effect=OSError('private-url')):
            with self.assertRaises(RuntimeError) as error:
                open_default_browser('https://auth.openai.com/example')
            self.assertEqual(str(error.exception), '无法打开登录窗口，请重试')
            self.assertNotIn('private-url', str(error.exception))

    def test_external_session_without_explicit_opener_uses_default_shell(self):
        server = Mock()
        server.stdin = io.BytesIO()
        result = dict(type='chatgpt', loginId='test', authUrl='https://auth.openai.com/example')
        server.stdout = io.BytesIO(b''.join(
            json.dumps(m).encode() + b'\n' for m in [dict(id=1, result={}), dict(id=2, result=result)]
        ))
        session = Session(self.paths.data, browser_mode='external')
        with patch('nx.isolated_login.locate_codex', return_value='codex.cmd'), \
                patch('nx.isolated_login.start_child', return_value=(server, None)) as start, \
                patch('nx.isolated_login.stop_child') as stop, \
                patch('nx.isolated_login.open_default_browser', return_value=True) as opened, \
                patch.dict(os.environ, OPENAI_API_KEY='fixture'):
            session.start()
            self.assertEqual(start.call_count, 1)
            opened.assert_called_once_with(result['authUrl'])
            self.assertIsNone(session.browser)
            self.assertFalse((session.root / 'browser').exists())
            session.close()
            stop.assert_called_once()
            self.assertFalse(session.root.exists())

    def test_login_url_rejects_control_characters_and_newlines_before_parsing(self):
        for bad_url in ('https://auth.openai.com/example\n',
                        'https://auth.openai.com/example\r',
                        'https://auth.openai.com/example\t',
                        'https://auth.openai.com/example\x00',
                        'https://auth.openai.com/\u2028example'):
            server = Mock()
            server.stdin = io.BytesIO()
            result = dict(type='chatgpt', loginId='test', authUrl=bad_url)
            server.stdout = io.BytesIO(b''.join(
                json.dumps(m).encode() + b'\n' for m in [dict(id=1, result={}), dict(id=2, result=result)]
            ))
            session = Session(self.paths.data)
            with patch('nx.isolated_login.locate_codex', return_value='codex.cmd'), \
                    patch('nx.isolated_login.locate_browser', return_value='msedge.exe'), \
                    patch('nx.isolated_login.start_child', return_value=(server, None)) as start, \
                    patch('nx.isolated_login.stop_child') as stop, \
                    patch.dict(os.environ, OPENAI_API_KEY='fixture'):
                with self.assertRaises(RuntimeError) as error:
                    session.start()
                self.assertEqual(str(error.exception), '登录地址无效')
                self.assertEqual(start.call_count, 1)
                session.close()
                stop.assert_called_once()
                self.assertFalse(session.root.exists())
        server = Mock()
        server.stdin = io.BytesIO()
        result = dict(type='chatgpt', loginId='test', authUrl='https://auth.openai.com/x\r\n')
        server.stdout = io.BytesIO(b''.join(
            json.dumps(m).encode() + b'\n' for m in [dict(id=1, result={}), dict(id=2, result=result)]
        ))
        opened = Mock()
        session = Session(self.paths.data, browser_mode='external', browser_opener=opened)
        with patch('nx.isolated_login.locate_codex', return_value='codex.cmd'), \
                patch('nx.isolated_login.start_child', return_value=(server, None)), \
                patch('nx.isolated_login.stop_child'), \
                patch.dict(os.environ, OPENAI_API_KEY='fixture'):
            with self.assertRaises(RuntimeError):
                session.start()
            session.close()
        opened.assert_not_called()

    @unittest.skipUnless(os.name == 'nt', 'Windows credential transaction')
    def test_current_reauth_survives_real_switch_script_roundtrip(self):
        script = (Path(__file__).resolve().parents[1] / 'src/switch_account.ps1').read_text(
            encoding='utf-8')
        marker = 'if ($RestoreProjects -and'
        self.paths.ps1.write_text(script.replace(marker, '''
function Session-AppProcesses {}
function Stop-App { throw 'fixture: real desktop stop forbidden' }
function Start-App { throw 'fixture: real desktop launch forbidden' }
''' + marker, 1), encoding='utf-8')
        self.s.runner = self.s._powershell
        raw = test_core.auth(A, {'chatgpt_plan_type': 'plus', 'revision': 2})
        self.session.poll.return_value = raw
        self.client.get.return_value = self.response(A)
        self.assertTrue(self.s.reauth_start(A).get('accepted'))
        self.wait()
        self.assertTrue(self.s.tick_login())
        self.wait()
        self.assertIsNone(self.s.last_error)
        self.assertEqual(self.paths.auth.read_bytes(), raw)
        self.assertEqual(read_credential_bytes(self.paths.snapshot(A)), raw)
        self.assertTrue(self.s.switch(B)['accepted'])
        self.wait()
        self.assertIsNone(self.s.last_error)
        self.assertEqual(self.s.accounts.current(), B)
        self.assertEqual(read_credential_bytes(self.paths.snapshot(A)), raw)
        self.assertTrue(self.s.switch(A)['accepted'])
        self.wait()
        self.assertIsNone(self.s.last_error)
        self.assertEqual(self.s.accounts.current(), A)
        self.assertEqual(self.paths.auth.read_bytes(), raw)

    @unittest.skipUnless(os.name == 'nt', 'Windows credential transaction')
    def test_current_reauth_survives_failed_real_switch_rollback(self):
        script = (Path(__file__).resolve().parents[1] / 'src/switch_account.ps1').read_text(
            encoding='utf-8')
        marker = 'if ($RestoreProjects -and'
        self.paths.ps1.write_text(script.replace(marker, '''
function Session-AppProcesses { 'desktop fixture' }
function Stop-App { }
function Start-App { throw 'fixture launch failure' }
''' + marker, 1), encoding='utf-8')
        self.s.runner = self.s._powershell
        raw = test_core.auth(A, {'chatgpt_plan_type': 'plus', 'revision': 2})
        self.session.poll.return_value = raw
        self.client.get.return_value = self.response(A)
        self.assertTrue(self.s.reauth_start(A).get('accepted'))
        self.wait()
        self.assertTrue(self.s.tick_login())
        self.wait()
        self.assertEqual(self.paths.auth.read_bytes(), raw)
        self.assertTrue(self.s.switch(B)['accepted'])
        self.wait(15)
        self.assertFalse(self.s.last_result['ok'])
        self.assertEqual(self.s.accounts.current(), A)
        self.assertEqual(self.paths.auth.read_bytes(), raw)
        self.assertEqual(read_credential_bytes(self.paths.snapshot(A)), raw)
        self.assertEqual(identity(self.paths.snapshot(B))[0], B)

    def test_restart_cleans_abandoned_session(self):
        folder = self.paths.data / 'isolated-login' / 'old'
        folder.mkdir(parents=True)
        (folder / 'file').touch()
        self.s.state.update(login=dict(mode='isolated'))
        other = Service(self.paths, self.s.query, self.s.runner)
        for handler in list(other.log.handlers):
            other.log.removeHandler(handler)
            handler.close()
        self.assertIsNone(other.state.get('login'))
        self.assertFalse(folder.exists())
        self.s.runner.assert_not_called()

    def test_workspace_conflict(self):
        with self.assertRaises(ValueError):
            strict_login_identity(test_core.auth(B, {'chatgpt_account_id': 'another'}))

    def test_jsonl_private_home_completion_and_cancel(self):
        for success in (True, False):
            server, browser = Mock(), Mock()
            server.stdin = io.BytesIO()
            result = dict(type='chatgpt', loginId='test', authUrl='https://auth.openai.com/example')
            messages = [dict(id=1, result={}), dict(id=2, result=result)]
            for key in ('other', 'test'):
                messages.append(dict(method='account/login/completed', params=dict(loginId=key, success=success)))
            server.stdout = io.BytesIO(b''.join(json.dumps(m).encode()+b'\n' for m in messages))
            session = Session(self.paths.data)
            with patch('nx.isolated_login.locate_codex', return_value='codex.cmd'), \
                    patch('nx.isolated_login.locate_browser', return_value='msedge.exe'), \
                    patch('nx.isolated_login.start_child', side_effect=[(server, None), (browser, None)]) as start, \
                    patch('nx.isolated_login.stop_child') as stop, \
                    patch.dict(os.environ, OPENAI_API_KEY='fixture'):
                session.start()
                env = start.call_args_list[0].kwargs['env']
                self.assertNotIn('OPENAI_API_KEY', env)
                self.assertEqual(env['CODEX_HOME'], str(session.root / 'home'))
                self.assertEqual(start.call_args.args[0], [
                    'msedge.exe', '--user-data-dir=' + str(session.root / 'browser'),
                    '--no-first-run', '--no-default-browser-check', '--new-window', result['authUrl'],
                ])
                self.assertFalse(start.call_args.kwargs['shell'])
                methods = [json.loads(line)['method'] for line in server.stdin.getvalue().splitlines()]
                self.assertEqual(methods, ['initialize', 'initialized', 'account/login/start'])
                if success:
                    (session.root / 'home' / 'auth.json').write_bytes(test_core.auth(B))
                    self.assertEqual(session.poll(), test_core.auth(B))
                with patch.object(session, '_send') as send:
                    session.close()
                    if not success:
                        send.assert_called_once_with('account/login/cancel', {'loginId': 'test'}, 3)
                self.assertEqual(stop.call_count, 2)
                self.assertFalse(session.root.exists())
