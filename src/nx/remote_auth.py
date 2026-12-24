"""Guarded by Remote.lock. Device rows, sessions and slot keys can persist."""
from hashlib import sha256
import secrets
import time

from .remote_windows import require

# A phone is paired once. The session outlives restarts; only an explicit
# removal, the absolute deadline or a long absence ends it.
SESSION_TTL = 400 * 86400
SESSION_IDLE = 30 * 86400
COOKIE_MAX_AGE = 400 * 86400
# Everything else a live session carries (channels, results, window choices,
# window labels, window creation times) is transient and must never be
# serialized: it is not JSON data and it must not survive a restart.
PERSISTED = ('device','name','mode','write','seen','end','csrf','autoEnter','windowsStopped')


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


class PairEnded(PermissionError):
    """The ticket or pending confirmation is no longer valid."""


class Auth:
    def __init__(self):
        self.sessions = {}
        self.pending = {}
        self.failures = {}
        self.ticket = None
        self.alert = False
        self.touched = False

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
            if session['end'] <= now or now-session['seen'] >= SESSION_IDLE:
                del self.sessions[key]

    def pair(self, data, mode, origin, ip, ua):
        self.expire()
        ticket = self.ticket
        if not ticket or (mode, origin) != (ticket['mode'], ticket['origin']):
            raise PairEnded
        if set(data) in ({'ticket'}, {'ticket','proof'}):
            if digest(data['ticket']) != ticket['hash']:
                raise PairEnded
            proof = data['proof'] if 'proof' in data else token()
            if 'proof' in data and (not isinstance(proof,str) or len(proof)!=64 or any(c not in '0123456789abcdef' for c in proof)):
                raise PermissionError
            hashed = digest(proof)
            for row in self.pending.values():
                if row['ip']==ip and row['proof']==hashed:
                    return dict(id=row['id'], proof=proof), None
            if any("write" in row for row in self.pending.values()) or len(self.pending)>=6:
                self.alert = True
                raise PermissionError
            ident = secrets.token_hex(4)
            self.alert |= bool(self.pending)
            self.pending[ident] = dict(id=ident, ip=ip, ua=device_name(ua), proof=hashed)
            return dict(id=ident, proof=proof), None
        if set(data) != {'id','proof'}:
            raise PermissionError
        row = self.pending.get(data['id'])
        if not row or row['ip'] != ip or row['proof'] != digest(data['proof']):
            raise PairEnded
        if 'write' not in row:
            return dict(id=row['id']), None
        self.cancel()
        secret = token()
        now = time.time()
        session = dict(device=token(), name=row["ua"], mode=mode, write=row['write'], seen=now,
                       end=now+SESSION_TTL, csrf=token(), results={}, channels={}, autoEnter=False)
        if 'slot' in ticket:
            session['slot'] = ticket['slot']
        self.sessions[digest(secret)] = session
        self.touched = True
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
        now = time.time()
        if now-session['seen'] > 60:
            session['seen'] = now
            self.touched = True
        return session

    def dump(self):
        """Only durable fields; transient window state never reaches disk."""
        rows, slots = [], {}
        for key, session in self.sessions.items():
            row = {name: session[name] for name in PERSISTED if name in session}
            row['key'] = key.hex()
            slot = session.get('slot')
            row['slot'] = slot.name if slot else ''
            rows.append(row)
            if slot:
                slots[slot.name] = slot.dump()
        return dict(version=1, sessions=rows, slots=slots)

    def restore(self, rows, slots):
        """Reattach persisted sessions; malformed rows are dropped silently."""
        now = time.time()
        for row in rows:
            try:
                row = dict(row)
                key = bytes.fromhex(row.pop('key'))
                require(len(key)==32 and row['mode'] in ('wifi','tailscale','relay'))
                require(isinstance(row['csrf'],str) and row['csrf'])
                require(float(row['end'])>now and now-float(row['seen'])<SESSION_IDLE)
                slot = slots.get(row.pop('slot')) if row.get('slot') else None
                if row['mode']=='relay':
                    require(slot is not None)
                    row['slot'] = slot
                else:
                    row.pop('slot',None)
                row['channels'], row['results'] = {}, {}
                row['write'] = row.get('write') is True
                row['autoEnter'] = row.get('autoEnter') is True
                self.sessions[key] = row
            except Exception:
                continue
        return len(self.sessions)
