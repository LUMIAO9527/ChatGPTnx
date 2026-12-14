"""Guarded by Remote.lock. Only device metadata survives process exit."""
from hashlib import sha256
import secrets
import time


def digest(value):
    return sha256(value.encode()).digest()


def token():
    return secrets.token_urlsafe(32)


def device_name(ua):
    agent = ua.casefold()
    for marker, name in (('openharmony','鸿蒙手机'),('harmonyos','鸿蒙手机'),
                         ('iphone','iPhone'),('ipad','iPad'),('android','安卓手机'),
                         ('macintosh','Mac'),('windows','Windows')):
        if marker in agent:
            return name
    return '手机'


class Auth:
    def __init__(self):
        self.sessions = {}
        self.pending = {}
        self.failures = {}
        self.ticket = None
        self.alert = False

    def issue(self, mode, origin):
        self.cancel()
        secret = token()
        self.ticket = dict(mode=mode, origin=origin, expiresAt=int(time.time())+120,
                           hash=digest(secret))
        self.alert = False
        return origin+'/#pair='+secret

    def cancel(self):
        self.ticket = None
        self.pending.clear()

    def expire(self):
        now = time.time()
        if self.ticket and self.ticket['expiresAt'] <= now:
            self.cancel()
        for key, session in list(self.sessions.items()):
            if session['end'] <= now or now-session['seen'] >= 1800:
                del self.sessions[key]

    def pair(self, data, mode, origin, ip, ua):
        self.expire()
        ticket = self.ticket
        if not ticket or (mode, origin) != (ticket['mode'], ticket['origin']):
            raise PermissionError
        if set(data) == {'ticket'}:
            if any("write" in row for row in self.pending.values()) or len(self.pending)>=6 or digest(data['ticket']) != ticket['hash']:
                self.alert = True
                raise PermissionError
            proof = token()
            ident = secrets.token_hex(4)
            self.alert |= bool(self.pending)
            self.pending[ident] = dict(id=ident, ip=ip, ua=device_name(ua), proof=digest(proof))
            return dict(id=ident, proof=proof), None
        if set(data) != {'id','proof'}:
            raise PermissionError
        row = self.pending.get(data['id'])
        if not row or row['ip'] != ip or row['proof'] != digest(data['proof']):
            raise PermissionError
        if 'write' not in row:
            return dict(id=row['id']), None
        self.cancel()
        secret = token()
        now = time.time()
        session = dict(device=token(), name=row["ua"], mode=mode, write=row['write'], seen=now, end=now+28800,
                       csrf=token(), results={}, channels={}, autoEnter=False)
        if 'slot' in ticket:
            session['slot'] = ticket['slot']
        self.sessions[digest(secret)] = session
        return session, secret

    def decide(self, ident, allow, write=False):
        self.expire()
        if ident not in self.pending:
            raise ValueError
        if allow:
            self.pending = {ident: dict(self.pending[ident], write=write is True)}
        else:
            del self.pending[ident]

    def session(self, mode, secret):
        self.expire()
        session = self.sessions.get(digest(secret))
        if not session or session['mode'] != mode:
            raise PermissionError
        return session
