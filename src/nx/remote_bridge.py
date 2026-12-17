"""The paired phone's window onto ChatGPTnx: quota, switching and continuation.

Every payload here is built from an explicit whitelist. Account passwords, 2FA
seeds, live authenticator codes, access tokens and full addresses never cross
this boundary: phones receive a stable opaque account id, a display name and
quota numbers only. Account switching reuses the desktop's single safe gate, so
a phone can never start a switch the desktop itself would refuse.
"""
from __future__ import annotations

import copy
import hmac
import secrets
import threading
import json
import math
import re
import time

from .quota_policy import fresh_windows, number

_DEFAULT_KEY = secrets.token_bytes(32)
ACCOUNT_ID = re.compile(r'[0-9a-f]{16}')
# Any address-shaped token in a label is masked before it leaves the process:
# aliases are free text, so they can carry the account's own mailbox. The local
# part accepts every RFC-legal character (including '/', '+', '=' and quotes),
# so an address is never skipped just for its spelling.
ADDRESS = re.compile(r'[^\s@]{1,64}@[^\s@,;:<>()\[\]{}"]{1,255}')
RESUME_STATES = {'queued': '排队中', 'resuming': '正在接续', 'waiting_account': '等待账号',
                 'failed': '接续失败', 'done': '接续完成'}
PLAN_LABELS = {'plus': 'Plus', 'pro': 'Pro', 'prolite': 'Pro', 'free': 'Free', 'go': 'Go',
               'team': 'Team', 'business': 'Business', 'enterprise': 'Enterprise', 'edu': 'Edu'}


def account_id(email, key=_DEFAULT_KEY):
    """Stable, non-reversible per-account id; not a credential of any kind."""
    return hmac.digest(key, str(email).encode(), 'sha256').hex()[:16]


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
    if any(mark in label for mark in ('\\','://','Bearer ','sk-')) or len(label)>48:
        return masked_name(email)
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
    counts = {k: count(summary.get(k)) for k in ('done','failed','blocked','waiting')}
    if sum(counts.values()) != summary.get('total') or state not in ('done','failed','resuming','queued','waiting_account'):
        return None
    stamp = summary.get('updated_at')
    return dict(counts, total=sum(counts.values()), phase=state,
                label='需处理' if counts['blocked'] and not counts['failed'] and not counts['waiting'] else RESUME_STATES[state],
                updatedAt=int(stamp) if isinstance(stamp,(int,float)) else 0)


def windows(account, now):
    rows = []
    for window in (account.get('windows') or []) if isinstance(account, dict) else []:
        if not isinstance(window, dict):
            continue
        used, resets = percent(window.get('used')), window.get('resets_at')
        if used is None or isinstance(resets, bool) or not isinstance(resets, (int, float)):
            continue
        if not math.isfinite(resets) or not now < resets < 253402300800:
            continue
        rows.append({'label': {300:'5h',10080:'周'}.get(window.get('duration_mins'),'额度'),
                     'durationMins': int(window.get('duration_mins') or 0),
                     'remaining': round(100.0 - used, 1), 'used': used,
                     'resetsAt': int(resets), 'resetIn': max(0, int(resets - now))})
    return rows


