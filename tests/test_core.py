"""Offline unit / transaction tests. All identities are synthetic."""
from pathlib import Path
import base64
import ctypes
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from types import SimpleNamespace
from unittest.mock import patch, Mock
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
import nx.core as core
from nx.storage import Paths, State, Accounts, atomic_bytes, identity, credential_metadata, safe_email, timestamp
from nx.core import (Service, relay_candidate, location_marker_issue,
                     LOCATION_MARKER)
from nx.quota import RPCError, Query, normalize_limits, normalize_usage
from nx.quota_http import credential_fingerprint
from nx.desktop import Desktop, launch_chatgpt, popup_position


_windll_patch = None

def setUpModule():
    global _windll_patch
    if not hasattr(ctypes, 'windll'):
        _windll_patch = patch.object(ctypes, 'windll', SimpleNamespace(user32=Mock()), create=True)
        _windll_patch.start()

def tearDownModule():
    if _windll_patch:
        _windll_patch.stop()

def auth(email, extra=None, *, subject=None):
    payload={'email':email, 'exp':1900000000, 'https://api.openai.com/auth':extra or {}}
    payload['sub'] = subject or 'fixture-' + email
    middle=base64.urlsafe_b64encode(json.dumps(payload).encode()).decode().rstrip('=')
    return json.dumps({'tokens':{'id_token':'fixture.'+middle+'.not-signed','account_id':'fixture-'+email,
                                 'access_token':'synthetic-test-only',
                                 'refresh_token':'synthetic-test-only'}}).encode()

def limits():
    return {'rateLimits':{'planType':'plus','primary':{'usedPercent':74,'windowDurationMins':300,'resetsAt':1900000000},
             'secondary':{'usedPercent':92,'windowDurationMins':10080,'resetsAt':1900500000},'credits':{'balance':'12.50'}}}

class FakeQuery:
    def __init__(self): self.calls=[];self.fail=set();self.codes={};self.delay=0;self.preflight=[]
    def run(self,email,current,usage=False,subscription=False,cancel=None,preflight=False):
        self.calls.append((email,current,usage))
        self.preflight.append((email,preflight))
        until=time.monotonic()+self.delay
        while time.monotonic()<until:
            if cancel and cancel.is_set():return {'email':email,'ok':False,'err':'paused','error_code':'cancelled'}
            time.sleep(.01)
        if email in self.fail or email in self.codes:return {'email':email,'ok':False,'err':'fixture failure','error_code':self.codes.get(email,'fixture')}
        if subscription:return {'ok':True,'status':'not_provided','date':None,'verified':False,'account_checked_online':True,'checked_at':int(time.time())}
        if usage:return normalize_usage({'summary':{'lifetimeTokens':42},'dailyUsageBuckets':None})
        return normalize_limits(limits(),email)


class Fixture(unittest.TestCase):
    def setUp(self):
        self.tmp=tempfile.TemporaryDirectory()
        root=Path(self.tmp.name)
        self.paths=Paths(root,root/'codex')
        self.accounts=Accounts(self.paths)
        self.accounts.write(['a@example.com','b@example.com'])
        for email in self.accounts.all():atomic_bytes(self.paths.snapshot(email),auth(email))
        atomic_bytes(self.paths.auth,auth('a@example.com'))
        self.query=FakeQuery()
        # No external client is installed for these fixtures: automatic relay
        # must be decided by quota alone, never by this machine's Orca profile.
        self.external=patch('nx.core.takeover',return_value=None)
        self.external.start()
        self.addCleanup(self.external.stop)
        self.service=Service(self.paths,self.query,self.runner)
    def test_early_anchor_selection_persists_only_plus_and_stays_optional(self):
        atomic_bytes(self.paths.snapshot('b@example.com'),
                     auth('b@example.com', {'chatgpt_plan_type': 'plus'}))
        before = self.paths.auth.read_bytes()
        self.assertFalse(self.service.state.get('settings')['early_anchor'])
        self.assertTrue(self.service.set_early_anchor_account('b@example.com', True)['ok'])
        self.assertFalse(self.service.set_early_anchor_account('a@example.com', True)['ok'])
        self.assertFalse(self.service.set_early_anchor_account('b@example.com', 'yes')['ok'])
        self.assertFalse(self.service._anchor_allowed('b@example.com'))
        self.assertTrue(self.service.set_preferences({'early_anchor': True})['ok'])
        self.assertTrue(self.service._anchor_allowed('b@example.com'))
        self.assertFalse(self.service._anchor_allowed('a@example.com'))
        self.assertEqual(State(self.paths).get('settings')['early_anchor_accounts'], ['b@example.com'])
        self.assertEqual(self.paths.auth.read_bytes(), before)

    def test_early_anchor_quota_update_preserves_other_accounts_and_reset_details(self):
        original = normalize_limits(limits(), 'a@example.com')
        original['banked_resets'] = {'available_count': 1, 'items': [{'title': 'fixture'}]}
        self.service.state.change('cache', lambda old: {'updated': 123, 'accounts': [
            original, {'email': 'b@example.com', 'ok': True}]})
        newer = normalize_limits(limits(), 'a@example.com')
        newer['windows'][0]['used'] = 0
        self.service._record_anchor_limits(newer)
        result = self.service.state.get('cache')
        self.assertEqual(result['updated'], 123)
        self.assertEqual(result['accounts'][0]['banked_resets'], original['banked_resets'])
        self.assertEqual(result['accounts'][0]['windows'][0]['used'], 0)
        self.assertEqual(result['accounts'][1], {'email': 'b@example.com', 'ok': True})

    def test_preheat_dispatch_yields_to_switch_and_resume_without_waiting(self):
        self.service.state.setting(early_anchor=True, early_anchor_accounts=['b@example.com'])
        with self.service._anchor_dispatch('b@example.com') as ready:
            self.assertTrue(ready)
            self.assertTrue(self.service.desktop_gate.locked())
        self.assertFalse(self.service.desktop_gate.locked())
        self.service.operation = {'kind': 'switch'}
        with self.service._anchor_dispatch('b@example.com') as ready:
            self.assertFalse(ready)
        self.service.operation = None
        self.service.desktop_gate.acquire()
        try:
            with self.service._anchor_dispatch('b@example.com') as ready:
                self.assertFalse(ready)
        finally:
            self.service.desktop_gate.release()

    def test_normal_refresh_updates_preheat_schedule(self):
        with patch.object(self.service.early_anchor, 'observe_limits') as observe:
            self.service._refresh(['b@example.com'])
        self.assertEqual(observe.call_count, 1)
        self.assertEqual(observe.call_args.args[0]['email'], 'b@example.com')
        self.assertTrue(observe.call_args.args[0]['ok'])

    def tearDown(self):
        self.service.stop.set()
        self.wait()
        for handler in list(self.service.log.handlers):
            self.service.log.removeHandler(handler)
            handler.close()
        self.tmp.cleanup()
    def wait(self,timeout=4):
        deadline=time.monotonic()+timeout
        while self.service.operation or self.service.gate.locked():
            if time.monotonic()>deadline:self.fail('operation did not finish')
            time.sleep(.015)
        time.sleep(.04)
        if self.service.operation:return self.wait(timeout)
    def runner(self,*args):
        if '-To' in args:
            # The real helper refreshes the current account's snapshot from the
            # live credential after stopping the desktop and before replacing it.
            if self.paths.auth.exists():
                email,_=identity(self.paths.auth)
                if email:atomic_bytes(self.paths.snapshot(email),self.paths.auth.read_bytes())
            atomic_bytes(self.paths.auth,self.paths.snapshot(args[-1]).read_bytes())
        elif '-Park' in args:
            email,_=identity(self.paths.auth)
            if email:atomic_bytes(self.paths.snapshot(email),self.paths.auth.read_bytes())
            self.paths.auth.unlink(missing_ok=True)
        elif '-Snapshot' in args:
            email,_=identity(self.paths.auth)
            atomic_bytes(self.paths.snapshot(email),self.paths.auth.read_bytes())
    def refresh(self):self.service.refresh();self.wait()

    @unittest.skipUnless(os.name == 'nt', 'Windows DPAPI credential store')
    def test_adopt_saves_live_credential_without_helper_script(self):
        atomic_bytes(self.paths.auth, auth('fresh@example.com'))
        with patch.object(self.service, 'runner',
                          side_effect=AssertionError('helper script must not run')):
            result = self.service.adopt_current()
        self.assertTrue(result.get('accepted'))
        self.wait()
        self.assertIn('fresh@example.com', self.accounts.all())
        saved = self.paths.snapshot('fresh@example.com')
        self.assertEqual(identity(saved), ('fresh@example.com', 'fixture-fresh@example.com'))
        self.assertIn(b'chatgptnx_credential', saved.read_bytes())

    @unittest.skipUnless(os.name == 'nt', 'Windows DPAPI credential store')
    def test_adopt_write_failure_is_actionable(self):
        atomic_bytes(self.paths.auth, auth('fresh-write@example.com'))
        with patch('nx.core.write_credential_bytes', side_effect=PermissionError('denied')):
            self.assertTrue(self.service.adopt_current().get('accepted'))
            self.wait()
        self.assertEqual(self.service.last_error['code'], 'write')
        self.assertNotIn('fresh-write@example.com', self.accounts.all())

    @unittest.skipUnless(os.name == 'nt', 'Windows DPAPI credential store')
    def test_adopt_protection_failure_is_actionable(self):
        from nx.credentials import CredentialProtectionError
        atomic_bytes(self.paths.auth, auth('fresh-protect@example.com'))
        with patch('nx.core.write_credential_bytes',
                   side_effect=CredentialProtectionError('synthetic protection failure')):
            self.assertTrue(self.service.adopt_current().get('accepted'))
            self.wait()
        self.assertEqual(self.service.last_error['code'], 'protect')

    @unittest.skipUnless(os.name == 'nt', 'Windows DPAPI credential store')
    def test_adopt_credential_failure_is_actionable(self):
        atomic_bytes(self.paths.auth, auth('fresh-credential@example.com'))
        with patch('nx.core.read_credential_bytes', side_effect=OSError('changed')):
            self.assertTrue(self.service.adopt_current().get('accepted'))
            self.wait()
        self.assertEqual(self.service.last_error['code'], 'credential')

    @unittest.skipUnless(os.name == 'nt', 'Windows DPAPI credential store')
    def test_adopt_existing_but_unreadable_auth_reports_protection(self):
        from nx.credentials import CredentialProtectionError
        dispatch = {'protect': CredentialProtectionError('synthetic'),
                    'credential': OSError('synthetic')}
        for code, failure in dispatch.items():
            with self.subTest(code=code):
                with patch('nx.storage._credential_record', return_value=({}, {})), \
                        patch('nx.core.read_credential_bytes', side_effect=failure):
                    self.assertTrue(self.service.adopt_current().get('accepted'))
                    self.wait()
                self.assertEqual(self.service.last_error['code'], code)

    def test_stale_relay_candidate_is_refreshed_and_selected(self):
        self.refresh()
        cache=self.service.state.get('cache')
        for a in cache['accounts']:
            a['fetched_at']=time.time()-601
        self.service.state.update(cache=cache)
        self.assertIsNone(self.service.get_data()['relay_email'])
        before=len(self.query.calls)
        self.assertTrue(self.service.refresh_stale_relay_accounts(self.service.get_data()))
        self.wait()
        self.assertEqual(len(self.query.calls)-before,2)
        self.assertEqual(self.service.get_data()['relay_email'],'b@example.com')
        self.assertFalse(self.service.refresh_stale_relay_accounts(self.service.get_data()))

    def test_failed_candidate_refresh_does_not_loop(self):
        self.refresh()
        cache=self.service.state.get('cache')
        for a in cache['accounts']:a['fetched_at']=time.time()-601
        self.service.state.update(cache=cache)
        self.query.fail=set(self.accounts.all())
        self.assertTrue(self.service.refresh_stale_relay_accounts(self.service.get_data()))
        self.wait()
        before=len(self.query.calls)
        self.assertFalse(self.service.refresh_stale_relay_accounts(self.service.get_data()))
        self.assertEqual(len(self.query.calls),before)

