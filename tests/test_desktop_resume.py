"""Regression checks for exact-task continuation after a desktop relay."""
import json
from pathlib import Path
import sqlite3
import sys
import tempfile
import threading
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
from nx.adapters.desktop import title_prefix
from nx.turns import latest_turn
from nx.storage import account_identity_key
from test_refactor import credential

class DesktopResumeTests(unittest.TestCase):
    THREAD = '67cc833f-6330-5bae-a638-9232b5ddfa21'
    FAILED = '33f2513a-16ea-55a8-87a7-c004d4db56a1'
    NEW = '972a9183-fdd0-5c84-9083-afa1ef7d4bc0'

    def setUp(self):
        temp_root = Path(__file__).resolve().parents[1] / '_wip' / 'temp'
        temp_root.mkdir(parents=True, exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(dir=temp_root)
        self.home = Path(self.temp.name)
        (self.home / 'auth.json').write_bytes(credential('native@example.com'))
        history = sqlite3.connect(self.home / 'thread_history_1.sqlite')
        history.execute('CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT, status TEXT, '
                        'error_json TEXT, started_at INTEGER, completed_at INTEGER, rollout_ordinal INTEGER)')
        history.commit()
        history.close()
        state = sqlite3.connect(self.home / 'state_5.sqlite')
        state.execute('CREATE TABLE threads (id TEXT, title TEXT, archived INTEGER, name TEXT)')
        state.execute('INSERT INTO threads VALUES (?,?,0,NULL)',
                      (self.THREAD, '测试任务：在原来的 ChatGPT 窗口继续'))
        state.commit()
        state.close()

    def tearDown(self):
        self.temp.cleanup()

    def add_turn(self, turn, status, ordinal):
        db = sqlite3.connect(self.home / 'thread_history_1.sqlite')
        error = json.dumps({'codexErrorInfo': 'usageLimitExceeded'}) if status == 'failed' else None
        db.execute('INSERT INTO thread_turns VALUES (?,?,?,?,?,?,?)',
                   (self.THREAD, turn, status, error, 1900000000 + ordinal,
                    1900000010 + ordinal if status != 'inProgress' else None, ordinal))
        db.commit()
        db.close()

    def test_runtime_id_uses_visible_thread_title(self):
        with sqlite3.connect(self.home / 'state_5.sqlite') as db:
            db.execute('ALTER TABLE threads ADD COLUMN rollout_path TEXT')
            db.execute('UPDATE threads SET rollout_path=? WHERE id=?',
                       (f'rollout-date-{self.THREAD}_{self.NEW}.jsonl', self.THREAD))
        db.close()
        self.assertEqual(title_prefix(self.home, self.NEW), title_prefix(self.home, self.THREAD))
        with sqlite3.connect(self.home / 'state_5.sqlite') as db:
            db.execute('UPDATE threads SET archived=1 WHERE id=?', (self.THREAD,))
        db.close()
        self.assertIsNone(title_prefix(self.home, self.NEW))

    def test_exact_turn_remains_readable_after_later_messages(self):
        self.add_turn(self.FAILED, 'failed', 1)
        self.add_turn(self.NEW, 'completed', 2)
        record = latest_turn(self.home, self.THREAD, self.FAILED)
        self.assertEqual(record['turn_id'], self.FAILED)
        self.assertEqual(record['status'], 'failed')
        self.assertIsNone(latest_turn(self.home, self.THREAD, 'not-present'))

    def test_archived_title_collision_blocks_wrong_window_target(self):
        self.add_turn(self.FAILED, 'interrupted', 1)
        db = sqlite3.connect(self.home / 'state_5.sqlite')
        try:
            db.execute('INSERT INTO threads VALUES (?,?,1,NULL)',
                       (self.NEW, '测试任务：在原来的 ChatGPT 窗口继续'))
            db.commit()
        finally:
            db.close()
        self.assertIsNone(title_prefix(self.home, self.THREAD))

    def test_display_name_overrides_stale_initial_title(self):
        db=sqlite3.connect(self.home / 'state_5.sqlite')
        db.execute('UPDATE threads SET name=? WHERE id=?',
                   ('修复 Codex 内置浏览器控制连接超时',self.THREAD))
        db.commit();db.close()
        self.assertEqual(title_prefix(self.home,self.THREAD),'修复 Codex 内置浏览器控制连接超时')
