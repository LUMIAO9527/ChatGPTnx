"""Relay v1. Slot keys live as long as the approved session they belong to."""
import base64
import hashlib
import json
import re
import secrets
from urllib.parse import urlsplit

from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from cryptography.hazmat.primitives.kdf.hkdf import HKDF

from . import credentials
from .remote_windows import require


def encode(raw):
    return base64.urlsafe_b64encode(raw).decode().rstrip('=')


def decode(value):
    raw = base64.urlsafe_b64decode(value+'===')
    require(encode(raw)==value)
    return raw


def canonical(url):
    require(isinstance(url,str) and len(url)<=267 and url.isascii())
    if not url:
        return ''
    parts = urlsplit(url)
    host = parts.hostname or ''
    require(parts.scheme=='https' and len(host)<=253 and
            all(re.fullmatch(r'[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?',label)
                for label in host.split('.')))
    require(parts.port != 0)
    origin = 'https://'+host+(f':{parts.port}' if parts.port else '')
    require(url.lower() in (origin,origin+'/'))
    return 'https://'+host if parts.port==443 else origin


def identity(root, origin, create=False):
    path = root/('relay-'+hashlib.sha256(origin.encode()).hexdigest()+'.dat')
    legacy = root/'relay.dat'
    if not path.exists() and legacy.exists():
        raw = credentials.assert_safe_path(legacy).read_bytes()
        require(json.loads(raw).get(credentials.FORMAT_KEY)==1)
        previous = json.loads(credentials.decode_credential_bytes(raw))
        if previous['origin']==origin:
            path = legacy
    if create and not path.exists():
        row = dict(origin=origin, host=secrets.token_urlsafe(16), secret=secrets.token_urlsafe(32))
        credentials.write_credential_bytes(path,json.dumps(row).encode())
    raw = credentials.assert_safe_path(path).read_bytes()
    require(json.loads(raw).get(credentials.FORMAT_KEY)==1)
    row = json.loads(credentials.decode_credential_bytes(raw))
    require(row['origin']==origin and len(decode(row['host']))==16 and len(decode(row['secret']))==32)
    return row


def registration(row):
    return json.dumps({row['host']:encode(hashlib.sha256(decode(row['secret'])).digest())}) if row else ''


class Slot:
    """One phone-facing relay slot. Everything here is E2E key material."""

    def __init__(self, origin, host):
        self.name = secrets.token_urlsafe(16)
        self.base = origin+'/h/'+host+'/'+self.name+'/'
        self.key = secrets.token_bytes(32)
        self.seal_key = secrets.token_bytes(32)
        self.seal = AESGCM(self.seal_key)
        self.counter = 0
        self.challenge = None
        self.card = None

    @classmethod
    def restore(cls, origin, host, row):
        require(isinstance(row,dict) and len(decode(row['name']))==16)
        slot = cls.__new__(cls)
        slot.name = row['name']
        slot.base = origin+'/h/'+host+'/'+slot.name+'/'
        slot.key = decode(row['key'])
        slot.seal_key = decode(row['seal'])
        require(len(slot.key)==32 and len(slot.seal_key)==32)
        slot.seal = AESGCM(slot.seal_key)
        counter = row.get('counter',0)
        require(isinstance(counter,int) and 0<=counter<2**53)
        slot.counter = counter
        slot.challenge = None
        slot.card = None
        return slot

    def dump(self):
        return dict(name=self.name, key=encode(self.key), seal=encode(self.seal_key),
                    counter=self.counter)

    def cookie(self, secret):
        nonce = secrets.token_bytes(12)
        return encode(nonce+self.seal.encrypt(nonce,secret.encode(),self.base.encode()))

    def unseal(self, value):
        raw = decode(value)
        return self.seal.decrypt(raw[:12],raw[12:],self.base.encode()).decode()

    def crypt(self, purpose, seq, data, decrypt=False):
        aad = ('nx1|'+self.base+'|'+purpose+'|'+str(seq)).encode()
        key = HKDF(hashes.SHA256(),32,decode(self.name),aad).derive(self.key)
        cipher = AESGCM(key)
        return (cipher.decrypt if decrypt else cipher.encrypt)(seq.to_bytes(12,'big'),data,aad)

    def answer(self, purpose, seq, data):
        """One response, one random 96-bit nonce and one nonce-bound key.

        The request nonce keeps each exchange distinct in normal use, but a
        replayed request (or a restart that restores a stale counter) would
        otherwise re-encrypt a new answer under the same key and IV. The
        nonce travels in clear and is authenticated as AAD, so neither the key
        nor the IV can ever repeat, even for the same purpose and seq.
        """
        nonce = secrets.token_bytes(12)
        aad = ('nx1|'+self.base+'|'+purpose+'|'+str(seq)+'|'+encode(nonce)).encode()
        key = HKDF(hashes.SHA256(),32,decode(self.name),aad).derive(self.key)
        return nonce+AESGCM(key).encrypt(nonce,data,aad)