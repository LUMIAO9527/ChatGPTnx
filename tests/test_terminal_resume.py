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
from nx.cli_resume import (attempt_terminal_continuation, classify, codex_exec_command,
                           match_worktree, resume_command, terminal_command, valid_message)
from nx.limit_watch import UsageLimitWatcher
from nx.relay_scope import ScopeUnavailable
from nx.resume_flow import ResumeCoordinator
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
    def test_cli_and_orca_limit_events_reach_one_queue(self):
        self.thread(THREAD, originator='codex_exec')
        self.thread(CHILD, originator='orca_desktop', source='vscode')
        self.failed_turn(THREAD, TURN, completed=100)
        watcher = UsageLimitWatcher(self.home)
        self.assertTrue(watcher.prime())
        self.failed_turn(CHILD, PARENT, completed=101)
        events = watcher.poll()
        self.assertEqual([event['thread_id'] for event in events], [CHILD])
        coordinator = ResumeCoordinator(
            Paths(self.home, self.home), lambda: 'a@example.com', threading.Event(), Mock(),
            lambda: None, threading.Lock(),
            settings=lambda: {'auto_relay': True, 'task_continuation': True})
        coordinator.note_limit_events(events, 'a@example.com', True)
        self.assertEqual([item['thread_id'] for item in coordinator.pending], [CHILD])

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

    def test_dispatch_recheck_keeps_terminal_work_and_retires_hidden_work(self):
        self.thread(THREAD, originator='codex_exec')
        self.thread(CHILD, source=json.dumps({'subagent': {'review': {}}}), thread_source='subagent')
        coordinator = ResumeCoordinator(
            Paths(self.home, self.home), lambda: 'a@example.com', threading.Event(), Mock(),
            lambda: None, threading.Lock(),
            settings=lambda: {'auto_relay': True, 'task_continuation': True})
        self.addCleanup(coordinator.stop.set)
        session_id = coordinator.prepare('a@example.com', 'a@example.com', 'relay',
                                         [{'thread_id': THREAD, 'turn_id': TURN, 'was_active': True}])
        # A row saved by an older version can still hold hidden work.
        coordinator._session(session_id)['items'].append(
            coordinator._item({'thread_id': CHILD, 'turn_id': PARENT, 'was_active': True}))
        coordinator._skip_external_work()
        items = coordinator._session(session_id)['items']
        self.assertEqual([(item['thread_id'], item['state'], item['reason']) for item in items],
                         [(THREAD, 'waiting', ''), (CHILD, 'skipped', 'subagent_task')])


