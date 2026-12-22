"""Read Antigravity quota in the background without blocking the panel."""
from datetime import datetime, timezone
import hashlib
import json
import logging
from pathlib import Path
import os
import shutil
import subprocess
from threading import Lock, Thread
import time

from .storage import atomic_bytes, read_json

GROUP_NAMES = {'Gemini Models': 'Gemini', 'Claude and GPT models': 'Claude & GPT'}


def parse_quota(payload):
    if payload.get('status') != 'SUCCESS':
        return []
    groups = {}
    for group in payload['command']['data']['groups']:
        name = GROUP_NAMES.get(group.get('name'))
        if name is None:
            continue
        windows = {}
        for bucket in group.get('buckets', []):
            window, fraction = bucket.get('window'), bucket.get('remaining_fraction')
            if window not in ('5h', 'weekly') or type(fraction) not in (int, float) or not 0 <= fraction <= 1:
                continue
            reset = bucket.get('reset_time')
            try:
                reset = datetime.fromisoformat(reset).isoformat() if isinstance(reset, str) else None
            except ValueError:
                reset = None
            windows[window] = {'window': window, 'remaining_fraction': fraction, 'reset_time': reset}
        if windows:
            groups[name] = {'name': name, 'buckets': [windows[w] for w in ('5h', 'weekly') if w in windows]}
    return list(groups.values())


def executable(name):
    if found := shutil.which(name):
        return found
    home = Path.home()
    local = Path(os.getenv('LOCALAPPDATA') or home / 'AppData/Local')
    roaming = Path(os.getenv('APPDATA') or home / 'AppData/Roaming')
    folders = {
        'agy': (local / 'agy/bin', local / 'Programs/Antigravity/bin', home / '.local/bin',
                home / '.antigravity/bin', roaming / 'npm'),
        'orca': (local / 'Programs/orca/resources/bin', roaming / 'npm'),
    }
    for directory in folders[name]:
        for suffix in ('.exe', '.cmd', ''):
            candidate = directory / (name + suffix)
            if candidate.is_file():
                return str(candidate)
    return None


def run_cli(exe, *args, timeout):
    return subprocess.run(
        [exe, *args], capture_output=True, stdin=subprocess.DEVNULL, timeout=timeout, check=True,
        creationflags=subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0,
    ).stdout


def account_key(identity):
    return 'antigravity:' + hashlib.sha256(identity.encode()).hexdigest()


def accounts_from_orca(provider):
    active = provider.get('activeAccountId')
    entries = provider['accounts']
    subjects = {}
    for entry in entries:
        if subject := entry.get('subject'):
            subjects.setdefault((entry.get('email') or '').strip().casefold(), set()).add(subject)
    accounts, aliases = {}, {}
    for entry in entries:
        uid = entry['id']
        email = (entry.get('email') or '').strip().casefold()
        user, separator, domain = email.partition('@')
        if not uid or not separator or not user or not domain or '@' in domain:
            raise ValueError('Invalid Antigravity account')
        known_subjects = subjects.get(email, ())
        subject = entry.get('subject') or (next(iter(known_subjects)) if len(known_subjects) == 1 else None)
        key = account_key('subject:' + subject if subject else 'email:' + email)
        aliases[uid] = key
        previous = accounts.get(key)
        if previous is None or uid == active:
            accounts[key] = dict(id=key, name=f'{user[:3]}***{user[-2:]}@{domain}', active=uid == active)
    return list(accounts.values()), aliases


