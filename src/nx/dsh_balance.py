"""Resolve the desktop route locally. Only official credentials reach DeepSeek."""
from decimal import Decimal
import hashlib
from http.client import HTTPSConnection
import json
import os
from pathlib import Path
import re
from threading import Lock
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
    if provider == 'tsinghua':
        return 'tsinghua', None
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


def grant(home):
    records = (load(home / '.credentials.yaml') or {}).get('records', {})
    entry = records.get('deepseek-account-platform/default')
    if entry is None:
        return None
    data = entry['payload']
    if (entry['kind'] != 'grant' or data['version'] != 1 or
            data['issuer'].rstrip('/') != 'https://platform.deepseek.com' or
            not isinstance(data['token'], str) or not data['token']):
        raise ValueError('invalid grant')
    return data['token']


def wallets(token):
    conn = HTTPSConnection('platform.deepseek.com', timeout=8)
    try:
        conn.request('GET', '/api/v0/users/get_user_summary', headers={'x-dsh-auth-token': token})
        response = conn.getresponse()
        if response.status == 401:
            raise PermissionError
        payload = json.loads(response.read(65536))
        if payload['code'] == 40003:
            raise PermissionError
        if response.status != 200 or payload['code'] != 0 or payload['data']['biz_code'] != 0:
            raise ValueError
        data = payload['data']['biz_data']
        result = []
        for kind in ('normal', 'bonus'):
            rows = data[kind + '_wallets']
            if not isinstance(rows, list):
                raise ValueError
            for row in rows:
                value = Decimal(row['balance'])
                if (row['currency'] not in ('CNY', 'USD') or not value.is_finite()
                        or abs(value.adjusted()) > 40 or len(value.as_tuple().digits) > 40):
                    raise ValueError
                result.append(dict(kind=kind, currency=row['currency'], amount=format(value.normalize(), 'f')))
        if not result:
            raise ValueError
        return result
    finally:
        conn.close()


def digest(value):
    return hashlib.sha256(value.encode()).hexdigest() if value else None


class DshBalance(BackgroundSnapshot):
    def __init__(self, *args, home=None, **kwargs):
        super().__init__(*args, **kwargs)
        self.home = home
        self.state_lock = Lock()

    def state(self):
        home = self.home or Path.home() / '.dsh'
        try:
            source, key = route(home)
        except Exception:
            source, key = 'unknown', None
        try:
            token = grant(home)
            status = 'pending' if token else 'signed-out'
        except Exception:
            token, status = None, 'failed'
        state = dict(route=source, wallet_status=status)
        previous = self.result or {}
        for value, field, fields in (
            (token, 'wallet_id', ('wallets', 'wallet_at', 'wallet_status')),
            (key, 'identity', ('balances', 'updated_at')),
        ):
            if value:
                state[field] = digest(value)
                if state[field] == previous.get(field):
                    state.update({k: previous[k] for k in fields if k in previous})
        return state, token, key

    def read(self, force=False):
        # Keep the local identity check and cache write together. Never hold
        # this lock during a network request.
        with self.state_lock:
            state, *_ = self.state()
            if state != self.result:
                self.publish(state)
                force = True
        return super().read(force)

    def refresh(self):
        with self.state_lock:
            state, token, key = self.state()
            self.publish(state)
        if token:
            try:
                update = dict(wallets=wallets(token), wallet_at=int(time.time()), wallet_status='ready')
            except PermissionError:
                update = dict(wallet_status='signed-out', wallets=[], wallet_at=None)
            except Exception:
                update = dict(wallet_status='failed')
            with self.state_lock:
                state, current, key = self.state()
                self.publish({**state, **update} if token == current else state)
        if key:
            values = balances(key)
            with self.state_lock:
                state, _, current = self.state()
                if current == key and values:
                    state.update(balances=values, updated_at=int(time.time()))
                self.publish(state)
