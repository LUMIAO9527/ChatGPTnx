"""Read-only account HTTP queries. No child processes or credential refreshes."""
from __future__ import annotations

import copy
import hashlib
import http.client
import json
import shutil
import socket
import ssl
import threading
import time
import urllib.error
import urllib.request

from .quota import RPCError, normalize_limits, normalize_usage, safe_reason
from .storage import fingerprint, identity, timestamp
from .credentials import read_credential_bytes
from .diagnostics_http import http_diagnostics, message, safe_code, safe_fields
from .query_policy import QueryPolicy
from .version import APP_VERSION

BASE = 'https://chatgpt.com/backend-api'
PRIMARY_ENDPOINT = '/wham/usage'
RESET_DETAIL_ENDPOINT = '/wham/rate-limit-reset-credits'
ENDPOINTS = frozenset((PRIMARY_ENDPOINT, '/wham/profiles/me', RESET_DETAIL_ENDPOINT))
MAX_BYTES = 2 * 1024 * 1024
# Optional spelling variants of one optional denial label. Missing or unusable
# values always degrade to None; nothing here is required for a valid read.
REASON_KEYS = ('reason', 'rejection_reason', 'blocked_reason', 'limit_reason')


def credential_fingerprint(saved):
    """Stable across DPAPI encryption and current/snapshot serialization."""
    tokens = json.loads(saved.decode('utf-8-sig')).get('tokens') or {}
    return hashlib.sha256(json.dumps(tokens, sort_keys=True, separators=(',', ':')).encode('utf-8')).hexdigest()


def failure_details(error, phase):
    raw = getattr(error, 'diagnostics', {})
    raw = raw if isinstance(raw, dict) else {}
    return {**safe_fields(raw), 'phase': phase, 'retry_after_at': raw.get('retry_after_at')}


def timeout_failure(timeout, deadline):
    remaining = max(0.0, deadline - time.monotonic())
    elapsed = max(0.0, timeout - remaining)
    error = RPCError('查询超时', 'timeout')
    error.diagnostics = {'transport_error': 'timeout',
                         'timeout_ms': round(timeout * 1000),
                         'elapsed_ms': round(elapsed * 1000)}
    return error


def shared_failure(error, state):
    """Copy a failure together with the cooldown it already wrote for its scope.

    Publishing the recorded state is what makes a joining caller see the same
    `retry_at` as the request that actually failed.
    """
    failure = RPCError(str(error), getattr(error, 'code', None))
    failure.diagnostics = dict(getattr(error, 'diagnostics', {}) or {})
    failure.policy_state = dict(state) if isinstance(state, dict) else None
    return failure