class StorageTests(Fixture):
    def test_identity(self):self.assertEqual(self.accounts.current(),'a@example.com')
    def test_no_chdir(self):
        before=os.getcwd();self.refresh();self.assertEqual(os.getcwd(),before)
    def test_atomic_state_settings_keep_cache(self):
        self.refresh();self.service.state.setting(notify_low=True);self.assertEqual(len(self.service.state.get('cache')['accounts']),2)
    def test_atomic_write_retries_transient_windows_reader_lock(self):
        target=self.paths.data/'retry.json';original=os.replace;attempts=[]
        def briefly_locked(source,destination):
            attempts.append(destination)
            if len(attempts)==1:raise PermissionError('fixture reader lock')
            return original(source,destination)
        with patch('nx.storage.os.replace',side_effect=briefly_locked):atomic_bytes(target,b'{"ok":true}')
        self.assertEqual(target.read_bytes(),b'{"ok":true}');self.assertEqual(len(attempts),2)
    def test_removed_settings_are_not_loaded(self):
        atomic_bytes(self.paths.data/'state.json',b'{"settings":{"obsolete":true,"theme":"orbit","relay_pick":"b@example.com","task_continuation":true,"auto_relay":true},"cache":{"updated":123,"accounts":[]}}')
        state=State(self.paths);self.assertNotIn('obsolete',state.get('settings'));self.assertNotIn('theme',state.get('settings'));self.assertNotIn('relay_pick',state.get('settings'));self.assertTrue(state.get('settings')['task_continuation']);self.assertTrue(state.get('settings')['auto_relay']);self.assertEqual(state.get('cache')['updated'],123)
        self.assertIn('task_continuation',json.loads((self.paths.data/'state.json').read_text(encoding='utf-8'))['settings'])
    def test_malformed_saved_continuation_settings_use_safe_defaults(self):
        atomic_bytes(self.paths.data/'state.json',
                     json.dumps({'settings':{'task_continuation':'false',
                                             'resume_message':'line one\nline two'}}).encode('utf-8'))
        settings=State(self.paths).get('settings')
        self.assertIs(settings['task_continuation'],False)
        self.assertEqual(settings['resume_message'],'继续')
    def test_email_path_traversal_rejected(self):
        for value in ('../../x','a/../b@example.com','a\\b@example.com','x:bad@example.com',None,'a@example.com\n'):
            with self.assertRaises(ValueError):safe_email(value)
    def test_order_and_comments_preserved(self):
        self.paths.order.write_text('# important\na@example.com\nb@example.com\n',encoding='utf-8')
        self.accounts.append('c@example.com');self.assertTrue(self.paths.order.read_text(encoding='utf-8').startswith('# important'))
    def test_duplicate_emails_removed(self):
        self.paths.order.write_text('a@example.com\nA@example.com\nb@example.com\n');self.assertEqual(len(self.accounts.all()),2)
    def test_archive_reversible(self):
        key=self.accounts.archive('b@example.com');self.assertNotIn('b@example.com',self.accounts.all())
        self.assertTrue((self.paths.snapshots/'removed'/key).exists())
        self.accounts.restore(key);self.assertIn('b@example.com',self.accounts.all())
    def test_readding_archived_identity_reactivates_without_duplicate_archive(self):
        key=self.accounts.archive('b@example.com');self.assertTrue((self.paths.snapshots/'removed'/key).exists())
        atomic_bytes(self.paths.snapshot('b@example.com'),auth('b@example.com'))
        self.accounts.activate('b@example.com')
        self.assertIn('b@example.com',self.accounts.all());self.assertFalse((self.paths.snapshots/'removed'/key).exists())
        self.assertFalse(any(item['email']=='b@example.com' for item in self.accounts.archived()))
    def test_archive_current_refused(self):
        with self.assertRaises(ValueError):self.accounts.archive('a@example.com')
    def test_archive_restore_no_overwrite(self):
        key=self.accounts.archive('b@example.com');atomic_bytes(self.paths.snapshot('b@example.com'),b'existing')
        with self.assertRaises(ValueError):self.accounts.restore(key)
        self.assertEqual(self.paths.snapshot('b@example.com').read_bytes(),b'existing')
    def test_restore_path_rejected(self):
        for key in ('../auth.json','..\\auth.json','/tmp/auth.json'):
            with self.assertRaises(ValueError):self.accounts.restore(key)
    def test_token_exp_not_subscription(self):
        meta=credential_metadata(self.paths.auth);self.assertIsNone(meta['subscription']['until']);self.assertEqual(meta['id_token_expires_at'],1900000000)
    def test_claim_subscription_explicit_unverified(self):
        atomic_bytes(self.paths.auth,auth('a@example.com',{'chatgpt_subscription_active_until':'2027-01-01T00:00:00Z'}))
        meta=credential_metadata(self.paths.auth);self.assertFalse(meta['subscription']['verified']);self.assertEqual(meta['subscription']['source'],'credential_hint')
    def test_bad_date_unknown(self):
        for v in (True,'tomorrow','2027-01-01T00:00:00',-3,None):self.assertIsNone(timestamp(v))
    def test_public_state_no_tokens(self):
        self.refresh();public=json.dumps(self.service.get_data());self.assertNotIn('synthetic-test-only',public);self.assertNotIn('fixture.',public)

