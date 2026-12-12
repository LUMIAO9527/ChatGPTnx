"""Read Antigravity quota in the background without blocking the panel."""
from datetime import datetime
import json
import os
import shutil
import subprocess
from threading import Lock, Thread
import time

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


class AgentQuota:
    def __init__(self, ttl=60):
        self.ttl = ttl
        self.lock = Lock()
        self.pending = False
        self.checked = float('-inf')
        self.result = None

    def read(self, force=False):
        with self.lock:
            if not self.pending and (force or time.monotonic() - self.checked >= self.ttl):
                self.pending = True
                Thread(target=self._update, daemon=True).start()
            return self.result

    def _update(self):
        groups = []
        try:
            if exe := shutil.which('agy'):
                response = subprocess.run(
                    [exe, 'usage', '--json'], capture_output=True, timeout=9, check=True,
                    creationflags=subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0,
                )
                groups = parse_quota(json.loads(response.stdout))
        except (OSError, subprocess.SubprocessError, ValueError, TypeError, KeyError, AttributeError):
            pass
        finally:
            with self.lock:
                if groups:
                    self.result = {'groups': groups, 'updated_at': int(time.time())}
                self.checked = time.monotonic()
                self.pending = False