class InFlight:
    """Share one in-flight primary quota read per path, credential and scope.

    The shared unit covers the wire request and its own failure accounting, so
    the published outcome already carries the final cooldown and a joining
    caller never reports a cooldown the leader has not written yet. Each caller
    still keeps its own deadline, policy gate and identity check.

    A leader cancelled on its own behalf leaves the table at once. Callers that
    were already waiting keep that old entry, and the first of them to wake
    registers one replacement through `old['replacement']` as the next leader;
    every later waiter follows that pointer instead of looking the key up
    again, so it reuses the replacement's result even after it finished and
    never starts a rival request.
    """

    def __init__(self):
        self._lock = threading.Lock()
        self._entries = {}

    def run(self, key, work, deadline, cancel=None, timeout=0.0):
        if cancel and cancel.is_set():
            raise RPCError('后台查询已暂停', 'cancelled')
        entry, leader = self._claim(key)
        while not leader:
            while not entry['done'].wait(.05):
                if cancel and cancel.is_set():
                    self._release(entry)
                    raise RPCError('后台查询已暂停', 'cancelled')
                if time.monotonic() >= deadline:
                    self._release(entry)
                    raise timeout_failure(timeout, deadline)
            self._release(entry)
            error = entry['error']
            if error is None:
                return copy.deepcopy(entry['value']), True
            if not (isinstance(error, RPCError) and getattr(error, 'code', None) == 'cancelled'):
                if not isinstance(error, RPCError):
                    # An unexpected failure keeps this caller's own semantics.
                    return work(), False
                failure = shared_failure(error, getattr(error, 'policy_state', None))
                failure.shared_primary = True
                raise failure
            # The leader was cancelled on its own behalf, which says nothing
            # about this caller: follow its single replacement.
            entry, leader = self._replace(key, entry)
        try:
            value = work()
        except BaseException as error:
            self._complete(key, entry, error=error)
            raise
        self._complete(key, entry, value=value)
        return copy.deepcopy(value), False

    def _attempt(self, key):
        """Register a fresh attempt; the caller already holds the lock."""
        entry = {'done': threading.Event(), 'value': None, 'error': None,
                 'waiters': 0, 'replacement': None}
        self._entries[key] = entry
        return entry

    def _claim(self, key):
        """Join the live attempt for this key, or become its leader."""
        with self._lock:
            entry = self._entries.get(key)
            if entry is None:
                return self._attempt(key), True
            entry['waiters'] += 1
            return entry, False

    def _release(self, entry):
        with self._lock:
            entry['waiters'] = max(0, entry['waiters'] - 1)

    def _replace(self, key, old):
        """Point a cancelled attempt's waiters at one shared replacement.

        The first waiter to arrive creates it under the lock and leads it; every
        other waiter, however late it wakes, follows the same entry and reuses
        its result even when it has already completed.
        """
        with self._lock:
            entry = old['replacement']
            if entry is not None:
                entry['waiters'] += 1
                return entry, False
            entry = self._entries.get(key)
            if entry is not None:
                # A brand-new caller already leads this key; share that attempt.
                old['replacement'] = entry
                entry['waiters'] += 1
                return entry, False
            entry = self._attempt(key)
            old['replacement'] = entry
            return entry, True

    def _complete(self, key, entry, *, value=None, error=None):
        """Publish one attempt and drop it from the table inside the lock.

        A cancelled attempt leaves at once, so nothing stays behind when no
        caller was waiting; its waiters reach the replacement through the old
        entry itself.
        """
        with self._lock:
            entry['value'], entry['error'] = value, error
            if self._entries.get(key) is entry:
                self._entries.pop(key, None)
        entry['done'].set()


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