def cached_orca_quota(reading):
    if not reading or reading.get('status') != 'ok':
        return None
    updated = reading.get('updatedAt')
    if type(updated) is not int or updated <= 0:
        return None
    groups = {}
    for bucket in reading.get('buckets') or []:
        group = bucket.get('group')
        window = {300: '5h', 10080: 'weekly'}.get(bucket.get('windowMinutes'))
        used = bucket.get('usedPercent')
        if group not in GROUP_NAMES or not window or type(used) not in (int, float) or not 0 <= used <= 100:
            continue
        reset = bucket.get('resetsAt')
        try:
            reset = datetime.fromtimestamp(reset / 1000, timezone.utc).isoformat() if reset else None
        except (OSError, OverflowError, TypeError, ValueError):
            reset = None
        groups.setdefault(group, []).append(dict(window=window, remaining_fraction=(100 - used) / 100, reset_time=reset))
    parsed = parse_quota(dict(status='SUCCESS', command=dict(data=dict(
        groups=[dict(name=name, buckets=buckets) for name, buckets in groups.items()]))))
    return dict(groups=parsed, updated_at=updated // 1000, stale=True) if parsed else None


def discover():
    exe = executable('orca')
    if not exe:
        raise OSError('Orca executable missing')
    result = json.loads(run_cli(exe, 'account', 'list', '--json', timeout=5))
    if result.get('ok') is not True:
        raise ValueError('Orca account list failed')
    result = result['result']
    accounts, aliases = accounts_from_orca(result['antigravity'])
    limits = result.get('rateLimits') or {}
    readings = {}
    for item in limits.get('antigravityAccounts') or []:
        if (key := aliases.get(item.get('accountId'))) and (quota := cached_orca_quota(item.get('rateLimits'))):
            if quota['updated_at'] >= readings.get(key, {}).get('updated_at', 0):
                readings[key] = quota
    local_target = (limits.get('antigravityTarget') or {}).get('runtime', 'host') == 'host'
    return accounts, aliases, readings, local_target


class BackgroundSnapshot:
    def __init__(self, ttl=60, *, path=None, log=None):
        self.ttl = ttl
        self.path = path
        self.log = log or logging.getLogger(__name__)
        self.lock = Lock()
        self.pending = False
        self.checked = float('-inf')
        saved = read_json(path) if path else None
        self.result = saved if isinstance(saved, dict) else None

    def read(self, force=False):
        with self.lock:
            if not self.pending and (force or time.monotonic() - self.checked >= self.ttl):
                self.pending = True
                Thread(target=self._update, daemon=True).start()
            return self.result

    def publish(self, result):
        if self.result == result:
            return
        with self.lock:
            self.result = result
        if self.path:
            atomic_bytes(self.path, json.dumps(result, allow_nan=False).encode())

    def _update(self):
        try:
            self.refresh()
        except Exception as exc:
            # Never log process output, arguments, credentials or YAML excerpts.
            self.log.warning('%s refresh failed: %s', type(self).__name__, type(exc).__name__)
        finally:
            with self.lock:
                self.checked = time.monotonic()
                self.pending = False


class AgentQuota(BackgroundSnapshot):
    def read(self, force=False):
        saved = super().read(force)
        # Legacy rosters may contain obsolete Orca IDs. Reconcile with the
        # authoritative roster before displaying those account rows.
        return None if saved and saved.get('accounts') and saved.get('version') != 2 else saved

    def refresh(self):
        previous = self.result or {}
        try:
            accounts, aliases, readings, local_target = discover()
        except (OSError, subprocess.SubprocessError, KeyError, TypeError, ValueError) as exc:
            self.log.warning('orca account list: %s', type(exc).__name__)
            if previous.get('accounts'):
                return
            accounts = []
            local_target = True
        snapshots = {}
        if accounts:
            previous_snapshots = previous.get('snapshots', {})
            snapshots = dict(readings)
            for old_key, new_key in [(account_key(uid), key) for uid, key in aliases.items()] + [
                (a['id'], a['id']) for a in accounts
            ]:
                cached = previous_snapshots.get(old_key)
                if cached and cached['updated_at'] >= snapshots.get(new_key, {}).get('updated_at', 0):
                    snapshots[new_key] = cached
            self.publish(dict(version=2, accounts=accounts, snapshots=snapshots))
            active = [a['id'] for a in accounts if a['active']]
            if len(active) != 1 or not local_target:
                return
        elif previous.get('accounts'):
            self.publish(dict(version=2, accounts=[], snapshots={}))
        if not local_target:
            return
        exe = executable('agy')
        if not exe:
            self.log.warning('agy: executable missing')
            return
        try:
            groups = parse_quota(json.loads(run_cli(exe, 'usage', '--json', timeout=18)))
        except subprocess.TimeoutExpired:
            self.log.warning('agy usage: timeout after 18s')
            return
        except subprocess.CalledProcessError as exc:
            self.log.warning('agy usage: exit %d', exc.returncode)
            return
        if not groups:
            self.log.warning('agy: no matching quota windows')
            return
        quota = dict(groups=groups, updated_at=int(time.time()))
        if accounts:
            latest, _, _, still_local = discover()
            if not still_local or latest != accounts:
                self.log.warning('agy: active account changed')
                return
            self.publish(dict(version=2, accounts=accounts, snapshots={**snapshots, active[0]: quota}))
        else:
            self.publish({**quota, 'snapshots': snapshots})
