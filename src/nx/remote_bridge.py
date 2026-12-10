"""The paired phone's window onto ChatGPTnx: quota, switching and continuation.

Every payload here is built from an explicit whitelist. Account passwords, 2FA
seeds, live authenticator codes, access tokens and full addresses never cross
this boundary: phones receive a stable opaque account id, a display name and
quota numbers only. Account switching reuses the desktop's single safe gate, so
a phone can never start a switch the desktop itself would refuse.
"""
from __future__ import annotations

import copy
import hashlib
import math
import re
import time

ACCOUNT_ID = re.compile(r'[0-9a-f]{16}')
PLAN_LABELS = {'plus': 'Plus', 'pro': 'Pro', 'prolite': 'Pro', 'free': 'Free', 'go': 'Go',
               'team': 'Team', 'business': 'Business', 'enterprise': 'Enterprise', 'edu': 'Edu'}


def account_id(email):
    """Stable, non-reversible per-account id; not a credential of any kind."""
    return hashlib.sha256(('nx-mobile\0' + str(email)).encode('utf-8')).hexdigest()[:16]


def masked_name(email):
    address = str(email or '')
    local, _, domain = address.partition('@')
    visible = local[:1] or '*'
    return f'{visible}***@{domain}' if domain else f'{visible}***'


def plan_label(plan):
    return PLAN_LABELS.get(plan) or ('其他' if isinstance(plan, str) and plan != 'unknown' else '待查询')


def percent(value):
    """One decimal place, bounded to 0-100; unknown is None, never 0."""
    if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value):
        return None
    return round(min(100.0, max(0.0, float(value))), 1)


def windows(account, now):
    rows = []
    for window in (account.get('windows') or []) if isinstance(account, dict) else []:
        if not isinstance(window, dict):
            continue
        used, resets = percent(window.get('used')), window.get('resets_at')
        if used is None or isinstance(resets, bool) or not isinstance(resets, (int, float)):
            continue
        if not math.isfinite(resets) or not 0 < resets < 253402300800:
            continue
        rows.append({'label': str(window.get('label') or ''),
                     'durationMins': int(window.get('duration_mins') or 0),
                     'remaining': round(100.0 - used, 1), 'used': used,
                     'resetsAt': int(resets), 'resetIn': max(0, int(resets - now))})
    return rows


class MobileBridge:
    """Adapter over Service for the three paired-phone endpoints."""

    def __init__(self, service):
        self.service = service

    # ---- reading -------------------------------------------------------
    def _cache(self):
        cache = self.service.state.get('cache') or {}
        rows = cache.get('accounts') if isinstance(cache, dict) else None
        return [row for row in rows or [] if isinstance(row, dict) and row.get('email')]

    def _operation(self):
        with self.service.lock:
            return copy.deepcopy(self.service.operation)

    def _resume_activity(self):
        try:
            return self.service.resumer.summary()
        except (OSError, ValueError, KeyError, TypeError):
            return None

    def _identity(self, email, alias, current, item, now):
        return {'id': account_id(email), 'name': alias or masked_name(email),
                'plan': plan_label(item.get('plan') if isinstance(item, dict) else None),
                'current': email == current,
                'windows': windows(item, now)}

    def status(self):
        now = time.time()
        current = self.service.accounts.current()
        meta = self.service.state.get('account_meta') or {}
        cache = {row['email']: row for row in self._cache()}
        order = list(self.service.accounts.all())
        accounts = [self._identity(email, (meta.get(email) or {}).get('alias') or '',
                                   current, cache.get(email) or {}, now) for email in order]
        operation = self._operation()
        switching = bool(operation and operation.get('kind') == 'switch')
        target = None
        if switching and operation.get('target'):
            wanted = account_id(operation['target'])
            target = next((row['name'] for row in accounts if row['id'] == wanted), None) \
                or masked_name(operation['target'])
        settings = self.service.state.get('settings') or {}
        summary = self._resume_activity()
        return {'ok': True, 'readAt': int(now),
                'currentId': account_id(current) if current else '',
                'accounts': accounts,
                'current': next((row for row in accounts if row['current']), None),
                'switching': {'active': switching, 'phase': str(operation.get('phase') or ''),
                              'target': target} if switching else {'active': False, 'phase': '', 'target': None},
                'resume': {'enabled': settings.get('task_continuation') is True,
                           'autoRelay': settings.get('auto_relay') is True,
                           'activity': summary if isinstance(summary, dict) else None}}

    # ---- writing -------------------------------------------------------
    def _target(self, payload):
        wanted = payload.get('id')
        if not isinstance(wanted, str) or not ACCOUNT_ID.fullmatch(wanted):
            return None
        return next((email for email in self.service.accounts.all()
                     if account_id(email) == wanted), None)

    def switch(self, payload):
        if not isinstance(payload, dict):
            raise ValueError('invalid_payload')
        email = self._target(payload)
        if email is None:
            return {'ok': False, 'error': '账号不存在，请刷新列表'}
        result = self.service.switch(email)
        if not isinstance(result, dict):
            result = {}
        if result.get('ok') is False:
            return {'ok': True, 'accepted': False, 'reason': 'refused',
                    'error': self.scrub(result.get('error') or '切换未完成，请重试'),
                    'switching': self.status()['switching']}
        return {'ok': True, 'accepted': result.get('accepted') is not False,
                'alreadyCurrent': result.get('already_current') is True,
                'target': masked_name(email), 'switching': self.status()['switching']}

    def resume(self, payload):
        if not isinstance(payload, dict) or type(payload.get('enabled')) is not bool:
            return {'ok': False, 'error': '续跑状态格式不合法'}
        result = self.service.set_preferences({'task_continuation': payload['enabled']})
        if not isinstance(result, dict) or result.get('ok') is not True:
            return {'ok': False, 'error': '续跑状态未保存，请重试'}
        return {'ok': True, 'enabled': payload['enabled']}

    def scrub(self, message):
        """Never let an address reach the phone through an error sentence."""
        text = str(message or '')
        for email in self.service.accounts.all():
            if email and email in text:
                text = text.replace(email, masked_name(email))
        return text