"""Paired phones survive a restart: DPAPI store, resume and revocation."""
import datetime
import json
from pathlib import Path
import sys
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
from nx import credentials
from nx.remote import Remote
from nx.remote_auth import COOKIE_MAX_AGE, SESSION_IDLE, SESSION_TTL, digest, token
from nx.remote_relay import RelayRoute
from nx.remote_relay_crypto import Slot


def machine(root, sessions=True, devices=None):
    """A desktop with one paired relay phone, as left behind by a pairing."""
    r = Remote(SimpleNamespace(data=root, resources=root))
    r.bridge = Mock()
    r.enabled = True
    r.configure_relay('https://relay.example.com')
    for row in devices or ():
        r.devices[row['id']] = row
    if sessions:
        slot = Slot(r.relay_url, r.relay_identity['host'])
        secret = token()
        device = 'phone'
        r.devices[device] = dict(id=device, name='手机', mode='relay')
        session = dict(device=device, name='手机', mode='relay', write=True, seen=time.time(),
                       end=time.time() + SESSION_TTL, csrf=token(), results={}, channels={},
                       autoEnter=False, slot=slot)
        r.auth.sessions[digest(secret)] = session
        r.auth.touched = True
        r.save()
        return r, secret, slot, session
    r.save()
    return r, None, None, None


def restart(root):
    """A new process on the same data directory, background threads stubbed."""
    r = Remote(SimpleNamespace(data=root, resources=root))
    r.bridge = Mock()
    with patch('nx.remote.threading.Thread'):
        r.start()
    return r


def add_phone(r, ident, streaming=False):
    """A second paired phone, optionally in the middle of a window stream."""
    slot = Slot(r.relay_url, r.relay_identity['host'])
    secret = token()
    r.devices[ident] = dict(id=ident, name='手机 '+ident, mode='relay')
    session = dict(device=ident, name='手机 '+ident, mode='relay', write=True, seen=time.time(),
                   end=time.time() + SESSION_TTL, csrf=token(), results={}, channels={},
                   autoEnter=False, slot=slot)
    if streaming:
        # Exactly what a live window list carries: a pywintypes timestamp.
        now = datetime.datetime(2026, 12, 14, 13, 0, 0)
        session['choices'] = {'w%d' % i: (11 + i, 1, 4242 + i, now, 'Orca') for i in range(3)}
        session['windowsNote'] = ''
        session['windowsPending'] = 2
        session['results'] = {'rid': {'ok': True}}
    r.auth.sessions[digest(secret)] = session
    r.auth.touched = True
    return secret, slot, session