class HTTPClient:
    def __init__(self, clock=None):
        self.clock = clock or time.time
        self._slots = threading.BoundedSemaphore(2)

    def get(self, endpoint, token, account_id, timeout, cancel=None):
        """Wait within the query budget while cancellation stays responsive.

        At most two read-only requests may remain in flight. Cancellation
        discards their results; it never starts another request or refreshes
        credentials. A blocked socket retains its own bounded timeout.
        """
        started = time.monotonic()
        deadline = started + timeout
        abort, done, outcome = threading.Event(), threading.Event(), {}

        def check():
            if cancel and cancel.is_set():
                abort.set()
                raise RPCError('后台查询已暂停', 'cancelled')
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                abort.set()
                raise timeout_failure(timeout, deadline)
            return remaining

        while not self._slots.acquire(timeout=min(.05, check())):
            pass
        try:
            remaining = check()
        except Exception:
            self._slots.release()
            raise

        def request():
            try:
                outcome['result'] = self._get(endpoint, token, account_id, remaining, abort)
            except Exception as error:
                outcome['error'] = error
            finally:
                self._slots.release()
                done.set()

        worker = threading.Thread(target=request, daemon=True, name='nx-quota-http')
        try:
            worker.start()
        except Exception:
            self._slots.release()
            raise
        while not done.wait(min(.05, check())):
            pass
        if cancel and cancel.is_set():
            abort.set()
            raise RPCError('后台查询已暂停', 'cancelled')
        if 'error' in outcome:
            raise outcome['error']
        return outcome['result']

    def _get(self, endpoint, token, account_id, timeout, cancel=None):
        if endpoint not in ENDPOINTS:
            raise RPCError('查询地址不受支持', 'schema')
        if cancel and cancel.is_set():
            raise RPCError('后台查询已暂停', 'cancelled')
        request = urllib.request.Request(BASE + endpoint, method='GET', headers={
            'Authorization': 'Bearer ' + token,
            'ChatGPT-Account-Id': account_id,
            'Accept': 'application/json', 'User-Agent': 'ChatGPTnx/' + APP_VERSION})
        started = time.monotonic()
        try:
            # Redirects must never forward account credentials to another URL.
            with urllib.request.build_opener(NoRedirect()).open(request, timeout=timeout) as response:
                body = response.read(MAX_BYTES + 1)
            if cancel and cancel.is_set():
                raise RPCError('后台查询已暂停', 'cancelled')
            if len(body) > MAX_BYTES:
                raise RPCError('查询响应超过读取上限', 'response_too_large')
            result = json.loads(body)
            if not isinstance(result, dict):
                raise RPCError('查询结构无法识别', 'schema')
            return result
        except urllib.error.HTTPError as error:
            details = http_diagnostics(error, self.clock())
            code = 'reauth_required' if error.code == 401 else safe_code(error.code)
            failure = RPCError(message(code), code)
            failure.diagnostics = details
            raise failure from None
        except (urllib.error.URLError, TimeoutError, OSError, http.client.HTTPException) as error:
            reason = getattr(error, 'reason', error)
            kinds = ((TimeoutError, 'timeout'), (socket.gaierror, 'dns'),
                     (ssl.SSLCertVerificationError, 'tls_certificate'), (ssl.SSLError, 'tls'),
                     (ConnectionRefusedError, 'connection_refused'),
                     (ConnectionResetError, 'connection_reset'),
                     (http.client.RemoteDisconnected, 'connection_closed'),
                     (http.client.IncompleteRead, 'incomplete_response'),
                     (http.client.BadStatusLine, 'http_protocol'))
            category = next((kind for cls, kind in kinds if isinstance(reason, cls)), 'connection_error')
            code = 'timeout' if category == 'timeout' else 'network'
            failure = RPCError(message(code), code)
            failure.diagnostics = {'transport_error': category, 'timeout_ms': round(timeout * 1000),
                                   'elapsed_ms': round((time.monotonic() - started) * 1000)}
            raise failure from None
        except (ValueError, UnicodeError):
            raise RPCError('查询结构无法识别', 'schema') from None


def rejection_reason(rate):
    """The first readable denial label; anything else degrades to None."""
    for key in REASON_KEYS:
        text = safe_reason(rate.get(key))
        if text:
            return text
    return None


def availability(rate):
    """A three-state backend verdict; a full percentage is not the same proof.

    `allowed` is kept only when the backend actually sent a boolean, so a
    missing field stays `None` instead of looking like a rejection.
    """
    allowed, reached = rate.get('allowed'), rate.get('limit_reached')
    return {'allowed': allowed if type(allowed) is bool else None,
            'limitReached': reached if type(reached) is bool else None,
            'rejectReason': rejection_reason(rate)}


def limits_payload(raw):
    def window(value):
        if value is None:
            return None
        if not isinstance(value, dict):
            return {}
        seconds = value.get('limit_window_seconds')
        return {'usedPercent': value.get('used_percent'),
                'windowDurationMins': seconds / 60 if type(seconds) in (int, float) else None,
                'resetsAt': value.get('reset_at')}
    rate = raw.get('rate_limit')
    if not isinstance(rate, dict):
        raise RPCError('额度窗口数据不完整', 'schema')
    credits = raw.get('credits')
    if isinstance(credits, dict):
        credits = {'hasCredits': credits.get('has_credits'),
                   'unlimited': credits.get('unlimited'), 'balance': credits.get('balance')}
    resets = raw.get('rate_limit_reset_credits')
    return {'rateLimits': {'limitId': 'codex', 'planType': raw.get('plan_type'),
            'primary': window(rate.get('primary_window')),
            'secondary': window(rate.get('secondary_window')), 'credits': credits,
            **availability(rate)},
            'rateLimitResetCredits': {'availableCount': resets.get('available_count')}
                if isinstance(resets, dict) else None}