class TransactionTests(Fixture):
    def test_snapshot_switch_keeps_remote_but_login_flows_revoke_before_work(self):
        remote = self.service.remote
        remote.bridge.status()
        remote.grant = grant = Mock()
        self.service.runner = self.service._powershell

        def replace_snapshot(args, **kwargs):
            self.runner(*args)
            return SimpleNamespace(returncode=0)

        with patch.object(remote, 'revoke_relay') as revoke, patch(
                'nx.core.subprocess.run', side_effect=replace_snapshot) as run:
            self.assertTrue(self.service.switch('b@example.com')['accepted'])
            self.wait()
            self.assertTrue(self.service.last_result['ok'], self.service.last_error)
            run.assert_called_once()
            self.assertEqual(remote.bridge.status()['currentId'], remote.bridge.opaque('b@example.com'))
            self.assertIs(remote.grant, grant)
            grant.close.assert_not_called()
            revoke.assert_not_called()
            for kind in ('add_start', 'reauth_start'):
                remote.grant = grant = Mock()
                observations = []
                def job():
                    observations.append((remote.changes, remote.grant, revoke.called))
                self.assertTrue(self.service.begin(kind, None, job)['accepted'])
                self.wait()
                self.assertEqual(observations, [(1, None, True)])
                grant.close.assert_called_once()
                revoke.assert_called_once()
                revoke.reset_mock()
                self.assertEqual(remote.changes, 0)

    def test_manual_switch_without_quota_never_queries_the_network(self):
        with patch.object(self.query, 'run', side_effect=AssertionError('manual switch queried HTTP')) as query:
            self.assertTrue(self.service.switch('b@example.com')['accepted'])
            self.wait()
            query.assert_not_called()
        self.assertTrue(self.service.last_result['ok'])
        self.assertEqual(self.accounts.current(), 'b@example.com')

    def test_manual_switch_ignores_stale_exhausted_quota_and_keeps_it_visible(self):
        target = normalize_limits(limits(), 'b@example.com')
        target.update(ok=False, error_code='network', fetched_at=time.time()-1800,
                      paused=False, retry_at=time.time()+900)
        target['windows'][1]['used'] = 100
        self.service._store_quota(target)
        before = self.service.state.get('cache')['accounts']
        with patch.object(self.query, 'run') as query:
            self.service.switch('b@example.com'); self.wait()
            query.assert_not_called()
        self.assertTrue(self.service.last_result['ok'])
        self.assertEqual(self.accounts.current(), 'b@example.com')
        self.assertEqual(self.service.state.get('cache')['accounts'], before)

    def test_manual_switch_does_not_depend_on_query_policy_or_server_status(self):
        real = Query(self.paths, lambda: self.service.state.get('settings'))
        self.service.query = real
        for code in ('network', 'timeout', 429, 403, 'reauth_required', 'query_policy_unavailable'):
            with self.subTest(code=code):
                atomic_bytes(self.paths.auth, auth('a@example.com'))
                with patch.object(real, 'run', side_effect=AssertionError('manual query')) as query, \
                        patch.object(real, 'status', return_value={
                            'ready':False, 'paused':True, 'error_code':code}) as status:
                    self.service.switch('b@example.com'); self.wait()
                    query.assert_not_called()
                    status.assert_not_called()
                self.assertTrue(self.service.last_result['ok'])
                self.assertEqual(self.accounts.current(), 'b@example.com')

    def test_manual_switch_rejects_missing_corrupt_or_wrong_local_identity(self):
        original = self.paths.auth.read_bytes()
        for saved in (None, b'not json', b'[]', auth('other@example.com'),
                      json.dumps({'tokens':{'access_token':'fixture'}}).encode()):
            with self.subTest(saved=saved):
                path = self.paths.snapshot('b@example.com')
                if saved is None:
                    path.unlink(missing_ok=True)
                else:
                    atomic_bytes(path, saved)
                with patch.object(self.service, 'runner') as switch, patch.object(self.query, 'run') as query:
                    self.service.switch('b@example.com'); self.wait()
                    switch.assert_not_called(); query.assert_not_called()
                self.assertFalse(self.service.last_result['ok'])
                self.assertEqual(self.paths.auth.read_bytes(), original)

    def test_manual_switch_rejects_incomplete_local_login(self):
        saved = json.loads(auth('b@example.com'))
        original = self.paths.auth.read_bytes()
        for token in (None, '', 1):
            with self.subTest(token=token):
                saved['tokens']['access_token'] = token
                atomic_bytes(self.paths.snapshot('b@example.com'), json.dumps(saved).encode())
                with patch.object(self.service, 'runner') as switch:
                    self.service.switch('b@example.com'); self.wait()
                    switch.assert_not_called()
                self.assertFalse(self.service.last_result['ok'])
                self.assertEqual(self.paths.auth.read_bytes(), original)

    def test_manual_switch_to_current_account_does_nothing(self):
        with patch.object(self.service, 'runner') as switch, patch.object(self.query, 'run') as query:
            result = self.service.switch('a@example.com')
            self.assertTrue(result['already_current'])
            switch.assert_not_called(); query.assert_not_called()

    def test_hotkey_switch_preempts_interruptible_refresh(self):
        self.query.delay = .2
        self.service.refresh(background=True); time.sleep(.03)
        host = SimpleNamespace(service=self.service, icon=Mock())
        Desktop.hotkey_switch(host, 'b@example.com')
        self.wait()
        self.assertEqual(self.accounts.current(), 'b@example.com')
        self.assertTrue(self.service.last_result['ok'])
        host.icon.notify.assert_not_called()

    def test_hotkey_switch_keeps_another_account_operation_intact(self):
        started, release = threading.Event(), threading.Event()
        def operation():
            started.set(); release.wait(2)
        self.service.begin('snapshot', None, operation)
        self.assertTrue(started.wait(1))
        try:
            host = SimpleNamespace(service=self.service, icon=Mock())
            Desktop.hotkey_switch(host, 'b@example.com')
            self.assertEqual(self.accounts.current(), 'a@example.com')
            host.icon.notify.assert_called_once()
        finally:
            release.set(); self.wait()

    def test_temporary_failure_keeps_zero_and_recovery_request(self):
        self.refresh()
        target = next(a for a in self.service.state.get('cache')['accounts'] if a['email']=='b@example.com')
        target['windows'][0]['used'] = 100
        self.service._record_anchor_limits(target)
        self.query.codes['b@example.com'] = 'network'
        self.service._refresh('b@example.com')
        shown = next(a for a in self.service.get_data()['accounts'] if a['email']=='b@example.com')
        self.assertEqual(shown['windows'][0]['used'], 100)
        self.assertEqual(shown['credits'], '12.50')
        self.assertEqual(self.service.set_relay_pick('b@example.com')['mode'], 'waiting')
        self.assertEqual(self.service.state.get('relay_wait')['origin'], 'a@example.com')
        self.assertIsNone(self.service.get_data()['relay_email'])

    def test_switch_with_known_quota_survives_temporary_preflight_failure(self):
        self.refresh()
        self.query.codes['b@example.com'] = 'network'
        self.assertTrue(self.service.switch('b@example.com')['accepted'])
        self.wait()
        self.assertTrue(self.service.last_result['ok'])
        self.assertEqual(self.accounts.current(), 'b@example.com')

    def test_relay_cached_quota_does_not_bypass_login_or_permission_failures(self):
        self.refresh()
        for code in (403, 'identity_mismatch', 'missing_snapshot', 'reauth_required'):
            with self.subTest(code=code):
                self.query.codes['b@example.com'] = code
                self.assertTrue(self.service._switch('b@example.com', 'relay')['accepted'])
                self.wait()
                self.assertFalse(self.service.last_result['ok'])
                self.assertEqual(self.accounts.current(), 'a@example.com')
                self.service.state.update(reauth=None)

    def test_all_failed_refresh_does_not_report_success_or_advance_updated(self):
        self.refresh()
        old = int(time.time())-120
        self.service.state.change('cache', lambda cache: {**cache, 'updated':old})
        self.query.codes = {email:'network' for email in self.accounts.all()}
        self.service.refresh(); self.wait()
        self.assertEqual(self.service.get_data()['updated'], old)
        self.assertFalse(self.service.last_result['ok'])

    def http_query(self):
        client = Mock()
        def get(endpoint, token, account_id, timeout, cancel):
            if endpoint == '/wham/rate-limit-reset-credits':
                return {'available_count': 2, 'credits': []}
            return {'account_id': account_id, 'email': account_id.removeprefix('fixture-'),
                    'plan_type': 'plus', 'rate_limit': {'primary_window': {
                        'used_percent': 10, 'limit_window_seconds': 18000, 'reset_at': 1900000000}}}
        client.get.side_effect = get
        query = Query(self.paths, lambda: self.service.state.get('settings'), client=client)
        self.service.query = query
        return query, client

    def pause_network(self, query, emails=None):
        for email in emails or self.accounts.all():
            path = self.paths.auth if email == self.accounts.current() else self.paths.snapshot(email)
            query.policy.failed(email, credential_fingerprint(path.read_bytes()), 'network', {'phase': 'quota'})

    def test_manual_refresh_recovers_network_then_updates_whole_roster_and_relay(self):
        self.refresh()
        self.service.state.change('cache', lambda cache: {**cache, 'updated': int(time.time())-2000})
        credentials = {p: p.read_bytes() for p in [self.paths.auth, *self.paths.snapshots.glob('*')] if p.is_file()}
        query, client = self.http_query()
        self.pause_network(query)
        self.assertFalse(self.service.refresh(background=True)['accepted'])
        client.get.assert_not_called()
        self.assertTrue(self.service.refresh()['accepted']); self.wait()
        self.assertTrue(self.service.last_result['ok'])
        data = self.service.get_data()
        self.assertTrue(all(account['ok'] for account in data['accounts']))
        self.assertEqual(data['relay_email'], 'b@example.com')
        self.assertLess(abs(data['updated']-time.time()), 3)
        self.assertEqual([call.args[2] for call in client.get.call_args_list
                          if call.args[0] == '/wham/usage'], ['fixture-a@example.com','fixture-b@example.com'])
        self.assertEqual(credentials, {p: p.read_bytes() for p in credentials})

    def test_failed_manual_network_probe_does_not_query_every_account(self):
        self.refresh()
        before = self.service.state.get('cache')
        query, client = self.http_query()
        self.pause_network(query)
        client.get.side_effect = RPCError('synthetic offline', 'network')
        self.service.refresh(); self.wait()
        self.assertEqual(client.get.call_count, 1)
        self.assertFalse(self.service.last_result['ok'])
        self.assertEqual(self.service.state.get('cache')['updated'], before['updated'])
        self.assertEqual([a['windows'] for a in self.service.state.get('cache')['accounts']],
                         [a['windows'] for a in before['accounts']])
        self.assertFalse(self.service.refresh(background=True)['accepted'])
        self.service.refresh(); self.wait()
        self.assertEqual(client.get.call_count, 2)

    def test_healthy_current_account_recovers_a_backup_network_wait(self):
        query, client = self.http_query()
        self.pause_network(query, ['b@example.com'])
        self.service.refresh(); self.wait()
        self.assertTrue(self.service.last_result['ok'])
        self.assertEqual([call.args[2] for call in client.get.call_args_list
                          if call.args[0] == '/wham/usage'], ['fixture-a@example.com','fixture-b@example.com'])
        self.assertTrue(all(a['ok'] for a in self.service.get_data()['accounts']))

    def test_manual_detail_network_recovery_stays_scoped_to_one_account(self):
        query, client = self.http_query()
        self.pause_network(query)
        self.service.refresh('b@example.com'); self.wait()
        self.assertTrue(self.service.last_result['ok'])
        self.assertEqual({call.args[2] for call in client.get.call_args_list}, {'fixture-b@example.com'})

    def test_manual_refresh_does_not_unpause_auth_permission_or_rate_limit(self):
        query, client = self.http_query()
        for code in ('reauth_required',403,429):
            with self.subTest(code=code):
                for email in self.accounts.all():
                    path = self.paths.auth if email == self.accounts.current() else self.paths.snapshot(email)
                    query.policy.failed(email, credential_fingerprint(path.read_bytes()), code, {})
                self.service.refresh(); self.wait()
                self.assertFalse(self.service.last_result['ok'])
                client.get.assert_not_called()

    def test_consecutive_manual_refreshes_never_overlap_network_probes(self):
        query, client = self.http_query()
        self.pause_network(query)
        entered = threading.Event()
        calls, active, peak = 0, 0, 0
        guard = threading.Lock()
        def get(endpoint, token, account_id, timeout, cancel):
            nonlocal calls, active, peak
            with guard:
                calls += 1; active += 1; peak = max(peak, active)
            entered.set()
            try:
                cancel.wait(.2)
                raise RPCError('synthetic offline', 'cancelled' if cancel.is_set() else 'network')
            finally:
                with guard: active -= 1
        client.get.side_effect = get
        self.assertTrue(self.service.refresh()['accepted'])
        self.assertTrue(entered.wait(2))
        self.assertTrue(self.service.refresh()['accepted']); self.wait()
        self.assertEqual((calls, peak, active), (2, 1, 0))
        self.assertFalse(self.service.last_result['ok'])

    def test_other_account_refresh_cannot_overwrite_preheat_result(self):
        self.refresh()
        started, release = threading.Event(), threading.Event()
        original = self.query.run
        def query(email, *args, **kwargs):
            result = original(email, *args, **kwargs)
            started.set(); release.wait(3)
            return result
        self.query.run = query
        worker = threading.Thread(target=self.service._refresh, args=('a@example.com',))
        worker.start()
        try:
            self.assertTrue(started.wait(2))
            value = normalize_limits(limits(), 'b@example.com')
            value['windows'][0]['used'] = 0
            value['fetched_at'] = time.time()
            self.service._record_anchor_limits(value)
        finally:
            release.set(); worker.join(3)
        self.assertFalse(worker.is_alive())
        self.assertEqual(next(a for a in self.service.get_data()['accounts'] if a['email']=='b@example.com')['windows'][0]['used'], 0)

    def test_late_older_read_of_same_account_cannot_overwrite_preheat(self):
        self.refresh()
        older = normalize_limits(limits(), 'b@example.com')
        newer = json.loads(json.dumps(older))
        newer['windows'][0]['used'] = 0
        newer['fetched_at'] = older['fetched_at'] + .5
        self.service._record_anchor_limits(newer)
        self.query.run = lambda *args, **kwargs: older
        self.service._refresh('b@example.com')
        self.assertEqual(next(a for a in self.service.get_data()['accounts'] if a['email']=='b@example.com')['windows'][0]['used'], 0)

    def test_refresh_progress_and_cache(self):
        self.refresh();data=self.service.get_data();self.assertTrue(all(a['ok'] for a in data['accounts']));self.assertEqual(data['current'],'a@example.com')
    def test_partial_failure_preserves_old_timestamp(self):
        self.refresh();old=self.service.get_data()['accounts'][1]['fetched_at'];self.query.fail.add('b@example.com');self.refresh()
        b=self.service.get_data()['accounts'][1];self.assertFalse(b['ok']);self.assertEqual(b['fetched_at'],old);self.assertEqual(len(b['windows']),2)
    def test_single_refresh_queries_one(self):
        self.refresh();self.query.calls=[];self.service.refresh('b@example.com');self.wait();self.assertEqual(len(self.query.calls),1)
    def test_default_refresh_updates_all_current_first(self):
        self.refresh();self.query.calls=[]
        self.service.refresh();self.wait()
        self.assertEqual([c[0] for c in self.query.calls], ['a@example.com','b@example.com'])
    def test_switch_verified_then_commit(self):
        self.refresh();self.query.calls=[];r=self.service.switch('b@example.com');self.assertTrue(r['ok']);self.wait();self.assertEqual(self.service.get_data()['current'],'b@example.com');self.assertEqual(self.query.calls,[])
    def test_relay_preflight_keeps_working_account_when_target_needs_login(self):
        self.query.codes['b@example.com']='reauth_required'
        self.service._switch('b@example.com', 'relay');self.wait()
        data=self.service.get_data();self.assertEqual(data['current'],'a@example.com')
        self.assertEqual(data['reauth']['email'],'b@example.com');self.assertEqual(data['reauth']['phase'],'ready')
        self.assertFalse(self.service.last_result['ok'])
    def test_no_false_switch_success(self):
        self.refresh();self.service.runner=lambda *a:None;self.service.switch('b@example.com');self.wait()
        self.assertEqual(self.service.get_data()['current'],'a@example.com');self.assertFalse(self.service.last_result['ok'])
    def test_switch_exception_retains_current(self):
        self.refresh()
        def failed(*a):raise RuntimeError('fixture failure')
        self.service.runner=failed;self.service.switch('b@example.com');self.wait()
        self.assertEqual(self.accounts.current(),'a@example.com');self.assertIsNotNone(self.service.last_error)
    def test_switch_preempts_running_refresh(self):
        self.query.delay=.2;self.service.refresh();time.sleep(.03);result=self.service.switch('b@example.com');self.assertTrue(result['accepted']);self.wait()
    def test_background_refresh_continues_while_panel_is_open(self):
        result=self.service.refresh(background=True);self.assertTrue(result['accepted']);self.wait();self.assertTrue(all(a['ok'] for a in self.service.get_data()['accounts']))
    def test_foreground_refresh_preempts_background_cleanup(self):
        self.query.delay=.25;self.service.refresh(background=True);time.sleep(.03)
        result=self.service.refresh();self.assertTrue(result['accepted']);self.wait()
    def test_add_leaves_desktop_free_and_blocks_manual_switch(self):
        original = self.paths.auth.read_bytes()
        with self.service.desktop_gate, patch('nx.core.Session') as session:
            session.return_value.poll.return_value = None
            self.service.add_start()
            self.wait()
            self.assertEqual(State(self.paths).get('login')['phase'], 'waiting')
            self.assertFalse(self.service.add_finish()['ok'])
            self.assertFalse(self.service.switch('b@example.com')['ok'])
            self.assertFalse(self.service.desktop_transitioning())
            self.service.add_cancel()
            self.wait()
            session.return_value.close.assert_called_once()
        self.assertEqual(self.paths.auth.read_bytes(), original)
        self.assertIsNone(self.service.state.get('login'))

    def test_reauth_cancel_before_login_does_not_switch(self):
        self.service.state.update(reauth={'email':'b@example.com','previous':'a@example.com','phase':'ready'})
        result=self.service.reauth_cancel();self.assertFalse(result['accepted'])
        self.assertIsNone(self.service.get_data()['reauth']);self.assertEqual(self.accounts.current(),'a@example.com')
    def test_current_reauth_keeps_current_login_and_cancels_without_park(self):
        original = self.paths.auth.read_bytes()
        with patch('nx.core.Session') as session, \
                patch.object(self.service, 'runner', wraps=self.runner) as runner:
            result = self.service.reauth_start('a@example.com')
            self.assertTrue(result.get('accepted'), result)
            self.wait()
            self.assertTrue(self.service._isolated_login_active(), self.service.last_error)
            self.assertEqual(self.paths.auth.read_bytes(), original)
            self.assertEqual(self.accounts.current(), 'a@example.com')
            self.assertIsNone(self.service.state.get('reauth'))
            session.return_value.close.assert_not_called()
            result = self.service.reauth_cancel()
            self.assertTrue(result.get('accepted'), result)
            self.wait()
            session.return_value.close.assert_called_once()
            runner.assert_not_called()
        self.assertEqual(self.paths.auth.read_bytes(), original)
        self.assertEqual(self.accounts.current(), 'a@example.com')
        self.assertIsNone(self.service.state.get('login'))

    def test_unknown_switch_rejected(self):self.assertFalse(self.service.switch('other@example.com')['ok'])
    def test_add_login_status_tracks_external_login(self):
        self.service.state.update(adding={'previous':'a@example.com','phase':'login'})
        self.paths.auth.unlink();self.assertEqual(self.service.get_data()['add_login_status'],'waiting')
        atomic_bytes(self.paths.auth,auth('a@example.com'));self.assertEqual(self.service.get_data()['add_login_status'],'unchanged')
        atomic_bytes(self.paths.auth,auth('b@example.com'));self.assertEqual(self.service.get_data()['add_login_status'],'existing')
        atomic_bytes(self.paths.auth,auth('new@example.com'));self.assertEqual(self.service.get_data()['add_login_status'],'ready')
    def test_add_finish_refuses_incomplete_or_existing_login(self):
        self.service.state.update(adding={'previous':'a@example.com','phase':'login'})
        self.paths.auth.unlink();self.assertIn('尚未检测到',self.service.add_finish()['error'])
        atomic_bytes(self.paths.auth,auth('b@example.com'));self.assertIn('已经在清单',self.service.add_finish()['error'])
    def test_settings_whitelist(self):
        self.assertFalse(self.service.set_preferences({'unknown':True})['ok']);self.assertFalse(self.service.set_preferences({'theme':'<script>'})['ok'])
        self.assertFalse(self.service.set_preferences({'theme':'orbit'})['ok'])
        self.assertFalse(self.service.set_preferences({'relay_pick':'b@example.com'})['ok'])
        self.assertFalse(self.service.set_preferences({'panel_mode':'compact'})['ok'])
        self.assertNotIn('panel_mode',self.service.state.get('settings'))
        self.assertFalse(self.service.set_preferences({'panel_mode':'tiny'})['ok'])
        self.assertTrue(self.service.set_preferences({'auto_relay':True})['ok'])
        self.assertTrue(self.service.state.get('settings')['auto_relay'])
        self.assertTrue(self.service.set_preferences({'task_continuation':False})['ok'])
        self.assertFalse(self.service.get_data()['settings']['task_continuation'])
        self.assertFalse(self.service.set_preferences({'resume_message':''})['ok'])
        self.assertFalse(self.service.set_preferences({'resume_message':'x\ny'})['ok'])
        self.assertFalse(self.service.set_preferences({'resume_message':'x'*201})['ok'])
        self.assertTrue(self.service.set_preferences({'resume_message':'请接着完成上个任务'})['ok'])
        self.assertEqual(self.service.get_data()['settings']['resume_message'],'请接着完成上个任务')
    def test_relay_pick_is_one_shot_and_survives_restart(self):
        self.assertTrue(self.service.set_relay_pick('b@example.com')['ok'])
        self.assertEqual(self.service.get_data()['settings']['relay_pick'],'b@example.com')
        self.assertNotIn('relay_pick',self.service.state.get('settings'))
        self.assertEqual(State(self.paths).get('relay_pick'),'b@example.com')
        result=self.service.switch('b@example.com');self.assertTrue(result['accepted'])
        self.wait();self.assertIsNone(self.service.get_data()['settings']['relay_pick'])
        self.assertIsNone(State(self.paths).get('relay_pick'))
    def test_relay_pick_rejects_current_account(self):
        self.assertFalse(self.service.set_relay_pick('a@example.com')['ok'])
    def exhaust_next(self, windows=(0,)):
        self.refresh()
        cache=self.service.state.get('cache')
        target=next(a for a in cache['accounts'] if a['email']=='b@example.com')
        for index in windows:target['windows'][index]['used']=100
        self.service.state.update(cache=cache)
    def recover_next(self):
        with patch('nx.desktop.chatgpt_running',return_value=True):
            return self.service.relay_when_recovered()
    def test_exhausted_next_creates_persisted_recovery_request(self):
        self.exhaust_next()
        result=self.service.set_relay_pick('b@example.com')
        self.assertEqual(result['mode'],'waiting')
        waiting=self.service.get_data()['relay_wait']
        self.assertEqual(waiting['origin'],'a@example.com')
        self.assertEqual(waiting,State(self.paths).get('relay_wait'))
        self.assertIsNone(self.service.get_data()['settings']['relay_pick'])
        self.assertEqual(self.accounts.current(),'a@example.com')
    def test_recovery_wait_can_be_cancelled_without_switching(self):
        self.exhaust_next()
        self.service.set_relay_pick('b@example.com')
        self.assertEqual(self.service.set_relay_pick()['mode'],'cancelled')
        self.refresh()
        self.assertEqual(self.recover_next()['reason'],'no_request')
        self.assertEqual(self.accounts.current(),'a@example.com')
        self.assertIsNone(State(self.paths).get('relay_wait'))
    def test_recovery_request_waits_for_both_quota_windows(self):
        self.exhaust_next((0,1))
        self.service.set_relay_pick('b@example.com')
        cache=self.service.state.get('cache')
        next(a for a in cache['accounts'] if a['email']=='b@example.com')['windows'][0]['used']=20
        self.service.state.update(cache=cache)
        self.assertEqual(self.recover_next()['reason'],'waiting')
        self.assertEqual(self.accounts.current(),'a@example.com')
        self.assertIsNotNone(self.service.state.get('relay_wait'))
    def test_verified_recovery_relays_once_even_when_automatic_rotation_is_off(self):
        self.exhaust_next()
        self.service.set_relay_pick('b@example.com')
        self.refresh()
        self.assertFalse(self.service.state.get('settings')['auto_relay'])
        with patch('nx.desktop.chatgpt_running',return_value=True):
            result=self.recover_next()
        self.assertTrue(result['accepted'])
        self.assertEqual(result['source'],'recovery')
        self.wait()
        self.assertEqual(self.accounts.current(),'b@example.com')
        self.assertIsNone(self.service.state.get('relay_wait'))
        self.assertEqual(self.recover_next()['reason'],'no_request')
    def test_reset_time_alone_refreshes_instead_of_switching(self):
        self.exhaust_next()
        self.service.set_relay_pick('b@example.com')
        cache=self.service.state.get('cache')
        target=next(a for a in cache['accounts'] if a['email']=='b@example.com')
        target['windows'][0]['resets_at']=time.time()-1
        self.service.state.update(cache=cache)
        with patch('nx.desktop.chatgpt_running',return_value=True):
            result=self.recover_next()
        self.assertEqual(result['reason'],'refreshing')
        self.wait()
        self.assertEqual(self.accounts.current(),'a@example.com')
        self.assertIsNotNone(self.service.state.get('relay_wait'))
    def test_paused_query_cannot_execute_recovery_request(self):
        self.exhaust_next()
        self.service.set_relay_pick('b@example.com')
        self.refresh()
        with patch('nx.desktop.chatgpt_running',return_value=True),patch.object(self.service,'_query_ready',return_value=False):
            self.assertEqual(self.recover_next()['reason'],'query_paused')
        self.assertEqual(self.accounts.current(),'a@example.com')
    def test_recovery_rechecks_online_quota_before_switching(self):
        self.exhaust_next()
        self.service.set_relay_pick('b@example.com')
        self.refresh()
        original=self.query.run
        def exhausted_online(*args,**kwargs):
            result=original(*args,**kwargs)
            result['windows'][1]['used']=100
            return result
        with patch('nx.desktop.chatgpt_running',return_value=True),patch.object(self.query,'run',side_effect=exhausted_online):
            self.assertTrue(self.recover_next()['accepted'])
            self.wait()
        self.assertFalse(self.service.last_result['ok'])
        self.assertEqual(self.accounts.current(),'a@example.com')
        self.assertIsNotNone(self.service.state.get('relay_wait'))
    def test_cancelling_during_recovery_preflight_prevents_switch(self):
        self.exhaust_next()
        self.service.set_relay_pick('b@example.com')
        self.refresh()
        entered,release=threading.Event(),threading.Event()
        original=self.query.run
        def preflight(*args,**kwargs):
            entered.set();release.wait(3)
            return original(*args,**kwargs)
        runner=Mock(side_effect=self.runner)
        self.service.runner=runner
        with patch('nx.desktop.chatgpt_running',return_value=True),patch.object(self.query,'run',side_effect=preflight):
            self.assertTrue(self.recover_next()['accepted'])
            try:
                self.assertTrue(entered.wait(2))
                self.assertEqual(self.service.set_relay_pick()['mode'],'cancelled')
            finally:release.set()
            self.wait()
        runner.assert_not_called()
        self.assertEqual(self.accounts.current(),'a@example.com')
        self.assertIsNone(self.service.state.get('relay_wait'))
    def test_switching_manually_cancels_recovery_request(self):
        self.exhaust_next()
        self.service.set_relay_pick('b@example.com')
        self.assertTrue(self.service.switch('b@example.com')['accepted'])
        self.wait()
        self.assertIsNone(self.service.state.get('relay_wait'))
    def test_changed_current_account_invalidates_recovery_request(self):
        self.exhaust_next()
        self.service.set_relay_pick('b@example.com')
        self.runner('-To','b@example.com')
        self.assertEqual(self.recover_next()['reason'],'request_obsolete')
        self.assertIsNone(self.service.state.get('relay_wait'))
    def test_archiving_target_invalidates_recovery_request(self):
        self.exhaust_next()
        self.service.set_relay_pick('b@example.com')
        self.accounts.archive('b@example.com')
        self.assertEqual(self.recover_next()['reason'],'request_obsolete')
        self.assertIsNone(self.service.state.get('relay_wait'))
    def test_invalid_persisted_recovery_requests_are_dropped(self):
        for invalid in (True,{}, {'id':'bad','email':'b@example.com','origin':'a@example.com'},
                        {'id':'0'*32,'email':'a@example.com','origin':'a@example.com'}):
            self.service.state.update(relay_wait=invalid)
            self.assertIsNone(State(self.paths).get('relay_wait'))
    def test_relay_path_is_distinct_and_uses_canonical_candidate(self):
        self.refresh();self.wait()
        self.assertEqual(self.service.get_data()['relay_email'],'b@example.com')
        result=self.service.relay('b@example.com');self.assertTrue(result['accepted']);self.assertEqual(result['source'],'relay');self.wait()
        self.assertEqual(self.accounts.current(),'b@example.com')
    def test_continuation_switch_off_skips_task_snapshot_but_keeps_relay(self):
        self.service.set_preferences({'task_continuation':False})
        with patch('nx.continuation.latest_turn') as snapshot:
            result=self.service.switch('b@example.com')
            self.assertTrue(result['accepted']);self.wait()
        snapshot.assert_not_called()
        self.assertEqual(self.accounts.current(),'b@example.com')
        self.assertEqual(self.service.resumer.rows(),[])
        self.assertIsNone(self.service.last_result['resume_session_id'])
    def test_auto_relay_still_switches_when_task_continuation_is_off(self):
        self.refresh();cache=self.service.state.get('cache');now=int(time.time())
        current=next(a for a in cache['accounts'] if a['email']=='a@example.com')
        current['fetched_at']=now;current['windows'][1]['used']=100
        self.service.state.update(cache=cache)
        self.service.set_preferences({'auto_relay':True,'task_continuation':False})
        with patch('nx.continuation.latest_turn') as snapshot:
            result=self.service.auto_relay_if_needed()
            self.assertTrue(result['accepted']);self.wait()
        snapshot.assert_not_called()
        self.assertEqual(self.accounts.current(),'b@example.com')
        self.assertEqual(self.service.resumer.rows(),[])
    @unittest.skipUnless(os.name == 'nt', 'Windows credential transaction')
    def test_background_quota_relay_updates_codex_auth_with_desktop_closed(self):
        origin, target = self.accounts.all()
        script = (Path(__file__).resolve().parents[1] / 'src/switch_account.ps1').read_text(encoding='utf-8')
        transaction = 'if ($RestoreProjects -and'
        # Use the production transaction with a closed desktop in every Windows session.
        self.paths.ps1.write_text(script.replace(transaction, '''
function Session-AppProcesses {}
function Stop-App { throw 'Headless relay stopped the desktop' }
function Start-App { throw 'Headless relay launched the desktop' }
''' + transaction, 1), encoding='utf-8')
        # Desktop workspace data is irrelevant to a terminal user's auth switch.
        workspace = self.paths.home / '.codex-global-state.json'
        workspace.write_bytes(b'incomplete desktop workspace')
        self.service.runner = self.service._powershell
        self.service.set_preferences({'auto_relay': True})
        wait = self.service.stop.wait

        def query(email, current, **kwargs):
            response = limits()
            if email == origin and current:
                response['rateLimits']['secondary']['usedPercent'] = 100
            return normalize_limits(response, email)

        with (patch('nx.desktop.chatgpt_running', return_value=False),
              patch('nx.core.OrcaProfiles.available', return_value=False),
              patch.object(self.query, 'run', side_effect=query) as probe,
              patch.object(self.service.stop, 'wait', side_effect=lambda delay: wait(.05 if delay == 15 else delay)),
              patch.object(self.service.updater, 'start_monitor')):
            self.service.start_poll()
            try:
                deadline = time.monotonic() + 20
                while True:
                    with self.service.lock:
                        relay = next((result for result in self.service.recent_results
                                      if result['source'] == 'auto'), None)
                    if relay:
                        break
                    if time.monotonic() >= deadline:
                        self.fail(f'background quota monitor did not switch accounts: {self.service.last_error}')
                    time.sleep(.02)
                self.wait()
                self.assertTrue(relay['ok'], relay)
            finally:
                self.service.stop.set()

        probe.assert_any_call(origin, True, cancel=unittest.mock.ANY)
        probe.assert_any_call(target, False, cancel=unittest.mock.ANY)
        self.assertEqual(self.paths.auth.read_bytes(), auth(target))
        self.assertEqual(identity(self.paths.snapshot(origin))[0], origin)
        self.assertEqual(workspace.read_bytes(), b'incomplete desktop workspace')

    @unittest.skipUnless(os.name == 'nt', 'Windows credential transaction')
    def test_manual_switch_replaces_credentials_without_launching_a_closed_desktop(self):
        origin, target = self.accounts.all()
        script = (Path(__file__).resolve().parents[1] / 'src/switch_account.ps1').read_text(encoding='utf-8')
        marker = 'if ($RestoreProjects -and'
        self.paths.ps1.write_text(script.replace(marker, '''
function Session-AppProcesses {}
function Stop-App { throw 'A closed desktop was stopped' }
function Start-App { throw 'A closed desktop was launched' }
''' + marker, 1), encoding='utf-8')
        self.service.runner = self.service._powershell
        with patch('nx.desktop.chatgpt_running', return_value=False):
            self.assertTrue(self.service.switch(target)['accepted'])
            self.wait()
        self.assertTrue(self.service.last_result['ok'], self.service.last_error)
        self.assertEqual(self.accounts.current(), target)
        self.assertEqual(identity(self.paths.auth)[0], target)
        self.assertEqual(identity(self.paths.snapshot(origin))[0], origin)

    @unittest.skipUnless(os.name == 'nt', 'Windows credential transaction')
    def test_manual_switch_restarts_the_running_desktop(self):
        origin, target = self.accounts.all()
        script = (Path(__file__).resolve().parents[1] / 'src/switch_account.ps1').read_text(encoding='utf-8')
        marker = 'if ($RestoreProjects -and'
        self.paths.ps1.write_text(script.replace(marker, '''
function Session-AppProcesses { 'desktop fixture' }
function Stop-App { Add-Content -LiteralPath (Join-Path $SnapshotDir 'stopped.txt') -Value 1 }
function Start-App { Add-Content -LiteralPath (Join-Path $SnapshotDir 'started.txt') -Value 1 }
''' + marker, 1), encoding='utf-8')
        self.service.runner = self.service._powershell
        with patch('nx.desktop.chatgpt_running', return_value=True):
            self.assertTrue(self.service.switch(target)['accepted'])
            self.wait()
        self.assertTrue(self.service.last_result['ok'], self.service.last_error)
        self.assertEqual(self.accounts.current(), target)
        self.assertEqual((self.paths.snapshots/'stopped.txt').read_text().split(), ['1'])
        self.assertEqual((self.paths.snapshots/'started.txt').read_text().split(), ['1'])

    def test_auto_relay_is_disabled_by_default(self):
        self.refresh();result=self.service.auto_relay_if_needed()
        self.assertFalse(result['accepted']);self.assertEqual(result['reason'],'disabled_or_busy')
    def test_auto_relay_retries_after_failed_switch(self):
        self.refresh();cache=self.service.state.get('cache');now=int(time.time())
        current=next(a for a in cache['accounts'] if a['email']=='a@example.com')
        current['fetched_at']=now;current['windows'][0]['used']=100;current['windows'][0]['resets_at']=now+3600
        self.service.state.update(cache=cache);self.service.set_preferences({'auto_relay':True})
        def failed(*args):raise RuntimeError('fixture launch failure')
        self.service.runner=failed
        first=self.service.auto_relay_if_needed();self.assertTrue(first['accepted']);self.assertEqual(first['source'],'auto');self.wait()
        self.assertIsNone(self.service.auto_relay_attempt)
        second=self.service.auto_relay_if_needed();self.assertFalse(second['accepted']);self.assertEqual(second['reason'],'cooldown')
        self.service.auto_relay_retry_after=0;self.service.runner=self.runner
        third=self.service.auto_relay_if_needed();self.assertTrue(third['accepted']);self.wait()
        self.assertEqual(self.accounts.current(),'b@example.com')
    def test_weekly_exhaustion_triggers_with_five_hour_quota_left(self):
        self.refresh();cache=self.service.state.get('cache');now=int(time.time())
        current=next(a for a in cache['accounts'] if a['email']=='a@example.com')
        current['fetched_at']=now;current['windows'][0]['used']=10;current['windows'][1]['used']=100
        self.service.state.update(cache=cache);self.service.set_preferences({'auto_relay':True})
        result=self.service.auto_relay_if_needed();self.assertTrue(result['accepted']);self.wait()
        self.assertEqual(self.accounts.current(),'b@example.com')
    def test_stale_exhaustion_does_not_switch_without_limit_event(self):
        self.refresh();cache=self.service.state.get('cache')
        current=next(a for a in cache['accounts'] if a['email']=='a@example.com')
        current['fetched_at']=int(time.time())-601;current['windows'][1]['used']=100
        self.service.state.update(cache=cache);self.service.set_preferences({'auto_relay':True})
        result=self.service.auto_relay_if_needed();self.assertEqual(result['reason'],'refreshing_candidates')
        self.wait();self.assertEqual(self.accounts.current(),'a@example.com')
    def test_limit_event_requests_a_current_quota_read_before_relay(self):
        self.refresh();self.service.set_preferences({'auto_relay':True})
        cache = self.service.state.get('cache')
        current = next(a for a in cache['accounts'] if a['email'] == 'a@example.com')
        current['fetched_at'] = int(time.time()) - 601
        self.service.state.update(cache=cache)
        self.assertEqual(self.service.auto_relay_on_usage_limit('a@example.com')['reason'], 'confirm_quota')
        current['fetched_at'] = int(time.time())
        current['windows'][0]['used'] = 100
        self.service.state.update(cache=cache)
        result=self.service.auto_relay_on_usage_limit('a@example.com')
        self.assertTrue(result['accepted']);self.assertEqual(result['source'],'auto-limit');self.wait()
        self.assertEqual(self.accounts.current(),'b@example.com')
    def test_auto_relay_account_selection_does_not_change_manual_relay(self):
        self.refresh();self.service.set_preferences({'auto_relay':True})
        self.assertEqual(self.service.get_data()['auto_relay_email'],'b@example.com')
        self.assertEqual(self.service.get_data()['relay_email'],'b@example.com')
        self.assertTrue(self.service.set_auto_relay_account('b@example.com',False)['ok'])
        data=self.service.get_data()
        self.assertIsNone(data['auto_relay_email'])
        # An account removed from automatic relay is never offered as the next
        # baton; only an explicit pick from the user can still name it.
        self.assertIsNone(data['relay_email'])
        self.assertEqual(self.service.set_relay_pick('b@example.com')['mode'],'picked')
        data=self.service.get_data()
        self.assertEqual(data['relay_email'],'b@example.com');self.assertIsNone(data['auto_relay_email'])
        with patch.object(self.service,'_switch',return_value={'ok':True}) as switch:
            self.assertTrue(self.service.relay()['ok'])
            switch.assert_called_once_with('b@example.com','relay')
        self.assertTrue(self.service.set_auto_relay_account('b@example.com',True)['ok'])
        self.assertTrue(self.service.set_auto_relay_account('a@example.com',False)['ok'])
        self.assertEqual(self.service.auto_relay_if_needed()['reason'],'excluded')
        self.assertIsNone(self.service.get_data()['auto_relay_email'])
    def test_waiting_uses_earliest_eligible_reset_without_short_poll(self):
        now=time.time()
        accounts=[
            {'email':'a@example.com','fetched_at':now-60,'windows':[
                {'used':100,'resets_at':now+18000},{'used':30,'resets_at':now+600000}]},
            {'email':'b@example.com','fetched_at':now-60,'windows':[
                {'used':100,'resets_at':now+9000},{'used':100,'resets_at':now+70000}]},
            {'email':'c@example.com','fetched_at':now-60,'windows':[
                {'used':100,'resets_at':now+12000}]},
        ]
        self.assertEqual(Service._next_relay_reset_at(accounts, now=now),now+12000)
        self.assertEqual(Service._next_relay_reset_at(accounts,['c@example.com'],now),now+18000)
        accounts[2]['windows'][0]['resets_at']=now-1
        self.assertEqual(Service._next_relay_reset_at(accounts,now=now),now)
        accounts[2]['attempted_at']=now
        self.assertEqual(Service._next_relay_reset_at(accounts,now=now),now+18000)
        accounts[0]['attempted_at']='invalid'
        self.assertEqual(Service._next_relay_reset_at(accounts,now=now),now+18000)
    def test_limit_event_never_switches_a_different_current_account(self):
        self.refresh();self.service.set_preferences({'auto_relay':True})
        result=self.service.auto_relay_on_usage_limit('old@example.com')
        self.assertFalse(result['accepted']);self.assertEqual(result['reason'],'current_changed')
    def test_relay_ranking_uses_bottleneck_instead_of_week_alone(self):
        now=int(time.time())+3600
        accounts=[
            {'email':'full@example.com','ok':True,'fetched_at':int(time.time()),'windows':[{'label':'5h','duration_mins':300,'used':0,'resets_at':now},{'label':'周','duration_mins':10080,'used':88,'resets_at':now}]},
            {'email':'week@example.com','ok':True,'fetched_at':int(time.time()),'windows':[{'label':'5h','duration_mins':300,'used':54,'resets_at':now},{'label':'周','duration_mins':10080,'used':8,'resets_at':now}]},
        ]
        self.assertEqual(relay_candidate(accounts,None)['email'],'week@example.com')
    def test_relay_ranking_keeps_weekly_only_account_as_reserve(self):
        now=int(time.time())+3600
        weekly_only={'email':'pro@example.com','ok':True,'fetched_at':int(time.time()),'windows':[{'label':'周','duration_mins':10080,'used':1,'resets_at':now}]}
        plus={'email':'plus@example.com','ok':True,'fetched_at':int(time.time()),'windows':[{'label':'5h','duration_mins':300,'used':70,'resets_at':now},{'label':'周','duration_mins':10080,'used':90,'resets_at':now}]}
        self.assertEqual(relay_candidate([weekly_only,plus],None)['email'],'pro@example.com')
        plus['windows'][0]['used']=100
        self.assertEqual(relay_candidate([weekly_only,plus],None)['email'],'pro@example.com')
    def test_relay_ranking_puts_one_percent_plus_after_healthy_accounts(self):
        now=int(time.time())
        def plus(email,five,week):
            return {'email':email,'ok':True,'fetched_at':int(time.time()),'windows':[
                {'label':'5h','duration_mins':300,'used':100-five,'resets_at':now+18000},
                {'label':'周','duration_mins':10080,'used':100-week,'resets_at':now+500000}]}
        accounts=[plus('emergency@example.com',1,53),plus('ample@example.com',100,53),
                  plus('stable@example.com',100,49)]
        self.assertEqual(relay_candidate(accounts,None)['email'],'ample@example.com')
    def test_relay_ranking_healthy_pro_precedes_tight_plus(self):
        now=int(time.time())
        pro={'email':'pro@example.com','ok':True,'fetched_at':int(time.time()),'windows':[{'label':'周','duration_mins':10080,'used':53,'resets_at':now+400000}]}
        tight={'email':'tight@example.com','ok':True,'fetched_at':int(time.time()),'windows':[{'label':'5h','duration_mins':300,'used':81,'resets_at':now+1000},{'label':'周','duration_mins':10080,'used':20,'resets_at':now+500000}]}
        self.assertEqual(relay_candidate([tight,pro],None)['email'],'pro@example.com')
    def test_relay_rejects_expired_or_stale_candidate(self):
        now=int(time.time())
        def account(email,fetched,reset):
            return {'email':email,'ok':True,'fetched_at':fetched,
                    'windows':[{'label':'周','duration_mins':10080,'used':20,'resets_at':reset}]}
        accounts=[account('expired@example.com',now,now-1),
                  account('stale@example.com',now-601,now+3600),
                  account('fresh@example.com',now,now+3600)]
        self.assertEqual(relay_candidate(accounts,None)['email'],'fresh@example.com')

    def test_temporary_failure_can_use_recent_known_quota_but_old_cache_cannot(self):
        now = int(time.time())
        recent = {'email':'recent@example.com','ok':False,'error_code':'network','fetched_at':now-601,
                  'windows':[{'label':'5h','used':20,'resets_at':now+3600}]}
        old = {'email':'old@example.com','ok':False,'error_code':'network','fetched_at':now-901,
               'windows':[{'label':'5h','used':20,'resets_at':now+3600}]}
        self.assertEqual(relay_candidate([recent],None), recent)
        self.assertIsNone(relay_candidate([old],None))
    def test_meta_validated(self):
        self.assertFalse(self.service.set_account_meta('a@example.com','test','not-date')['ok'])
        self.assertTrue(self.service.set_account_meta('a@example.com','Work','2027-01-01')['ok'])
    def test_hotkey_assignment_validated_and_unique(self):
        self.assertFalse(self.service.set_account_hotkey('a@example.com','win+1')['ok'])
        self.assertTrue(self.service.set_account_hotkey('a@example.com','ctrl+shift+7')['ok'])
        self.assertFalse(self.service.set_account_hotkey('b@example.com','ctrl+shift+7')['ok'])
        self.assertEqual(self.service.resolved_hotkeys()['a@example.com'],'ctrl+shift+7')
    def test_usage_is_on_demand(self):
        self.refresh();self.assertFalse(any(c[2] for c in self.query.calls));self.service.get_usage('a@example.com');self.wait();self.assertEqual(self.service.read_usage('a@example.com')['summary']['lifetimeTokens'],42)
    def test_usage_cache_no_requery(self):
        self.service.get_usage('a@example.com');self.wait();count=len(self.query.calls);self.service.get_usage('a@example.com');self.assertEqual(len(self.query.calls),count)
    def test_powershell_exit_code_enforced(self):
        self.paths.ps1.touch()
        private = b'synthetic-token fixture@example.invalid C:/private/fixture'
        with patch('nx.core.subprocess.run', return_value=subprocess.CompletedProcess([], 1, private, private)):
            with self.assertRaisesRegex(RuntimeError, '退出码 1') as error:
                self.service._powershell('-To', 'b@example.com')
            for value in private.decode().split():
                self.assertNotIn(value, str(error.exception))

    def test_powershell_allowlisted_exit_codes(self):
        self.paths.ps1.touch()
        phrases = {40: '脚本', 41: '快照', 42: '验证失败', 43: '文件权限',
                   44: '无法锁定', 45: '工作区', 46: '无法关闭',
                   47: '无法重新启动', 48: '未能完成回滚'}
        noise = b'synthetic-token fixture@example.invalid C:/private/fixture'
        script = (Path(__file__).resolve().parents[1] / 'src/switch_account.ps1').read_text(encoding='utf-8')
        contract = script.split('$failureCodes = @{', 1)[1].split('}', 1)[0]
        self.assertEqual(set(phrases), {int(code) for code in re.findall(r'= (\d+)', contract)})
        self.assertEqual(set(phrases), set(Service._SWITCH_FAILURES))
        for code, phrase in phrases.items():
            with self.subTest(code=code), patch('nx.core.subprocess.run',
                    return_value=subprocess.CompletedProcess([], code, noise, noise)):
                with self.assertRaisesRegex(RuntimeError, phrase) as error:
                    self.service._powershell('-To', 'b@example.com')
                for value in noise.decode().split():
                    self.assertNotIn(value, str(error.exception))

    def test_powershell_preflight_blocks_missing_script_and_snapshot(self):
        with patch('nx.core.subprocess.run') as run:
            with self.assertRaisesRegex(RuntimeError, '缺少账号切换脚本'):
                self.service._powershell('-To', 'b@example.com')
            self.paths.ps1.touch()
            with self.assertRaisesRegex(RuntimeError, '缺少目标账号快照'):
                self.service._powershell('-To', 'absent@example.invalid')
            run.assert_not_called()

    def test_powershell_does_not_capture_output_from_relaunched_desktop(self):
        self.paths.ps1.touch()
        with patch('nx.core.subprocess.run',return_value=subprocess.CompletedProcess([],0)) as run:
            self.service._powershell('-To','b@example.com')
        self.assertEqual(run.call_args.kwargs['stdout'],subprocess.DEVNULL)
        self.assertEqual(run.call_args.kwargs['stderr'],subprocess.DEVNULL)
    def test_powershell_receives_live_snapshot_directory(self):
        resources=self.paths.root/'embedded';resources.mkdir()
        self.service.paths.resources=resources;self.service.paths.ps1=resources/'switch_account.ps1'
        self.service.paths.ps1.touch()
        with patch('nx.core.subprocess.run',return_value=subprocess.CompletedProcess([],0,b'',b'')) as run:
            self.service._powershell('-To','b@example.com')
        command=run.call_args.args[0]
        self.assertEqual(command[command.index('-File')+1],str(resources/'switch_account.ps1'))
        self.assertEqual(command[command.index('-SnapshotDir')+1],str(self.paths.snapshots))
        self.assertEqual(run.call_args.kwargs['cwd'],os.environ.get('WINDIR') or os.environ.get('SystemRoot'))

