import threading
import time
from unittest.mock import patch
import test_stop_storage as base

clock = time.monotonic


class Retry(base.StopStore):
    def backup(self,path,data):
        if 'runtime' in self.bad:
            self.trace.append('backup')
            raise RuntimeError('injected backup')
        super().backup(path,data)

    def status(self):
        return self.remote.snapshot('')['stopSave']

    def test_request_exception(self):
        self.assertIn('尚未保存',self.stop('primary','runtime'))
        self.assertEqual(self.status(),'pending')

    def test_worker_exception(self):
        self.stop('primary','backup')
        self.bad={'primary','runtime'}
        self.tick(self.remote,30)
        self.tick(self.remote,29)
        self.assertEqual(self.trace.count('backup'),2)
        self.bad.clear()
        self.tick(self.remote,1)
        self.assertEqual(self.status(),'')
        self.assertTrue(self.paired['sessions'][0]['windowsStopped'])

    def test_close_retry(self):
        self.stop('primary','backup')
        self.bad.clear()
        r=self.remote
        r.routes['wifi']=base.Mock()
        r.close()
        r.close()
        self.assertEqual(self.trace.count('primary'),2)
        self.assertTrue(self.paired['sessions'][0]['windowsStopped'])
        self.assertFalse(r.auth.sessions)

    def test_close_bounded(self):
        self.stop('primary','backup')
        self.bad={'primary','runtime'}
        self.remote.close()
        self.remote.close()
        self.assertEqual(self.trace,['closed','primary','backup','primary','backup'])
        self.assertEqual(self.status(),'pending')

    def test_desktop_state(self):
        self.stop('primary','backup')
        self.assertEqual(self.status(),'pending')
        self.bad.remove('backup')
        self.remote.save_meta()
        self.assertEqual(self.status(),'backup')
        self.assertTrue(self.remote.auth.touched)
        self.assertTrue(next(iter(self.rebuild().auth.sessions.values()))['windowsStopped'])
        self.bad.clear()
        self.remote.persist()
        self.assertEqual(self.status(),'')
        self.tick(self.remote,31)
        self.assertEqual(self.trace.count('primary'),2)

    def test_missing_record(self):
        self.remote.devices.clear()
        self.stop('primary')
        self.remote.save_meta()
        self.assertEqual(self.status(),'pending')
        self.bad.clear()
        self.remote.close()
        self.assertEqual(self.status(),'')

    def test_remove_device(self):
        self.stop('primary','backup')
        self.bad.clear()
        self.assertFalse(self.remote.revoke_device(self.old['device']))
        self.assertEqual(self.status(),'')
        self.tick(self.remote,35)
        self.assertEqual(self.paired['sessions'],[])

    def test_same_name_pair(self):
        r=self.remote
        r.enabled=True
        def pair():
            args=('wifi','http://test','local','iPad')
            ticket=r.auth.issue(*args[:2]).split('=')[1]
            proof,_=r.pair({'ticket':ticket},*args)
            r.auth.decide(proof['id'],True,True)
            with patch('nx.remote.secure_path'),patch.object(base.Path,'mkdir'):
                _,secret=r.pair(proof,*args)
            return r.auth.session('wifi',secret)
        r.devices.clear()
        r.auth.sessions.clear()
        self.old=pair()
        self.trace.clear()
        self.stop('primary','backup')
        self.bad.clear()
        new=pair()
        self.assertEqual(new['name'],self.old['name'])
        self.assertNotEqual(new['device'],self.old['device'])
        self.assertEqual(self.status(),'')
        self.tick(r,60)
        rows={s['device']:s for s in self.rebuild().auth.sessions.values()}
        self.assertTrue(rows[self.old['device']]['windowsStopped'])
        self.assertFalse(rows[new['device']].get('windowsStopped'))
        self.assertTrue(rows[new['device']]['write'])

    def test_close_backup_only(self):
        self.stop('primary','backup')
        self.bad.remove('backup')
        self.remote.close()
        self.assertEqual(self.status(),'backup')
        self.assertTrue(next(iter(self.rebuild().auth.sessions.values()))['windowsStopped'])

    def test_unrelated_write_failure_propagates(self):
        self.bad={'runtime'}
        with self.assertRaises(RuntimeError):
            self.remote.save_meta()
        self.assertEqual(self.status(),'')

    def test_real_worker(self):
        r=self.remote
        with patch('nx.remote.time.monotonic',clock):
            self.stop('primary','backup')
            self.bad={'primary','runtime'}
            start=clock()
            worker=threading.Thread(target=r.check_grant,daemon=True)
            worker.start()
            try:
                while worker.is_alive() and self.trace.count('backup')<2 and clock()-start<33:
                    time.sleep(.05)
                self.assertTrue(worker.is_alive())
                self.assertEqual(self.trace.count('backup'),2)
                self.bad.clear()
                while worker.is_alive() and r.auth.touched and clock()-start<64:
                    time.sleep(.05)
                elapsed=clock()-start
                print('real seconds',round(elapsed,2),'alive',worker.is_alive(),'trace',self.trace)
                self.assertTrue(worker.is_alive())
                self.assertGreaterEqual(elapsed,60)
                self.assertEqual(self.trace.count('primary'),3)
                self.assertTrue(self.paired['sessions'][0]['windowsStopped'])
                self.assertEqual(self.status(),'')
            finally:
                r.stop.set()
                worker.join(2)