def reset_payload(raw):
    rows = raw.get('credits')
    return {'availableCount': raw.get('available_count'), 'credits': [
        {'id': r.get('id'), 'title': r.get('title'), 'description': r.get('description'),
         'resetType': 'codexRateLimits' if r.get('reset_type') in ('codex', 'codex_rate_limits', 'codexRateLimits') else 'unknown',
         'status': r.get('status'), 'grantedAt': timestamp(r.get('granted_at')),
         **({'expiresAt': timestamp(r.get('expires_at'))} if 'expires_at' in r else {})}
        for r in rows if isinstance(r, dict)] if isinstance(rows, list) else None}


def usage_payload(raw):
    stats = raw.get('stats')
    if not isinstance(stats, dict) or (raw.get('metadata') or {}).get('stats_error'):
        raise RPCError('用量统计暂不可用', 'schema')
    keys = {'lifetimeTokens': 'lifetime_tokens', 'peakDailyTokens': 'peak_daily_tokens',
            'longestRunningTurnSec': 'longest_running_turn_sec',
            'currentStreakDays': 'current_streak_days', 'longestStreakDays': 'longest_streak_days'}
    rows = stats.get('daily_usage_buckets')
    return {'summary': {k: stats.get(v) for k, v in keys.items()},
            'dailyUsageBuckets': [{'startDate': r.get('start_date'), 'tokens': r.get('tokens')}
                for r in rows if isinstance(r, dict)] if isinstance(rows, list) else None}