class ProtocolTests(unittest.TestCase):
    def test_auto_relay_blur_is_held_and_chatgpt_focus_is_reclaimed(self):
        panel=object.__new__(Desktop)
        panel.service=SimpleNamespace(operation={'id':'relay','kind':'switch','source':'auto'},log=Mock())
        panel.window=object();panel.visible=True;panel._relay_restore=None
        panel.closing=False;panel._shown_at=1;panel._relay_pinned=False
        panel.hide(reason='blur')
        self.assertTrue(panel.visible)
        panel.service.operation=None
        panel._relay_restore={'id':'relay','visible':True}
        with patch('nx.desktop.chatgpt_foreground',return_value=True), patch.object(panel,'show') as show:
            panel._restore_after_relay('relay')
        show.assert_called_once_with(relay_operation_id='relay')
        self.assertIsNotNone(panel._relay_restore)

    def test_relay_panel_uses_topmost_without_activating_other_apps(self):
        panel=object.__new__(Desktop)
        with patch('nx.desktop.os.name', 'nt'), patch('nx.desktop._find_hwnd',return_value=123), patch('nx.desktop.ctypes.windll.user32') as user32:
            user32.SetWindowPos.return_value=1
            user32.GetWindowLongPtrW.side_effect=[0x8,0]
            self.assertTrue(panel._set_panel_topmost(True))
            self.assertEqual(user32.SetWindowPos.call_args.args[1].value,ctypes.c_void_p(-1).value)
            self.assertEqual(user32.SetWindowPos.call_args.args[-1],0x0213)
            self.assertTrue(panel._set_panel_topmost(False))
            self.assertEqual(user32.SetWindowPos.call_args.args[1].value,ctypes.c_void_p(-2).value)

    def test_relay_panel_stays_over_chatgpt_and_unpins_on_other_app(self):
        panel=Desktop(SimpleNamespace(operation=None,log=Mock(),listeners=[]))
        panel.window=object();panel.visible=True;panel._relay_restore={'id':'relay','pinned':True}
        panel._relay_pinned=True;panel._shown_at=1
        with patch('nx.desktop.chatgpt_foreground',side_effect=[True,False,False]), \
             patch('nx.desktop.threading.Timer') as timer, \
             patch('nx.desktop._find_hwnd',return_value=123), \
             patch('nx.desktop.ctypes.windll.user32') as user32, \
             patch.object(panel,'_dispatch_ui',side_effect=lambda action:action() or True), \
             patch.object(panel,'_set_panel_topmost',return_value=True) as topmost, \
             patch.object(panel,'_post_script'), patch.object(panel,'_form',return_value=Mock()) as form:
            panel.hide(reason='focus')
            self.assertTrue(panel.visible)
            panel.hide(reason='focus')
            self.assertTrue(panel.visible)
            user32.GetForegroundWindow.return_value=999
            timer.call_args.args[1]()
        self.assertFalse(panel.visible)
        self.assertIsNone(panel._relay_restore)
        self.assertFalse(panel._relay_pinned)
        topmost.assert_called_once_with(False)
        form.return_value.Hide.assert_called_once()

    def test_hide_removes_window_before_changing_z_order(self):
        panel=Desktop(SimpleNamespace(operation=None,log=Mock(),listeners=[]))
        panel.window=object();panel.visible=True;panel._shown_at=1
        events=[]
        form=Mock();form.Hide.side_effect=lambda:events.append('hide')
        with patch('nx.desktop.threading.Timer') as timer, \
             patch('nx.desktop._find_hwnd',return_value=123), \
             patch('nx.desktop.ctypes.windll.user32') as user32, \
             patch.object(panel,'_dispatch_ui',side_effect=lambda action:action() or True), \
             patch.object(panel,'_set_panel_topmost',side_effect=lambda enabled:events.append('unpin') or True), \
             patch.object(panel,'_post_script'),patch.object(panel,'_form',return_value=form):
            panel.hide(reason='focus')
            user32.GetForegroundWindow.return_value=999
            timer.call_args.args[1]()
        self.assertEqual(events,['hide','unpin'])

    def test_relay_show_pins_visible_handle_and_records_verified_state(self):
        panel=object.__new__(Desktop)
        panel.window=object();panel.visible=True;panel._relay_restore={'id':'relay','visible':True}
        panel._relay_pinned=False;panel._hide_token=0;panel.last_layout=None
        panel.service=SimpleNamespace(log=Mock())
        with patch('nx.desktop.chatgpt_foreground',return_value=True), \
             patch('nx.desktop._find_hwnd',return_value=123), \
             patch('nx.desktop.ctypes.windll.user32') as user32, \
             patch.object(panel,'_dispatch_ui',side_effect=lambda action:action() or True), \
             patch.object(panel,'_style_window'), patch.object(panel,'_form',return_value=Mock()), \
             patch.object(panel,'_physical_size',return_value=(300,400)), \
             patch.object(panel,'_place_at_tray'), patch.object(panel,'_apply_native_shape'), \
             patch.object(panel,'_post_script'), \
             patch.object(panel,'_set_panel_topmost',return_value=True) as topmost:
            user32.GetForegroundWindow.return_value=123
            user32.IsWindowVisible.return_value=1
            panel._show_view('home','fixture',relay_operation_id='relay')
        self.assertTrue(panel._relay_pinned)
        self.assertTrue(panel._relay_restore['pinned'])
        topmost.assert_called_once_with(True,123)
        self.assertIn('visible=%s foreground=%s topmost=%s',
                      panel.service.log.info.call_args_list[0].args[0])

    def test_relay_show_cancels_if_user_switched_apps_while_queued(self):
        panel=object.__new__(Desktop)
        panel.window=object();panel.visible=True;panel._relay_restore={'id':'relay','visible':True}
        panel._relay_pinned=False;panel._hide_token=0;panel.service=SimpleNamespace(log=Mock())
        callbacks=[]
        with patch.object(panel,'_dispatch_ui',side_effect=lambda action:callbacks.append(action) or True), \
             patch('nx.desktop.chatgpt_foreground',return_value=False), \
             patch('nx.desktop._find_hwnd',return_value=123), \
             patch('nx.desktop.ctypes.windll.user32') as user32, \
             patch.object(panel,'hide') as hide, \
             patch.object(panel,'_set_panel_topmost') as topmost:
            user32.GetForegroundWindow.return_value=999
            panel._show_view('home','fixture',relay_operation_id='relay')
            callbacks[0]()
        self.assertIsNone(panel._relay_restore)
        hide.assert_called_once_with(reason='focus')
        topmost.assert_not_called()

    def test_relay_does_not_steal_focus_from_another_app(self):
        panel=object.__new__(Desktop)
        panel.service=SimpleNamespace(operation=None,log=Mock())
        panel._relay_restore={'id':'relay','visible':True};panel.closing=False;panel._relay_pinned=False;panel.visible=False
        with patch('nx.desktop.chatgpt_foreground',return_value=False), patch.object(panel,'show') as show:
            panel._restore_after_relay('relay')
        show.assert_not_called()
    def test_relay_waits_briefly_for_late_chatgpt_focus(self):
        panel=object.__new__(Desktop)
        panel.service=SimpleNamespace(operation=None,log=Mock())
        panel._relay_restore={'id':'relay','visible':True,'deadline':time.monotonic()+3}
        panel.closing=False;panel._relay_pinned=False
        with patch('nx.desktop.chatgpt_foreground',return_value=False), patch('nx.desktop.threading.Timer') as timer:
            panel._restore_after_relay('relay')
        self.assertIsNotNone(panel._relay_restore)
        timer.assert_called_once()
        timer.return_value.start.assert_called_once()
    def test_relay_restore_survives_immediate_followup_refresh(self):
        panel=object.__new__(Desktop)
        panel.visible=True;panel._relay_restore={'id':'switch','visible':True,'scheduled':False}
        panel.changed=__import__('threading').Event()
        panel.service=SimpleNamespace(operation={'id':'refresh','kind':'refresh'},last_result=None,log=Mock())
        with patch('nx.desktop.threading.Timer') as timer:
            panel._on_service_change()
        self.assertTrue(panel._relay_restore['scheduled'])
        timer.assert_called_once()
        timer.return_value.start.assert_called_once()

    def test_switch_panel_closes_only_after_its_resume_session_finishes(self):
        panel=object.__new__(Desktop)
        session={'id':'session','phase':'resuming'}
        panel.service=SimpleNamespace(
            operation={'id':'switch','kind':'switch'}, last_result=None,
            resumer=SimpleNamespace(groups=lambda:[session]),log=Mock())
        panel.visible=True;panel._relay_restore=None;panel.changed=threading.Event()
        with patch.object(panel,'hide') as hide, patch('nx.desktop.threading.Timer') as timer:
            panel._on_service_change()
            panel.service.operation=None
            panel.service.last_result={'id':'switch','ok':True,'resume_session_id':'session'}
            panel._on_service_change()
            hide.assert_not_called()
            self.assertTrue(panel._relay_restore['scheduled'])
            timer.assert_called_once()
            panel.service.last_result={'id':'refresh','ok':True}
            session['phase']='done'
            panel._on_service_change()
            hide.assert_called_once_with(reason='complete')

    def test_switch_panel_closes_without_tasks_but_keeps_failures_visible(self):
        panel=object.__new__(Desktop)
        panel.service=SimpleNamespace(operation=None,last_result={'id':'switch','ok':True,
            'resume_session_id':None},log=Mock())
        panel.visible=True;panel._relay_restore={'id':'switch','visible':True,'scheduled':False}
        panel.changed=threading.Event()
        with patch.object(panel,'hide') as hide:
            panel._on_service_change()
            hide.assert_called_once_with(reason='complete')
        panel.service.last_result={'id':'switch','ok':False}
        panel._relay_restore={'id':'switch','visible':True,'scheduled':False}
        with patch.object(panel,'hide') as hide, patch('nx.desktop.threading.Timer'):
            panel._on_service_change()
            hide.assert_not_called()

    def test_restore_timeout_keeps_long_continuation_protected_from_chatgpt_blur(self):
        panel=object.__new__(Desktop)
        panel.service=SimpleNamespace(operation=None,log=Mock())
        panel._relay_restore={'id':'switch','visible':True,'deadline':time.monotonic()-1}
        panel.closing=False;panel.visible=True;panel.window=object()
        with patch('nx.desktop.chatgpt_foreground',return_value=False), \
             patch.object(panel,'show') as show,patch('nx.desktop.threading.Timer') as timer:
            panel._restore_after_relay('switch')
            panel._retry_relay_restore('switch')
            show.assert_not_called();timer.assert_not_called()
        self.assertIsNotNone(panel._relay_restore)
        with patch('nx.desktop.chatgpt_foreground',return_value=True):
            panel.hide(reason='focus')
        self.assertTrue(panel.visible)

    def test_chatgpt_launch_is_brokered_from_neutral_directory(self):
        if hasattr(launch_chatgpt, '_aumid'):delattr(launch_chatgpt, '_aumid')
        found=subprocess.CompletedProcess([],0,b'OpenAI.Codex_test!App\r\n',b'')
        with patch('nx.desktop.subprocess.run',return_value=found) as run, patch('nx.desktop.subprocess.Popen') as popen:
            launch_chatgpt()
        neutral=os.environ.get('WINDIR') or os.environ.get('SystemRoot')
        self.assertEqual(run.call_args.kwargs['cwd'],neutral)
        self.assertEqual(popen.call_args.args[0],['explorer.exe','shell:AppsFolder\\OpenAI.Codex_test!App'])
        self.assertEqual(popen.call_args.kwargs['cwd'],neutral)
    def test_embedded_script_launches_from_neutral_directory(self):
        script=(Path(__file__).resolve().parents[1]/'src'/'switch_account.ps1').read_text(encoding='utf-8-sig')
        self.assertIn("Start-Process -FilePath explorer.exe", script)
        self.assertIn("-WorkingDirectory $neutralDir", script)
        self.assertIn('Wait-AppWindow', script)
        self.assertNotIn("Name LIKE 'codex%'", script)




    def test_query_orphan_cleanup_removes_only_old_private_query_home(self):
        temp_root=Path(__file__).resolve().parents[1]/'_wip'/'temp'
        temp_root.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(dir=temp_root) as folder:
            root=Path(folder);paths=Paths(root,root/'codex')
            old=paths.data/'query-old';old.mkdir();atomic_bytes(old/'auth.json',auth('a@example.com'))
            recent=paths.data/'query-recent';recent.mkdir();atomic_bytes(recent/'auth.json',auth('b@example.com'))
            past=time.time()-7200;os.utime(old,(past,past))
            removed,failed=Query(paths,lambda:{}).cleanup_orphans()
            self.assertEqual((removed,failed),(1,0))
            self.assertFalse(old.exists())
            self.assertTrue((recent/'auth.json').exists())


    @unittest.skipUnless(os.name == 'nt', 'PowerShell transaction is Windows-only')
    def test_embedded_script_dry_run_uses_explicit_snapshot_directory(self):
        with tempfile.TemporaryDirectory() as folder:
            root=Path(folder);snapshots=root/'live-snapshots';snapshots.mkdir()
            atomic_bytes(snapshots/'b@example.com.json',auth('b@example.com'))
            atomic_bytes(root/'auth.json',auth('a@example.com'))
            script=Path(__file__).resolve().parents[1]/'src'/'switch_account.ps1'
            result=subprocess.run(['powershell.exe','-NoLogo','-NoProfile','-NonInteractive',
                '-ExecutionPolicy','Bypass','-File',str(script),'-AuthFile',str(root/'auth.json'),
                '-SnapshotDir',str(snapshots),'-To','b@example.com','-DryRun'],
                stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,timeout=20)
            self.assertEqual(result.returncode,0,result.stderr)
            self.assertIn('Dry run',result.stdout)
            self.assertFalse((snapshots/'recovery').exists())
    def test_popup_tracks_all_taskbar_edges(self):
        monitor=(0,0,1920,1080);size=(372,520)
        self.assertEqual(popup_position((1800,1040,1824,1064),(0,0,1920,1040),monitor,size)[1],512)
        self.assertEqual(popup_position((1800,16,1824,40),(0,40,1920,1080),monitor,size)[1],48)
        self.assertEqual(popup_position((16,500,40,524),(40,0,1920,1080),monitor,size)[0],48)
        self.assertEqual(popup_position((1880,500,1904,524),(0,0,1880,1080),monitor,size)[0],1500)
    def test_plus_two_windows(self):
        a=normalize_limits(limits(),'a@example.com');self.assertEqual([w['label'] for w in a['windows']],['5h','周']);self.assertEqual(a['windows'][1]['used'],92)
    def test_banked_resets_count_expiry_and_partial_details(self):
        raw=limits();raw['rateLimitResetCredits']={'availableCount':2,'credits':[
            {'id':'opaque-1','resetType':'codexRateLimits','status':'available','grantedAt':1900000000,
             'expiresAt':1900500000,'title':'完整重置','description':'一次性额度重置'}]}
        a=normalize_limits(raw,'a@example.com')
        self.assertEqual(a['banked_resets']['available_count'],2)
        self.assertEqual(len(a['banked_resets']['items']),1)
        self.assertEqual(a['banked_resets']['items'][0]['expires_at'],1900500000)
        self.assertTrue(a['banked_resets']['items'][0]['expires_known'])
        self.assertEqual(a['banked_resets']['items'][0]['id'],'opaque-1')
        self.assertEqual(a['credits'],'12.50')
    def test_banked_resets_unknown_zero_and_no_expiry_are_distinct(self):
        raw=limits()
        self.assertIsNone(normalize_limits(raw,'a@example.com')['banked_resets'])
        raw['rateLimitResetCredits']={'availableCount':0,'credits':[]}
        self.assertEqual(normalize_limits(raw,'a@example.com')['banked_resets'],
                         {'available_count':0,'items':[]})
        raw['rateLimitResetCredits']={'availableCount':1,'credits':[
            {'resetType':'codexRateLimits','status':'available','grantedAt':1900000000,'expiresAt':None}]}
        self.assertIsNone(normalize_limits(raw,'a@example.com')['banked_resets']['items'][0]['expires_at'])
        self.assertTrue(normalize_limits(raw,'a@example.com')['banked_resets']['items'][0]['expires_known'])
        raw['rateLimitResetCredits']['credits'][0]['expiresAt']='invalid'
        self.assertFalse(normalize_limits(raw,'a@example.com')['banked_resets']['items'][0]['expires_known'])
        raw['rateLimitResetCredits']['credits']=None
        self.assertIsNone(normalize_limits(raw,'a@example.com')['banked_resets']['items'])
    def test_malformed_banked_resets_do_not_hide_valid_quota(self):
        for invalid in ({'availableCount':True,'credits':[]}, {'availableCount':-1,'credits':[]},
                        {'credits':[]}, 'invalid'):
            raw=limits();raw['rateLimitResetCredits']=invalid
            a=normalize_limits(raw,'a@example.com')
            self.assertIsNone(a['banked_resets'])
            self.assertEqual(len(a['windows']),2)
    def test_pro_single_window(self):
        raw=limits();raw['rateLimits']['primary']=raw['rateLimits'].pop('secondary');raw['rateLimits']['planType']='prolite'
        a=normalize_limits(raw,'a@example.com');self.assertEqual(len(a['windows']),1);self.assertEqual(a['windows'][0]['label'],'周')
    def test_never_clamp_invalid_percent(self):
        for value in (None,True,-1,101,float('nan'),'20'):
            raw=limits();raw['rateLimits']['primary']['usedPercent']=value
            with self.assertRaises(RPCError):normalize_limits(raw,'a@example.com')
    def test_missing_reset_invalid(self):
        raw=limits();raw['rateLimits']['primary'].pop('resetsAt')
        with self.assertRaises(RPCError):normalize_limits(raw,'a@example.com')
    def test_multibucket_not_added(self):
        raw=limits();raw['rateLimitsByLimitId']={'codex':raw['rateLimits'],'image':{'primary':{'usedPercent':99}}}
        a=normalize_limits(raw,'a@example.com');self.assertEqual(a['other_buckets'],['image']);self.assertEqual(len(a['windows']),2)
    def test_usage_nulls_remain_null(self):
        result=normalize_usage({'summary':{'lifetimeTokens':None},'dailyUsageBuckets':None});self.assertIsNone(result['summary']['lifetimeTokens']);self.assertIsNone(result['dailyUsageBuckets'])
    def test_usage_dates_not_zero_filled(self):
        result=normalize_usage({'summary':{},'dailyUsageBuckets':[{'startDate':'2026-09-01','tokens':10},{'startDate':'2026-09-03','tokens':20}]});self.assertEqual(len(result['dailyUsageBuckets']),2)
    def test_usage_duplicate_dates_not_added(self):
        result=normalize_usage({'summary':{},'dailyUsageBuckets':[{'startDate':'2026-09-01','tokens':10}]*2});self.assertEqual(len(result['dailyUsageBuckets']),1)
    def test_usage_malformed_rejected(self):
        with self.assertRaises(RPCError):normalize_usage({'usage':'unknown'})





