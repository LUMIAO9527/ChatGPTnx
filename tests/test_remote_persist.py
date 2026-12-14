"""Paired phones survive a restart: DPAPI store, resume and revocation."""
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


def machine(root, sessions=True):
    """A desktop with one paired relay phone, as left behind by a pairing."""
    r = Remote(SimpleNamespace(data=root, resources=root))
    r.bridge = Mock()
    r.enabled = True
    r.configure_relay('https://relay.example.com')
    if sessions:
        slot = Slot(r.relay_url, r.relay_identity['host'])
        secret = token()
        session = dict(device='phone', name='手机', mode='relay', write=True, seen=time.time(),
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
        self.assertFalse((r.root / 'paired.dat').exists())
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


if __name__ == '__main__':
    unittest.main()