"""Quota validity shared by ranking, persisted cache recovery and automation."""
from __future__ import annotations
import math
import threading
import time

def number(value):
    return type(value) is int or type(value) is float and math.isfinite(value)

def complete_windows(windows):
    return isinstance(windows, list) and bool(windows) and all(
        isinstance(w, dict) and number(w.get('used')) and 0 <= w['used'] <= 100
        and number(w.get('resets_at')) and 0 < w['resets_at'] < 253402300800 for w in windows)

def readable_quota(account):
    """A temporary query failure does not erase previously returned quota."""
    code = account.get('error_code')
    return account.get('ok') is True or code in (
        'network', 'timeout', 'cancelled', 'schema', 'response_too_large',
        'query_policy_unavailable', -32603, '-32603', 408, 429) or \
        (type(code) is int and 500 <= code <= 599)

def known_windows(account):
    return readable_quota(account) and complete_windows(account.get('windows'))

def usable_windows(account, now=None, *, require_timestamp=True):
    now = time.time() if now is None else now
    if not known_windows(account):
        return False
    stamp = account.get('fetched_at')
    if stamp is None and not require_timestamp:
        age = 0
    elif not number(stamp) or not -60 <= now - stamp <= (900 if account.get('ok') is not True else 600):
        return False
    return all(w['resets_at'] > now for w in account['windows'])

def fresh_windows(account, now=None, *, require_timestamp=True):
    now = time.time() if now is None else now
    if account.get('ok') is not True or not complete_windows(account.get('windows')):
        return False
    stamp = account.get('fetched_at')
    if stamp is None and not require_timestamp:
        pass
    elif not number(stamp) or not -60 <= now - stamp <= 600:
        return False
    return all(w['resets_at'] > now for w in account['windows'])

DETAIL_FIELDS = ('banked_resets', 'reset_details_fetched_at')

def merge_reset_details(previous, result):
    """The reset entitlement has its own read time, independent of the windows.

    It is read by its own request, so it is always chosen by its own stamp: a
    slow full refresh behind a newer preflight still delivers what it fetched,
    a newer primary read never rolls a confirmed detail back, and a read that
    did not confirm the entitlement never touches the stored pair.

    Returns the detail fields this merge must keep (or None to leave the
    incoming ones) and whether this result confirmed them most recently.
    """
    incoming = result.get('reset_details_fetched_at')
    if number(incoming):
        known = previous.get('reset_details_fetched_at')
        if number(known) and known > incoming:
            return {key: previous[key] for key in DETAIL_FIELDS if key in previous} or None, False
        return ({'banked_resets': result.get('banked_resets'),
                 'reset_details_fetched_at': incoming}, True)
    if result.get('reset_details_skipped') is True:
        return {key: previous[key] for key in DETAIL_FIELDS if key in previous} or None, False
    return None, False

def merge_quota(previous, result):
    """Merge one account, retaining good data on failure and newer reads on races."""
    if not result.get('ok'):
        failure = {key: value for key, value in result.items() if key not in
                   ('windows', 'fetched_at', 'credits', 'credit_info', 'banked_resets')}
        return {**previous, **failure, 'fetched_at': previous.get('fetched_at')}
    if previous.get('windows') and not result.get('windows'):
        # An empty response cannot verify either the credential or the limits.
        return {**previous, 'attempted_at': result.get('attempted_at') or result.get('fetched_at'),
                'ok': False, 'error_code': 'schema', 'err': '未返回额度记录'}
    details, confirmed = merge_reset_details(previous, result)
    if number(previous.get('fetched_at')) and number(result.get('fetched_at')) \
            and previous['fetched_at'] > result['fetched_at']:
        # The windows lose this race, but the entitlement keeps its own verdict.
        merged = {**previous} if details is None else {**previous, **details}
        if confirmed:
            # A confirmed detail makes the deferred-detail marker obsolete.
            merged.pop('reset_details_skipped', None)
        return merged
    updated = {**previous, **result}
    if details is not None:
        updated.update(details)
    if confirmed:
        updated.pop('reset_details_skipped', None)
    for key in ('query_warning', 'http_status', 'request_id', 'server_error_code',
                'phase', 'transport_error', 'timeout_ms', 'elapsed_ms',
                'reset_details_skipped'):
        if key not in result:
            updated.pop(key, None)
    updated.update(paused=False, retry_at=None)
    return updated


def refused(account):
    """A backend verdict that outranks the percentage, which cannot express it."""
    return account.get('allowed') is False or account.get('limit_reached') is True


def credits_available(account):
    """Usable credits need the backend's own declaration, never a guess.

    A positive balance without an explicit has_credits declaration keeps the
    previous percentage-based behaviour, so older persisted state is unchanged.
    """
    info = account.get('credit_info')
    info = info if isinstance(info, dict) else {}
    if info.get('status') == 'unlimited':
        return True
    if account.get('credits_declared') is not True:
        return False
    try:
        return float(info.get('balance')) > 0
    except (TypeError, ValueError):
        return False


def exhausted_windows(account):
    """Windows a relay may treat as used up: percentage plus backend evidence.

    A full-looking percentage is not proof of exhaustion when the backend still
    allows the account or usable credits remain, so those reads never count as
    an exhausted window on the percentage alone.
    """
    windows = [window for window in account.get('windows') or []
               if isinstance(window, dict) and number(window.get('used'))
               and window['used'] >= 100]
    if not windows:
        return []
    if account.get('allowed') is True or credits_available(account):
        return []
    return windows

