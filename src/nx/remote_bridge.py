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
# Any address-shaped token in a label is masked before it leaves the process:
# aliases are free text, so they can carry the account's own mailbox. The local
# part accepts every RFC-legal character (including '/', '+', '=' and quotes),
# so an address is never skipped just for its spelling.
ADDRESS = re.compile(r'[^\s@]{1,64}@[^\s@,;:<>()\[\]{}"]{1,255}')
RESUME_STATES = {'switching': '正在切号', 'resuming': '正在接续', 'waiting_account': '等待账号',
                 'failed': '接续失败', 'done': '接续完成', 'cancelled': '已取消'}
PLAN_LABELS = {'plus': 'Plus', 'pro': 'Pro', 'prolite': 'Pro', 'free': 'Free', 'go': 'Go',
               'team': 'Team', 'business': 'Business', 'enterprise': 'Enterprise', 'edu': 'Edu'}


def account_id(email):
    """Stable, non-reversible per-account id; not a credential of any kind."""
    return hashlib.sha256(('nx-mobile\0' + str(email)).encode('utf-8')).hexdigest()[:16]


def masked_name(email):
    address = str(email or '')
    local, _, domain = address.partition('@')
    visible = next((character for character in local if character.isalnum()), '*')
    return f'{visible}***@{domain}' if domain else f'{visible}***'


def redact(text):
    """Mask every address-shaped token, whatever string it arrived in."""
    return ADDRESS.sub(lambda match: masked_name(match.group(0)), str(text or ''))


def display_name(alias, email):
    """Aliases are free text: an alias holding a mailbox is still a mailbox."""
    label = redact(str(alias or '').strip())
    return label or masked_name(email)


def plan_label(plan):
    return PLAN_LABELS.get(plan) or ('其他' if isinstance(plan, str) and plan != 'unknown' else '待查询')


def percent(value):
    """One decimal place, bounded to 0-100; unknown is None, never 0."""
    if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value):
        return None
    return round(min(100.0, max(0.0, float(value))), 1)


def count(value):
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        return 0
    return value


def resume_activity(summary):
    """A whitelist of the continuation summary, never the internal record.

    ``ResumeCoordinator.summary()`` builds ids such as 'waiting:<address>' and
    the raw session id; neither may reach the phone.
    """
    if not isinstance(summary, dict):
        return None
    state = str(summary.get('phase') or '')
    if state not in RESUME_STATES:
        return None
    return {'state': state, 'label': RESUME_STATES[state],
            'done': count(summary.get('done')), 'failed': count(summary.get('failed')),
            'attention': count(summary.get('attention')), 'total': count(summary.get('total'))}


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
        return {'id': account_id(email), 'name': display_name(alias, email),
                'plan': plan_label(item.get('plan') if isinstance(item, dict) else None),
                'current': email == current,
                'windows': windows(item, now)}

    def _listening(self):
        """Whether the desktop currently listens on a LAN address."""
        remote = getattr(self.service, 'remote', None)
        if remote is None or not hasattr(remote, 'wifi_listening'):
            return False
        try:
            return bool(remote.wifi_listening())
        except (OSError, ValueError, AttributeError, TypeError):
            return False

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
        return {'ok': True, 'readAt': int(now),
                'currentId': account_id(current) if current else '',
                'accounts': accounts,
                'current': next((row for row in accounts if row['current']), None),
                'switching': {'active': switching, 'phase': redact(operation.get('phase') or ''),
                              'target': target} if switching else {'active': False, 'phase': '', 'target': None},
                'wifiListening': self._listening(),
                'resume': {'enabled': settings.get('task_continuation') is True,
                           'autoRelay': settings.get('auto_relay') is True,
                           'activity': resume_activity(self._resume_activity())}}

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
        return redact(text)