class ChannelTests(HistoryFixture):
    def setUp(self):
        super().setUp()
        self.calls = []
        self.thread(THREAD, originator='codex_exec')

    def runner(self, response=None, error=None):
        def run(command, *, cwd, home=None, timeout=None):
            self.calls.append({'command': command, 'cwd': str(cwd), 'home': home,
                               'timeout': timeout})
            if error is not None:
                raise error
            return response or reply(stdout='{"type":"turn.completed"}\n')
        return run

    def item(self):
        return {'thread_id': THREAD, 'turn_id': TURN}

    def test_generic_channel_uses_a_plain_argument_array(self):
        state, reason = attempt_terminal_continuation(
            self.home, self.item(), '继续', run=self.runner(), worktrees=[], log=Mock())
        self.assertEqual((state, reason), ('done', 'cli_resume_started'))
        call = self.calls[0]
        self.assertEqual(call['command'],
                         ['codex', 'exec', 'resume', THREAD, '继续', '--json', '--skip-git-repo-check'])
        self.assertIsInstance(call['command'], list)
        # The session's own folder and CODEX_HOME travel with the call.
        self.assertEqual(Path(call['cwd']), Path(FOLDER) if Path(FOLDER).is_dir() else self.home)
        self.assertEqual(str(call['home']), ORCA_HOME)
        self.assertEqual(codex_exec_command(THREAD, '继续')[0], 'codex')

    def test_message_quoting_cannot_escape_the_terminal_command(self):
        message = "继续'); Remove-Item -Recurse C:\\ #tail"
        command = resume_command(THREAD, message)
        literal = command.split(' ', 3)[3]
        self.assertTrue(literal.startswith("'") and literal.endswith("'"))
        self.assertEqual(literal[1:-1].replace("''", "'"), message)
        self.assertNotIn('\n', command)
        for broken in ('继续\nrm', '继续\t', '', ' 继续', '继续\x00'):
            self.assertFalse(valid_message(broken))
            with self.assertRaises(ValueError):
                resume_command(THREAD, broken)
        with self.assertRaises(ValueError):
            resume_command("11111111-1111-4111-8111-11111111111", '继续')

    def test_worktree_match_opens_one_tab_in_the_original_folder(self):
        orca = SimpleNamespace(executable='C:/Orca/orca.exe')
        worktrees = [{'path': FOLDER, 'isArchived': False},
                     {'path': 'C:\\work', 'isArchived': False}]
        state, reason = attempt_terminal_continuation(
            self.home, self.item(), '继续', run=self.runner(
                reply(stdout='{"ok":true,"result":{"id":"tab"}}')),
            orca=orca, worktrees=worktrees, log=Mock())
        self.assertEqual((state, reason), ('done', 'cli_resume_started'))
        command = self.calls[0]['command']
        self.assertEqual(command[:3], ['C:/Orca/orca.exe', 'terminal', 'create'])
        self.assertIn('path:' + FOLDER, command)
        self.assertIn('--keep-open', command)
        self.assertIn('powershell.exe', command)
        self.assertIn('--command', command)
        self.assertIn('codex resume ' + THREAD, command[command.index('--command') + 1])
        self.assertTrue(any(value.startswith('任务接续：') for value in command))
        self.assertIsNone(self.calls[0]['home'])  # Orca keeps its own environment

    def test_archived_or_missing_worktree_falls_back_to_the_generic_channel(self):
        for worktrees, executable in (([{'path': FOLDER, 'isArchived': True}], 'C:/Orca/orca.exe'),
                                      ([{'path': 'D:\\other'}], 'C:/Orca/orca.exe'),
                                      ([{'path': FOLDER, 'isArchived': False}], None)):
            self.calls.clear()
            state, reason = attempt_terminal_continuation(
                self.home, self.item(), '继续', run=self.runner(), worktrees=worktrees,
                orca=SimpleNamespace(executable=executable), log=Mock())
            self.assertEqual((state, reason), ('done', 'cli_resume_started'))
            self.assertEqual(self.calls[0]['command'][0], 'codex')
        self.assertIsNone(match_worktree([{'path': 'D:\\other'}], FOLDER))
        self.assertEqual(match_worktree([{'path': 'C:\\work'}, {'path': 'C:\\work\\project'}],
                                        FOLDER)['path'], 'C:\\work\\project')

    def test_rejected_tab_creation_is_never_retried(self):
        state, reason = attempt_terminal_continuation(
            self.home, self.item(), '继续', run=self.runner(reply(returncode=1, stdout='{"ok":false}')),
            orca=SimpleNamespace(executable='C:/Orca/orca.exe'),
            worktrees=[{'path': FOLDER, 'isArchived': False}], log=Mock())
        self.assertEqual((state, reason), ('failed', 'action_outcome_unknown'))
        self.assertEqual(len(self.calls), 1)
        self.assertEqual(self.calls[0]['command'][1:3], ['terminal', 'create'])

    def test_result_classification_maps_limit_auth_and_ciphertext_failures(self):
        limit = json.dumps({'type': 'item.completed',
                            'item': {'type': 'error', 'message': "You've hit your usage limit"}})
        cipher = json.dumps({'type': 'turn.failed',
                             'error': {'message': '400 invalid_encrypted_content'}})
        auth = json.dumps({'type': 'turn.failed',
                           'error': {'message': '401 Unauthorized; please sign in again'}})
        self.assertEqual(classify(0, '{"type":"turn.completed"}'), ('done', 'cli_resume_started'))
        self.assertEqual(classify(0, limit), ('failed', 'resumed_turn_limit'))
        self.assertEqual(classify(0, cipher), ('failed', 'cli_resume_unsupported'))
        self.assertEqual(classify(1, auth), ('failed', 'cli_resume_auth_failed'))
        self.assertEqual(classify(1, 'not a json line'),
                         ('failed', 'resumed_turn_failed'))
        self.assertEqual(classify(127, '', "codex: command not found"),
                         ('failed', 'cli_resume_unavailable'))

    def test_missing_cli_and_bad_arguments_stay_pre_dispatch(self):
        state, reason = attempt_terminal_continuation(
            self.home, self.item(), '继续', run=self.runner(error=FileNotFoundError('codex')),
            worktrees=[], log=Mock())
        self.assertEqual((state, reason), ('failed', 'cli_resume_unavailable'))
        # A timeout means the CLI really ran, so nothing may be retried blindly.
        self.assertEqual(attempt_terminal_continuation(
            self.home, self.item(), '继续',
            run=self.runner(error=subprocess.TimeoutExpired('codex', 600)),
            worktrees=[], log=Mock()), ('failed', 'action_outcome_unknown'))
        self.assertEqual(attempt_terminal_continuation(
            self.home, {'thread_id': 'not-a-uuid', 'turn_id': TURN}, '继续', run=self.runner(),
            worktrees=[], log=Mock()), ('failed', 'invalid_task_id'))
        self.assertEqual(attempt_terminal_continuation(
            self.home, self.item(), 'bad\nmessage', run=self.runner(), worktrees=[], log=Mock()),
            ('failed', 'invalid_resume_message'))
        with self.assertRaises(ScopeUnavailable):
            terminal_command(FOLDER, '任务', THREAD, '继续', None)