class SingleInstanceTests(unittest.TestCase):
    @unittest.skipUnless(os.name == 'nt', 'Windows named mutex')
    def test_restart_retries_until_the_previous_core_exits(self):
        import uuid
        from chatgptnx import acquire_single_instance, release_single_instance
        # Never touch the production mutex: the user's app may be running.
        name = 'ChatGPTnx_SingleInstance.Test.' + uuid.uuid4().hex
        first = acquire_single_instance(0, name)
        self.assertIsNotNone(first)
        try:
            # A deliberate second launch gives up immediately.
            self.assertIsNone(acquire_single_instance(0, name))
            # A restart handoff waits for the old core to release the mutex.
            timer = threading.Timer(0.12, release_single_instance, args=(first,))
            timer.start()
            try:
                second = acquire_single_instance(2.0, name)
            finally:
                timer.join()
            self.assertIsNotNone(second)
            release_single_instance(second)
        finally:
            release_single_instance(first)  # harmless if the timer already did


class LocationSetupTests(unittest.TestCase):
    """The first-run bootstrap chooses a folder before anything is written."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        root = Path(self.tmp.name)
        self.download = root / 'download'
        self.download.mkdir()
        self.launcher = root / 'ChatGPTnx.exe'
        self.launcher.write_bytes(b'synthetic-launcher')
        self.paths = Paths(root / 'bootstrap', root / 'codex')
        atomic_bytes(self.paths.auth, auth('fresh@example.com'))
        self.environment = patch.dict(os.environ, {'CHATGPTNX_LAUNCHER_EXE': str(self.launcher)})
        self.environment.start()
        self.service = Service(self.paths, FakeQuery(), lambda *args: None,
                               executable=self.launcher, location_setup=True,
                               location_root=self.download)

    def tearDown(self):
        self.service.stop.set()
        for handler in list(self.service.log.handlers):
            self.service.log.removeHandler(handler)
            handler.close()
        self.environment.stop()
        self.tmp.cleanup()

    def test_bootstrap_payload_points_at_the_download_folder(self):
        info = self.service.get_data()['location']
        self.assertEqual(Path(info['current']), self.download)
        self.assertTrue(info['recommended'].endswith('ChatGPTnx'))
        self.assertTrue(info['can_relocate'])

    def test_bootstrap_writes_nothing_beside_the_download(self):
        self.service.get_data()
        self.assertEqual(list(self.download.iterdir()), [])

    def test_normal_launch_never_offers_the_folder_choice(self):
        root = Path(self.tmp.name)
        service = Service(Paths(root / 'normal', root / 'codex-normal'), FakeQuery(),
                          lambda *args: None, executable=self.launcher)
        try:
            self.assertIsNone(service.get_data()['location'])
        finally:
            service.stop.set()
            for handler in list(service.log.handlers):
                service.log.removeHandler(handler)
                handler.close()

    def test_keep_current_marks_the_download_folder_and_restarts(self):
        with patch.object(self.service, '_schedule_launch') as schedule, \
                patch.object(self.service, '_finish_location') as finish:
            self.assertTrue(self.service.keep_current_location()['ok'])
            self.wait()
        document = json.loads((self.download / '.chatgptnx-location').read_text(encoding='utf-8'))
        self.assertNotIn('moved_to', document)
        schedule.assert_called_once_with(self.launcher)
        finish.assert_called_once()

    def test_keep_current_failed_launch_keeps_a_recoverable_location(self):
        # A failed restart must not undo the confirmed location: the marker is
        # valid, so the next manual open starts the normal app instead of setup.
        with patch.object(self.service, '_schedule_launch',
                          side_effect=RuntimeError('synthetic start failure')), \
                patch.object(self.service, '_finish_location') as finish:
            self.assertTrue(self.service.keep_current_location()['ok'])
            self.wait()
        self.assertIsNone(location_marker_issue(self.download))
        finish.assert_not_called()
        self.assertIn('无法从当前位置启动程序', self.service.last_error['message'])

    def test_install_copies_the_launcher_and_redirects_the_download(self):
        target = Path(self.tmp.name) / 'target'
        with patch.object(self.service, '_schedule_launch') as schedule, \
                patch.object(self.service, '_finish_location') as finish:
            self.assertTrue(self.service.install_location(str(target))['ok'])
            self.wait()
        self.assertEqual((target / 'ChatGPTnx.exe').read_bytes(), self.launcher.read_bytes())
        installed = json.loads((target / '.chatgptnx-location').read_text(encoding='utf-8'))
        self.assertNotIn('moved_to', installed)
        redirect = json.loads((self.download / '.chatgptnx-location').read_text(encoding='utf-8'))
        self.assertEqual(Path(redirect['moved_to']), target)
        schedule.assert_called_once_with(target / 'ChatGPTnx.exe')
        finish.assert_called_once()

    @unittest.skipUnless(os.name == 'nt', 'Windows path comparison')
    def test_same_folder_selection_does_not_copy_again(self):
        with patch.object(self.service, '_schedule_launch') as schedule, \
                patch.object(self.service, '_finish_location'):
            self.assertTrue(self.service.install_location(str(self.download).upper())['ok'])
            self.wait()
        self.assertTrue((self.download / '.chatgptnx-location').is_file())
        schedule.assert_called_once_with(self.launcher)

    def test_existing_program_is_rejected_without_copying(self):
        target = Path(self.tmp.name) / 'occupied'
        target.mkdir()
        (target / 'ChatGPTnx.exe').write_bytes(b'other-program')
        with patch.object(self.service, '_schedule_launch') as schedule, \
                patch.object(self.service, '_finish_location') as finish:
            self.assertTrue(self.service.install_location(str(target))['ok'])
            self.wait()
        self.assertEqual((target / 'ChatGPTnx.exe').read_bytes(), b'other-program')
        self.assertIn('已有 ChatGPTnx', self.service.last_error['message'])
        schedule.assert_not_called()
        finish.assert_not_called()

    def test_setup_without_launcher_has_no_install_action(self):
        with patch.dict(os.environ, {'CHATGPTNX_LAUNCHER_EXE': ''}):
            info = self.service.get_data()['location']
            self.assertFalse(info['can_relocate'])
            result = self.service.keep_current_location()
        self.assertFalse(result['ok'])

    def test_invalid_markers_never_count_as_a_confirmed_location(self):
        marker = self.download / LOCATION_MARKER
        cases = {
            'missing': None,
            'corrupt': 'not-json',
            'stale target': {'schema': 1, 'moved_to': str(Path(self.tmp.name) / 'gone')},
            'empty target': {'schema': 1, 'moved_to': ''},
            'relative target': {'schema': 1, 'moved_to': 'installed'},
        }
        for name, document in cases.items():
            with self.subTest(name=name):
                marker.unlink(missing_ok=True)
                if document is not None:
                    marker.write_text(json.dumps(document), encoding='utf-8')
                self.assertIsNotNone(location_marker_issue(self.download))
        marker.write_text(json.dumps({'schema': 1}), encoding='utf-8')
        self.assertIsNone(location_marker_issue(self.download))

    def test_marker_writes_are_atomic_and_leave_valid_json(self):
        with patch.object(self.service, '_schedule_launch'), \
                patch.object(self.service, '_finish_location'):
            self.assertTrue(self.service.keep_current_location()['ok'])
            self.wait()
        marker = self.download / LOCATION_MARKER
        self.assertEqual(json.loads(marker.read_text(encoding='utf-8')), {'schema': 1})
        self.assertEqual(list(self.download.glob('.' + LOCATION_MARKER + '.*.tmp')), [])
        target = Path(self.tmp.name) / 'atomic-target'
        with patch.object(self.service, '_schedule_launch'), \
                patch.object(self.service, '_finish_location'):
            self.assertTrue(self.service.install_location(str(target))['ok'])
            self.wait()
        self.assertEqual(json.loads(marker.read_text(encoding='utf-8')),
                         {'schema': 1, 'moved_to': str(target)})
        self.assertEqual(json.loads((target / LOCATION_MARKER).read_text(encoding='utf-8')),
                         {'schema': 1})

    def test_install_rolls_back_when_the_target_does_not_start(self):
        target = Path(self.tmp.name) / 'failing-target'
        with patch.object(self.service, '_schedule_launch',
                          side_effect=RuntimeError('synthetic start failure')), \
                patch.object(self.service, '_finish_location') as finish:
            self.assertTrue(self.service.install_location(str(target))['ok'])
            self.wait()
        self.assertFalse((target / 'ChatGPTnx.exe').exists())
        self.assertFalse((target / LOCATION_MARKER).exists())
        self.assertFalse((self.download / LOCATION_MARKER).exists())
        finish.assert_not_called()
        self.assertIn('安装已撤销', self.service.last_error['message'])
        self.assertIsNone(self.service.operation)

    def test_install_writes_both_markers_before_it_launches_the_target(self):
        target = Path(self.tmp.name) / 'marker-order-target'
        seen = {}
        def launch(executable):
            seen['executable'] = Path(executable)
            seen['target_exe'] = (target / 'ChatGPTnx.exe').is_file()
            seen['target_marker'] = (target / LOCATION_MARKER).read_text(encoding='utf-8')
            seen['redirect'] = (self.download / LOCATION_MARKER).read_text(encoding='utf-8')
            raise RuntimeError('synthetic start failure')
        with patch.object(self.service, '_schedule_launch', side_effect=launch) as schedule, \
                patch.object(self.service, '_finish_location') as finish:
            self.assertTrue(self.service.install_location(str(target))['ok'])
            self.wait()
        self.assertEqual(seen['executable'], target / 'ChatGPTnx.exe')
        self.assertTrue(seen['target_exe'])
        self.assertEqual(json.loads(seen['target_marker']), {'schema': 1})
        self.assertEqual(Path(json.loads(seen['redirect'])['moved_to']), target)
        schedule.assert_called_once_with(target / 'ChatGPTnx.exe')
        finish.assert_not_called()
        # Nothing survives a launch that was not confirmed.
        self.assertFalse((target / 'ChatGPTnx.exe').exists())
        self.assertFalse((target / LOCATION_MARKER).exists())
        self.assertFalse((self.download / LOCATION_MARKER).exists())

    def test_redirect_write_failure_happens_before_launch_and_leaves_no_files(self):
        target = Path(self.tmp.name) / 'redirect-failure-target'
        original = self.service._write_location_marker
        def writer(folder, moved_to=None):
            if Path(folder) == self.download and moved_to is not None:
                raise OSError('synthetic redirect failure')
            return original(folder, moved_to)
        with patch.object(self.service, '_write_location_marker', side_effect=writer), \
                patch.object(self.service, '_schedule_launch') as schedule, \
                patch.object(self.service, '_finish_location') as finish:
            self.assertTrue(self.service.install_location(str(target))['ok'])
            self.wait()
        schedule.assert_not_called()
        finish.assert_not_called()
        self.assertFalse((target / 'ChatGPTnx.exe').exists())
        self.assertFalse((target / LOCATION_MARKER).exists())
        self.assertEqual(list(self.download.iterdir()), [])
        self.assertIn('安装已撤销', self.service.last_error['message'])
        self.assertIsNone(self.service.operation)

    def test_confirmed_launch_keeps_both_markers_and_never_rolls_back(self):
        target = Path(self.tmp.name) / 'confirmed-target'
        seen = {}
        def launch(executable):
            seen['executable'] = Path(executable)
            seen['target_marker'] = (target / LOCATION_MARKER).is_file()
            seen['redirect'] = (self.download / LOCATION_MARKER).is_file()
            return Mock()
        def finish():
            seen['markers_at_finish'] = ((target / LOCATION_MARKER).is_file()
                                         and (self.download / LOCATION_MARKER).is_file())
        with patch.object(self.service, '_schedule_launch', side_effect=launch) as schedule, \
                patch.object(self.service, '_finish_location', side_effect=finish) as finish_mock:
            self.assertTrue(self.service.install_location(str(target))['ok'])
            self.wait()
        self.assertEqual(seen['executable'], target / 'ChatGPTnx.exe')
        self.assertTrue(seen['target_marker'] and seen['redirect'])
        self.assertTrue(seen['markers_at_finish'])
        self.assertTrue((target / 'ChatGPTnx.exe').is_file())
        self.assertTrue((target / LOCATION_MARKER).is_file())
        self.assertTrue((self.download / LOCATION_MARKER).is_file())
        schedule.assert_called_once_with(target / 'ChatGPTnx.exe')
        finish_mock.assert_called_once()

    def test_interrupted_copy_never_leaves_a_destination_executable(self):
        target = Path(self.tmp.name) / 'copy-failure-target'
        def partial_copy(source, destination, **kwargs):
            Path(destination).write_bytes(b'partial-launcher')
            raise OSError('synthetic copy failure')
        with patch.object(core.shutil, 'copy2', side_effect=partial_copy), \
                patch.object(self.service, '_schedule_launch') as schedule, \
                patch.object(self.service, '_finish_location') as finish:
            self.assertTrue(self.service.install_location(str(target))['ok'])
            self.wait()
        self.assertFalse((target / 'ChatGPTnx.exe').exists())
        self.assertEqual(list(target.iterdir()), [])
        schedule.assert_not_called()
        finish.assert_not_called()
        self.assertIn('无法写入所选文件夹', self.service.last_error['message'])

    def test_launcher_copy_is_renamed_only_after_the_copy_completes(self):
        target = Path(self.tmp.name) / 'atomic-copy-target'
        visible = []
        real_copy = core.shutil.copy2
        def copy(source, destination, **kwargs):
            visible.append((target / 'ChatGPTnx.exe').exists())
            return real_copy(source, destination, **kwargs)
        with patch.object(core.shutil, 'copy2', side_effect=copy), \
                patch.object(self.service, '_schedule_launch'), \
                patch.object(self.service, '_finish_location'):
            self.assertTrue(self.service.install_location(str(target))['ok'])
            self.wait()
        self.assertEqual(visible, [False])
        self.assertEqual((target / 'ChatGPTnx.exe').read_bytes(), self.launcher.read_bytes())

    def test_self_redirect_marker_is_not_a_confirmed_location(self):
        (self.download / 'ChatGPTnx.exe').write_bytes(self.launcher.read_bytes())
        (self.download / LOCATION_MARKER).write_text(
            json.dumps({'schema': 1, 'moved_to': str(self.download)}), encoding='utf-8')
        self.assertEqual(location_marker_issue(self.download), 'self_redirect')

    @unittest.skipUnless(os.name == 'nt', 'Windows path identity')
    def test_aliased_folder_selection_is_the_same_folder(self):
        link = Path(self.tmp.name) / 'download-junction'
        try:
            import _winapi
            _winapi.CreateJunction(str(self.download), str(link))
        except (ImportError, AttributeError, OSError):
            self.skipTest('junction creation is unavailable')
        try:
            with patch.object(self.service, '_schedule_launch') as schedule, \
                    patch.object(self.service, '_finish_location'):
                self.assertTrue(self.service.install_location(str(link))['ok'])
                self.wait()
            # The alias resolves to the download folder: no second copy and the
            # launcher is restarted from the real location.
            self.assertTrue((self.download / LOCATION_MARKER).is_file())
            self.assertFalse((self.download / 'ChatGPTnx.exe').exists())
            schedule.assert_called_once_with(self.launcher)
        finally:
            try:
                os.rmdir(link)  # removes the junction, never the target
            except OSError:
                pass

    def test_install_adopts_a_real_existing_install_folder(self):
        target = Path(self.tmp.name) / 'existing-install'
        target.mkdir()
        (target / 'ChatGPTnx.exe').write_bytes(b'existing-launcher')
        (target / '_data').mkdir()
        with patch.object(self.service, '_schedule_launch') as schedule, \
                patch.object(self.service, '_finish_location') as finish:
            self.assertTrue(self.service.install_location(str(target))['ok'])
            self.wait()
        self.assertEqual((target / 'ChatGPTnx.exe').read_bytes(), b'existing-launcher')
        self.assertFalse((target / LOCATION_MARKER).exists())
        redirect = json.loads((self.download / LOCATION_MARKER).read_text(encoding='utf-8'))
        self.assertEqual(Path(redirect['moved_to']), target)
        schedule.assert_called_once_with(target / 'ChatGPTnx.exe')
        finish.assert_called_once()

    def test_failed_adoption_of_an_existing_install_leaves_no_redirect(self):
        target = Path(self.tmp.name) / 'failed-adoption'
        target.mkdir()
        (target / 'ChatGPTnx.exe').write_bytes(b'existing-launcher')
        (target / '_data').mkdir()
        with patch.object(self.service, '_schedule_launch',
                          side_effect=RuntimeError('synthetic start failure')), \
                patch.object(self.service, '_finish_location') as finish:
            self.assertTrue(self.service.install_location(str(target))['ok'])
            self.wait()
        self.assertFalse((self.download / LOCATION_MARKER).exists())
        self.assertEqual((target / 'ChatGPTnx.exe').read_bytes(), b'existing-launcher')
        finish.assert_not_called()
        self.assertIn('无法启动已有程序', self.service.last_error['message'])

    def test_restart_is_detached_in_the_target_folder_with_a_host_temp(self):
        target = Path(self.tmp.name) / 'restart-target'
        target.mkdir()
        executable = target / 'ChatGPTnx.exe'
        executable.write_bytes(b'launcher')
        host = Path(self.tmp.name) / 'host-temp'
        host.mkdir()
        process = Mock()
        process.poll.return_value = None
        with patch.dict(os.environ, {'CHATGPTNX_HOST_TEMP': str(host)}), \
                patch('nx.core.subprocess.Popen', return_value=process) as popen, \
                patch('nx.core.LAUNCH_VERIFY_SECONDS', 0):
            self.assertIs(self.service._schedule_launch(executable), process)
        command, options = popen.call_args.args[0], popen.call_args.kwargs
        self.assertEqual(command, [str(executable)])
        self.assertEqual(options['cwd'], str(target))
        self.assertEqual(options['env']['TEMP'], str(host))
        self.assertEqual(options['env']['TMP'], str(host))
        self.assertNotIn('cmd.exe', ' '.join(command))
        if os.name == 'nt':
            self.assertTrue(options['creationflags'] & subprocess.DETACHED_PROCESS)

    def test_restart_verification_reports_a_target_that_exits_immediately(self):
        target = Path(self.tmp.name) / 'dying-target'
        target.mkdir()
        executable = target / 'ChatGPTnx.exe'
        executable.write_bytes(b'launcher')
        process = Mock()
        process.poll.return_value = 1
        with patch('nx.core.subprocess.Popen', return_value=process), \
                patch('nx.core.LAUNCH_VERIFY_SECONDS', 0.05), \
                patch('nx.core.LAUNCH_VERIFY_INTERVAL', 0.001):
            with self.assertRaises(RuntimeError):
                self.service._schedule_launch(executable)

    def wait(self, timeout=4):
        deadline = time.monotonic() + timeout
        while self.service.operation or self.service.gate.locked():
            if time.monotonic() > deadline:
                self.fail('operation did not finish')
            time.sleep(.015)


class ProtectedSnapshotTests(Fixture):
    """A stored snapshot is a container; the switch installs the document inside.

    The live installation keeps snapshots DPAPI-wrapped while auth.json stays
    plaintext, so a post-switch check has to compare documents, not containers.
    """
    WRAP = b'wrapped:'

    @classmethod
    def plain(cls, path):
        return path.read_bytes().removeprefix(cls.WRAP)

    @classmethod
    def unwrap(cls, raw):
        return raw.removeprefix(cls.WRAP)

    def protect(self, email):
        path = self.paths.snapshot(email)
        atomic_bytes(path, self.WRAP + path.read_bytes())

    def synthetic_store(self):
        """Model the live store's wrapper for every reader, without DPAPI."""
        for target, fake in (('nx.storage.read_credential_bytes', self.plain),
                             ('nx.storage.decode_credential_bytes', self.unwrap),
                             ('nx.core.read_credential_bytes', self.plain)):
            stub = patch(target, side_effect=fake)
            stub.start()
            self.addCleanup(stub.stop)

    def install(self, content=None):
        """Stand-in for the helper script: it writes the snapshot's document."""
        def runner(*args):
            if '-To' in args:
                target = self.paths.snapshot(args[-1])
                atomic_bytes(self.paths.auth, self.plain(target) if content is None else content)
        return runner

    def switch(self, runner):
        self.service.runner = runner
        self.assertTrue(self.service.switch('b@example.com')['accepted'])
        self.wait()

    def test_content_fingerprint_reads_the_document_not_the_container(self):
        import hashlib
        from nx.storage import content_fingerprint, fingerprint
        path = self.paths.snapshot('b@example.com')
        self.assertEqual(content_fingerprint(path), fingerprint(path))
        self.protect('b@example.com')
        with patch('nx.storage.read_credential_bytes', side_effect=self.plain):
            self.assertEqual(content_fingerprint(path), hashlib.sha256(self.plain(path)).hexdigest())
            self.assertNotEqual(content_fingerprint(path), fingerprint(path))
            self.assertIsNone(content_fingerprint(self.paths.snapshot('missing@example.com')))

    def test_switch_confirms_a_wrapped_target_snapshot_by_its_document(self):
        self.protect('b@example.com')
        self.synthetic_store()
        self.switch(self.install())
        self.assertTrue(self.service.last_result['ok'], self.service.last_result)
        self.assertEqual(self.accounts.current(), 'b@example.com')
        self.assertEqual(self.paths.auth.read_bytes(), auth('b@example.com'))
        fact = self.service.resumer.store.data['switches'][0]
        self.assertEqual((fact['origin'], fact['target']), ('a@example.com', 'b@example.com'))

    def test_switch_rejects_a_credential_that_differs_from_the_target_snapshot(self):
        # Same account, different document: another writer rotated the token
        # before the install. Content equality must still fail closed, so no
        # switch is ever recorded from a document nobody verified.
        self.protect('b@example.com')
        self.synthetic_store()
        rotated = json.loads(auth('b@example.com'))
        rotated['tokens']['access_token'] = 'synthetic-rotated-only'
        self.service.runner = self.install(json.dumps(rotated).encode())
        self.service.switch('b@example.com')
        self.wait()
        self.assertFalse(self.service.last_result['ok'])
        self.assertEqual(self.service.last_error['message'], '切换后未确认目标凭据')
        self.assertFalse(self.service.resumer.store.data['switches'])

    @unittest.skipUnless(os.name == 'nt', 'Windows DPAPI credential store')
    def test_switch_confirms_a_dpapi_protected_target_snapshot(self):
        from nx.credentials import read_credential_bytes, write_credential_bytes
        path = self.paths.snapshot('b@example.com')
        write_credential_bytes(path, path.read_bytes())
        self.assertIn(b'chatgptnx_credential', path.read_bytes())
        def runner(*args):
            if '-To' in args:
                atomic_bytes(self.paths.auth, read_credential_bytes(self.paths.snapshot(args[-1])))
        self.service.runner = runner
        self.service.switch('b@example.com')
        self.wait()
        self.assertTrue(self.service.last_result['ok'], self.service.last_result)
        self.assertEqual(self.accounts.current(), 'b@example.com')
        self.assertEqual(read_credential_bytes(self.paths.auth), auth('b@example.com'))
        self.assertEqual(self.service.resumer.store.data['switches'][0]['target'], 'b@example.com')

    @unittest.skipUnless(os.name == 'nt', 'Windows DPAPI credential store')
    def test_a_dpapi_protected_snapshot_never_confirms_a_different_document(self):
        from nx.credentials import write_credential_bytes
        path = self.paths.snapshot('b@example.com')
        rotated = json.loads(path.read_bytes())
        write_credential_bytes(path, path.read_bytes())
        rotated['tokens']['refresh_token'] = 'synthetic-rotated-only'
        def runner(*args):
            if '-To' in args:
                atomic_bytes(self.paths.auth, json.dumps(rotated).encode())
        self.service.runner = runner
        self.service.switch('b@example.com')
        self.wait()
        self.assertFalse(self.service.last_result['ok'])
        self.assertEqual(self.service.last_error['message'], '切换后未确认目标凭据')
        self.assertFalse(self.service.resumer.store.data['switches'])


if __name__=='__main__':unittest.main(verbosity=2)
