"""Exercise the installed-product service path with disposable fixtures only."""
from contextlib import closing
from concurrent.futures import ThreadPoolExecutor
from threading import Barrier
import json
import os
from pathlib import Path
import sqlite3
import time
import unittest
from unittest.mock import patch
import test_orca_chat_resume as base
from nx import relay_scope, turns
from nx.adapters import orca
from nx.continuation import Continuation
from nx.desktop import Bridge

A, B = base.A, base.B
AUTO = 'automaticAccountSwitching'
NATIVE = 'nativeChatAutoContinueAfterUsageLimit'
MIGRATED = NATIVE + 'DefaultedOn'
OFF = {AUTO:False, NATIVE:False, MIGRATED:True}


class Handoff(base.ChatTests):
    def setup_chain(self, settings=OFF, cancel=False, busy=False, manual=False, reset=False, before_poll=None):
        self.external.stop()
        self.old_limit(journal=False)
        self.flow = self.service.resumer
        self.bridge = Bridge(self.service, None)
        self.profile = self.paths.root/'profiles'/'test'/'profile-state.db'
        self.profile.parent.mkdir(parents=True, exist_ok=True)
        (self.paths.root/'orca-profile-index.json').write_text('{"activeProfileId":"test"}')
        self.settings_doc(settings)
        profile = relay_scope.OrcaProfiles(self.paths.root, 'fixture')
        profile._command = lambda *a: dict(accounts=[],activeAccountIdsByRuntime=dict(host=None))
        self.client.profile_settings.side_effect = profile.profile_settings
        for p in (patch.object(relay_scope,'OrcaProfiles',return_value=profile),
                  patch.object(orca,'latest_turn',turns.latest_turn)):
            p.start()
            self.addCleanup(p.stop)
        now = int(time.time())
        os.utime(self.paths.auth, (now-100, now-100))
        self.owner['processStartTimeMs'] = (now-80)*1000
        self.save_lease()
        self.service.set_preferences(dict(auto_relay=not manual,task_continuation=True,resume_message='继续工作'))
        query = self.query.run
        def exhausted(email,*args,**kwargs):
            result = query(email,*args,**kwargs)
            if (reset or email == A) and result.get('windows'):
                result['windows'][0]['used'] = 100
                if reset:
                    result['windows'][0]['resets_at'] = now + 60
            return result
        self.query.run = exhausted
        self.refresh()
        with closing(sqlite3.connect(self.home/'state_5.sqlite')) as db,db:
            db.execute('CREATE TABLE threads(id,source,originator,archived)')
            db.execute("INSERT INTO threads VALUES (?,'vscode','orca_desktop',0)",(self.item['thread_id'],))
        self.hist = self.home/'thread_history_1.sqlite'
        with base.database(self.hist):
            pass
        self.watch = turns.UsageLimitWatcher(self.home,self.flow.store)
        self.assertTrue(self.watch.prime())
        with closing(sqlite3.connect(self.hist)) as db,db:
            db.execute("INSERT INTO thread_turns VALUES (?,?,1,'failed',?,?,?)",
                       (self.item['thread_id'],self.item['turn_id'],json.dumps(self.error),now-10,now))
        with closing(sqlite3.connect(self.domain)) as db,db:
            for field in ('kind','owner_fence','provider_turn_id','lifecycle_state','payload_json'):
                db.execute('ALTER TABLE journal_items ADD COLUMN '+field)
            db.execute("""INSERT INTO journal_items VALUES
                (?, 'ep','turn1',2,NULL,?,'turn',2,?,'completed',NULL),
                (?, 'ep','status1',3,NULL,0,'status',2,NULL,NULL,?)""",
                (self.sid, busy, self.item['turn_id'], self.sid, json.dumps(dict(
                    turnScope=dict(turnItemId='turn1'), body=dict(failure=dict(
                        kind='usageLimitReached',usageLimit=dict(resetsAt=(now+3600)*1000)))))))
            self.finish_schema(db)
        if cancel:
            self.cancel_native()
        self.client.run.side_effect = self.respond
        if before_poll:
            before_poll()
        self.watch.poll(self.service._record_usage_limit_events)
        self.assertEqual(len(self.flow.rows()),1)
        if reset:
            self.flow.relay_due()
            self.wait()
            row = self.flow.rows()[0]
            self.assertTrue(row.get('refreshed'), row['note'])
            self.assertEqual(row['account_reset_at'], now + 60)
            self.query.run = query
            with patch.object(time, 'time', return_value=now + 65):
                self.refresh()
                self.flow.relay_due()
                self.wait()
            row = self.flow.rows()[0]
            self.assertEqual((row.get('source'),row.get('target')), ('reset',A), row['note'])
            self.assertFalse(self.flow.store.data['switches'])
            return
        if manual:
            self.assertEqual(self.sends(), 0)
            self.service.switch(B)
        else:
            self.flow.relay_due()
        self.wait()

    def settings_doc(self, settings):
        with closing(sqlite3.connect(self.profile)) as db,db:
            db.execute('CREATE TABLE IF NOT EXISTS profile_state_documents(domain,payload)')
            db.execute("DELETE FROM profile_state_documents WHERE domain='settings'")
            db.execute("INSERT INTO profile_state_documents VALUES('settings',?)",
                       (json.dumps(settings) if settings is not None else 'broken',))

    def respond(self,*args):
        if args[1]=='send':
            self.assertEqual(self.accounts.current(),self.flow.rows()[0]['target'])
            self.lease['runtimeFence']=4
            self.owner['processStartTimeMs']=int(time.time()*1000)+100
            self.save_lease()
            with closing(sqlite3.connect(self.hist)) as db,db:
                db.execute("INSERT INTO thread_turns VALUES (?,?,2,'inProgress',NULL,?,NULL)",
                           (self.item['thread_id'],self.turn,time.time()))
        return self.command(*args)

    def restart(self):
        self.flow=self.service.resumer=Continuation(self.service)

    def target(self):
        row=self.flow.rows()[0]
        self.assertEqual(row.get('target'),B,row['note'])
        self.assertEqual(row['source'],'auto-limit')
        self.assertEqual(self.accounts.current(),B)
        self.assertEqual(len(self.flow.store.data['switches']),1)

    def done(self):
        self.flow.tick()
        self.restart()
        self.flow.tick()
        self.flow.tick()
        self.assertEqual(self.sends(),1,self.flow.rows()[0]['note'])
        self.assertEqual(self.flow.rows()[0]['state'],'done')
        self.assertEqual(self.lease['runtimeFence'],4)

    def test_chain_manual_switch(self):
        self.setup_chain(manual=True)
        self.assertEqual(self.accounts.current(), B)
        self.assertEqual(self.flow.rows()[0]['source'], 'manual')
        self.restart()
        self.done()

    def test_chain_manual_missing_commands(self):
        self.setup_chain(manual=True)
        self.client.capability_registry.return_value['commands'].clear()
        self.flow.tick()
        self.assertEqual(self.sends(), 0)

    def test_chain_manual_without_continuation(self):
        self.setup_chain(manual=True)
        self.service.set_preferences(dict(task_continuation=False))
        self.flow.tick()
        self.assertEqual(self.sends(), 0)

    def test_chain_manual_inactive_tab(self):
        self.setup_chain(manual=True)
        self.place.update(active=False, focused=False)
        self.done()

    def test_chain_manual_cancelled(self):
        self.setup_chain(manual=True, cancel=True)
        self.flow.tick()
        self.restart()
        self.flow.tick()
        self.assertEqual(self.sends(), 0)

    def test_chain_manual_unknown_switch(self):
        self.setup_chain(manual=True)
        with self.flow.store.transaction() as data:
            data['switches'].clear()
        self.restart()
        self.flow.tick()
        self.assertEqual(self.sends(), 0)

    def test_chain_manual_new_input(self):
        self.setup_chain(manual=True)
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("INSERT INTO journal_items(session_id,epoch,item_id,ordinal,message_role,live_work) "
                       "VALUES (?, 'ep', 'user2', 4, 'user', 0)", (self.sid,))
        self.flow.tick()
        self.restart()
        self.flow.tick()
        self.assertEqual(self.sends(), 0)

    def test_chain_manual_worker(self):
        self.setup_chain(manual=True)
        with closing(sqlite3.connect(self.orch)) as db, db:
            db.execute("INSERT INTO dispatch_contexts VALUES (?,NULL,'dispatched',NULL,NULL)", (self.sid,))
        self.flow.tick()
        self.assertEqual(self.flow.rows()[0]['state'], 'delegated')
        self.assertEqual(self.sends(), 0)

    def test_chain_manual_bot(self):
        self.setup_chain(manual=True)
        with closing(sqlite3.connect(self.orch)) as db, db:
            db.execute("INSERT INTO bot_conversation_acts_for VALUES (?)", (self.sid,))
        self.flow.tick()
        self.assertEqual(self.sends(), 1)

    def test_chain_manual_native_window(self):
        self.setup_chain({**OFF, NATIVE:True}, manual=True)
        self.assertEqual(self.accounts.current(), B)
        self.flow.tick()
        self.restart()
        self.flow.tick()
        self.assertEqual(self.sends(), 1)

    def test_chain_reset_native(self):
        self.setup_chain({**OFF, NATIVE:True}, reset=True)
        self.restart()
        self.flow.tick()
        self.assertEqual(self.sends(),0)

    def test_chain_reset_off(self):
        self.setup_chain(reset=True)
        self.flow.tick()
        self.assertEqual(self.sends(), 0)

    def test_chain_auto(self):
        self.setup_chain()
        self.target()
        self.done()

    def test_chain_restart_before_send(self):
        self.setup_chain()
        self.target()
        self.restart()
        self.done()

    def test_chain_cancelled(self):
        self.setup_chain(cancel=True)
        self.target()
        self.flow.tick()
        self.restart()
        self.assertEqual(self.sends(),0)
        self.assertIsNone(self.bridge.get_resume_details()[0]['items'][0]['retry_action'])
        self.flow.tick()
        details=self.bridge.get_resume_details()
        item=details[0]['items'][0]
        self.assertEqual(item['retry_action'],'retry',item['note'])
        self.assertIn('手动重试',item['note'])
        if os.environ.get('NX_HANDOFF_UI'):
            Path(os.environ['NX_HANDOFF_UI']).write_text(json.dumps(details),encoding='utf8')
        self.assertTrue(self.bridge.retry_resume_task(item['revision'],item['thread_id'])['ok'])
        self.assertFalse(self.bridge.retry_resume_task(item['revision'],item['thread_id'])['ok'])
        self.done()

    def test_chain_flip_auto_during_show(self):
        self.setup_chain()
        self.target()
        def flip(*args):
            if args[1]=='show':
                self.settings_doc(dict(OFF,automaticAccountSwitching=True))
            return self.respond(*args)
        self.client.run.side_effect=flip
        self.flow.tick()
        self.assertEqual(self.sends(),0)

    def test_chain_source_busy(self):
        self.setup_chain(busy=True)
        row=self.flow.rows()[0]
        self.assertEqual(row.get('target'), B)
        self.assertEqual(row['state'],'queued')
        with closing(sqlite3.connect(self.domain)) as db,db:
            db.execute('UPDATE journal_items SET live_work=0')
        self.flow._change(row,wake_at=0)
        self.flow.relay_due()
        self.wait()
        self.target()
        self.done()

    def test_chain_busy_timeout_retry(self):
        self.setup_chain(busy=True)
        self.flow._change(self.flow.rows()[0], wake_at=0, recheck_until=1)
        self.flow.tick()
        row=self.flow.rows()[0]
        self.assertEqual(row['state'],'blocked')
        self.assertEqual(row.get('target'), B)
        with closing(sqlite3.connect(self.domain)) as db,db:
            db.execute('UPDATE journal_items SET live_work=0')
        self.restart()
        self.bridge.get_resume_details()
        self.flow.tick()
        item=self.bridge.get_resume_details()[0]['items'][0]
        self.assertEqual(item['retry_action'],'retry',item['note'])
        self.assertTrue(self.bridge.retry_resume_task(item['revision'],item['thread_id'])['ok'])
        self.assertEqual(self.flow.rows()[0].get('target'), B)
        self.flow.relay_due()
        self.wait()
        self.target()
        self.done()

    def after_claim(self, change, retry=False, **options):
        self.setup_chain(cancel=retry, **options)
        self.assertEqual(self.flow.rows()[0]['state'], 'queued')
        if retry:
            self.flow.tick()
            row=self.flow.rows()[0]
            self.assertTrue(self.bridge.retry_resume_task(row['revision'],row['thread_id'])['ok'])
        original=self.flow.store.append
        def append(row,**kw):
            accepted=original(row,**kw)
            if not kw:
                change()
            return accepted
        with patch.object(self.flow.store,'append',side_effect=append):
            self.flow.tick()
        self.restart()
        self.flow.tick()
        self.assertEqual(self.sends(),0)
        self.assertEqual(self.flow.rows()[0]['state'],'blocked')

    def test_chain_cancel_boolean_timestamp(self):
        self.setup_chain(cancel=True)
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("""UPDATE journal_items SET payload_json=json_set(payload_json,
                '$.body.failure.usageLimit.resetsAt',json('true')) WHERE kind='status'""")
            db.execute("""UPDATE agent_session_records SET record_json=json_set(record_json,
                '$.usageLimitContinueCancel.resetsAt',json('true'))""")
        self.flow.tick()
        row = self.flow.rows()[0]
        self.assertFalse(self.bridge.retry_resume_task(row['revision'], row['thread_id'])['ok'])
        self.assertEqual(self.sends(), 0)

    def test_chain_late_cancel_retry(self):
        self.after_claim(self.cancel_native)
        row = self.flow.rows()[0]
        self.assertTrue(self.bridge.retry_resume_task(row['revision'], row['thread_id'])['ok'])
        self.dispatch_twice()

    def test_chain_late_cancel_new_input(self):
        self.after_claim(self.cancel_native)
        row = self.flow.rows()[0]
        with closing(sqlite3.connect(self.domain)) as db, db:
            db.execute("INSERT INTO journal_items(session_id,epoch,item_id,ordinal,message_role,live_work) "
                       "VALUES (?, 'ep', 'user2', 4, 'user', 0)", (self.sid,))
        self.assertFalse(self.bridge.retry_resume_task(row['revision'], row['thread_id'])['ok'])
        self.flow.tick()
        self.assertEqual(self.sends(), 0)

    def released_reset(self, fence):
        self.setup_chain(reset=True)
        self.lease.update(claimStatus='released', runtimeFence=3, ownerProcess=None,
                          deathEvidence=dict(kind='pid-absent', ownerFence=fence))
        self.save_lease()
        self.restart()

    def test_chain_released_reset(self):
        self.released_reset(2)
        self.flow.tick()
        self.assertEqual(self.sends(), 0)

    def test_chain_released_wrong_turn(self):
        self.released_reset(1)
        self.flow.tick()
        self.assertEqual(self.sends(), 0)

    def test_chain_manual_claim_concurrent_dispatch(self):
        self.setup_chain(manual=True)
        self.dispatch_twice()

    def dispatch_twice(self):
        row = self.flow.rows()[0]
        gate = Barrier(2)
        def dispatch():
            gate.wait(timeout=5)
            self.flow.dispatch(dict(row))
        with ThreadPoolExecutor(2) as workers:
            first, second = workers.submit(dispatch), workers.submit(dispatch)
            first.result(timeout=15)
            second.result(timeout=15)
        self.restart()
        self.done()

    def test_chain_two_switches_old_owner(self):
        # Model a late failure bound to the latest switch, but the owner
        # predates the preceding switch. The target and auth still match.
        self.setup_chain()
        self.target()
        self.service.switch(A)
        self.wait()
        with self.flow.store.transaction() as data:
            self.assertEqual(len(data['switches']), 2)
            row = data['work'][self.item['thread_id']]
            self.flow._ready_account(row, data['switches'][-1])
            row['crossed'] = True
        self.restart()
        self.flow.tick()
        self.assertEqual(self.sends(), 0)
        self.assertIn('未确认 Orca 进程', self.flow.rows()[0]['note'])

    def test_chain_manual_claim_switch(self):
        def change():
            self.flow.store.data['switches'][-1]['operation_id'] = 'superseded'
        self.after_claim(change, manual=True)

    def test_chain_reset_switch_away_and_back(self):
        self.setup_chain(reset=True)
        for target in (B, A):
            self.service.switch(target)
            self.wait()
            self.assertEqual(self.accounts.current(), target)
        self.owner['processStartTimeMs'] = int(time.time()*1000)+100
        self.save_lease()
        self.restart()
        self.flow.tick()
        self.assertEqual(self.sends(), 0)
        self.assertIn('未确认原账号', self.flow.rows()[0]['note'])

    def test_chain_reset_stale_owner(self):
        self.setup_chain(reset=True)
        self.owner['processStartTimeMs'] = int(time.time()*1000)-60000
        self.save_lease()
        self.flow.tick()
        self.assertEqual(self.sends(), 0)

    def test_chain_reset_cancel_mismatch(self):
        self.setup_chain(reset=True)
        self.cancel_native(1)
        self.flow.tick()
        self.assertEqual(self.sends(), 0)

    def test_chain_two_switches(self):
        self.setup_chain()
        self.target()
        self.service.switch(A)
        self.wait()
        self.assertEqual(self.accounts.current(), A)
        self.assertEqual(len(self.flow.store.data['switches']), 2)
        self.restart()
        self.flow.tick()
        self.assertEqual(self.sends(), 0)

    def test_chain_native_flip_after_claim(self):
        self.after_claim(lambda:self.settings_doc({**OFF,NATIVE:None}))

    def test_chain_cancel_revoked_after_claim(self):
        self.after_claim(lambda:self.cancel_native(1), retry=True)

    def test_chain_target_changed_after_claim(self):
        self.after_claim(lambda:self.runner('-To',A))

    def test_chain_later_turn_after_claim(self):
        def new_turn():
            with closing(sqlite3.connect(self.hist)) as db,db:
                db.execute("INSERT INTO thread_turns VALUES (?,?,2,'inProgress',NULL,?,NULL)",
                           (self.item['thread_id'],self.turn,time.time()))
        self.after_claim(new_turn)

    def test_chain_auto_flip_during_manual_show(self):
        self.setup_chain(cancel=True)
        self.flow.tick()
        row=self.flow.rows()[0]
        self.assertTrue(self.bridge.retry_resume_task(row['revision'],row['thread_id'])['ok'])
        def flip(*args):
            if args[1]=='show':
                self.settings_doc({**OFF,AUTO:True})
            return self.respond(*args)
        self.client.run.side_effect=flip
        self.flow.tick()
        self.assertEqual(self.sends(),0)

    def retry_item(self):
        self.bridge.get_resume_details()
        self.flow.tick()
        return self.bridge.get_resume_details()[0]['items'][0]

    def test_chain_no_target_never_rebinds(self):
        self.setup_chain(None)
        self.flow._change(self.flow.rows()[0],wake_at=0,recheck_until=1)
        self.flow.relay_due()
        with closing(sqlite3.connect(self.domain)) as db,db:
            self.settings_doc(OFF)
        self.runner('-To',B)
        item=self.retry_item()
        self.assertIsNone(item['retry_action'])
        self.assertFalse(self.bridge.retry_resume_task(item['revision'],item['thread_id'])['ok'])
        self.assertFalse(self.flow.rows()[0].get('target'))
        self.assertEqual(self.sends(),0)

    def test_chain_source_settings_recovered(self):
        self.setup_chain(None)
        self.assertFalse(self.flow.rows()[0].get('target'))
        self.settings_doc(OFF)
        self.restart()
        item=self.retry_item()
        self.assertEqual(item['retry_action'],'retry',item['note'])
        self.assertTrue(self.bridge.retry_resume_task(item['revision'],item['thread_id'])['ok'])
        self.flow.relay_due()
        self.wait()
        self.target()
        self.done()

    def test_chain_after_abort_recover(self):
        self.after_claim(lambda:self.settings_doc(None))
        self.assertFalse(self.flow.store.consumed(self.flow.rows()[0]))
        self.settings_doc(OFF)
        item=self.retry_item()
        self.assertEqual(item['retry_action'],'retry',item['note'])
        self.assertTrue(self.bridge.retry_resume_task(item['revision'],item['thread_id'])['ok'])
        self.done()

    def test_chain_unknown_send_only_ack(self):
        self.setup_chain()
        self.target()
        def lose(*args):
            if args[1]=='send':
                raise orca.ScopeUnavailable('unknown')
            return self.respond(*args)
        self.client.run.side_effect=lose
        self.flow.tick()
        self.restart()
        item=self.retry_item()
        self.assertEqual(self.sends(),1)
        self.assertTrue(item['can_ack'])
        self.assertIsNone(item['retry_action'])
        self.assertTrue(self.flow.store.consumed(self.flow.rows()[0]))
        self.assertIn('待核实',item['note'])
        self.assertFalse(self.bridge.retry_resume_task(item['revision'],item['thread_id'])['ok'])
        self.assertEqual(self.sends(),1)

    def claim_race(self, mode, change):
        def mutate():
            if change == 'native':
                self.settings_doc({**OFF, NATIVE:None})
            elif change == 'cancel':
                self.cancel_native()
            elif change == 'contract':
                self.client.capability_registry.return_value['commands'].clear()
            elif change == 'account':
                self.runner('-To', B if mode == 'reset' else A)
            elif change == 'input':
                with closing(sqlite3.connect(self.domain)) as db, db:
                    db.execute("INSERT INTO journal_items(session_id,epoch,item_id,ordinal,message_role,live_work) "
                               "VALUES (?, 'ep', 'later', 4, 'user', 0)", (self.sid,))
            else:
                self.place[change] = True
        self.after_claim(mutate, manual=mode == 'manual', reset=mode == 'reset')

    def switch_matrix(self, mode, active, settings):
        self.place.update(active=active, focused=active)
        self.setup_chain(settings, manual=mode == 'manual', reset=mode == 'reset')
        self.assertEqual(self.flow.rows()[0]['source'], mode)
        self.restart()
        if mode != 'reset' and settings.get(NATIVE) is not None:
            self.done()
        else:
            self.flow.tick()
            self.restart()
            self.flow.tick()
            self.assertEqual(self.sends(), 0)

    def no_send(self, settings):
        self.setup_chain(settings)
        self.flow.tick()
        self.restart()
        self.flow.tick()
        self.assertEqual(self.sends(),0)
        if settings and settings.get(AUTO):
            self.assertEqual(self.accounts.current(),A)

for key, doc in dict(on_on={**OFF,AUTO:True,NATIVE:True}, on_off={**OFF,AUTO:True},
                     absent={},
                     missing_native={AUTO:False,MIGRATED:True}, malformed=None).items():
    setattr(Handoff,'test_chain_'+key,lambda self,d=doc:self.no_send(d))


for mode in ('reset', 'manual', 'auto-limit'):
    for change in ('native', 'cancel', 'contract', 'account', 'input', 'worker', 'isBot', 'background'):
        setattr(Handoff, 'test_chain_claim_' + mode.replace('-', '_') + '_' + change,
                lambda self,m=mode,c=change:self.claim_race(m,c))
    for active in (True, False):
        for label, settings in [('default', {}), ('enabled', {**OFF,NATIVE:True}), ('disabled', OFF)]:
            name = 'test_chain_{}_{}_{}'.format(mode.replace('-', '_'), 'active' if active else 'inactive', label)
            setattr(Handoff, name, lambda self,m=mode,a=active,d=settings:self.switch_matrix(m,a,d))


def load_tests(loader, tests, pattern):
    return unittest.TestSuite(Handoff(n) for n in loader.getTestCaseNames(Handoff) if n.startswith('test_chain_'))
