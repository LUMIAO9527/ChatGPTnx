"""Coding Plan limits. Only an explicitly bound subscription key may go online."""
from datetime import datetime, timezone
from http.client import HTTPSConnection
import json
import os
import time

from .agent_quota import BackgroundSnapshot
from .dsh_balance import digest
from .local_agents import stamp


def parse_limits(payload):
    if not isinstance(payload, dict) or payload.get('success') is False:
        return []
    data = payload.get('data', payload)
    if not isinstance(data, dict) or not isinstance(data.get('limits'), list):
        return []
    windows = {}
    for item in data.get('limits', []):
        if not isinstance(item, dict):
            continue
        kind, unit, n = (item.get(k) for k in ('type', 'unit', 'number'))
        key = None
        if kind == 'TOKENS_LIMIT':
            key = 'weekly' if unit == 6 else '5h' if (unit, n) == (3, 5) else None
        elif kind == 'TIME_LIMIT' and (unit, n) == (5, 1):
            key = 'mcp'
        used = item.get('percentage')
        if key and type(used) in (int, float) and 0 <= used <= 100:
            reset = stamp(item.get('nextResetTime'))
            windows[key] = dict(window=key, remaining_fraction=(100 - used) / 100,
                                reset_time=datetime.fromtimestamp(reset, timezone.utc).isoformat() if reset else None)
    return [windows[k] for k in ('5h', 'weekly', 'mcp') if k in windows]


def query(host, key):
    conn = HTTPSConnection(host, timeout=8)
    try:
        conn.request('GET', '/api/monitor/usage/quota/limit', headers={'Authorization': key})
        response = conn.getresponse()
        if response.status != 200:
            raise ValueError
        return json.loads(response.read(65536))
    finally:
        conn.close()


def binding():
    host = {'zai': 'api.z.ai', 'bigmodel': 'open.bigmodel.cn'}.get(os.getenv('NX_ZCODE_PLAN_PROVIDER'))
    key = os.getenv('NX_ZCODE_PLAN_KEY') if host else None
    return host, key, digest(host + key) if key else None


class ZcodeQuota(BackgroundSnapshot):
    def __init__(self, cache, **kwargs):
        super().__init__(**kwargs)
        self.cache = cache

    def read(self, force=False):
        identity = binding()[2]
        if self.result and self.result.get('identity') != identity:
            self.publish({})
            force = True
        result = super().read(force)
        if result and result.get('identity') == identity:
            return result.get('quota')

    def refresh(self):
        host, key, identity = binding()
        try:
            if key:
                payload = query(host, key)
                updated = int(time.time())
            elif self.cache.is_file():
                payload = json.loads(self.cache.read_text(encoding='utf-8-sig'))
                updated = stamp(payload.get('updatedAt'))
                payload = payload.get('quota', payload)
            else:
                self.publish({})
                return
            windows = parse_limits(payload)
            if key and not windows:
                raise ValueError('no quota windows')
        except Exception:
            previous = self.result or {}
            if previous.get('identity') == identity and previous.get('quota'):
                self.publish(dict(identity=identity, quota=dict(previous['quota'], stale=True)))
            raise
        if binding()[2] != identity:
            return
        if windows:
            quota = dict(groups=[dict(name='', buckets=windows)], updated_at=updated, stale=not key)
            self.publish(dict(identity=identity, quota=quota))
        elif self.result:
            self.publish({})
