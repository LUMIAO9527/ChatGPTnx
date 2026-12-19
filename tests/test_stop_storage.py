"""Offline fault injection. No real storage, observer, service or network."""
from copy import deepcopy
import json
from pathlib import Path
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0,str(Path(__file__).resolve().parents[1]/'src'))
from nx.remote import Remote
from nx import credentials


class StopStore(unittest.TestCase):
    def setUp(self):
        self.wall=1000000.
        self.trace=[]
        self.bad=set()
        self.enterContext(patch('nx.remote.time.time',side_effect=lambda:self.wall))
        self.enterContext(patch('nx.remote.time.monotonic',side_effect=lambda:self.wall))
        self.enterContext(patch('nx.remote.credentials.write_credential_bytes',side_effect=self.primary))
        self.enterContext(patch('nx.remote.private_json',side_effect=self.backup))
        self.enterContext(patch('nx.remote.assert_safe_path',return_value=SimpleNamespace(read_bytes=self.read)))
        self.enterContext(patch('nx.remote.credentials.decode_credential_bytes',side_effect=lambda _:json.dumps(self.paired)))
        self.remote=self.machine()
        self.old=self.add(self.remote,1)
        self.remote.save_paired()
        self.remote.save_meta()
        self.trace.clear()
        self.wall+=1

    def machine(self):
        return Remote(SimpleNamespace(data=Path('unused'),resources=Path('unused')))

    def add(self,r,i):
        device='device-'+str(i)
        r.devices[device]=dict(id=device,mode='wifi',name='same display name')
        s=dict(device=device,name='same display name',mode='wifi',write=True,autoEnter=True,
               seen=self.wall,end=self.wall+86400,csrf='synthetic',channels={},results={})
        r.auth.sessions[bytes([i])*32]=s
        return s

    def primary(self,path,data):
        self.trace.append('primary')
        if 'primary' in self.bad:
            raise OSError('injected')
        self.paired=json.loads(data)

    def backup(self,path,data):
        self.trace.append('backup')
        if 'backup' in self.bad:
            raise OSError('injected')
        self.meta=deepcopy(data)

    def read(self):
        return json.dumps({credentials.FORMAT_KEY:1,'protection':'dpapi-current-user'}).encode()

    def rebuild(self):
        r=self.machine()
        r.devices=deepcopy(self.meta['devices'])
        self.assertGreater(r.load_paired(),0)
        return r

    def stop(self,*bad):
        self.bad=set(bad)
        r=self.remote
        r.grant=Mock(session=self.old,peer=None)
        r.grant.close.side_effect=lambda:self.trace.append('closed')
        result=r.request('stop')
        self.assertIsNone(r.grant)
        self.assertTrue(self.old['windowsStopped'])
        self.assertFalse(self.old['autoEnter'])
        self.assertEqual(self.trace[0],'closed')
        return result['error']

    def tick(self,r,seconds=0):
        self.wall+=seconds
        with patch.object(r.stop,'wait',side_effect=[False,True]):
            r.check_grant()

    def test_primary_failure_backup_success_retains_dirty(self):
        r=self.remote
        saved=r.saved
        self.assertFalse(self.stop('primary'))
        self.assertEqual(self.trace,['closed','primary','backup'])
        self.assertTrue(self.meta['devices']['device-1']['windowsStopped'])
        self.assertTrue(r.auth.touched)
        self.assertEqual(r.saved,saved)
        self.bad.clear()
        self.tick(r,60)
        self.assertTrue(self.paired['sessions'][0]['windowsStopped'])
        self.assertFalse(r.auth.touched)

    def test_both_failed_recover_primary_without_stopping_new_pairing(self):
        self.assertIn('停止',self.stop('primary','backup'))
        self.assertEqual(self.trace,['closed','primary','backup'])
        self.assertTrue(self.remote.auth.touched)
        new=self.add(self.remote,2)
        self.bad.clear()
        self.tick(self.remote,60)
        rows={row['device']:row for row in self.paired['sessions']}
        self.assertTrue(rows['device-1'].get('windowsStopped'))
        self.assertFalse(rows['device-2'].get('windowsStopped'))
        self.assertTrue(new['write'] and new['autoEnter'])
        self.assertFalse(self.remote.auth.touched)

    def test_only_backup_recovers_first(self):
        self.assertTrue(self.stop('primary','backup'))
        self.bad.remove('backup')
        self.tick(self.remote,60)
        self.assertTrue(self.meta['devices']['device-1'].get('windowsStopped'))
        self.assertTrue(self.remote.auth.touched)
        self.tick(self.remote,60)
        self.assertEqual(self.trace.count('backup'),2)

    def test_missing_device_still_writes_live_stop(self):
        self.remote.devices.clear()
        self.assertFalse(self.stop())
        self.assertEqual(self.trace,['closed','primary'])
        self.assertTrue(self.paired['sessions'][0]['windowsStopped'])
        self.assertFalse(self.remote.devices)

    def test_missing_device_unwritable_reports_and_retries(self):
        self.remote.devices.clear()
        self.assertTrue(self.stop('primary'))
        self.assertTrue(self.remote.auth.touched)
        self.assertEqual(self.trace,['closed','primary'])
        self.bad.clear()
        self.tick(self.remote,60)
        self.assertTrue(self.paired['sessions'][0].get('windowsStopped'))
        self.assertFalse(self.remote.devices)

    def test_backup_marker_overrides_old_store_then_repairs_after_rebuild(self):
        self.stop('primary')
        r=self.rebuild()
        old=next(iter(r.auth.sessions.values()))
        self.assertTrue(old['windowsStopped'] and old['write'])
        self.assertFalse(old['autoEnter'])
        self.assertTrue(r.auth.touched)
        self.bad.clear()
        self.tick(r,60)
        self.assertTrue(self.paired['sessions'][0].get('windowsStopped'))
        self.assertFalse(r.auth.touched)

    def test_no_busy_loop_and_no_old_snapshot_after_repair(self):
        self.stop('primary','backup')
        for _ in range(8):
            self.tick(self.remote,.25)
        self.assertEqual(self.trace.count('primary'),1)
        self.remote.auth.sessions.clear()
        self.remote.devices.clear()
        self.add(self.remote,2)
        self.bad.clear()
        self.tick(self.remote,60)
        self.assertEqual([s['device'] for s in self.paired['sessions']],['device-2'])
        self.assertFalse(self.paired['sessions'][0].get('windowsStopped'))

    def test_existing_marker_survives_two_rebuilds_without_affecting_same_name(self):
        self.add(self.remote,2)
        self.remote.save_paired()
        self.remote.save_meta()
        self.meta['devices']['device-1']['windowsStopped']=True
        self.bad={'primary'}
        for _ in range(2):
            r=self.rebuild()
            rows={s['device']:s for s in r.auth.sessions.values()}
            self.assertTrue(rows['device-1']['windowsStopped'])
            self.assertTrue(rows['device-1']['write'])
            self.assertFalse(rows['device-1']['autoEnter'])
            self.assertFalse(rows['device-2'].get('windowsStopped'))
            self.assertTrue(rows['device-2']['autoEnter'])
            self.tick(r,60)
            self.assertTrue(r.auth.touched)
        self.bad.clear()
        self.tick(r,60)
        self.assertFalse(r.auth.touched)
        self.assertTrue(self.paired['sessions'][0]['windowsStopped'])
        self.assertFalse(self.paired['sessions'][1].get('windowsStopped'))

    def test_persistent_error_bounded_retry_then_primary_recovers(self):
        self.assertIn('尚未保存',self.stop('primary','backup'))
        for _ in range(119):
            self.tick(self.remote,.25)
        self.assertEqual(self.trace,['closed','primary','backup'])
        self.tick(self.remote,.25)
        self.assertEqual(self.trace,['closed','primary','backup','primary','backup'])
        self.bad.clear()
        self.tick(self.remote,30)
        self.assertEqual(self.trace[-1],'primary')
        self.assertFalse(self.remote.auth.touched)
        self.assertTrue(self.paired['sessions'][0]['windowsStopped'])

    def test_primary_failure_without_stop_does_not_fake_a_commit(self):
        self.remote.auth.touched=True
        saved=self.remote.saved
        self.bad={'primary'}
        with self.assertRaises(OSError):
            self.remote.save_paired()
        self.assertTrue(self.remote.auth.touched)
        self.assertEqual(self.remote.saved,saved)

    def test_unrelated_success_cancels_retry(self):
        self.stop('primary','backup')
        self.bad.clear()
        self.remote.save_paired()
        previous=list(self.trace)
        self.tick(self.remote,60)
        self.assertEqual(self.trace,previous)
        self.assertFalse(self.remote.auth.touched)

    def test_unsaved_stop_was_not_durable(self):
        self.assertTrue(self.stop('primary','backup'))
        cold=self.rebuild()
        self.assertFalse(next(iter(cold.auth.sessions.values())).get('windowsStopped'))


if __name__=='__main__':
    unittest.main()
