"""Resolve the desktop route locally. Only official credentials reach DeepSeek."""
import hashlib
from http.client import HTTPSConnection
import json
import os
from pathlib import Path
import re
import time

import yaml

from .agent_quota import BackgroundSnapshot


def load(path):
    if path.is_file():
        return yaml.safe_load(path.read_text(encoding='utf-8-sig'))
    return None


def route(home):
    provider, providers = None, {}
    desktop = home / 'profiles/desktop'
    for filename in ('cordis.yml', 'cordis.patch.yml'):
        for plugin in load(desktop / filename) or []:
            if not isinstance(plugin, dict) or plugin.get('disabled'):
                continue
            config = plugin.get('config') or {}
            if plugin.get('name') == '@deepseek-ai/dsh-agent-default-model':
                provider = config.get('provider', provider)
            if plugin.get('name') == '@deepseek-ai/dsh-llm-pi-ai':
                providers.update(config.get('providers') or {})
    config = providers.get(provider, {})
    if provider and provider not in ('deepseek', 'deepseek-official'):
        return 'custom', None
    endpoint = config.get('baseURL') or os.getenv('DEEPSEEK_BASE_URL')
    if endpoint and endpoint.rstrip('/') not in ('https://api.deepseek.com', 'https://api.deepseek.com/v1'):
        return 'custom', None
    key = config.get('apiKey')
    ref = config.get('apiKeyEnv', 'DEEPSEEK_API_KEY')
    if not key and ref == 'DEEPSEEK_API_KEY':
        key = os.getenv(ref) or (load(home / '.credentials.yaml') or {}).get('refs', {}).get(ref)
    if isinstance(key, str) and re.fullmatch(r'sk-[a-zA-Z0-9_-]+', key):
        return 'official', key
    return ('official' if provider else 'unknown'), None


def balances(key):
    connection = HTTPSConnection('api.deepseek.com', timeout=8)
    try:
        connection.request('GET', '/user/balance', headers={'Authorization': 'Bearer ' + key})
        response = connection.getresponse()
        if response.status != 200:
            raise ValueError('balance unavailable')
        rows = json.loads(response.read(65536))['balance_infos']
        return [{'currency': row['currency'], 'amount': row['total_balance']} for row in rows
                if row.get('currency') in ('CNY', 'USD')
                and re.fullmatch(r'-?\d{1,15}(?:\.\d{1,12})?', row.get('total_balance', ''))]
    finally:
        connection.close()


class DshBalance(BackgroundSnapshot):
    def refresh(self):
        source, key = route(Path.home() / '.dsh')
        if not key:
            self.publish({'route': source})
            return
        identity = hashlib.sha256(key.encode()).hexdigest()
        if (self.result or {}).get('identity') != identity:
            self.publish(dict(route=source, identity=identity))
        if values := balances(key):
            self.publish(dict(route=source, identity=identity, balances=values, updated_at=int(time.time())))
