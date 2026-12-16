"""Two-route contract regressions. Synthetic data; no Windows E2E claim.

The integrated fixture uses real local SQLite/JSON/journaling. Only the desktop
pipe and UIA process are replaced with deterministic test doubles.
"""
from pathlib import Path
import json
import os
import sqlite3
import sys
import tempfile
import threading
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT/'src'))
from nx import app_bridge
from nx.turns import continuation_guard
from nx.adapters.desktop import title_prefix
from nx.desktop_location import canonical_task
from nx.storage import Paths, atomic_bytes, account_identity_key, fingerprint
from test_refactor import credential

TASK = '11111111-1111-4111-8111-111111111111'
ALIAS = '22222222-2222-4222-8222-222222222222'
SOURCE = '33333333-3333-4333-8333-333333333333'
TURN = '44444444-4444-4444-8444-444444444444'
NEW = '55555555-5555-4555-8555-555555555555'
OTHER = '66666666-6666-4666-8666-666666666666'
EMAIL = 'contract@example.com'


def reply(value):
    return {'success': True, 'contentItems': [{'type': 'inputText', 'text': json.dumps(value)}]}


class ContinuationContractTests(unittest.TestCase):
    def setUp(self):
        temp_root = ROOT / '_wip' / 'temp'
        temp_root.mkdir(parents=True, exist_ok=True)
        self.tmp = tempfile.TemporaryDirectory(dir=temp_root)
        self.addCleanup(self.tmp.cleanup)
        self.paths = Paths(Path(self.tmp.name), Path(self.tmp.name)/'desktop')
        atomic_bytes(self.paths.auth, credential(EMAIL))
        atomic_bytes(self.paths.snapshot(EMAIL), credential(EMAIL))
        self.settings = self.paths.data/'state.json'
        self.settings.write_text(json.dumps({'settings': {
            'task_continuation': True, 'resume_source_thread_id': SOURCE,
            'resume_message': '接着核对测试结果'}}), encoding='utf-8')
        with sqlite3.connect(self.paths.home/'state_1.sqlite') as db:
            db.execute('CREATE TABLE threads (id TEXT, archived INTEGER, rollout_path TEXT, title TEXT)')
            db.execute('INSERT INTO threads VALUES (?,0,?,?)', (TASK, f'rollout_{ALIAS}.jsonl', 'Synthetic contract task'))
            db.execute('INSERT INTO threads VALUES (?,0,NULL,?)', (SOURCE, 'Synthetic caller task'))
        db.close()
        with sqlite3.connect(self.paths.home/'thread_history_1.sqlite') as db:
            db.execute('CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT, status TEXT, '
                       'error_json TEXT, started_at INTEGER, completed_at INTEGER, rollout_ordinal INTEGER)')
        db.close()
        self.add_turn(TURN, 'failed', 1)
        self.item = {'thread_id': ALIAS, 'turn_id': TURN, 'settings_file': str(self.settings),
                     'expected_account_key': account_identity_key(self.paths.auth, EMAIL)}
        self.stop = threading.Event()
        self.fast_stop = Mock(is_set=lambda: False, wait=lambda _: False)
        self.log = Mock()

    def add_turn(self, turn, status, ordinal, started=1900000000):
        with sqlite3.connect(self.paths.home/'thread_history_1.sqlite') as db:
            db.execute('INSERT INTO thread_turns VALUES (?,?,?,?,?,?,?)',
                       (ALIAS, turn, status, json.dumps({'codexErrorInfo': 'usageLimitExceeded'})
                        if status == 'failed' else None, started, None, ordinal))
        db.close()

    def test_account_mismatch_prevents_even_bridge_discovery(self):
        atomic_bytes(self.paths.auth, credential('other@example.com'))
        with patch('nx.app_bridge.discover') as discover:
            self.assertEqual(app_bridge.resume_existing(self.paths.home, self.item, self.fast_stop, self.log),
                             ('failed', 'account_changed'))
        discover.assert_not_called()

    def test_same_person_different_workspace_is_rejected(self):
        atomic_bytes(self.paths.auth, credential(EMAIL, workspace='different-workspace'))
        self.assertEqual(continuation_guard(self.paths.home, self.item), (None, 'account_changed'))

    def test_missing_queued_identity_is_not_inferred_from_stable_auth(self):
        self.item.pop('expected_account_key')
        self.assertEqual(continuation_guard(self.paths.home, self.item), (None, 'account_guard_unavailable'))

    def test_missing_subject_cannot_fall_back_to_email_identity(self):
        atomic_bytes(self.paths.auth, b'{"tokens":{"account_id":"test-workspace"}}')
        self.assertEqual(continuation_guard(self.paths.home, self.item), (None, 'account_guard_unavailable'))

    def test_atomic_auth_replacement_invalidates_same_size_mtime_cache(self):
        original = self.paths.auth.stat()
        self.assertEqual(continuation_guard(self.paths.home, self.item)[1], '')
        atomic_bytes(self.paths.auth, credential('contrast@example.com'))
        os.utime(self.paths.auth, ns=(original.st_atime_ns, original.st_mtime_ns))
        self.assertEqual(continuation_guard(self.paths.home, self.item), (None, 'account_changed'))

    def test_alias_collision_against_exact_id_is_ambiguous(self):
        with sqlite3.connect(self.paths.home/'state_1.sqlite') as db:
            db.execute('INSERT INTO threads VALUES (?,0,NULL,?)', (ALIAS, 'Another synthetic task'))
        db.close()
        self.assertIsNone(canonical_task(self.paths.home, ALIAS))
        self.assertIsNone(title_prefix(self.paths.home, ALIAS))