class GateTests(HistoryFixture):
    def coordinator(self):
        coordinator = ResumeCoordinator(
            Paths(self.home, self.home), lambda: 'a@example.com', threading.Event(), Mock(),
            lambda: None, threading.Lock(),
            settings=lambda: {'auto_relay': True, 'task_continuation': True,
                              'resume_message': '继续'})
        self.addCleanup(coordinator.stop.set)
        return coordinator

    def test_terminal_action_runs_inside_the_one_existing_gate(self):
        self.thread(THREAD, originator='codex_exec')
        coordinator = self.coordinator()
        session_id = coordinator.prepare('a@example.com', 'a@example.com', 'relay',
                                         [{'thread_id': THREAD, 'turn_id': TURN, 'was_active': True}])
        coordinator.switched(session_id)
        seen = []

        def terminal(home, item, message, **kwargs):
            seen.append((coordinator.desktop_gate.locked(), message))
            return 'done', 'cli_resume_started'

        with patch('nx.resume_flow.attempt_terminal_continuation', side_effect=terminal), \
             patch('nx.resume_flow.continuation_guard', return_value=('digest', '')), \
             patch('nx.resume_flow.attempt_continuation',
                   side_effect=AssertionError('desktop route must not run')):
            coordinator.start()
            deadline = time.time() + 5
            while not seen and time.time() < deadline:
                time.sleep(0.02)
        self.assertEqual(seen, [(True, '继续')])
        self.assertFalse(hasattr(coordinator, 'cli_gate'))

    def test_unsafe_account_never_starts_a_terminal_resume(self):
        self.thread(THREAD, originator='codex_exec')
        coordinator = self.coordinator()
        session_id = coordinator.prepare('a@example.com', 'a@example.com', 'relay',
                                         [{'thread_id': THREAD, 'turn_id': TURN, 'was_active': True}])
        coordinator.switched(session_id)
        result = coordinator._continue_in_terminal({}, {'thread_id': THREAD, 'turn_id': TURN,
                                                       'expected_account_key': 'f' * 64})
        self.assertEqual(result, ('failed', 'account_guard_unavailable'))


if __name__ == '__main__':
    unittest.main()