def sanitize_cached_account(account):
    account = dict(account)
    if not complete_windows(account.get('windows')):
        account.update(ok=False, windows=[], err='额度缓存需要重新读取', error_code='cache_invalid')
    else:
        account['ok'] = account.get('ok') is True
    if not number(account.get('fetched_at')):
        account['fetched_at'] = None
    if not isinstance(account.get('plan'), str):
        account['plan'] = 'unknown'
    # Older persisted records simply lack this evidence; a damaged value must
    # degrade to "unknown" rather than look like a rejection.
    for key in ('allowed', 'limit_reached', 'credits_declared'):
        if key in account and type(account[key]) is not bool:
            account[key] = None
    if 'reject_reason' in account and not isinstance(account['reject_reason'], str):
        account['reject_reason'] = None
    if isinstance(account.get('reject_reason'), str) and len(account['reject_reason']) > 64:
        account['reject_reason'] = None
    return account


def relay_plan(account):
    plan = str(account.get('plan') or '').strip().casefold()
    return 'pro' if plan == 'prolite' else plan


def quota_window(account, minutes):
    for window in account.get('windows') or []:
        duration = window.get('duration_mins') or {'5h': 300, '周': 10080}.get(window.get('label'))
        if duration == minutes:
            return window


def relay_exhaustion(account):
    windows = exhausted_windows(account)
    if relay_plan(account) == 'pro':
        return [w for w in windows if w in (quota_window(account, 300), quota_window(account, 10080))]
    return windows


def paid_target(account, now):
    if relay_plan(account) not in ('plus', 'pro') or not fresh_windows(account, now):
        return False
    retry = account.get('retry_at')
    if (refused(account) or account.get('paused') or account.get('locked')
            or (number(retry) and retry > now)):
        return False
    if str(account.get('plan')).strip().casefold() == 'prolite' and not quota_window(account, 300):
        return len(account['windows']) == 1 and (quota_window(account, 10080) or {}).get('used', 100) < 100
    return all((quota_window(account, minutes) or {}).get('used', 100) < 100
               for minutes in (300, 10080))


def balance_target(origin, target, now, model_relay=None):
    """Both accounts must still have spendable quota, even after preflight."""
    if model_relay and not model_relay.available(target):
        return False
    plan = relay_plan(origin)
    if (relay_plan(target) != plan or not paid_target(origin, now) or not paid_target(target, now)
            or not all(quota_window(a, m) for a in (origin, target) for m in (300, 10080))
            or quota_window(target, 300)['used'] > 80):
        return False
    current = quota_window(origin, 10080)
    other = quota_window(target, 10080)
    if current['used'] - other['used'] < (10 if plan == 'pro' else 16):
        return False
    left = current['resets_at'] - now
    remaining = other['resets_at'] - now
    # Keep spending an earlier expiring window in its last day, or whenever
    # its remaining quota per day already matches or exceeds the alternative.
    return not (left < remaining and left <= 86400) and (
        (100 - current['used']) / left < (100 - other['used']) / remaining)


class ModelRelay:
    """Persistent wall-clock refusals and wall-clock switch caps restored from committed operations."""

    def __init__(self, state=None):
        self.state = state
        self.lock = threading.RLock()
        self.refused_until = {}
        self.identities = {}
        self.switches = {}
        self.global_switches = []
        self.rejections = set()
        rows = state.get('model_refusals', []) if state else []
        for row in rows if isinstance(rows, list) else ():
            if (isinstance(row, list) and len(row) == 5 and number(row[4])
                    and all(isinstance(x, str) for x in row[:4])
                    and time.time() < row[4] <= time.time() + 86400):
                email, model, plan, workspace, end = row
                self.identities[email] = (plan, workspace)
                self.refused_until[email, model] = end

    def _save(self):
        if self.state:
            self.state.update(model_refusals=[
                [email, model, *self.identities[email], end]
                for (email, model), end in self.refused_until.items()])

    def _sync(self, account):
        email = account['email'].casefold()
        plan = str(account.get('plan') or '').strip().casefold()
        workspace = str(account.get('identity_key') or account.get('workspace_id') or '')
        old_plan, old_workspace = self.identities.get(email, ('', ''))
        changed = ((plan and old_plan and plan != old_plan)
                   or (workspace and old_workspace and workspace != old_workspace))
        self.identities[email] = (plan or old_plan, workspace or old_workspace)
        now = time.time()
        before = len(self.refused_until)
        self.refused_until = {k: end for k, end in self.refused_until.items()
                              if end > now and not (changed and k[0] == email)}
        if len(self.refused_until) != before:
            self._save()
        return email

    def reject(self, account, model, turn=None):
        with self.lock:
            if isinstance(account, str):
                account = {'email': account}
            email = self._sync(account)
            if turn:
                key = (email, self.identities[email], model, turn)
                if key in self.rejections:
                    return
                self.rejections.add(key)
            self.refused_until[email, model] = time.time() + 86400
            self._save()

    def available(self, account, models=None):
        with self.lock:
            email = self._sync(account)
            return (relay_plan(account) in ('pro', 'plus')
                    and not any(key == email and (models is None or model in models)
                                for key, model in self.refused_until))

    def global_capped(self):
        now = time.time()
        return (sum(t > now - 600 for t in self.global_switches) >= 3
                or sum(t > now - 3600 for t in self.global_switches) >= 6)

    def capped(self, thread):
        return sum(t > time.time() - 600 for t in self.switches.get(thread, ())) >= 2

    def switched(self, events, at=None):
        now = time.time() if at is None else at
        if any(e.get('failure_kind') == 'model_not_supported' for e in events):
            self.global_switches = (self.global_switches + [now])[-6:]
        self.switches = {k: ts for k, ts in self.switches.items() if ts[-1] > now - 600}
        for thread in {e['thread_id'] for e in events if e.get('failure_kind') == 'model_not_supported'}:
            self.switches[thread] = (self.switches.get(thread, []) + [now])[-2:]
