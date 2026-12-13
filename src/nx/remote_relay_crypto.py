"""Relay v1. Slot keys live only as long as the ticket or approved session."""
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
    path = root/'relay.dat'
    if create:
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
    def __init__(self, origin, host):
        self.name = secrets.token_urlsafe(16)
        self.base = origin+'/h/'+host+'/'+self.name+'/'
        self.key = secrets.token_bytes(32)
        self.seal = AESGCM(secrets.token_bytes(32))
        self.counter = 0
        self.challenge = None
        self.card = None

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