class BridgeCatalogTests(unittest.TestCase):
    @staticmethod
    def catalog():
        return {'tools': [{'namespace': 'codex_app', 'name': name,
                           'inputSchema': {'properties': {key: {} for key in keys}}}
                          for name, keys in [('read_thread', ['threadId']),
                                             ('send_message_to_thread', ['threadId', 'prompt'])]]}

    def test_new_app_tools_pipe_is_discovered_alongside_legacy_names(self):
        current = 'codex-app-tools-11111111-1111-4111-8111-111111111111'
        legacy = 'codex-browser-use-22222222-2222-4222-8222-222222222222'
        names = [current, legacy, current, 'codex-app-tools-invalid',
                 'unrelated-11111111-1111-4111-8111-111111111111']
        with patch.dict('nx.app_bridge.os.environ', {'CODEX_APP_TOOLS_PIPE_PATH': ''}), \
             patch('nx.app_bridge.os.listdir', return_value=names), \
             patch('nx.app_bridge.os.name', 'nt'):
            self.assertEqual(app_bridge.candidates(), [app_bridge.PIPE_ROOT + current,
                                                     app_bridge.PIPE_ROOT + legacy])

    def test_new_inherited_pipe_is_preferred_without_requiring_enumeration(self):
        inherited = app_bridge.PIPE_ROOT + 'codex-app-tools-11111111-1111-4111-8111-111111111111'
        live = Mock(); live.request.return_value = self.catalog()
        with patch.dict('nx.app_bridge.os.environ', {'CODEX_APP_TOOLS_PIPE_PATH': inherited}), \
             patch('nx.app_bridge.os.listdir', side_effect=OSError()), \
             patch('nx.app_bridge.os.name', 'nt'), \
             patch('nx.app_bridge.Pipe', return_value=live) as open_pipe:
            selected = app_bridge.discover()
        self.assertIs(selected, live)
        open_pipe.assert_called_once_with(inherited, timeout=.6)
        live.request.assert_called_once_with('tools/list', {'threadStartKind': 'all'})

    def test_unrelated_inherited_pipe_is_not_opened(self):
        with patch.dict('nx.app_bridge.os.environ', {'CODEX_APP_TOOLS_PIPE_PATH': r'\\remote\pipe\codex-app-tools-11111111-1111-4111-8111-111111111111'}), \
             patch('nx.app_bridge.os.listdir', return_value=[]), \
             patch('nx.app_bridge.os.name', 'nt'), patch('nx.app_bridge.Pipe') as open_pipe:
            with self.assertRaisesRegex(app_bridge.BridgeUnavailable, 'desktop_bridge_unavailable'):
                app_bridge.discover()
        open_pipe.assert_not_called()

    def test_working_new_pipe_survives_stale_legacy_pipes(self):
        current = app_bridge.PIPE_ROOT + 'codex-app-tools-11111111-1111-4111-8111-111111111111'
        stale = app_bridge.PIPE_ROOT + 'codex-browser-use-22222222-2222-4222-8222-222222222222'
        live = Mock(); live.request.return_value = self.catalog()
        with patch.dict('nx.app_bridge.os.environ', {'CODEX_APP_TOOLS_PIPE_PATH': ''}), \
             patch('nx.app_bridge.candidates', return_value=[stale, current]), \
             patch('nx.app_bridge.Pipe', side_effect=[OSError(), live]):
            self.assertIs(app_bridge.discover(), live)
        live.request.assert_called_once_with('tools/list', {'threadStartKind': 'all'})

    def test_new_pipe_name_does_not_bypass_schema_check(self):
        path = app_bridge.PIPE_ROOT + 'codex-app-tools-11111111-1111-4111-8111-111111111111'
        incompatible = self.catalog()
        incompatible['tools'][1]['inputSchema']['properties'].pop('prompt')
        live = Mock(); live.request.return_value = incompatible
        with patch('nx.app_bridge.candidates', return_value=[path]), \
             patch('nx.app_bridge.Pipe', return_value=live):
            with self.assertRaisesRegex(app_bridge.BridgeUnavailable, 'desktop_bridge_unavailable'):
                app_bridge.discover()
        live.close.assert_called_once()
        self.assertEqual(live.request.call_args.args[0], 'tools/list')

    def test_stale_pipe_names_do_not_count_as_ambiguity(self):
        names = [f'codex-browser-use-{i:08x}-0000-4000-8000-000000000000'
                 for i in range(14)]
        with patch.dict('nx.app_bridge.os.environ', {'CODEX_APP_TOOLS_PIPE_PATH': ''}), \
             patch('nx.app_bridge.os.listdir', return_value=names), \
             patch('nx.app_bridge.os.name', 'nt'):
            paths = app_bridge.candidates()
        self.assertEqual(len(paths), 14)
        live = Mock(); live.request.return_value = self.catalog()
        with patch('nx.app_bridge.candidates', return_value=paths), \
             patch('nx.app_bridge.Pipe', side_effect=lambda path, timeout: live if path == paths[-1] else (_ for _ in ()).throw(OSError())):
            selected = app_bridge.discover()
        self.assertIs(selected, live)
        self.assertEqual(live.request.call_count, 1)

    def test_current_executor_pipe_wins_over_other_compatible_pipes(self):
        current, other = Mock(), Mock()
        current.request.return_value = other.request.return_value = self.catalog()
        inherited = r'\\.\pipe\codex-browser-use-11111111-1111-4111-8111-111111111111'
        with patch.dict('nx.app_bridge.os.environ', {'CODEX_APP_TOOLS_PIPE_PATH': inherited}), \
             patch('nx.app_bridge.candidates', return_value=[inherited, 'another-live-pipe']), \
             patch('nx.app_bridge.Pipe', side_effect=[current, other]):
            selected = app_bridge.discover()
        self.assertIs(selected, current)
        current.close.assert_not_called()
        other.request.assert_not_called()

    def test_multiple_compatible_pipes_are_closed_and_rejected(self):
        first, second = Mock(), Mock()
        first.request.return_value = second.request.return_value = self.catalog()
        with patch('nx.app_bridge.candidates', return_value=['a', 'b']), \
             patch('nx.app_bridge.Pipe', side_effect=[first, second]):
            with self.assertRaisesRegex(app_bridge.BridgeUnavailable, 'desktop_bridge_ambiguous'):
                app_bridge.discover()
        first.close.assert_called_once(); second.close.assert_called_once()
        self.assertTrue(all(c.args[0] == 'tools/list' for p in (first, second) for c in p.request.call_args_list))

    def test_malformed_tool_catalog_fails_before_any_write(self):
        pipe = Mock(); pipe.request.return_value = {'tools': [{'namespace': 'codex_app', 'name': 'read_thread'}]}
        with patch('nx.app_bridge.candidates', return_value=['a']), patch('nx.app_bridge.Pipe', return_value=pipe):
            with self.assertRaises(app_bridge.BridgeUnavailable): app_bridge.discover()
        pipe.close.assert_called_once()
        self.assertEqual(pipe.request.call_args.args[0], 'tools/list')

    def test_malformed_receipts_are_rejected(self):
        for value in (None, [], {'success': True, 'contentItems': [{}]},
                      {'success': True, 'contentItems': [{'type': 'inputText', 'text': '[]'}]},
                      {'success': True, 'contentItems': [{'type': 'inputText', 'text': '{}'}]*2}):
            with self.subTest(value=value), self.assertRaises(app_bridge.BridgeUnavailable):
                app_bridge.text_result(value)

    def test_changed_or_invalid_ack_turn_id_is_uncertain(self):
        for value in ({'threadId': OTHER}, {'threadId': TASK, 'turnId': 'invalid'}):
            pipe = Mock(); pipe.request.return_value = reply(value)
            with self.assertRaises(app_bridge.BridgeUncertain):
                app_bridge.dispatch_message(pipe, SOURCE, TASK, 'synthetic', call_id='nx-synthetic')
            pipe.request.assert_called_once()


class TimestampPrecision(unittest.TestCase):
    def test_account_boundary(self):
        from nx.continuation import _before
        self.assertTrue(_before(99, 100.501))
        self.assertFalse(_before(100, 100.501))
        self.assertTrue(_before(100.500, 100.501))
        self.assertFalse(_before(100.502, 100.501))


if __name__ == '__main__':
    unittest.main()
