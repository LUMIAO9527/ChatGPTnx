"""Opt-in Windows loopback. Copy only table definitions from installed Orca."""
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
from nx.history_store import read_only
from nx.relay_scope import OrcaProfiles
from test_orca_handoff import A, Handoff, NATIVE, OFF, orca

RUN = subprocess.run
ROOT = Path(os.environ['APPDATA']) / 'orca'

FAKE = r'''
import json, sqlite3, sys, time
from pathlib import Path
root = Path(__file__).parent
cfg = json.loads((root/'fixture.json').read_text(encoding='utf-8-sig'))
args = sys.argv[1:]
assert args[-1] == '--json'
place = cfg['place']
sid = place['orcaSessionId']
if args[0] == 'agent-context':
    print(json.dumps(cfg['registry']))
    sys.exit()
elif args[:2] == ['account','list']:
    result = dict(accounts=[], activeAccountIdsByRuntime=dict(host=None))
elif args[:2] == ['agent','list']:
    result = dict(agents=[place], truncated=False)
elif args[:2] == ['agent','show']:
    result = dict(orcaSessionId=sid,kind='chat',places=[place])
else:
    with (root/'sends').open('a') as f:
        print(json.dumps(args), file=f)
    assert args[:3] == ['agent','send','orca_session_id:'+sid] and len(args)==5
    assert '--retry-request' not in args
    turn = cfg['turn']
    thread = cfg['thread']
    with sqlite3.connect(root/'agent-session-domain.db') as db:
        rec = json.loads(db.execute('select record_json from agent_session_records').fetchone()[0])
        rec['lease']['runtimeFence'] = rec['launchedAccount']['fence'] = 4
        rec['lease']['ownerProcess']['processStartTimeMs'] = int(time.time()*1000)
        db.execute('update agent_session_records set record_json=?',(json.dumps(rec),))
        db.execute("""insert into journal_submission_attempts
            (session_id,epoch,message_id,attempt_sequence,attempt_index,current,item_id,ordinal,
            submitted_at,fingerprint,dispatch_state,payload_json,codex_thread_id,codex_turn_id,dispatch_fence)
            values (?,'ep','op',2,0,1,'user2',5,1,'fake','accepted','{}',?,?,4)""",(sid,thread,turn))
        db.execute("""insert into journal_items(session_id,epoch,item_id,ordinal,revision,sequence,
            sequence_index,owner_fence,payload_json,kind,provider_turn_id,lifecycle_state)
            values (?,'ep','turn2',6,1,6,0,4,'{}','turn',?,'running')""",(sid,turn))
    with sqlite3.connect(root/'.codex'/'thread_history_1.sqlite') as db:
        db.execute("insert into thread_turns values (?,?,2,'inProgress',NULL,?,NULL)",(thread,turn,time.time()))
    result=cfg['receipt']
print(json.dumps(dict(ok=True,result=result)))
'''


def mirror(path, source):
    with read_only(source) as real, closing(sqlite3.connect(path)) as db, db:
        db.row_factory = sqlite3.Row
        data = {name: [dict(row) for row in db.execute(f'SELECT * FROM {name}')]
                for name, in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}
        for table in data:
            db.execute(f'DROP TABLE {table}')
        for name, ddl in real.execute("SELECT name,sql FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'"):
            if 'VIRTUAL TABLE' not in ddl:
                db.execute(ddl)
        for table, rows in data.items():
            for row in rows:
                for _, key, kind, required, default, pk in db.execute(f'PRAGMA table_info({table})'):
                    if (required or pk) and default is None and row.get(key) is None:
                        row[key] = 1 if kind == 'INTEGER' else '{}'
                db.execute(f"INSERT INTO {table} ({','.join(row)}) VALUES ({','.join('?' for k in row)})",
                           tuple(row.values()))


def main():
    t = Handoff('test_chain_auto')
    t.setUp()
    root = t.paths.root

    def prepare():
        with closing(sqlite3.connect(t.domain)) as db, db:
            db.execute("UPDATE journal_items SET owner_fence=2 WHERE owner_fence IS NULL")
            db.execute("INSERT INTO journal_items SELECT session_id,epoch,'copy',4,NULL,0,'status',"
                       "owner_fence,NULL,NULL,payload_json,0,0,0 FROM journal_items WHERE kind='status'")
        mirror(t.domain, ROOT/t.domain.name)
        mirror(t.orch, ROOT/t.orch.name)
        profile = json.loads((ROOT/'orca-profile-index.json').read_text(encoding='utf-8-sig'))['activeProfileId']
        mirror(t.profile, ROOT/'profiles'/profile/t.profile.name)
        cfg = dict(place=t.place, receipt=t.receipt, thread=t.item['thread_id'], turn=t.turn,
                   registry=t.client.capability_registry.return_value)
        (root/'fixture.json').write_text(json.dumps(cfg))
        (root/'fake.py').write_text(FAKE)
        exe = root/'orca.cmd'
        exe.write_text(f'@"{sys.executable}" -B "%~dp0fake.py" %*\n')
        client = OrcaProfiles(root, exe)
        for obj, key, value in ((orca.OrcaProfiles, 'return_value', client), (subprocess, 'run', RUN)):
            change = patch.object(obj, key, value)
            change.start()
            t.addCleanup(change.stop)

    try:
        t.setup_chain({**OFF, NATIVE: True}, before_poll=prepare)
        t.target()
        t.flow.tick()
        t.restart()
        t.flow.tick()
        row, = t.flow.rows()
        assert row['state'] == 'done' and row['linked'] == t.turn, row['note']
        assert row['receipt']['operation'] == 'op' and row['receipt']['request'] == 'req'
        t.service.switch(A)
        t.wait()
        assert t.accounts.current() == A and len(t.flow.store.data['switches']) == 2
        t.restart()
        for _ in range(3):
            t.flow.tick()
        assert len((root/'sends').read_text().splitlines()) == 1
        print('PASS: mirrored tables, one subprocess send, fence 2 -> 4, observed, restarted, switched back')
    finally:
        t.tearDown()
        t.doCleanups()


if __name__ == '__main__':
    main()