class MobileBridge:
    """Adapter over Service for the three paired-phone endpoints."""

    def __init__(self, service):
        self.service = service
        self.lock = threading.RLock()
        self.key = _DEFAULT_KEY
        self.current = None
        self.seen_switch = None
        self.previous = None
        self.revision = 0

    def opaque(self, email):
        return account_id(email, self.key) if email else ''

    # ---- reading -------------------------------------------------------
    def _cache(self):
        cache = self.service.state.get('cache') or {}
        rows = cache.get('accounts') if isinstance(cache, dict) else None
        return [row for row in rows or [] if isinstance(row, dict) and row.get('email')]

    def _operation(self):
        with self.service.lock:
            return copy.deepcopy(self.service.operation)

    def _identity(self, email, alias, current, item, now):
        return {'id': self.opaque(email), 'name': display_name(alias, email),
                'plan': plan_label(item.get('plan') if isinstance(item, dict) else None),
                'current': email == current,
                'windows': windows(item, now) if fresh_windows(item, now) else [],
                'available': fresh_windows(item, now),
                'updatedAt': int(item['fetched_at']) if number(item.get('fetched_at')) else 0}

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
        with self.lock:
            data = self._snapshot()
            fingerprint = json.dumps(data, sort_keys=True, default=str)
            fingerprint = re.sub(r'"(readAt|resetIn)": [0-9]+', '', fingerprint)
            if self.previous != fingerprint:
                self.previous = fingerprint
                self.revision += 1
            return dict(data, revision=self.revision)

    def _usage(self):
        # Published snapshots are replaced atomically. read() would schedule a scan.
        cache = getattr(getattr(self.service, 'multi_agent_usage', None), 'reports', None)
        try:
            report = (getattr(cache, 'result', None) or {}).get('7') or {}
            rows = {r['platform']: r for r in report.get('rows', [])}
            rows['codex'] = report.get('stats', {}).get('codex', {})
            today = time.strftime('%Y-%m-%d')
            totals = {}
            daily = 0
            for key in ('codex', 'claude', 'dsh', 'antigravity', 'zcode', 'opencode', 'copilot', 'gemini'):
                row = rows.get(key, {})
                if not re.fullmatch(r'[0-9]{1,20}', str(row.get('tokens'))):
                    continue
                totals[key] = int(row['tokens'])
                daily += sum(int(d['tokens']) for d in row.get('daily', []) if d['date'] == today)
            if not totals:
                return None
            costs = []
            for c in report.get('costs', []):
                low, high = c.get('amount_min'), c.get('amount_max')
                if c.get('currency') in ('USD', 'CNY') and all(
                        re.fullmatch(r'[0-9]{1,16}\.[0-9]{2}', str(x)) for x in (low, high)):
                    costs.append({'currency': c['currency'], 'min': low, 'max': high,
                                  'partial': c.get('pricing_status') == 'partial'})
            top = sorted(totals, key=totals.get, reverse=True)[:3]
            return {'today': daily, 'week': sum(totals.values()), 'costs': costs,
                    'agents': {key: totals[key] for key in top}}
        except (AttributeError, KeyError, TypeError, ValueError, OverflowError):
            return None

    def _snapshot(self):
        now = time.time()
        current = self.service.accounts.current()
        meta = self.service.state.get('account_meta') or {}
        cache = {row['email']: row for row in self._cache()}
        order = list(self.service.accounts.all())
        for email in order:
            cache.setdefault(email, {'email': email, 'ok': False, 'windows': []})
        accounts = [self._identity(email, (meta.get(email) or {}).get('alias') or '',
                                   current, cache.get(email) or {}, now) for email in order]
        operation = self._operation()
        switching = bool(operation and operation.get('kind') == 'switch')
        target = None
        if switching and operation.get('target'):
            wanted = self.opaque(operation['target'])
            target = next((row['name'] for row in accounts if row['id'] == wanted), None) \
                or masked_name(operation['target'])
        settings = self.service.state.get('settings') or {}
        from .core import relay_choices
        picked = self.service.state.get('relay_pick')
        settings = dict(settings, relay_pick=picked if picked in order and picked!=current else None)
        recommended, automatic = relay_choices([cache[e] for e in order], current, settings,
                                                getattr(self.service, 'model_relay', None))
        failed = False
        try:
            groups = [resume_activity(g) for g in self.service.resumer.groups(False)]
        except Exception:
            groups, failed = [], True
        last = next((r for r in reversed(getattr(self.service,'recent_results',())) if r.get('kind')=='switch'), {})
        # A switch can finish between two polls. Only accept its actual destination
        # once, and continue to revoke on an unrelated identity replacement.
        current_id = self.opaque(current) if current else ''
        completed = last.get('id') != self.seen_switch and last.get('ok')
        # The credential read may have preceded completion during this poll.
        # Do not consume that completion until its destination is observable.
        if self.current is None or current == last.get('target') or self.current != current_id:
            self.seen_switch = last.get('id')
        expected = operation if switching else (last if completed else {})
        if self.current is not None and self.current != current_id:
            known = (expected.get('target') == current and
                     self.opaque(expected.get('previous')) == self.current)
            if not known:
                remote = self.service.remote
                with remote.lock:
                    remote.stop_window()
        self.current = current_id
        return {'ok': True, 'readAt': int(now), 'usage': self._usage(),
                'lastSwitch': {'ok':last.get('ok') is True and current == last.get('target'),
                               'target':self.opaque(last.get('target')), 'at':int(last.get('finished_at',0))} if last else None,
                'quotaUpdatedAt': max((a['updatedAt'] for a in accounts),default=0),
                'nextId': self.opaque((recommended or {}).get('email')),
                'autoNextId': self.opaque(automatic[0]) if automatic and current not in (settings.get('auto_relay_excluded') or []) else '',
                'currentId': current_id,
                'accounts': accounts,
                'current': next((row for row in accounts if row['current']), None),
                'switching': {'active': switching, 'phase': '正在切号',
                              'target': target} if switching else {'active': False, 'phase': '', 'target': None},
                'wifiListening': self._listening(),
                'resume': {'enabled': settings.get('task_continuation') is True,
                           'autoRelay': settings.get('auto_relay') is True,
                           'latest': groups[0] if groups else None, 'unavailable': failed,
                           'active': next((g for g in groups[1:] if g and g['waiting']), None)}}

    # ---- writing -------------------------------------------------------
    def _target(self, payload):
        wanted = payload.get('id')
        if not isinstance(wanted, str) or not ACCOUNT_ID.fullmatch(wanted):
            return None
        return next((email for email in self.service.accounts.all()
                     if self.opaque(email) == wanted), None)

    def switch(self, payload):
        if not isinstance(payload, dict):
            raise ValueError('invalid_payload')
        email = self._target(payload)
        if email is None:
            return {'ok': False, 'error': '账号不存在，请刷新列表'}
        result = self.service.switch(email)
        if not isinstance(result, dict):
            result = {'ok': False}
        if result.get('ok') is False:
            return {'ok': True, 'accepted': False, 'reason': 'refused',
                    'error': '切换未完成，请重试',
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