class Query:
    def __init__(self, paths, settings, log=None, client=None, clock=None):
        self.paths, self.settings, self.log = paths, settings, log
        self.clock = clock or time.time
        self.client = client or HTTPClient(self.clock)
        self.policy = QueryPolicy(paths.data, self.clock)
        self._policy_unavailable = False
        self._status_cache = {}
        self.flight = InFlight()

    def _credential_hint(self, path, email):
        """Cache only an opaque digest and local error category, never plaintext."""
        stat = path.stat()
        signature = (stat.st_mtime_ns, stat.st_ctime_ns, stat.st_size, stat.st_ino)
        key = (str(path), email.casefold())
        cached = self._status_cache.get(key)
        if cached and cached[0] == signature:
            return cached[1:]
        try:
            saved = read_credential_bytes(path)
            tokens = json.loads(saved.decode('utf-8-sig')).get('tokens') or {}
            digest = credential_fingerprint(saved)
            token, account_id = tokens.get('access_token'), tokens.get('account_id')
            who = identity(path)
            code = None
            if not who[0] or who[0].casefold() != email.casefold() or not account_id or who[1] != account_id:
                code = 'identity_mismatch'
            elif not isinstance(token, str) or not token:
                code = 'reauth_required'
        except (OSError, ValueError, TypeError, AttributeError):
            digest, code = None, 'credential_unreadable'
        self._status_cache[key] = (signature, digest, code)
        return digest, code

    def status(self, email, current=False):
        """Read-only scheduling metadata; decrypted token contents never escape."""
        path = self.paths.auth if current else self.paths.snapshot(email)
        try:
            if self._policy_unavailable:
                raise ValueError('query policy unavailable')
            try:
                credential, code = self._credential_hint(path, email)
            except FileNotFoundError:
                credential, code = None, 'missing_snapshot'
            if code:
                return {**safe_fields({'phase': 'credentials'}), 'ready': False, 'paused': True,
                        'retry_at': None, 'error_code': code}
            return self.policy.status(email, credential)
        except (OSError, ValueError, TypeError, AttributeError):
            return {**safe_fields({}), 'ready': False, 'paused': True, 'retry_at': None,
                    'error_code': 'query_policy_unavailable'}

    def ready(self, email, current=False):
        return self.status(email, current)['ready']

    def preheat_status(self, email, consume=False):
        status = self.status(email)
        if not status['ready']:
            return status
        credential, _ = self._credential_hint(self.paths.snapshot(email), email)
        return self.policy.status(email, credential, consume=consume)

    def record_preheat_result(self, email, error=None):
        try:
            credential, code = self._credential_hint(self.paths.snapshot(email), email)
        except (OSError, ValueError, TypeError):
            return self.status(email)
        if code:
            return self.status(email)
        if error is not None:
            code = safe_code(getattr(error, 'code', 'timeout' if isinstance(error, TimeoutError) else 'network'))
            return self._record_failure(email, credential, code, failure_details(error, 'quota'))
        try:
            self.policy.succeeded(email, credential)
        except (OSError, ValueError, TypeError):
            self._policy_unavailable = True
        return self.status(email)

    def resume(self, email):
        try:
            resumed = self.policy.resume(email)
            self._policy_unavailable = False
            return resumed
        except (OSError, ValueError, TypeError):
            return False

    def recover_network(self, email, current=False):
        try:
            if self._policy_unavailable:
                return False
            path = self.paths.auth if current else self.paths.snapshot(email)
            credential, code = self._credential_hint(path, email)
            return not code and self.policy.recover_network(email, credential)
        except (OSError, ValueError, TypeError, AttributeError):
            return False

    def _failure(self, email, code, details, policy=None):
        if (policy or {}).get('error_code') == 'query_policy_unavailable':
            code = 'query_policy_unavailable'
        return {'email': email, 'ok': False, 'err': message(code), 'error_code': code,
                'unsupported': False, 'attempted_at': int(self.clock()),
                **safe_fields(details), 'paused': bool((policy or {}).get('paused')),
                'retry_at': (policy or {}).get('retry_at')}

    def _record_failure(self, email, credential, code, details, scope='account'):
        if self.log:
            safe = safe_fields(details)
            self.log.warning('query_failed phase=%s code=%s transport=%s timeout_ms=%s elapsed_ms=%s',
                safe['phase'], safe_code(code), safe.get('transport_error', 'none'),
                safe.get('timeout_ms'), safe.get('elapsed_ms'))
        try:
            return self.policy.failed(email, credential, code, details, scope=scope)
        except (OSError, ValueError, TypeError):
            self._policy_unavailable = True
            return {'paused': True, 'retry_at': None, 'error_code': 'query_policy_unavailable'}

    def cleanup_orphans(self):
        # Migration only: old versions left isolated app-server query homes.
        root = self.paths.data.resolve()
        removed = failed = 0
        for folder in root.glob('query-*'):
            try:
                if (not folder.is_dir() or folder.is_symlink() or folder.resolve().parent != root
                        or time.time() - folder.stat().st_mtime < 3600):
                    continue
                shutil.rmtree(folder)
                removed += 1
            except OSError:
                failed += 1
        return removed, failed

    def verify_candidate(self, email, expected_id, raw, cancel):
        """A single primary read, without touching the registered credential policy."""
        from .storage import strict_login_identity
        from .credentials import decode_credential_bytes
        who, workspace = strict_login_identity(raw)
        if who.casefold() != email.casefold() or workspace != expected_id:
            return dict(ok=False, identity_verified=False, error_code='identity_mismatch')
        token = json.loads(decode_credential_bytes(raw).decode('utf-8-sig'))['tokens']['access_token']
        try:
            timeout = float(self.settings().get('query_timeout', 45))
            response = self.client.get(PRIMARY_ENDPOINT, token, workspace, timeout, cancel)
            if (response.get('account_id') != workspace or
                    str(response.get('email')).casefold() != email.casefold()):
                raise RPCError('登录账号与目标账号不一致', 'identity_mismatch')
            result = normalize_limits(limits_payload(response), email)
            result.update(identity_verified=True, fetched_at=self.clock(), retry_at=None)
            return result
        except (RPCError, OSError, ValueError, TypeError, AttributeError) as error:
            code = getattr(error, 'code', 'network' if isinstance(error, OSError) else 'invalid_response')
            return dict(ok=False, identity_verified=False, error_code=code,
                        retry_at=failure_details(error, 'quota').get('retry_after_at'))

    def run(self, email, current, usage=False, subscription=False, cancel=None, preflight=False):
        """Read one account. `preflight` waits only for the verified primary read.

        A switch preflight needs identity, windows, credits and the backend
        verdict; the independent reset-detail entitlement has its own cooldown
        and stays with the full detail refresh.
        """
        path = self.paths.auth if current else self.paths.snapshot(email)
        before, credential, phase, warning = None, None, 'credentials', None
        identity_verified = False
        try:
            if cancel and cancel.is_set():
                raise RPCError('后台查询已暂停', 'cancelled')
            if not path.is_file():
                raise RPCError('未找到该账号的凭据快照', 'missing_snapshot')
            before = fingerprint(path)
            saved = read_credential_bytes(path)
            credential = credential_fingerprint(saved)
            who = identity(path)
            tokens = json.loads(saved.decode('utf-8-sig')).get('tokens') or {}
            token, account_id = tokens.get('access_token'), tokens.get('account_id')
            if not who[0] or who[0].casefold() != email.casefold() or not account_id or who[1] != account_id:
                raise RPCError('本地凭据与查询账号不一致', 'identity_mismatch')
            if not isinstance(token, str) or not token:
                raise RPCError('登录已失效，请重新登录该账号', 'reauth_required')
            try:
                if self._policy_unavailable:
                    raise ValueError('query policy unavailable')
                state = self.policy.status(email, credential, consume=True)
            except (OSError, ValueError, TypeError):
                return self._failure(email, 'query_policy_unavailable', {'phase': 'policy'}, {'paused': True})
            if not state['ready']:
                return self._failure(email, state['error_code'], state, state)
            timeout = float(self.settings().get('query_timeout', 45))
            deadline = time.monotonic() + timeout
            def get(endpoint):
                nonlocal phase
                phase = {PRIMARY_ENDPOINT: 'quota', '/wham/profiles/me': 'usage',
                         RESET_DETAIL_ENDPOINT: 'reset_credits'}[endpoint]
                if fingerprint(path) != before:
                    raise RPCError('查询期间账号已变化', 'identity_mismatch')
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise timeout_failure(timeout, deadline)
                return self.client.get(endpoint, token, account_id, remaining, cancel)
            def primary():
                nonlocal phase
                phase = 'quota'
                if fingerprint(path) != before:
                    raise RPCError('查询期间账号已变化', 'identity_mismatch')
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise timeout_failure(timeout, deadline)
                return self.client.get(PRIMARY_ENDPOINT, token, account_id, remaining, cancel)
            def shared_primary():
                """The wire read and its own failure accounting, published once.

                Recording the failure inside the shared unit means the cooldown
                is on disk before any waiting caller is woken, so leader and
                follower report the same `retry_at`.
                """
                try:
                    return primary()
                except (RPCError, OSError, ValueError, TypeError, AttributeError) as error:
                    code = safe_code(getattr(error, 'code', 'credential_unreadable'))
                    state = self._record_failure(email, credential, code,
                                                 failure_details(error, 'quota'))
                    raise shared_failure(error, state) from None
            # Ranking and the switch preflight may ask for the same credential at
            # the same moment; one wire request answers both.
            raw, _ = self.flight.run((str(path), credential, 'quota'), shared_primary,
                                     deadline, cancel=cancel, timeout=timeout)
            quota_read_at = self.clock()
            if raw.get('account_id') != account_id or str(raw.get('email', '')).casefold() != email.casefold():
                raise RPCError('查询身份与账号清单不一致', 'identity_mismatch')
            identity_verified = True
            if usage:
                result = normalize_usage(usage_payload(get('/wham/profiles/me')))
            elif subscription:
                from .subscription import from_credential
                result = {'ok': True, **from_credential(path, checked_at=int(time.time()), account_read_ok=True),
                          'plan': raw.get('plan_type') or 'unknown'}
            else:
                payload = limits_payload(raw)
                if preflight:
                    result = normalize_limits(payload, email)
                    result.update(fetched_at=quota_read_at, reset_details_skipped=True)
                else:
                    details_at = None
                    optional = self.policy.status(email, credential, scope='reset_credits')
                    if not optional['ready']:
                        warning = self._failure(email, optional['error_code'], optional, optional)
                    else:
                        try:
                            payload['rateLimitResetCredits'] = reset_payload(get(RESET_DETAIL_ENDPOINT))
                        except RPCError as error:
                            if error.code in ('reauth_required', 'identity_mismatch', 'cancelled'):
                                raise
                            # A denied optional entitlement endpoint does not revoke
                            # access to the successful primary quota endpoint.
                            code = safe_code(error.code)
                            details = failure_details(error, phase)
                            state = self._record_failure(email, credential, code, details, scope='reset_credits')
                            warning = self._failure(email, code, details, state)
                        else:
                            # The entitlement is its own read, so it is stamped
                            # when it actually returned, never with the primary
                            # read's time.
                            details_at = self.clock()
                    if warning:
                        warning.pop('email', None)
                        warning['scope'] = 'reset_credits'
                        if warning['error_code'] == 403:
                            warning.update(scope='reset_credits', err='额度重置详情不可用，已暂停该接口；主额度查询继续')
                    result = normalize_limits(payload, email)
                    result['fetched_at'] = quota_read_at
                    if details_at is None:
                        # Only a real detail response may write details and their
                        # stamp; a skipped or failed one keeps the confirmed pair.
                        result['reset_details_skipped'] = True
                    else:
                        result['reset_details_fetched_at'] = details_at
            if cancel and cancel.is_set():
                raise RPCError('后台查询已暂停', 'cancelled')
            if fingerprint(path) != before:
                raise RPCError('查询期间账号已变化', 'identity_mismatch')
            if warning:
                result.update(query_warning=warning, paused=warning['paused'], retry_at=warning['retry_at'])
            if not warning or warning.get('scope') == 'reset_credits':
                try:
                    self.policy.succeeded(email, credential)
                except (OSError, ValueError, TypeError):
                    self._policy_unavailable = True
                    return self._failure(email, 'query_policy_unavailable', {'phase': 'policy'}, {'paused': True})
                result.update(paused=False, retry_at=None)
            result['identity_verified'] = identity_verified
            return result
        except (RPCError, OSError, ValueError, TypeError, AttributeError) as error:
            code = safe_code(getattr(error, 'code', 'credential_unreadable'))
            details = failure_details(error, phase)
            recorded = getattr(error, 'policy_state', None)
            if isinstance(recorded, dict):
                # The shared primary read already wrote this exact cooldown for
                # the same credential scope; counting it twice would double the
                # backoff of one real request.
                state = recorded
            else:
                state = self._record_failure(email, credential, code, details) if credential else None
            result = self._failure(email, code, details, state)
            # Distinguish successful server identity from a later quota parse
            # or optional query failure. Revocation, cancellation and credential
            # changes always invalidate that proof.
            result['identity_verified'] = bool(identity_verified and code not in
                ('reauth_required', 401, 403, 'identity_mismatch', 'cancelled')
                and fingerprint(path) == before)
            return result
