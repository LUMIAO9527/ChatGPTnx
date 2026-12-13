"""Terminal-owned Codex tasks: projection intake, channel choice and quoting.

Synthetic indexes and fake subprocess results only: no live Codex database, no
terminal, no credential and no Orca command is touched.
"""
import json
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from contextlib import closing
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'src'))
from nx.turns import UsageLimitWatcher
from nx.relay_scope import ScopeUnavailable
from nx.storage import Paths

THREAD = '11111111-1111-4111-8111-111111111111'
TURN = '22222222-2222-4222-8222-222222222222'
PARENT = '33333333-3333-4333-8333-333333333333'
CHILD = '44444444-4444-4444-8444-444444444444'
GUARDIAN = '55555555-5555-4555-8555-555555555555'
ARCHIVED = '66666666-6666-4666-8666-666666666666'
FOLDER = 'C:\\work\\project'
ORCA_HOME = 'C:\\orca\\codex-accounts\\fixture\\home'
ROLLOUT = ORCA_HOME + '\\sessions\\2026\\12\\10\\rollout-2026-12-10T10-00-00-' + THREAD + '.jsonl'


def reply(returncode=0, stdout='', stderr=''):
    return SimpleNamespace(returncode=returncode, stdout=stdout, stderr=stderr)


class HistoryFixture(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(dir=ROOT / '_wip')
        self.addCleanup(self.temp.cleanup)
        self.home = Path(self.temp.name) / 'codex'
        self.home.mkdir(parents=True)
        with closing(sqlite3.connect(self.home / 'state_5.sqlite')) as db, db:
            db.execute('CREATE TABLE threads (id TEXT, name TEXT, title TEXT, source TEXT, '
                       'thread_source TEXT, agent_path TEXT, rollout_path TEXT, originator TEXT, '
                       'cwd TEXT, archived INTEGER)')
            db.execute('CREATE TABLE thread_spawn_edges (parent_thread_id TEXT, child_thread_id TEXT)')
        with closing(sqlite3.connect(self.home / 'thread_history_1.sqlite')) as db, db:
            db.execute('CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT, rollout_ordinal INTEGER, '
                       'status TEXT, error_json TEXT, started_at INTEGER, completed_at INTEGER)')

    def thread(self, ident, *, originator='codex_exec', source='exec', thread_source='user',
               archived=0, cwd=FOLDER, rollout=ROLLOUT, title='项目任务'):
        with closing(sqlite3.connect(self.home / 'state_5.sqlite')) as db, db:
            db.execute('INSERT INTO threads VALUES (?,?,?,?,?,?,?,?,?,?)',
                       (ident, title, title, source, thread_source, None, rollout, originator,
                        cwd, archived))

    def failed_turn(self, thread, turn, completed=None, code='usageLimitExceeded'):
        with closing(sqlite3.connect(self.home / 'thread_history_1.sqlite')) as db, db:
            db.execute('INSERT INTO thread_turns VALUES (?,?,?,?,?,?,?)',
                       (thread, turn, 1, 'failed',
                        json.dumps({'message': 'redacted fixture', 'codexErrorInfo': code}),
                        1, int(time.time()) if completed is None else completed))


class ProjectionIntakeTests(HistoryFixture):
    def test_hidden_agent_guardian_and_archived_turns_stay_out(self):
        self.thread(THREAD, source=json.dumps({'subagent': {'thread_spawn': {
            'parent_thread_id': PARENT, 'agent_path': '/root/checker'}}}), thread_source='subagent')
        self.thread(GUARDIAN, originator='Codex Desktop', source='vscode', thread_source='guardian_review')
        self.thread(ARCHIVED, originator='Codex Desktop', source='vscode', archived=1)
        self.thread(CHILD, originator='codex_work_desktop', source='vscode')
        self.failed_turn(THREAD, PARENT, completed=100)
        watcher = UsageLimitWatcher(self.home)
        self.assertTrue(watcher.prime())
        for thread in (GUARDIAN, ARCHIVED, CHILD):
            self.failed_turn(thread, TURN, completed=101)
        self.assertEqual([event['thread_id'] for event in watcher.poll()], [CHILD])


    def test_cli_uses_literal_argv_and_cannot_start_a_tab(self):
        from nx.adapters import cli
        with patch.object(cli.shutil, 'which', return_value='codex.exe'), patch.object(cli.subprocess,'Popen') as popen:
            action = cli.inspect(self.home, {}, THREAD, "a'; exit")
            self.assertEqual(cli.send_once(self.home, action)[0], 'failed')
            self.assertEqual(popen.call_args.args[0][:5], ['codex.exe','exec','resume',THREAD,"a'; exit"])
            self.assertEqual(popen.call_count, 1)
        with patch.object(cli.shutil, 'which', return_value=None), self.assertRaises(ValueError):
            cli.inspect(self.home, {}, THREAD, "continue")
