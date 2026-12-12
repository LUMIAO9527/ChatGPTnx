"""Read Antigravity quota in the background without blocking the panel."""
from datetime import datetime
import hashlib
import json
import logging
from pathlib import Path
import re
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


def accounts_from_orca(output):
    accounts = {}
    inside = False
    for line in output.splitlines():
        if line.startswith('Managed '):
            inside = line.startswith('Managed Antigravity accounts')
        elif inside:
            match = re.fullmatch(r'\s*([\w-]+)\s+([^\s@]+)@([^\s@]+)(\s+\(active\))?\s*', line)
            if match:
                uid, user, domain, active = match.groups()
                key = 'antigravity:' + hashlib.sha256(uid.encode()).hexdigest()
                accounts[key] = dict(id=key, name=f'{user[:3]}***{user[-2:]}@{domain}', active=bool(active))
    return list(accounts.values())


def discover():
    exe = executable('orca')
    if not exe:
        return []
    output = run_cli(exe, 'account', 'list', timeout=5).decode('utf-8')
    accounts = accounts_from_orca(output)
    count = re.search(r'Managed Antigravity accounts \((\d+)\)', output)
    if count and len(accounts) != int(count[1]):
        raise ValueError('account format')
    return accounts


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
    def refresh(self):
        previous = self.result or {}
        snapshots = previous.get('snapshots', {})
        try:
            accounts = discover()
        except (OSError, subprocess.SubprocessError, ValueError) as exc:
            self.log.warning('orca account list: %s', type(exc).__name__)
            if previous.get('accounts'):
                return
            accounts = []
        if accounts:
            self.publish(dict(accounts=accounts, snapshots=snapshots))
            active = [a['id'] for a in accounts if a['active']]
            if len(active) != 1:
                self.log.warning('orca: no unique active account')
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
            latest = discover()
            if [a['id'] for a in latest if a['active']] != active:
                self.log.warning('agy: active account changed')
                return
            self.publish(dict(accounts=latest, snapshots={**snapshots, active[0]: quota}))
        else:
            self.publish({**quota, 'snapshots': snapshots})
