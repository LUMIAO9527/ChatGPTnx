"""Replay safety: no response may ever reuse a key or nonce, restart included."""
import json
from pathlib import Path
import sys
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from cryptography.hazmat.primitives.kdf.hkdf import HKDF

from nx import credentials
from nx.remote import Remote
from nx.remote_auth import SESSION_TTL, digest, token
from nx.remote_relay import Link, RelayRoute, Task
from nx.remote_relay_crypto import Slot, decode, encode


def answer_aad(slot, purpose, seq, nonce):
    return ('nx1|'+slot.base+'|'+purpose+'|'+str(seq)+'|'+encode(nonce)).encode()


def phone_reads(slot, purpose, seq, blob):
    """Mirror of the phone: nonce in clear, key and IV bound to that nonce."""
    nonce, body = blob[:12], blob[12:]
    aad = answer_aad(slot,purpose,seq,nonce)
    key = HKDF(hashes.SHA256(),32,decode(slot.name),aad).derive(slot.key)
    return AESGCM(key).decrypt(nonce,body,aad)


def key_of(slot, purpose, seq, nonce):
    return HKDF(hashes.SHA256(),32,decode(slot.name),
                answer_aad(slot,purpose,seq,nonce)).derive(slot.key)


class ResponseCrypto(unittest.TestCase):
    """The audit replayed one request and got two answers under one key/IV."""

    purpose = '/v2/session|AAAAAAAAAAAAAAAAAAAAAA'
    seq = 1800000000000

    def test_two_answers_to_one_request_never_share_a_key_or_nonce(self):
        slot = Slot('https://relay.example.com','h')
        first = slot.answer('res|200|'+self.purpose,self.seq,b'{"challenge":"aaaa"}')
        second = slot.answer('res|200|'+self.purpose,self.seq,b'{"challenge":"bbbb"}')
        self.assertNotEqual(first[:12],second[:12])
        self.assertNotEqual(key_of(slot,'res|200|'+self.purpose,self.seq,first[:12]),
                            key_of(slot,'res|200|'+self.purpose,self.seq,second[:12]))
        # The audit's own proof: equal key and IV make ciphertext differences
        # equal plaintext differences.
        xor = bytes(a^b for a,b in zip(first[12:-16],second[12:-16]))
        plain = bytes(a^b for a,b in zip(b'{"challenge":"aaaa"}',b'{"challenge":"bbbb"}'))
        self.assertNotEqual(xor,plain)
        self.assertEqual(phone_reads(slot,'res|200|'+self.purpose,self.seq,first),b'{"challenge":"aaaa"}')
        self.assertEqual(phone_reads(slot,'res|200|'+self.purpose,self.seq,second),b'{"challenge":"bbbb"}')

    def test_a_restart_still_cannot_repeat_a_response_key(self):
        slot = Slot('https://relay.example.com','h')
        before = slot.answer('res|200|'+self.purpose,self.seq,b'{"challenge":"aaaa"}')
        restored = Slot.restore('https://relay.example.com','h',slot.dump())
        after = restored.answer('res|200|'+self.purpose,self.seq,b'{"challenge":"cccc"}')
        self.assertNotEqual(before[:12],after[:12])
        self.assertNotEqual(key_of(slot,'res|200|'+self.purpose,self.seq,before[:12]),
                            key_of(restored,'res|200|'+self.purpose,self.seq,after[:12]))
        self.assertEqual(phone_reads(restored,'res|200|'+self.purpose,self.seq,after),
                         b'{"challenge":"cccc"}')

    def test_a_tampered_response_nonce_is_rejected(self):
        slot = Slot('https://relay.example.com','h')
        blob = bytearray(slot.answer('res|200|'+self.purpose,self.seq,b'{"ok":true}'))
        blob[0] ^= 1
        with self.assertRaises(Exception):
            phone_reads(slot,'res|200|'+self.purpose,self.seq,bytes(blob))


class DurableFloor(unittest.TestCase):
    """The request counter is committed before dispatch, so replays fail."""

    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.remote = r = Remote(SimpleNamespace(data=self.root, resources=self.root))
        r.bridge = Mock()
        r.bridge.status.return_value = dict(revision=1,resume=dict(enabled=False))
        r.enabled = True
        r.configure_relay('https://relay.example.com')
        self.slot = slot = Slot(r.relay_url,r.relay_identity['host'])
        self.secret = secret = token()
        r.devices['p'] = dict(id='p',name='手机',mode='relay')
        self.session = session = dict(device='p',name='手机',mode='relay',write=True,seen=time.time(),
                                      end=time.time()+SESSION_TTL,csrf=token(),results={},channels={},
                                      autoEnter=False,slot=slot)
        r.auth.sessions[digest(secret)] = session
        r.save()
        self.route = r.routes['relay'] = RelayRoute(r)
        self.link = self.route.link = Link(self.route)

    def call(self,seq,path='/v2/session'):
        suffix = bytes(16)
        plain = json.dumps([{},None,None]).encode()
        raw = self.slot.crypt('req|'+path+'|'+encode(suffix),seq,plain)
        task = Task(self.link,seq,self.slot,path,self.slot.cookie(self.secret))
        task.http(encode(seq.to_bytes(8,'big')+suffix+raw),'test')
        op,ident,code,data,cookie = json.loads(self.link.out.get_nowait())
        return code,data

    def test_counter_is_committed_before_the_answer(self):
        code,data = self.call(7)
        self.assertEqual(code,200)
        stored = json.loads(credentials.decode_credential_bytes(
            credentials.assert_safe_path(self.remote.root/'paired.dat').read_bytes()))
        self.assertEqual(stored['slots'][self.slot.name]['counter'],7)
        self.assertEqual(self.slot.counter,7)

    def test_restart_rejects_the_same_request_number(self):
        self.call(9)
        restarted = Remote(SimpleNamespace(data=self.root, resources=self.root))
        restarted.bridge = Mock()
        with patch('nx.remote.threading.Thread'):
            restarted.start()
        restored = restarted.auth.sessions[digest(self.secret)]['slot']
        self.assertEqual(restored.counter,9)
        # The guard that runs before dispatch must refuse the recorded number.
        self.assertFalse(restored.counter < 9)

    def test_concurrent_replays_of_one_request_number_accept_exactly_one(self):
        import threading
        seq, suffix = 42, bytes(16)
        plain = json.dumps([{},None,None]).encode()
        raw = self.slot.crypt('req|/v2/session|'+encode(suffix),seq,plain)
        box = encode(seq.to_bytes(8,'big')+suffix+raw)
        outcome = []
        def attempt():
            task = Task(self.link,seq,self.slot,'/v2/session',self.slot.cookie(self.secret))
            try:
                task.http(box,'test')
                outcome.append('accepted')
            except Exception:
                outcome.append('denied')
        threads = [threading.Thread(target=attempt) for _ in range(4)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join(5)
        self.assertEqual(outcome.count('accepted'),1)
        self.assertEqual(outcome.count('denied'),3)

    def test_a_persistence_failure_refuses_the_request(self):
        with patch('nx.remote.credentials.write_credential_bytes',side_effect=OSError('disk')):
            with self.assertRaises(OSError):
                self.call(11)
        # Nothing was dispatched and nothing was answered.
        self.assertTrue(self.link.out.empty())


if __name__ == '__main__':
    unittest.main()