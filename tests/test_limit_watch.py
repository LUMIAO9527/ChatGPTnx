"""Read-only usage limit detection tests."""
from pathlib import Path
from contextlib import closing, contextmanager
import json
import logging
import sqlite3
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
from nx.core import Service
from nx.diagnostics import Diagnostics
from nx.turns import UsageLimitWatcher


@contextmanager
def database(path: Path):
    connection = sqlite3.connect(path)
    try:
        connection.execute('''CREATE TABLE thread_turns (
            thread_id TEXT NOT NULL, turn_id TEXT NOT NULL,
            rollout_ordinal INTEGER NOT NULL, status TEXT NOT NULL,
            error_json TEXT, started_at INTEGER, completed_at INTEGER,
            PRIMARY KEY (thread_id, turn_id))''')
        yield connection
        connection.commit()
    finally:
        connection.close()


def error(code):
    return json.dumps({'message': 'redacted fixture', 'codexErrorInfo': code})


class LimitWatcherTests(unittest.TestCase):
    def setUp(self):
        self.service = Mock()
        self.service.diagnostics = Diagnostics(logging.getLogger(__name__), clock=lambda: 100)

    def test_fresh_install_waits_quietly_then_recovers_at_normal_cadence(self):
        with tempfile.TemporaryDirectory() as raw:
            home = Path(raw) / '.codex'
            watcher = UsageLimitWatcher(home)
            for _ in range(3):
                self.assertEqual(Service._poll_usage_limit(self.service, watcher), 1)
                self.assertEqual(self.service.diagnostics.snapshot(),
                                 {'monitor': {'state': 'waiting', 'failures': 0, 'retry_at': None},
                                  'events': []})
            self.service.notify.assert_not_called()
            self.service.resumer.relay_due.assert_not_called()
            home.mkdir()
            with database(home / 'thread_history_1.sqlite'):
                pass
            self.assertEqual(Service._poll_usage_limit(self.service, watcher), 1)
            self.assertEqual(self.service.diagnostics.snapshot()['monitor']['state'], 'ok')
            self.service.notify.assert_not_called()
            self.service.resumer.relay_due.assert_called_once_with()

    def test_discovered_database_io_error_degrades_and_recovers(self):
        with tempfile.TemporaryDirectory() as raw:
            home = Path(raw)
            with database(home / 'thread_history_1.sqlite'):
                pass
            watcher = UsageLimitWatcher(home)
            self.assertEqual(Service._poll_usage_limit(self.service, watcher), 1)
            with patch('nx.turns.read_only', side_effect=PermissionError('private fixture')):
                self.assertEqual(Service._poll_usage_limit(self.service, watcher), 5)
            health = self.service.diagnostics.snapshot()['monitor']
            self.assertEqual((health['state'], health['retry_at'], health['error_type']),
                             ('degraded', 105, 'PermissionError'))
            self.service.notify.assert_called_once_with()
            self.assertEqual(Service._poll_usage_limit(self.service, watcher), 1)
            self.assertEqual(self.service.diagnostics.snapshot()['monitor']['state'], 'ok')

    def test_missing_schema_exposes_only_safe_failure_location(self):
        with tempfile.TemporaryDirectory() as raw:
            home = Path(raw)
            sqlite3.connect(home/'thread_history_1.sqlite').close()
            watcher = UsageLimitWatcher(home)
            self.assertFalse(watcher.prime())
            self.assertFalse(watcher.available)
            self.assertEqual(watcher.failure['error_type'], 'OperationalError')
            self.assertNotIn(raw, json.dumps(watcher.failure))

    def test_concurrent_insert_between_queries_is_emitted_on_next_poll_once(self):
        from nx.history_store import read_only
        with tempfile.TemporaryDirectory() as raw:
            home = Path(raw); path = home/'thread_history_1.sqlite'
            with database(path) as db:
                db.execute('PRAGMA journal_mode=WAL')
                db.execute('INSERT INTO thread_turns VALUES (?,?,?,?,?,?,?)',
                           ('base','base',1,'completed',None,1,10))
            watcher = UsageLimitWatcher(home); self.assertTrue(watcher.prime())
            @contextmanager
            def concurrent_read(target):
                with read_only(target) as db:
                    class Connection:
                        def execute(self, sql, *args):
                            result = db.execute(sql, *args)
                            if 'MAX(completed_at)' in sql:
                                with closing(sqlite3.connect(path)) as writer:
                                    writer.execute('INSERT INTO thread_turns VALUES (?,?,?,?,?,?,?)',
                                        ('new','new',1,'failed',error('usageLimitExceeded'),2,11))
                                    writer.commit()
                            return result
                    yield Connection()
            with patch('nx.turns.read_only', concurrent_read):
                self.assertEqual(watcher.poll(), [])
            self.assertEqual([e['turn_id'] for e in watcher.poll()], ['new'])
            self.assertEqual(watcher.poll(), [])

    def test_history_is_ignored_and_new_same_second_limit_is_emitted_once(self):
        with tempfile.TemporaryDirectory() as raw:
            home = Path(raw); path = home / 'thread_history_1.sqlite'
            with database(path) as db:
                db.execute('INSERT INTO thread_turns VALUES (?,?,?,?,?,?,?)',
                           ('old','turn-old',1,'failed',error('usageLimitExceeded'),1,100))
            watcher = UsageLimitWatcher(home)
            self.assertTrue(watcher.prime());self.assertEqual(watcher.poll(),[])
            with closing(sqlite3.connect(path)) as db:
                db.execute('INSERT INTO thread_turns VALUES (?,?,?,?,?,?,?)',
                           ('new','turn-new',1,'failed',error('usageLimitExceeded'),2,100))
                db.commit()
            events = watcher.poll()
            self.assertEqual(events[0]['failure_kind'], 'usage_limit')
            self.assertEqual([(e['thread_id'],e['turn_id']) for e in events],[('new','turn-new')])
            self.assertEqual(watcher.poll(),[])

    def test_rate_limit_and_network_failures_are_not_quota_events(self):
        with tempfile.TemporaryDirectory() as raw:
            home = Path(raw); path = home / 'thread_history_1.sqlite'
            with database(path) as db:
                db.execute('INSERT INTO thread_turns VALUES (?,?,?,?,?,?,?)',
                           ('base','base-turn',1,'completed',None,1,10))
            watcher = UsageLimitWatcher(home);self.assertTrue(watcher.prime())
            with closing(sqlite3.connect(path)) as db:
                for index, payload in enumerate((
                        json.dumps({'message': '429 Too Many Requests', 'codexErrorInfo': 'other'}),
                        json.dumps({'message': 'network error', 'codexErrorInfo': 'other'}),
                        json.dumps({'message': 'Selected model is at capacity.',
                                    'codexErrorInfo': 'serverOverloaded'}))):
                    db.execute('INSERT INTO thread_turns VALUES (?,?,?,?,?,?,?)',
                               (f'other{index}', f'turn-{index}', 1, 'failed', payload, 2, 11))
                db.commit()
            # One short 429, a dropped connection or a capacity error never
            # proves an account is out of quota.
            self.assertEqual(watcher.poll(), [])

    def test_non_limit_failure_is_never_emitted(self):
        with tempfile.TemporaryDirectory() as raw:
            home = Path(raw); path = home / 'thread_history_1.sqlite'
            with database(path) as db:
                db.execute('INSERT INTO thread_turns VALUES (?,?,?,?,?,?,?)',
                           ('base','base-turn',1,'completed',None,1,10))
            watcher = UsageLimitWatcher(home);self.assertTrue(watcher.prime())
            with closing(sqlite3.connect(path)) as db:
                db.execute('INSERT INTO thread_turns VALUES (?,?,?,?,?,?,?)',
                           ('other','other-turn',1,'failed',error('serverOverloaded'),2,11))
                db.commit()
            self.assertEqual(watcher.poll(),[])


if __name__ == '__main__':
    unittest.main()
