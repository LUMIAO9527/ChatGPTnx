"""Hidden agent histories must never become desktop continuation requests."""
import copy
import json
from pathlib import Path
import sqlite3
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]/'src'))
from nx.desktop import Bridge
from nx.turns import UsageLimitWatcher
from nx.storage import Paths


class SubagentResumeTests(unittest.TestCase):
    PARENT = '00000000-0000-4000-8000-000000000001'
    CHILD = '00000000-0000-4000-8000-000000000002'
    TURN = '00000000-0000-4000-8000-000000000003'
    OTHER_TURN = '00000000-0000-4000-8000-000000000004'

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.paths = Paths(Path(self.temp.name), Path(self.temp.name)/'codex')
        self.paths.home.mkdir()
        with sqlite3.connect(self.paths.home/'state_5.sqlite') as db:
            db.execute('CREATE TABLE threads (id TEXT,title TEXT,archived INTEGER,source TEXT,name TEXT,rollout_path TEXT,thread_source TEXT)')
            db.execute('INSERT INTO threads VALUES (?,?,0,?,NULL,NULL,?)',
                (self.PARENT,'有完整名称的主任务','cli','cli'))
            db.execute('INSERT INTO threads VALUES (?,?,0,?,NULL,NULL,?)',
                (self.CHILD,'',json.dumps({'subagent':{'thread_spawn':{
                    'parent_thread_id':self.PARENT,'agent_path':'/root/checker'}}}), 'subagent'))
        db.close()
        self.stop = threading.Event()
    def tearDown(self):
        self.stop.set()
        self.temp.cleanup()

    def event(self, child=True):
        return {'thread_id':self.CHILD if child else self.PARENT,
                'turn_id':self.TURN if child else self.OTHER_TURN,'was_active':True}

    def history(self):
        db = sqlite3.connect(self.paths.home/'thread_history_1.sqlite')
        db.execute('CREATE TABLE thread_turns (thread_id TEXT,turn_id TEXT,status TEXT,error_json TEXT,started_at INTEGER,completed_at INTEGER,rollout_ordinal INTEGER)')
        return db

    def test_child_limit_does_not_trigger_desktop_relay(self):
        with self.history() as db:
            db.execute('INSERT INTO thread_turns VALUES (?,?,?,?,?,?,?)',
                (self.PARENT,self.OTHER_TURN,'completed',None,1,10,1))
        watcher=UsageLimitWatcher(self.paths.home)
        self.assertTrue(watcher.prime())
        with db:
            db.execute('INSERT INTO thread_turns VALUES (?,?,?,?,?,?,?)',
                (self.CHILD,self.TURN,'failed',json.dumps({'codexErrorInfo':'usageLimitExceeded'}),2,11,1))
        db.close()
        consumer=Mock()
        self.assertEqual(watcher.poll(consumer),[])
        consumer.assert_not_called()
        self.assertEqual(watcher.poll(),[])


    def test_legacy_child_is_read_only_and_points_to_parent(self):
        from nx.continuation import Continuation
        self.paths.data.mkdir(exist_ok=True)
        (self.paths.data/'resume.json').write_text(json.dumps({'pending':[self.event()]}))
        flow = Continuation(Mock(paths=self.paths))
        self.assertEqual(flow.rows(), [])
        item = flow.details()[0]['items'][0]
        self.assertEqual(item['open_target'], self.PARENT)
        self.assertIsNone(item['retry_action'])