class Persistence(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def test_paired_session_and_slot_keys_are_encrypted_on_disk(self):
        r, secret, slot, session = machine(self.root)
        raw = (r.root / 'paired.dat').read_bytes()
        self.assertIn(b'chatgptnx_credential', raw)
        for value in (secret, session['csrf'], slot.name, slot.dump()['key'], slot.dump()['seal']):
            self.assertNotIn(value.encode(), raw)
        payload = json.loads(credentials.decode_credential_bytes(raw))
        self.assertEqual(payload['version'], 1)
        self.assertEqual(len(payload['sessions']), 1)
        self.assertIn('key', payload['sessions'][0])  # digest only, never the secret
        self.assertNotIn(secret, json.dumps(payload))
        self.assertEqual(list(payload['slots']), [slot.name])

    def test_restart_restores_the_same_phone_without_a_scan(self):
        r, secret, slot, session = machine(self.root)
        r.close()
        restarted = restart(self.root)
        self.assertEqual(len(restarted.auth.sessions), 1)
        again = restarted.auth.session('relay', secret)
        self.assertEqual(again['device'], session['device'])
        self.assertIs(type(again['slot']), Slot)
        self.assertEqual(again['slot'].name, slot.name)
        self.assertEqual(again['slot'].base, slot.base)
        self.assertEqual(again['slot'].key, slot.key)
        self.assertEqual(again['slot'].seal_key, slot.seal_key)
        # The cookie the phone already holds still resolves to this session.
        self.assertEqual(again['slot'].unseal(slot.cookie(secret)), secret)
        self.assertEqual(again['csrf'], session['csrf'])
        self.assertTrue(again['write'])

    def test_start_resumes_relay_and_keeps_a_locked_desktop_reachable(self):
        r, secret, slot, session = machine(self.root)
        r.close()
        opened = []
        restarted = Remote(SimpleNamespace(data=self.root, resources=self.root))
        restarted.bridge = Mock()
        with patch('nx.remote.threading.Thread'), \
             patch.object(restarted, 'open_route', side_effect=opened.append):
            restarted.start()
            restarted.resume_relay()
        self.assertEqual(opened, ['relay'])
        restarted.routes['relay'] = RelayRoute(restarted)
        with patch('nx.remote.unlocked', side_effect=PermissionError):
            restarted.monitor()
        # Locking the desktop ends control, never the pairing.
        self.assertIn('relay', restarted.routes)
        self.assertEqual(restarted.auth.session('relay', secret)['slot'].name, slot.name)

    def test_start_does_not_open_the_tunnel_without_a_paired_phone(self):
        r, *_ = machine(self.root, sessions=False)
        opened = []
        restarted = Remote(SimpleNamespace(data=self.root, resources=self.root))
        restarted.bridge = Mock()
        with patch('nx.remote.threading.Thread'), patch.object(restarted, 'open_route', side_effect=opened.append):
            restarted.start()
            restarted.resume_relay()
        self.assertEqual(opened, [])

    def test_removing_the_device_deletes_the_stored_session(self):
        r, secret, slot, session = machine(self.root)
        r.devices[session['device']] = dict(id=session['device'], name='手机', mode='relay')
        r.save()
        r.request('revoke', dict(deviceId=session['device']))
        self.assertFalse(r.auth.sessions)
        # The document is overwritten atomically with an empty session list,
        # so a stale copy can never outlive the revocation.
        envelope = json.loads((r.root / 'paired.dat').read_bytes())
        self.assertEqual(json.loads(credentials.decode_credential_bytes(
            json.dumps(envelope).encode())), dict(version=1, sessions=[], slots={}))
        restarted = restart(self.root)
        self.assertFalse(restarted.auth.sessions)
        with self.assertRaises(PermissionError):
            restarted.auth.session('relay', secret)

    def test_expired_or_idle_sessions_are_not_restored(self):
        r, secret, slot, session = machine(self.root)
        payload = json.loads(credentials.decode_credential_bytes((r.root / 'paired.dat').read_bytes()))
        payload['sessions'][0]['seen'] = time.time() - SESSION_IDLE - 5
        credentials.write_credential_bytes(r.root / 'paired.dat', json.dumps(payload).encode())
        self.assertFalse(restart(self.root).auth.sessions)
        payload['sessions'][0]['seen'] = time.time()
        payload['sessions'][0]['end'] = time.time() - 1
        credentials.write_credential_bytes(r.root / 'paired.dat', json.dumps(payload).encode())
        self.assertFalse(restart(self.root).auth.sessions)

    def test_corrupt_or_plaintext_store_is_ignored(self):
        r, secret, slot, session = machine(self.root)
        (r.root / 'paired.dat').write_bytes(b'{"sessions":[]}')
        self.assertFalse(restart(self.root).auth.sessions)

    def test_cookie_and_session_outlive_the_old_eight_hour_window(self):
        self.assertGreater(SESSION_TTL, 30 * 86400)
        self.assertGreater(SESSION_IDLE, 86400)
        self.assertGreaterEqual(COOKIE_MAX_AGE, SESSION_TTL)
        r, secret, slot, session = machine(self.root)
        self.assertGreater(session['end'] - time.time(), 86400)


class Revocation(unittest.TestCase):
    """A removed device must never come back, whatever the phone was doing."""

    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def test_transient_window_state_never_reaches_the_document(self):
        r, secret, slot, session = machine(self.root)
        session['choices'] = {'w': (11, 1, 4242, datetime.datetime(2026, 12, 14), 'Orca')}
        session['windowsNote'] = 'empty'
        session['windowsPending'] = 3
        session['results'] = {'rid': {'ok': True}}
        payload = r.auth.dump()
        json.dumps(payload)  # must not raise on a pywintypes/datetime value
        row, = payload['sessions']
        for name in ('choices','windowsNote','windowsPending','results','channels'):
            self.assertNotIn(name,row)
        self.assertIsInstance(row['slot'],str)  # the slot name, never the object
        self.assertEqual(sorted(row), ['autoEnter','csrf','device','end','key','mode','name',
                                       'seen','slot','write'])
        r.save()  # and the document actually lands
        self.assertTrue((r.root/'paired.dat').exists())

    def test_revoking_one_phone_while_another_streams_is_durable(self):
        r, secret_a, slot_a, session_a = machine(self.root)
        secret_b, slot_b, session_b = add_phone(r, 'phone-b', streaming=True)
        r.grant = Mock(session=session_b)
        r.save()
        r.request('revoke', dict(deviceId='phone'))
        self.assertNotIn('phone', r.devices)
        restored = restart(self.root)
        self.assertEqual(len(restored.auth.sessions), 1)
        survivor, = restored.auth.sessions.values()
        self.assertEqual(survivor['device'], 'phone-b')
        self.assertEqual(survivor['csrf'], session_b['csrf'])
        with self.assertRaises(PermissionError):
            restored.auth.session('relay', secret_a)
        self.assertIs(restored.auth.session('relay', secret_b)['slot'].__class__, Slot)

    def test_a_failed_metadata_write_still_leaves_the_device_revoked(self):
        r, secret, slot, session = machine(self.root)
        other, _, _ = add_phone(r, 'phone-b')
        r.save()
        with patch('nx.remote.private_json', side_effect=OSError('disk full')):
            state = r.request('revoke', dict(deviceId='phone'))
        # The authorization document was already committed, so the device is
        # gone from memory and the caller is told the list could not be saved.
        self.assertIn('保存失败', state['error'])
        self.assertNotIn('phone', r.devices)
        self.assertFalse([s for s in r.auth.sessions.values() if s['device'] == 'phone'])
        # A restart cannot resurrect the phone: the store no longer has it,
        # and a stale metadata row alone carries no authorization.
        restarted = restart(self.root)
        self.assertFalse([s for s in restarted.auth.sessions.values() if s['device'] == 'phone'])
        with self.assertRaises(PermissionError):
            restarted.auth.session('relay', secret)

    def test_a_failed_store_write_keeps_the_device_for_a_retry(self):
        r, secret, slot, session = machine(self.root)
        real = credentials.write_credential_bytes
        def failing(path, data, **kwargs):
            if Path(path).name == 'paired.dat':
                raise OSError('disk full')
            return real(path, data, **kwargs)
        with patch('nx.remote.credentials.write_credential_bytes', side_effect=failing):
            state = r.request('revoke', dict(deviceId='phone'))
        # Revoked immediately, but the row stays so the owner can retry.
        self.assertFalse([s for s in r.auth.sessions.values() if s['device'] == 'phone'])
        with self.assertRaises(PermissionError):
            r.auth.session('relay', secret)
        self.assertIn('phone', r.devices)
        self.assertIn('移除失败', state['error'])
        self.assertTrue(next(d for d in state['devices'] if d['id'] == 'phone')['retry'])
        # The store still holds the old authorization: a restart alone must
        # not look like a successful removal, and the phone keeps working.
        reopened = restart(self.root)
        self.assertEqual(len(reopened.auth.sessions), 1)
        # Retrying the removal once the disk accepts writes finishes the job.
        retried = Remote(SimpleNamespace(data=self.root, resources=self.root))
        retried.bridge = Mock()
        retried.devices = dict(r.devices)
        retried.auth = r.auth
        retried.windows_allowed = set(r.windows_allowed)
        state = retried.request('revoke', dict(deviceId='phone'))
        self.assertNotIn('phone', retried.devices)
        self.assertEqual(state['error'], '')
        self.assertFalse(state['devices'])
        self.assertFalse([s for s in retried.auth.sessions.values() if s['device'] == 'phone'])
        restarted = restart(self.root)
        self.assertFalse(restarted.auth.sessions)
        with self.assertRaises(PermissionError):
            restarted.auth.session('relay', secret)

    def test_a_stale_document_cannot_resurrect_a_removed_device(self):
        r, secret, slot, session = machine(self.root)
        keep = json.loads(credentials.decode_credential_bytes((r.root/'paired.dat').read_bytes()))
        r.request('revoke', dict(deviceId='phone'))
        # An attacker (or an old backup) puts the previous document back.
        credentials.write_credential_bytes(r.root/'paired.dat', json.dumps(keep).encode())
        restarted = restart(self.root)
        self.assertFalse(restarted.auth.sessions)
        with self.assertRaises(PermissionError):
            restarted.auth.session('relay', secret)

    def test_a_plaintext_document_is_not_trusted(self):
        r, secret, slot, session = machine(self.root)
        payload = json.loads(credentials.decode_credential_bytes((r.root/'paired.dat').read_bytes()))
        (r.root/'paired.dat').write_text(json.dumps(payload, default=str), encoding='utf-8')
        self.assertFalse(restart(self.root).auth.sessions)


if __name__ == '__main__':
    unittest.main()