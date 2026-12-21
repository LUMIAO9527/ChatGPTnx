"""One operation coordinator; small stable bridge; no UI dependencies."""
from __future__ import annotations
from concurrent.futures import ThreadPoolExecutor, as_completed
from contextlib import contextmanager, nullcontext
from dataclasses import dataclass, field
import copy
import hashlib
import json
import logging
from logging.handlers import RotatingFileHandler
import math
import os
from pathlib import Path
import re
import subprocess
import shutil
import sys
import tempfile
import threading
import time
import uuid
from .storage import (Accounts, Paths, State, atomic_bytes, content_fingerprint, credential_metadata,
                      identity, account_identity_key, activity_identity_key, claims, fingerprint)
from .credentials import (CredentialProtectionError, assert_safe_path, read_credential_bytes,
                          write_credential_bytes, credential_store_lock)
from .quota import Query
from .quota_http import credential_fingerprint
from .storage import strict_login_identity
from .isolated_login import (BROWSER_EXTERNAL, BROWSER_MODES, Session, cleanup,
                             open_default_browser)


NO_WINDOW = 0x08000000 if os.name == 'nt' else 0
from .continuation import Continuation, split_client_owned_events, stage_timings

from .version import APP_VERSION
from .quota_policy import (complete_windows, exhausted_windows, fresh_windows, known_windows,
                           refused, usable_windows, merge_quota, balance_target, paid_target,
                           quota_window, relay_plan, relay_exhaustion, ModelRelay)
from .turns import relay_idle
from .settings import valid_setting
from .diagnostics import Diagnostics, query_summary
from .diagnostics_http import safe_code
from .reset_credits import ResetCredits, MESSAGES as RESET_MESSAGES
from .relay_scope import (OrcaProfiles, ScopeUnavailable, SelfManaging, TerminalProfiles,
                          choose, selection_source, takeover)

# Operation keys kept for local diagnostics only. They are never serialized to
# the panel bridge or the mobile status.
OPERATION_LOCAL_ONLY = ('timings',)


@dataclass
class IsolatedLoginFlow:
    kind: str
    email: str | None
    session: Session
    id: str = field(default_factory=lambda: uuid.uuid4().hex)
    cancel: threading.Event = field(default_factory=threading.Event)
    raw: bytes | None = field(default=None, repr=False)
    baseline: tuple | None = None
    live_baseline: tuple | None = None
    retry: bool = False
    failure: bool = False


class SaveFailure(RuntimeError):
    """First-run save failure carrying the action class the panel should show."""

    def __init__(self, message, code):
        super().__init__(message)
        self.code = code


LOCATION_MARKER = '.chatgptnx-location'
LOCATION_SCHEMA = 1
# How long a freshly started launcher must stay alive before the restart is
# considered handed off. The old core still owns the single-instance mutex
# briefly, so a new core may spend that window retrying acquisition.
LAUNCH_VERIFY_SECONDS = 1.2
LAUNCH_VERIFY_INTERVAL = 0.1
HOST_TEMP_ENV = 'CHATGPTNX_HOST_TEMP'


def same_folder(first, second):
    """Whether two paths name the same folder, including filesystem aliases.

    String normalization alone only compares spelling: an 8.3 short name, a
    junction, a SUBST drive or a UNC path can still point at one folder. File
    identity (samefile) sees through all of them; a destination that does not
    exist yet has no identity, so resolved paths cover the remaining spelling
    differences."""
    try:
        return os.path.samefile(first, second)
    except (OSError, ValueError):
        pass
    try:
        return (os.path.normcase(str(Path(first).resolve()))
                == os.path.normcase(str(Path(second).resolve())))
    except (OSError, ValueError):
        return False


def location_marker_issue(folder):
    """Return None when *folder* holds a valid confirmed-location marker.

    Mirrors the launcher rule: a stale or unresolvable `moved_to` is NOT a
    completed setup and must never let the app run normally in the download
    folder. A short reason string is returned for the invalid cases; callers
    treat any non-None value as "setup is still required" (or as a failed
    write when read back right after writing)."""
    marker = Path(folder) / LOCATION_MARKER
    try:
        raw = marker.read_text(encoding='utf-8')
    except FileNotFoundError:
        return 'missing'
    except OSError:
        return 'unreadable'
    try:
        document = json.loads(raw)
    except ValueError:
        return 'invalid'
    if not isinstance(document, dict):
        return 'invalid'
    if 'moved_to' not in document:
        return None
    target = document.get('moved_to')
    if not isinstance(target, str) or not target:
        return 'invalid'
    try:
        target_path = Path(target)
        if not target_path.is_absolute():
            return 'invalid'
        # A redirect back to the folder itself (including aliased spellings)
        # would start the same launcher again, so it is never a location.
        if same_folder(target_path, folder):
            return 'self_redirect'
        return None if (target_path / 'ChatGPTnx.exe').is_file() else 'missing_target'
    except (OSError, ValueError):
        return 'missing_target'


def relay_candidates(accounts, current, excluded=(), model_relay=None):
    """One ordering for both the desktop decision and its UI."""
    now = time.time()
    def remaining(account, minutes):
        window = quota_window(account, minutes)
        return 100 - window['used'] if window else None

    def usable(account):
        # One rule for the source and for every target: an explicit backend
        # refusal disqualifies the account, and a window the service still
        # allows or covers with usable credits is not an exhausted window.
        return (relay_plan(account) != 'free' and usable_windows(account, now) and not refused(account)
                and not exhausted_windows(account))

    excluded = set(excluded)
    candidates = [account for account in accounts if account.get('email') != current
                  and account.get('email') not in excluded and usable(account)
                  and (not model_relay or model_relay.available(account))]
    def rank(account):
        five, week = remaining(account, 300), remaining(account, 10080)
        windows = account['windows']
        floor = min(100 - window['used'] for window in windows)
        has_five = five is not None
        # Max-uptime tiers: healthy Plus first, healthy weekly-only accounts
        # as a reserve, then tight and emergency accounts.  The floor is the
        # actual bottleneck because using a Plus account consumes both windows.
        if has_five and floor >= 50:
            tier = 5
        elif has_five and floor >= 20:
            tier = 4
        elif not has_five and floor >= 20:
            tier = 3
        elif floor >= 5:
            tier = 2
        else:
            tier = 1
        limiting_resets = [window.get('resets_at') for window in windows
                           if 100 - window['used'] == floor and
                           isinstance(window.get('resets_at'), (int, float))]
        reset_rank = -min(limiting_resets) if limiting_resets else float('-inf')
        return (tier, floor, has_five, reset_rank,
                five if five is not None else -1,
                week if week is not None else -1, fresh_windows(account, now))
    ranked = sorted(candidates, key=rank, reverse=True)
    origin = next((a for a in accounts if a.get('email') == current), {})
    if relay_plan(origin) == 'free':
        return [a for a in ranked if paid_target(a, now)]
    if relay_plan(origin) == 'pro':
        ranked = [a for a in ranked if relay_plan(a) in ('pro', 'plus')]
        ranked.sort(key=lambda a: relay_plan(a) != 'pro')
    return ranked


def relay_candidate(accounts, current, picked=None):
    candidates = relay_candidates(accounts, current)
    return next((account for account in candidates if account.get('email') == picked),
                candidates[0] if candidates else None)


def automatic_targets(accounts, current, settings, *, balance=False, ranked=None, model_relay=None):
    """Apply source-specific constraints before the pick and one fallback."""
    origin = next((a for a in accounts if a['email'] == current), {})
    if ranked is None:
        ranked = relay_candidates(accounts, current, settings.get('auto_relay_excluded') or (),
                                  model_relay)
    if balance:
        now = time.time()
        ranked = [a for a in ranked if balance_target(origin, a, now, model_relay)]
    picked = settings.get('relay_pick')
    if picked:
        if relay_plan(origin) == 'pro' and ranked and relay_plan(ranked[0]) == 'pro':
            # A reserved Plus cannot preempt another usable Pro.
            if any(a['email'] == picked and relay_plan(a) == 'plus' for a in accounts):
                return [a['email'] for a in ranked if relay_plan(a) == 'pro'][:2]
        selected = [a['email'] for a in ranked if a['email'] == picked]
        if selected or relay_plan(origin) != 'free':
            return selected
    return [a['email'] for a in ranked[:2]]


def pro_limit(account, events):
    """An exact, recent usageLimitExceeded turn can precede quota percentages."""
    if relay_plan(account) != 'pro':
        return False
    now = time.time()
    return any(event.get('failure_kind') in (None, 'usage_limit')
               and now - 600 <= (event.get('completed_at') or 0) <= now + 60
               and (event.get('account_reset_at') or now + 1) > now
               for event in events)


class Service:
    def __init__(self, paths: Paths, query=None, runner=None, executable=None, update_parent_pid=None,
                 location_setup=False, location_root=None):
        from .backup import recover, Backups
        from .credentials import credential_store_lock
        with credential_store_lock(paths.snapshots):
            recover(paths)
        self.paths, self.accounts, self.state = paths, Accounts(paths), State(paths)
        from .remote import Remote
        self.remote = Remote(paths)
        from .account_vault import Vault, VaultError
        try:
            self.vault = Vault(paths.data / 'vault.json')
            self.vault_error = ''
        except (VaultError, OSError) as error:
            # A damaged vault must not stop the program; it simply disables the
            # sign-in shortcuts until the file is dealt with.
            self.vault = None
            self.vault_error = str(error)
        self.executable = executable
        self.location_setup = bool(location_setup)
        self.location_root = Path(location_root) if location_root else paths.root
        self.lock = threading.RLock()
        self.gate = threading.Lock()
        self.stop = threading.Event()
        self.listeners = []
        self.operation = None
        self.last_error = None
        self.last_result = None
        self.recent_results = []
        self._relay_wait_refresh_after = 0.0
        self._roster_schedule = None
        self._relay_wait_attempt_after = 0.0
        self.model_relay = ModelRelay(self.state)
        self.auto_relay_attempt = None
        self._balance_after = {}
        self.auto_relay_retry_after = 0.0
        self._desktop_binding = None
        self._desktop_binding_since = time.time()
        self._external_takeover = None
        self._external_takeover_until = 0.0
        self._terminal_notice = None
        self._terminal_probe_after = {}
        self.hotkey_status = {}
        self._cancel_event = None
        self.desktop_gate = threading.Lock()
        self.login_progress = None
        self.login_result = None
        self._isolated = None
        if self.state.get('login') is not None:
            self.state.update(login=None)
        cleanup(paths.data / 'isolated-login')
        self._login_observation = None
        self._login_cancel = threading.Event()
        self._login_commit = threading.RLock()
        self._mfa_pending = {}
        self._authenticator_pending = {}
        self.query = query or Query(paths, lambda: self.state.get('settings'))
        self.runner = runner or self._powershell
        self.log = logging.getLogger('chatgptnx.' + str(id(self)))
        self.log.setLevel(logging.INFO)
        self.log.propagate = False
        handler = RotatingFileHandler(paths.data / 'run.log', maxBytes=128 * 1024, backupCount=1, encoding='utf-8')
        handler.setFormatter(logging.Formatter('%(asctime)s %(message)s'))
        self.log.addHandler(handler)
        from .multi_agent_usage import MultiAgentUsage
        self.multi_agent_usage = MultiAgentUsage(paths.home, data=paths.data, log=self.log)
        self.diagnostics = Diagnostics(self.log)
        if isinstance(self.query, Query):
            self.query.log = self.log
            removed, failed = self.query.cleanup_orphans()
            if removed or failed:
                self.log.info('query_orphan_cleanup removed=%d failed=%d', removed, failed)
        self.resumer = Continuation(self)
        from .early_anchor import EarlyAnchor
        self.early_anchor = EarlyAnchor(paths, self.accounts.current, self._record_anchor_limits,
                                       self._anchor_allowed, dispatch=self._anchor_dispatch,
                                       query=self.query if isinstance(self.query, Query) else None)
        self.resetter = ResetCredits(paths, self.accounts.current, lambda: self.state.get('settings'),
                                     self._record_reset_limits)
        from .updater import UpdateManager
        self.updater = UpdateManager(paths.root, paths.resources, self.notify,
                                     executable=executable)
        self.backups = Backups(self)
        self.backup_lock = threading.RLock()
        self.update_parent_pid = update_parent_pid
        # Remote exposes only the paired phone projection.
        from .remote_bridge import MobileBridge
        self.remote.bridge = MobileBridge(self)
        if self.state.recovery_path or self.resumer.recovery_path:
            self.last_error = {'id': uuid.uuid4().hex, 'kind': 'recovery', 'target': None,
                'message': '本地状态文件损坏，已保留原文件并恢复；请检查设置与接续记录',
                'created_at': time.time(), 'seen': False}
        self.log.info('service_started version=%s pid=%d', APP_VERSION, os.getpid())

    # Exit statuses emitted by switch_account.ps1 with -ReportFailureCode.
    _SWITCH_FAILURES = {
        40: '账号切换脚本无法初始化',
        41: '无法读取、解密或验证账号快照，请检查快照是否对应目标账号和当前 Windows 用户',
        42: '账号凭据验证失败，请检查目标快照或当前账号状态',
        43: '无法访问或保护账号凭据，请检查文件权限、占用及 Windows 用户是否正确',
        44: '账号凭据正在使用或无法锁定，请稍后重试',
        45: '无法迁移桌面工作区，请检查本地项目和工作区状态',
        46: '无法关闭桌面端，请手动关闭后重试',
        47: '无法重新启动桌面端，请检查桌面端是否可正常启动',
        48: '账号切换失败且未能完成回滚，请先检查当前登录状态',
    }

    def _powershell(self, *args):
        try:
            if not self.paths.ps1.is_file():
                raise RuntimeError('缺少账号切换脚本，请检查 ChatGPTnx 安装')
            if '-To' in args:
                try:
                    snapshot = self.paths.snapshot(args[args.index('-To') + 1])
                except (IndexError, ValueError):
                    raise RuntimeError('目标账号无效') from None
                if not snapshot.is_file():
                    raise RuntimeError('缺少目标账号快照，请重新登录该账号')
        except OSError:
            raise RuntimeError('无法访问账号切换脚本或目标快照，请检查文件权限') from None

        neutral_cwd = os.environ.get('WINDIR') or os.environ.get('SystemRoot')
        # Only a gated switch restores a known snapshot without opening a login UI.
        # Other flows also use -To (for rollback), so the flag alone is insufficient.
        with self.lock:
            switching = (self.operation or {}).get('kind') == 'switch' and '-To' in args
        with nullcontext() if switching else self.remote.account_change():
            try:
                # A relaunched desktop can inherit these handles and outlive the script.
                result = subprocess.run(['powershell.exe', '-NoLogo', '-NoProfile', '-NonInteractive',
                                         '-ExecutionPolicy', 'Bypass', '-File', str(self.paths.ps1),
                                         '-ReportFailureCode', '-AuthFile', str(self.paths.auth),
                                         '-SnapshotDir', str(self.paths.snapshots), *args],
                                        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                        stderr=subprocess.DEVNULL,
                                        timeout=120, creationflags=NO_WINDOW, cwd=neutral_cwd)
            except OSError:
                raise RuntimeError('无法启动 PowerShell 加载账号切换脚本') from None
            except subprocess.TimeoutExpired:
                raise RuntimeError('本地账号操作超时，请检查桌面端和文件占用') from None
        if result.returncode:
            reason = self._SWITCH_FAILURES.get(result.returncode)
            if reason is None:
                reason = f'本地账号操作失败（退出码 {result.returncode}）；请检查脚本是否可加载及文件占用'
            raise RuntimeError(reason)

    def notify(self):
        for listener in tuple(self.listeners):
            try:
                listener()
            except Exception:
                self.log.warning('listener_failed')

    def phase(self, message):
        with self.lock:
            if self.operation:
                self.operation['phase'] = message
        self.notify()

    def begin(self, kind, target, job, allow_adding=False, allow_reauth=False, refresh_after=False,
              background=False, interruptible=False, cancel_event=None, source=None, previous=None):
        def blocked():
            flow = self._isolated
            return flow and not (
                kind in (flow.kind + '_cancel', flow.kind + '_finish') or
                kind == 'switch' and source in ('auto', 'auto-limit', 'recovery') or
                kind == 'refresh' and background or kind == 'terminal-relay')
        if blocked():
            return {'ok': False, 'error': '请先完成或取消当前登录'}
        if self.state.get('adding') and not allow_adding:
            return {'ok': False, 'error': '请先完成或取消添加账号'}
        if self.state.get('reauth') and not allow_reauth:
            return {'ok': False, 'error': '请先完成或取消重新登录'}
        if not self.gate.acquire(blocking=False):
            with self.lock:
                maintenance = bool(self.operation and (self.operation.get('background')
                                                        or self.operation.get('interruptible')))
                if not background and maintenance and self._cancel_event:
                    self._cancel_event.set()
            # A foreground click may arrive just after show() asked automatic
            # maintenance to stop. Waiting here blocks only the bridge worker,
            # never the WebView UI thread, and makes that click deterministic.
            if background or not maintenance or not self.gate.acquire(timeout=2.5):
                return {'ok': False, 'error': '当前操作尚未完成'}
        # Recheck after acquiring the gate: another workflow may have started
        # while this request was waiting for interruptible maintenance.
        if blocked() or self.stop.is_set() or (self.state.get('adding') and not allow_adding) or (self.state.get('reauth') and not allow_reauth):
            self.gate.release()
            return {'ok': False, 'error': '状态已变化，请重新打开操作页'}
        changing = kind in ('add_start','add_cancel','add_finish','adopt',
                            'reauth_start','reauth_cancel','reauth_finish','restore','remove')
        if changing:
            self.remote.begin_change()
        ident = uuid.uuid4().hex
        cancel_event = cancel_event or threading.Event()
        started_at = time.time()
        with self.lock:
            self.operation = {'id': ident, 'kind': kind, 'target': target, 'phase': '准备中',
                              'started_at': started_at, 'background': bool(background),
                              'interruptible': bool(interruptible), 'source': source,
                              'previous': previous}
            self._cancel_event = cancel_event
            self.last_error = None
            # Keep the last terminal result while a follow-up refresh runs.
        self.notify()

        def settled_target():
            # A relay round may resolve a different target than the ranked first
            # candidate; the reported result always names the account it used.
            return (self.operation or {}).get('target') or target

        def work():
            resume_ready = False
            try:
                job()
                resume_ready = kind == 'switch' and bool(self.operation.get('resume_session_id'))
                with self.lock:
                    self.last_result = {'id': ident, 'kind': kind, 'target': settled_target(),
                                        'ok': True,
                                        'source': source, 'previous': previous,
                                        'resume_session_id': self.operation.get('resume_session_id'),
                                        'message': self.operation.get('message'),
                                        'started_at': started_at, 'finished_at': time.time()}
                    if source in ('auto', 'auto-limit'):
                        self.auto_relay_retry_after = 0.0
                if refresh_after and not self.stop.is_set():
                    self.phase('更新当前账号额度')
                    try:
                        self._refresh(self.accounts.current(), cancel_event)
                    except Exception as error:
                        # The account transaction is already committed. A quota
                        # read failure must not trigger another account switch.
                        self.log.warning('post_commit_refresh_failed type=%s', type(error).__name__)
                        with self.lock:
                            self.last_error = {'id': ident, 'kind': 'refresh', 'target': target,
                                'message': '账号操作已完成，额度更新失败；可单独刷新额度',
                                'created_at': time.time(), 'seen': False}
                self.log.info('operation_completed kind=%s source=%s', kind, source or 'direct')
            except Exception as error:
                self.diagnostics.operation_failed(kind, error)
                message = str(error) if isinstance(error, (ValueError, RuntimeError)) else '操作失败；原数据未被主动删除，请重试'
                with self.lock:
                    self.last_error = {'id': ident, 'kind': kind, 'target': settled_target(),
                                       'message': message[:180],
                                       'code': getattr(error, 'code', None),
                                       'created_at': time.time(), 'seen': False}
                    self.last_result = {'id': ident, 'kind': kind, 'target': settled_target(),
                                        'ok': False,
                                        'source': source, 'previous': previous,
                                        'resume_session_id': self.operation.get('resume_session_id'),
                                        'started_at': started_at, 'finished_at': time.time()}
                    if source in ('auto', 'auto-limit'):
                        self.auto_relay_retry_after = time.monotonic() + 15
                self.log.warning('operation_failed kind=%s source=%s type=%s',
                                 kind, source or 'direct', type(error).__name__)
            finally:
                with self.lock:
                    if self.last_result and self.last_result['id'] == ident:
                        self.recent_results = (self.recent_results + [copy.deepcopy(self.last_result)])[-8:]
                    if changing:
                        self.remote.end_change()
                    self.operation = None
                    self._cancel_event = None
                self.gate.release()
                # The worker may have consumed committed()'s pulse while the switch was active.
                if resume_ready:
                    self.resumer.wake.set()
                self.notify()
        threading.Thread(target=work, daemon=True, name='nx-' + kind).start()
        return {'ok': True, 'accepted': True, 'operation_id': ident, 'source': source}

    @property
    def relay_pick(self):
        return self.state.get('relay_pick')

    @relay_pick.setter
    def relay_pick(self, email):
        self.state.update(relay_pick=email)

    def get_data(self):
        cache = self.state.get('cache')
        meta = self.state.get('account_meta', {})
        emails = self.accounts.all()
        indexed = {a['email']: a for a in cache.get('accounts', [])}
        accounts = []
        current_email = self.accounts.current()
        subscriptions = self.state.get('subscriptions', {})
        for email in emails:
            item = copy.deepcopy(indexed.get(email, {'email': email, 'ok': False, 'err': '等待首次查询', 'windows': [], 'plan': 'unknown'}))
            if isinstance(self.query, Query):
                policy = self.query.status(email, email == current_email)
                if not policy.get('ready', True):
                    from .diagnostics_http import message
                    item.update(policy, ok=False, err=message(policy.get('error_code')))
            item['alias'] = meta.get(email, {}).get('alias', '')
            auth_path = self.paths.auth if current_email == email else self.paths.snapshot(email)
            item['identity_key'] = account_identity_key(auth_path, email)
            item['activity_key'] = activity_identity_key(auth_path, email)
            # Whether this account can be exported from its own detail page.
            item['credential_ready'] = bool(identity(auth_path)[0])
            item['reset_attempt'] = self.resetter.pending(email)
            from .subscription import from_credential
            subscription = subscriptions.get(email)
            if not subscription or subscription.get('identity_key') != item['identity_key']:
                subscription = from_credential(auth_path)
            item['membership'] = subscription
            item['manual_subscription_date'] = meta.get(email, {}).get('subscription_date')
            accounts.append(item)
        with self.lock:
            raw_op = copy.deepcopy(self.operation)
            terminal_notice = self._terminal_notice[1] if self._terminal_notice else ''
        if raw_op:
            # Local stage durations stay in run.log and the continuation journal;
            # the panel and the mobile status never receive them.
            for key in OPERATION_LOCAL_ONLY:
                raw_op.pop(key, None)
        op = None if raw_op and raw_op.get('background') else raw_op
        try:
            from .desktop import chatgpt_running
            app_running = chatgpt_running()
        except Exception:
            app_running = True
        # Onboarding hint: an account is logged into the desktop app but the
        # roster is still empty (or does not contain it yet).
        pending = None
        if not emails:
            logged_in = identity(self.paths.auth)[0]
            if logged_in:
                pending = logged_in
        hotkeys = self.resolved_hotkeys(emails)
        add_state = self.state.get('adding')
        add_login_status = self._add_login_status(add_state, emails)
        settings = self.state.get('settings')
        picked = self.relay_pick
        if picked and (picked not in emails or picked == current_email or
                       any(a['email'] == picked and relay_plan(a) == 'free' for a in accounts)):
            self.relay_pick = picked = None
        settings['relay_pick'] = picked
        excluded = set(settings.get('auto_relay_excluded') or [])
        ranked_all = relay_candidates(accounts, None)
        # One exclusion set for both the suggestion and the automatic action.
        recommended, automatic = relay_choices(self._relay_roster(accounts), current_email, settings, self.model_relay)
        origin = next((a for a in accounts if a['email'] == current_email), {})
        unavailable = (current_email and settings.get('auto_relay') and current_email not in excluded
                       and not raw_op and not add_state and not self.state.get('reauth')
                       and not recommended and not automatic and fresh_windows(origin)
                       and relay_exhaustion(origin) and origin.get('quota_credential')
                       and origin['quota_credential'] == fingerprint(self.paths.auth)
                       and all(a['email'] in excluded or fresh_windows(a) or a.get('paused')
                               or a.get('error_code') == 'reauth_required' for a in accounts))
        return {'version': APP_VERSION, 'updated': cache.get('updated'), 'accounts': accounts,
                'monitor_health': self.diagnostics.snapshot()['monitor'],
                'current': current_email, 'operation': op,
                'switching': op['target'] if op and op['kind'] == 'switch' else None,
                'refreshing': bool(op and op['kind'] == 'refresh'),
                'background_refreshing': bool(raw_op and raw_op.get('background')),
                'login': self.state.get('login'),
                'adding': bool(add_state), 'add_state': add_state,
                'add_login_status': add_login_status,
                'reauth': self.state.get('reauth'),
                'login_progress': copy.deepcopy(self.login_progress),
                'login_result': copy.deepcopy(self.login_result),
                'update': self.updater.snapshot(),
                'last_error': self.visible_error(), 'last_result': copy.deepcopy(self.last_result),
                'recent_results': copy.deepcopy(self.recent_results),
                'hotkeys': [{'email': email, 'shortcut': hotkeys.get(email),
                             'registered': self.hotkey_status.get(email)} for email in emails],
                'settings': settings, 'relay_wait': self.state.get('relay_wait'),
                'terminal_relay': {'notice': terminal_notice} if terminal_notice else {},
                'relay_email': recommended.get('email') if recommended else None,
                'auto_relay_email': automatic[0] if automatic and current_email not in excluded else None,
                'relay_order': [a['email'] for a in ranked_all],
                'chatgpt_running': app_running,
                'pending': pending, 'location': self._location_state(),
                'usage_revision': self.state.get('usage_revision', 0),
                'vault': self.vault_public(),
                'vault_error': self.vault_error,
                'mfa_pending': self.mfa_public(),
                'resume': self.resumer.summary(current_email if unavailable else None)}

    @staticmethod
    def _browser_login_options(browser_mode, browser_opener):
        if browser_mode not in BROWSER_MODES:
            return None, '浏览器打开方式无效'
        if browser_mode == BROWSER_EXTERNAL:
            browser_opener = browser_opener or open_default_browser
            if not callable(browser_opener):
                return None, '未指定明确的浏览器打开方式'
        else:
            browser_opener = None
        return {'browser_mode': browser_mode, 'browser_opener': browser_opener}, None

    # ---- account vault -------------------------------------------------
    def vault_public(self):
        """Roster for the panel: no password, no secret, only a live code."""
        if self.vault is None:
            return []
        from . import mfa_migration
        rows = []
        for item in self.vault.public():
            row = {**item, 'code': '', 'remain': 0, 'code_expires_at': 0}
            entry = self.vault.get(item['email'])
            if entry is not None and entry.secret:
                try:
                    row.update(mfa_migration.code_snapshot(entry.secret))
                except Exception:
                    pass
            rows.append(row)
        return rows

    def vault_secret(self, payload):
        payload = payload if isinstance(payload, dict) else {}
        if self.vault is None:
            return {'ok': False, 'error': self.vault_error or '账号库不可用'}
        entry = self.vault.get(payload.get('email'))
        if entry is None:
            return {'ok': False, 'error': '没有这个账号的记录'}
        field = payload.get('field') or 'password'
        if field not in ('password', 'secret', 'exchange_code', 'exchange_url', 'recovery_codes'):
            return {'ok': False, 'error': '没有这一项资料'}
        value = getattr(entry, field)
        if not value:
            return {'ok': False, 'error': '没有保存这一项'}
        return {'ok': True, 'value': value}

    def vault_import(self, payload):
        from .account_vault import parse_line, VaultError
        from .totp import TotpError
        payload = payload if isinstance(payload, dict) else {}
        if self.vault is None:
            return {'ok': False, 'error': self.vault_error or '账号库不可用'}
        records, errors = [], []
        for number, line in enumerate(str(payload.get('text') or '').splitlines(), 1):
            line = line.strip()
            if not line:
                continue
            try:
                records.append(parse_line(line))
            except (VaultError, TotpError):
                errors.append(number)
        if not records:
            return {'ok': False, 'error': '没有可导入的账号，请检查填写格式', 'lines': errors}
        try:
            self.vault.put_many(records)
        except (OSError, ValueError):
            return {'ok': False, 'error': '账号库保存失败，请重试'}
        self.notify()
        return {'ok': True, 'added': len(records), 'skipped': len(errors), 'lines': errors}

    def vault_fill_preview(self, payload):
        from .vault_fill import FillError, fill
        payload = payload if isinstance(payload, dict) else {}
        if self.vault is None:
            return {'ok': False, 'error': self.vault_error or '账号库不可用'}
        try:
            return fill(payload.get('text') or '', accounts=self.accounts.all(), vault=self.vault,
                        replace=payload.get('replace') is True)
        except FillError as error:
            return {'ok': False, 'error': str(error)}

    def vault_fill_apply(self, payload):
        from .vault_fill import FillError, fill
        payload = payload if isinstance(payload, dict) else {}
        if self.vault is None:
            return {'ok': False, 'error': self.vault_error or '账号库不可用'}
        try:
            result = fill(payload.get('text') or '', accounts=self.accounts.all(), vault=self.vault,
                          replace=payload.get('replace') is True, commit=True)
        except FillError as error:
            return {'ok': False, 'error': str(error)}
        if result['written']:
            self.notify()
        return result

    # ---- single-account transfer (account detail page) -----------------
    def _account_call(self, action, payload):
        from .account_transfer import TransferError
        payload = payload if isinstance(payload, dict) else {}
        try:
            return action(payload)
        except TransferError as error:
            return {'ok': False, 'error': str(error)}
        except (ValueError, KeyError, TypeError):
            return {'ok': False, 'error': '操作未完成，请重试'}
        except OSError:
            return {'ok': False, 'error': '读写未完成，请检查文件后重试'}

    def account_credential_text(self, payload):
        from .account_transfer import credential_text
        return self._account_call(
            lambda item: {'ok': True, 'document': credential_text(self, item.get('email'))}, payload)

    def account_login_line(self, payload):
        from .account_transfer import login_line
        return self._account_call(
            lambda item: {'ok': True, 'text': login_line(self, item.get('email'))}, payload)

    def account_import_login(self, payload):
        from .account_transfer import import_login
        return self._account_call(
            lambda item: import_login(self, item.get('email'), item.get('text')), payload)

    def account_import_credential(self, payload):
        from .account_transfer import import_credential
        return self._account_call(
            lambda item: import_credential(self, item.get('email'), item.get('paths')), payload)

    def vault_save(self, payload):
        from .account_vault import material_fields, VaultError
        from .totp import TotpError
        payload = payload if isinstance(payload, dict) else {}
        if self.vault is None:
            return {'ok': False, 'error': self.vault_error or '账号库不可用'}
        try:
            fields = material_fields(payload.get('material') or '', payload.get('exchange_url') or '')
            if payload.get('password'):
                fields['password'] = payload['password']
            if payload.get('recovery_codes'):
                fields['recovery_codes'] = payload['recovery_codes']
            if payload.get('create_only'):
                if not fields.get('password'):
                    raise VaultError('请输入密码')
                if payload.get('material') and 'secret' not in fields:
                    raise VaultError('请填写验证器密钥，或将此项留空')
                if any(email.lower() == str(payload.get('email')).strip().lower() for email in self.accounts.all()):
                    raise VaultError('这个账号已在列表中')
                if self.vault.get(payload.get('email')):
                    return {'ok': False, 'existing': True, 'error': '这个邮箱已有登录资料'}
            self.vault.put(payload.get('email'), create_only=bool(payload.get('create_only')), **fields)
        except (VaultError, TotpError) as error:
            return {'ok': False, 'error': str(error)}
        except (OSError, ValueError):
            return {'ok': False, 'error': '保存未完成，请重试'}
        self.notify()
        return {'ok': True}

    def authenticator_preview(self, payload):
        from .authenticator_import import parse_uri, read_images, combine, ImportError
        payload = payload if isinstance(payload, dict) else {}
        if self.vault is None:
            return {'ok': False, 'error': self.vault_error or '账号库不可用'}
        try:
            if payload.get('paths'):
                accounts = read_images(payload['paths'])
            else:
                accounts = combine([parse_uri(payload.get('text') or '')])
        except ImportError as error:
            return {'ok': False, 'error': str(error)}
        except Exception:
            return {'ok': False, 'error': '二维码读取未完成，请重新选择图片'}
        with self.lock:
            roster = {email.lower(): email for email in self.accounts.all()}
            rows, candidates = [], {}
            for entry in accounts:
                labels = entry.emails
                distinct = {label.lower() for label in labels}
                email = roster.get(labels[0].lower()) if len(distinct) == 1 else None
                source = labels[0] if labels else entry.name or '未标邮箱'
                if not entry.is_chatgpt:
                    problem = '非 ChatGPT 验证器'
                elif len(distinct) > 1:
                    problem = '二维码包含多个邮箱'
                elif not labels:
                    problem = '二维码未标邮箱'
                elif not email:
                    problem = '未找到对应账号'
                else:
                    problem = ''
                if problem:
                    rows.append({'source': source, 'problem': problem})
                    continue
                if email in candidates:
                    row, secret = candidates[email]
                    if secret != entry.secret:
                        row['problem'] = '同一邮箱有多个验证器'
                    continue
                old = self.vault.get(email)
                row = {'id': str(len(rows)), 'source': source, 'email': email,
                       'replaces': bool(old and old.secret)}
                candidates[email] = row, entry.secret
                rows.append(row)

            entries = {row['id']: {'email': email, 'secret': secret}
                       for email, (row, secret) in candidates.items() if not row.get('problem')}
            token = uuid.uuid4().hex
            now = time.time()
            self._authenticator_pending = {key: item for key, item in self._authenticator_pending.items()
                                            if item['expires_at'] > now}
            self._authenticator_pending[token] = {'entries': entries, 'expires_at': now + 900}
        return {'ok': True, 'token': token, 'rows': rows}

    def authenticator_commit(self, payload):
        payload = payload if isinstance(payload, dict) else {}
        if self.vault is None:
            return {'ok': False, 'error': self.vault_error or '账号库不可用'}
        token = payload.get('token')
        with self.lock:
            pending = self._authenticator_pending.get(token) if isinstance(token, str) else None
            if not pending or pending['expires_at'] <= time.time():
                return {'ok': False, 'error': '请重新选择二维码图片'}
            selections = payload.get('selections')
            if not isinstance(selections, list) or not selections:
                return {'ok': False, 'error': '请至少选择一个账号'}
            records, seen = [], set()
            roster = {email.lower() for email in self.accounts.all()}
            for selection in selections:
                index = selection.get('id') if isinstance(selection, dict) else None
                record = pending['entries'].get(index) if isinstance(index, str) else None
                if (not record or index in seen or selection.get('email') != record['email']
                        or record['email'].lower() not in roster):
                    return {'ok': False, 'error': '请重新核对所选账号'}
                records.append(record)
                seen.add(index)
            try:
                self.vault.put_many(records)
            except (ValueError, OSError):
                return {'ok': False, 'error': '验证器保存未完成，请重试'}
            del self._authenticator_pending[token]
        self.notify()
        return {'ok': True, 'imported': len(records)}

    def authenticator_cancel(self, token=None):
        with self.lock:
            if token is None:
                self._authenticator_pending.clear()
            elif isinstance(token, str):
                self._authenticator_pending.pop(token, None)
        return {'ok': True}

    def vault_open_exchange(self, payload):
        from .account_vault import _url
        payload = payload if isinstance(payload, dict) else {}
        entry = self.vault.get(payload.get('email')) if self.vault else None
        if not entry or not entry.exchange_url:
            return {'ok': False, 'error': '没有保存兑换链接'}
        try:
            import webbrowser
            opened = webbrowser.open(_url(entry.exchange_url))
        except Exception:
            opened = False
        return {'ok': bool(opened), **({} if opened else {'error': '未能打开兑换链接，请复制后打开'})}

    def mfa_public(self):
        now = time.time()
        with self.lock:
            self._mfa_pending = {token: item for token, item in self._mfa_pending.items()
                                 if item['expires_at'] > now}
            return [self._mfa_display(token, item, now) for token, item in self._mfa_pending.items()]

    @staticmethod
    def _mfa_display(token, item, now):
        from .mfa_migration import code_snapshot
        return {'email': item['email'], 'token': token, 'expires_at': item['expires_at'],
                'account_matched': item['account_matched'], **code_snapshot(item['secret'], at=now)}

    def _stage_mfa(self, email, secret, *, source, matched=True):
        with self.lock:
            if source == 'imported':
                if email not in {saved.lower() for saved in self.accounts.all()}:
                    return {'ok': False, 'error': '请先登录并保存该账号'}
            elif email != str(self.accounts.current() or '').lower():
                return {'ok': False, 'error': '请先切换到这个账号，再打开安全设置'}
            token, now = uuid.uuid4().hex, time.time()
            item = {'email': email, 'secret': secret, 'expires_at': now + 900,
                    'source': source, 'account_matched': matched}
            self._mfa_pending[token] = item
            return {'ok': True, **self._mfa_display(token, item, now)}

    def mfa_preview_images(self, payload):
        from .authenticator_import import read_images, ImportError
        from .account_vault import _clean_email, VaultError
        payload = payload if isinstance(payload, dict) else {}
        if self.vault is None:
            return {'ok': False, 'error': self.vault_error or '账号库不可用'}
        try:
            email = _clean_email(payload.get('email')).lower()
            accounts = read_images(payload.get('paths') or [])
        except (ImportError, VaultError) as error:
            return {'ok': False, 'error': str(error)}
        matches = [entry for entry in accounts if entry.is_chatgpt and
                   {label.lower() for label in entry.emails} == {email}]
        if matches and len({entry.secret for entry in matches}) == 1:
            return self._stage_mfa(email, matches[0].secret, source='imported')
        if len(accounts) == 1 and accounts[0].is_chatgpt and not accounts[0].emails:
            return self._stage_mfa(email, accounts[0].secret, source='imported', matched=False)
        return {'ok': False, 'error': '请选择此账号的 ChatGPT 验证器二维码'}

    def mfa_preview(self, payload):
        from .totp import normalize_secret, TotpError
        payload = payload if isinstance(payload, dict) else {}
        email = str(payload.get('email') or '').strip().lower()
        if self.vault is None:
            return {'ok': False, 'error': self.vault_error or '账号库不可用'}
        try:
            secret = normalize_secret(payload.get('secret'))
        except TotpError as error:
            return {'ok': False, 'error': str(error)}
        return self._stage_mfa(email, secret, source='enrolled')

    def mfa_commit(self, payload):
        payload = payload if isinstance(payload, dict) else {}
        email = str(payload.get('email') or '').strip().lower()
        token = payload.get('token')
        if self.vault is None:
            return {'ok': False, 'error': self.vault_error or '账号库不可用'}
        with self.lock:
            item = self._mfa_pending.get(token) if isinstance(token, str) else None
            if not item or item['expires_at'] <= time.time() or item['email'] != email:
                return {'ok': False, 'error': '请重新读取验证器二维码'}
            if payload.get('confirmed') is not True:
                return {'ok': False, 'error': '请先核对验证码'}
            fields = {'secret': item['secret']}
            if item['source'] == 'imported':
                roster = {saved.lower(): saved for saved in self.accounts.all()}
                if email not in roster:
                    return {'ok': False, 'error': '请先登录并保存该账号'}
                target = roster[email]
            else:
                if email != str(self.accounts.current() or '').lower() or self.desktop_transitioning():
                    return {'ok': False, 'error': '当前账号已变化，请切回后继续'}
                target = email
                fields.update(secret_source='enrolled', migrated_at=time.time(), exchange_code='',
                              exchange_url='', recovery_codes=str(payload.get('recovery_codes') or ''))
            try:
                self.vault.put(target, **fields)
            except (OSError, ValueError):
                return {'ok': False, 'error': '保存未完成，请重试'}
            del self._mfa_pending[token]
        self.notify()
        return {'ok': True}

    def mfa_cancel(self, payload):
        payload = payload if isinstance(payload, dict) else {}
        email, token = str(payload.get('email') or '').lower(), payload.get('token')
        with self.lock:
            self._mfa_pending = {key: item for key, item in self._mfa_pending.items()
                                 if item['email'] != email or (token is not None and key != token)}
        return {'ok': True}

    def vault_forget(self, payload):
        payload = payload if isinstance(payload, dict) else {}
        if self.vault is None:
            return {'ok': False, 'error': self.vault_error or '账号库不可用'}
        removed = self.vault.forget(payload.get('email'))
        self.notify()
        return {'ok': True, 'removed': bool(removed)}


    def get_diagnostics(self):
        """Preview only: creates no file and never reads credential/log bodies."""
        data = self.get_data()
        result = {'version': APP_VERSION, 'generated_at': int(time.time()),
                  'auto_relay': data['settings']['auto_relay'],
                  'task_continuation': data['settings']['task_continuation'],
                  **self.diagnostics.snapshot(),
                  'accounts': [query_summary(a, i + 1) for i, a in enumerate(data['accounts'])]}
        return {'ok': True, 'text': json.dumps(result, ensure_ascii=False, indent=2, allow_nan=False)}

    def retry_query(self, email):
        if email not in self.accounts.all():
            return {'ok': False, 'error': '账号不存在'}
        def work():
            if isinstance(self.query, Query):
                if not self.query.resume(email):
                    raise RuntimeError('查询仍暂停，请检查保护状态、登录状态或等待冷却结束')
            self._refresh(email)
        return self.begin('refresh', email, work, interruptible=True)

    def _query_ready(self, email, current):
        return not isinstance(self.query, Query) or self.query.ready(email, email == current)

    def _query_ready_or_known(self, email, current, account):
        if self._query_ready(email, current):
            return True
        if not isinstance(self.query, Query):
            return False
        policy = self.query.status(email, email == current)
        return usable_windows({**account, **policy, 'ok': False})

    def visible_error(self):
        with self.lock:
            error = self.last_error
            if not error or error.get('seen') or time.time() - error.get('created_at', time.time()) >= 86400:
                return None
            return copy.deepcopy(error)

    def dismiss_error(self, error_id):
        with self.lock:
            if self.last_error and self.last_error.get('id') == error_id:
                self.last_error['seen'] = True
        self.notify()
        return {'ok': True}

    def get_resume_details(self):
        return self.resumer.details()

    def clear_resume_history(self):
        return self.resumer.clear_history()

    def mark_resume_seen(self, session_id):
        return self.resumer.mark_seen(session_id)

    def retry_resume_task(self, revision, thread_id, confirm=False):
        if self.desktop_transitioning():
            return {'ok': False, 'error': '账号操作尚未完成，请稍后重试'}
        return self.resumer.retry_task(revision, thread_id, confirm)

    def desktop_transitioning(self):
        operation = self.operation
        if self._isolated_login_active():
            return bool(operation and operation['kind'] in ('switch', 'adopt'))
        return bool(self.state.get('adding') or self.state.get('reauth') or
                    operation and operation['kind'] in
                    ('switch', 'add_start', 'add_cancel', 'add_finish', 'adopt',
                     'reauth_start', 'reauth_cancel', 'reauth_finish'))

    def _serialize_desktop(self, work):
        with self.desktop_gate:
            work()

    def _add_login_status(self, pending=None, emails=None):
        """Describe the external desktop login without persisting its identity."""
        pending = self.state.get('adding') if pending is None else pending
        if not pending or pending.get('phase') != 'login':
            return 'inactive'
        email, account_id = identity(self.paths.auth)
        if not email or not account_id:
            return 'waiting'
        if email == pending.get('previous'):
            return 'unchanged'
        if pending.get('target') and email.lower() != pending['target'].lower():
            return 'wrong'
        if email in (emails if emails is not None else self.accounts.all()):
            return 'existing'
        return 'ready'

    def _record_current(self):
        self.state.change('cache', lambda cache: {**cache, 'current': self.accounts.current()})

    def _login_pending(self):
        reauth = self.state.get('reauth')
        if reauth:
            return 'reauth', reauth
        return 'adding', self.state.get('adding')

    def _login_status(self, kind, pending):
        if not pending or pending.get('phase') != 'login':
            return 'inactive'
        actual = identity(self.paths.auth)
        if not all(actual):
            return 'waiting'
        if kind == 'reauth':
            return 'ready' if actual == identity(self.paths.snapshot(pending['email'])) else 'wrong'
        return self._add_login_status(pending)

    def _login_message(self, status):
        return {'waiting': '等待登录',
                'ready': '正在核对账号',
                'wrong': '登录账号与目标账号不一致',
                'existing': '账号已存在',
                'unchanged': '仍是原账号',
                'inactive': '正在准备登录窗口'}.get(status, '等待完成登录')

    def tick_login(self, now=None):
        """Only an explicit pending workflow can trigger an automatic commit.

        Debounce actual credential bytes, serialize with manual actions, bound
        retries, and leave cancelled/denied workflows for deliberate user action.
        """
        now = time.monotonic() if now is None else now
        flow = self._isolated
        if flow:
            if flow.cancel.is_set() and not self.operation:
                return bool(self._cancel_isolated(flow).get('accepted'))
            if self.operation or flow.retry or self.stop.is_set():
                return False
            with self._login_commit:
                if flow is not self._isolated or self.operation:
                    return False
                if not flow.raw and not flow.failure:
                    try:
                        flow.raw = flow.session.poll()
                    except Exception:
                        flow.failure = True
                if not flow.raw and not flow.failure:
                    return False
            return bool(self._finish_isolated(flow, True).get('accepted'))
        kind, pending = self._login_pending()
        if not pending:
            self._login_observation = None
            self.login_progress = None
            return False
        status = self._login_status(kind, pending)
        key = (kind, pending.get('id'), pending.get('email'), pending.get('previous'),
               status, fingerprint(self.paths.auth))
        with self.lock:
            observed = self._login_observation
            if not observed or observed['key'] != key:
                self._login_observation = observed = {
                    'key': key, 'since': now, 'attempts': 0, 'next': now, 'blocked': False}
                self.login_progress = {'kind': kind, 'status': status,
                                       'message': self._login_message(status)}
                self.notify()
            if (status != 'ready' or self.operation or observed['blocked'] or self.stop.is_set() or self._login_cancel.is_set()
                    or now - observed['since'] < 2 or now < observed['next'] or observed['attempts'] >= 3):
                return False
            observed['attempts'] += 1
            observed['next'] = now + 60
        result = self.reauth_finish(automatic=True) if kind == 'reauth' else self.add_finish(automatic=True)
        return bool(result.get('accepted'))

    def _complete_login(self, kind, pending, expected, digest, cancel):
        key = 'reauth' if kind == 'reauth' else 'adding'
        def unchanged():
            if (cancel.is_set() or self._login_cancel.is_set() or self.stop.is_set()
                    or self.state.get(key) != pending or identity(self.paths.auth) != expected
                    or fingerprint(self.paths.auth) != digest):
                raise RuntimeError('登录操作已取消或账号发生变化；尚未保存')
        unchanged()
        target = pending.get('target') if kind == 'adding' else pending.get('email')
        if target and target.lower() != str(expected[0] or '').lower():
            raise RuntimeError('登录的账号与所选账号不一致，请确认后重试')
        verified_bytes = read_credential_bytes(self.paths.auth)
        if hashlib.sha256(verified_bytes).hexdigest() != digest:
            raise RuntimeError('登录凭据正在变化，请稍后重试')
        self.phase('自动验证登录身份')
        with self.lock:
            self.login_progress = {'kind': kind, 'status': 'checking', 'message': '正在验证并保存登录'}
        # Query uses the live credential explicitly; a new account need not be
        # present in the roster before its server identity has been verified.
        checked = self.query.run(expected[0], True, cancel=cancel)
        unchanged()
        if not checked.get('ok') and not checked.get('identity_verified'):
            code = checked.get('error_code')
            blocked = code in ('reauth_required', 401, 403, 'identity_mismatch',
                               'credential_unreadable', 'query_policy_unavailable')
            message = ('登录验证被拒绝，请确认账号后重新登录' if blocked else
                       '已检测到登录，联网验证暂未完成；可重试验证')
            with self.lock:
                if self._login_observation:
                    self._login_observation['blocked'] = blocked
                    delay = max(60, (checked.get('retry_at') or time.time()) - time.time())
                    self._login_observation['next'] = time.monotonic() + delay
                self.login_progress = {'kind': kind, 'status': 'blocked' if blocked else 'retry',
                                       'message': message}
            raise RuntimeError(message)
        unchanged()
        self.phase('保存已验证的登录')
        # Save the exact bytes verified above, never reread a different login
        # inside the snapshot helper after the network request has finished.
        with self._login_commit:
            unchanged()
            with self.lock:
                self.operation['interruptible'] = False
            with credential_store_lock(self.paths.snapshots):
                unchanged()
                write_credential_bytes(self.paths.snapshot(expected[0]), verified_bytes)
                if identity(self.paths.snapshot(expected[0])) != expected:
                    raise RuntimeError('保存后的账号身份不一致，请保留登录流程并重试')
            if kind == 'adding':
                self._activate_login(expected[0])
            self.state.update(**{key: None})
        if checked.get('ok'):
            checked.update(email=expected[0], **credential_metadata(self.paths.auth))
            self._store_quota(checked)
        self._record_current()
        if self.vault is not None and self.vault.get(expected[0]):
            try:
                self.vault.record_login(expected[0], 'ok')
            except OSError:
                self.log.warning('vault_login_result_save_failed')
        with self.lock:
            self.login_progress = None
            self.login_result = {'id': uuid.uuid4().hex, 'kind': kind, 'email': expected[0],
                'message': '登录已验证并保存' if checked.get('ok') else '登录已保存，额度暂未更新',
                'quota_ok': bool(checked.get('ok'))}

    def check_update(self):
        return self.updater.check()

    def download_update(self):
        return self.updater.download()

    def cancel_update_download(self):
        return self.updater.cancel_download()

    def install_update(self):
        if not self.gate.acquire(blocking=False):
            return {'ok': False, 'error': '请等待当前账号操作完成后更新'}
        desktop_locked = self.desktop_gate.acquire(blocking=False)
        committed = False
        try:
            resume = self.resumer.summary() or {}
            if (not desktop_locked or self._isolated_login_active() or self.operation or self.state.get('adding') or self.state.get('reauth')
                    or resume.get('phase') in ('switching', 'resuming') or self.stop.is_set()):
                return {'ok': False, 'error': '请完成登录、切号或任务接续后再更新'}
            result = self.updater.install(self.update_parent_pid or os.getpid())
            if result.get('ok'):
                self.stop.set()
                committed = True
            return result
        except Exception:
            return {'ok': False, 'error': '无法启动更新程序；当前版本继续运行'}
        finally:
            # Freeze the coordinator until process exit after launching helper.
            if not committed:
                if desktop_locked:
                    self.desktop_gate.release()
                self.gate.release()

    def _store_quota(self, value, preserve_resets=False):
        stored = None
        # A read that did not confirm the reset entitlement (a preflight, or a
        # detail request that failed) keeps the last confirmed pair untouched.
        keep_details = preserve_resets or value.get('reset_details_skipped') is True
        def merge(cache):
            nonlocal stored
            accounts = cache.get('accounts', [])
            previous = next((a for a in accounts if a.get('email') == value['email']), {})
            incoming = dict(value)
            if keep_details:
                incoming.pop('banked_resets', None)
                incoming.pop('reset_details_fetched_at', None)
                # A read that carries its own detail warning describes the
                # current state better than the warning already stored.
                if ('query_warning' not in value and
                        (previous.get('query_warning') or {}).get('scope') == 'reset_credits'):
                    incoming['query_warning'] = previous['query_warning']
            stored = merge_quota(previous, incoming)
            cache['accounts'] = [stored if a.get('email') == value['email'] else a for a in accounts]
            if not previous:
                cache['accounts'].append(stored)
            return cache
        self.state.change('cache', merge)
        return copy.deepcopy(stored)

    def _roster_due(self, interval, updated):
        now = time.monotonic()
        schedule = self._roster_schedule
        if not schedule or schedule[0] != interval:
            elapsed = max(0, time.time() - (updated or 0))
            self._roster_schedule = (interval, now + max(0, interval - elapsed))
        return now >= self._roster_schedule[1]

    def _schedule_roster(self, success):
        interval = max(60, int(self.state.get('settings')['poll_minutes']) * 60)
        self._roster_schedule = (interval, time.monotonic() + (interval if success else min(interval, 300)))

    def _refresh(self, targets=None, cancel=None, recover_network=False, preflight=False, *, roster=False):
        emails = self.accounts.all()
        current = self.accounts.current()
        if targets is None:
            targets = ([current] if current in emails else []) + [email for email in emails if email != current]
        elif isinstance(targets, str):
            targets = [targets]
        else:
            targets = list(dict.fromkeys(email for email in targets if email in emails))
        settings = self.state.get('settings')
        count = 0
        results = {}
        probe = None
        if recover_network and isinstance(self.query, Query):
            statuses = {email: self.query.status(email, email == current) for email in targets}
            if any(not status['ready'] and status['error_code'] in ('network', 'timeout')
                   for status in statuses.values()):
                probe = next((email for email in targets if statuses[email]['ready'] or
                              self.query.recover_network(email, email == current)), None)
        batches = [[probe], [email for email in targets if email != probe]] if probe else [targets]
        with ThreadPoolExecutor(max_workers=min(2, max(1, int(settings['query_workers'])))) as pool:
            for batch in batches:
                paths = {email: self.paths.auth if email == current else self.paths.snapshot(email)
                         for email in batch}
                credentials = {email: fingerprint(path) for email, path in paths.items()}
                # A preflight asks for the primary read only; a normal refresh keeps
                # the full detail path and its own optional endpoint.
                def submit(email):
                    if preflight:
                        return pool.submit(self.query.run, email, email == current,
                                           preflight=True, cancel=cancel)
                    return pool.submit(self.query.run, email, email == current, cancel=cancel)
                futures = {submit(email): email for email in batch}
                for future in as_completed(futures):
                    if cancel and cancel.is_set():
                        continue
                    email = futures[future]
                    try:
                        result = future.result()
                    except Exception:
                        result = {'email': email, 'ok': False, 'err': '查询失败', 'error_code': 'unexpected'}
                    with self._login_commit:
                        if fingerprint(paths[email]) != credentials[email]:
                            continue
                        digest = fingerprint(paths[email])
                        if result.get('ok') and (not digest or digest != credentials[email]):
                            result = {'email': email, 'ok': False, 'err': '查询期间账号已变化',
                                      'error_code': 'identity_mismatch'}
                        if not result.get('ok'):
                            result['attempted_at'] = int(time.time())
                        result['quota_credential'] = digest if result.get('ok') else None
                        result.update(credential_metadata(paths[email]))
                        result = self._store_quota(result)
                    self.early_anchor.observe_limits(result)
                    results[email] = copy.deepcopy(result)
                    count += 1
                    self.phase(f'正在刷新 {count}/{len(targets)}')
                    self.notify()
                # Recover the connection once before querying the remaining roster.
                if (cancel and cancel.is_set()) or (probe and not results.get(probe, {}).get('ok')):
                    break
        full = (roster and len(results) == len(targets) and not (cancel and cancel.is_set())
                and any(a.get('ok') for a in results.values()))
        self.state.change('cache', lambda cache: {**cache, 'current': self.accounts.current(),
            'updated': int(time.time()) if full
                       else cache.get('updated')})
        if full:
            self._schedule_roster(True)
        if current in targets and self.resumer.has_limit_origin(current):
            self.resumer.update_wait(current, wake_at=0, refreshed=True)
        return results

    def refresh(self, email=None, background=False):
        """The home refresh updates the whole roster, current account first.
        Account detail refresh remains deliberately scoped to that account."""
        if email is not None and email not in self.accounts.all():
            return {'ok': False, 'error': '账号不存在'}
        targets = email
        if background:
            current = self.accounts.current()
            targets = [e for e in ([email] if email else self.accounts.all())
                       if self._query_ready(e, current)]
            if not targets:
                if email is None:
                    self._schedule_roster(False)
                return {'ok': True, 'accepted': False, 'reason': 'query_paused'}
        cancel = threading.Event()
        def work():
            if email is None:
                # Reserve a retry even if the batch is interrupted or raises.
                self._schedule_roster(False)
            results = self._refresh(targets, cancel, recover_network=not background, roster=email is None)
            if results and not any(a.get('ok') for a in results.values()):
                raise RuntimeError('额度查询未完成，请稍后刷新')
        return self.begin('refresh', email, work,
                          background=background, interruptible=True, cancel_event=cancel)

    def switch(self, email):
        return self._switch(email, 'manual')

    def _verify_automatic_relay(self, previous, email):
        settings = self.state.get('settings')
        if not settings.get('auto_relay'):
            raise RuntimeError('自动接力已关闭；当前账号没有切换')
        excluded = set(settings.get('auto_relay_excluded') or [])
        if previous in excluded or email in excluded:
            raise RuntimeError('账号已退出自动接力；当前账号没有切换')

    # A fault that belongs to one target may be answered by checking the next
    # eligible account in the same round. Anything shared or ambiguous stops
    # the round immediately, so no rotation is ever guessed from a fault.
    FALLBACK_CODES = frozenset({'reauth_required', 401, 403, 429, 'identity_mismatch',
                                'missing_snapshot'})
    SHARED_CODES = frozenset({'network', 'timeout', 'cancelled', 'query_policy_unavailable'})

    @staticmethod
    def _preflight_fault(message, *, target=False, code=None):
        error = RuntimeError(message)
        error.target_scoped = bool(target)
        error.preflight_code = code
        return error

    def _preflight_target(self, previous, email, automatic, cancel):
        """Verify one relay target with the verified primary quota read only."""
        self.phase('验证目标账号登录状态')
        results = self._refresh(email, cancel, preflight=True)
        if automatic:
            self._verify_automatic_relay(previous, email)
        target = results.get(email) or {}
        code = target.get('error_code')
        scoped = code in self.FALLBACK_CODES
        if code == 'reauth_required' and not self._isolated_login_active() and not self._login_pending()[1]:
            self.state.update(reauth={'email': email, 'previous': previous, 'phase': 'ready'})
            raise self._preflight_fault('目标账号需要重新登录；当前账号没有切换',
                                        target=True, code=code)
        if automatic and (not fresh_windows(target) or not target.get('quota_credential')):
            raise self._preflight_fault('目标账号额度暂未确认', target=scoped, code=code)
        if not target.get('ok') and not usable_windows(target):
            raise self._preflight_fault('目标账号在线状态尚未确认；当前账号没有切换',
                                        target=scoped, code=code)
        warning = target.get('query_warning') or {}
        if (warning.get('scope') != 'reset_credits' and
                (warning.get('paused') or (warning.get('retry_at') or 0) > time.time())):
            raise self._preflight_fault('目标账号查询已暂停；当前账号没有切换',
                                        target=True, code=code)
        if not self._query_ready_or_known(email, previous, target):
            raise self._preflight_fault('目标账号查询已暂停；当前账号没有切换',
                                        target=self._target_policy_local(email), code=code)
        # Availability belongs inside the candidate check: a target that this read
        # proved unusable is one more target-only fault the round may fall past.
        if not relay_candidates([target], None):
            raise self._preflight_fault('目标账号额度已耗尽；当前账号没有切换',
                                        target=True, code=code)
        return target

    def _clear_target_reauth(self, email, previous):
        """A target that fell through leaves no re-login parked on the old source.

        Only the marker this very preflight just wrote is dropped: a re-login the
        user already started (any later phase, another origin) stays untouched.
        """
        pending = self.state.get('reauth')
        if self._isolated_login_active() or not pending or pending.get('email') != email:
            return
        if pending.get('phase') != 'ready' or pending.get('previous') != previous:
            return
        self.state.update(reauth=None)
        self.log.info('relay_target_reauth_cleared')

    def _target_policy_local(self, email):
        """A pause recorded against this credential alone may fall through."""
        if not isinstance(self.query, Query):
            return False
        try:
            status = self.query.status(email, False)
        except Exception:
            return False
        return status.get('error_code') not in self.SHARED_CODES

    def _fallback_allowed(self, previous, cancel, expected_auth):
        """Shared problems, external ownership and identity changes stop a round."""
        if self.stop.is_set() or cancel.is_set() or self.accounts.current() != previous:
            return False
        if expected_auth is not None and fingerprint(self.paths.auth) != expected_auth:
            return False
        return self.external_takeover() is None

    def _switch(self, email, source, exhaustion_key=None, failure_events=(), relay_wait_id=None,
                expected_current=None, expected_auth=None, alternates=(), event_at=None, balance=False):
        if email not in self.accounts.all():
            return {'ok': False, 'error': '账号不在清单中'}
        previous = self.accounts.current()
        if expected_current is not None and (previous != expected_current or
                (expected_auth is not None and fingerprint(self.paths.auth) != expected_auth)):
            return {'ok': True, 'accepted': False, 'reason': 'current_changed'}
        if previous == email:
            self._record_current()
            return {'ok': True, 'accepted': False, 'already_current': True}
        automatic = source in ('auto', 'auto-limit')
        cancel = threading.Event()
        marks = {'event_at': time.time() if event_at is None else float(event_at)}
        def work():
            nonlocal email
            marks['preflight_at'] = time.time()
            try:
                if source == 'manual':
                    # A deliberate local switch never depends on quota HTTP or its
                    # cooldown/cache age. The transaction also verifies identity.
                    self.phase('核验目标账号本地凭据')
                    path = self.paths.snapshot(email)
                    try:
                        saved = json.loads(read_credential_bytes(path).decode('utf-8-sig'))
                        tokens = saved.get('tokens') or {}
                        token = tokens.get('access_token')
                        who, account_id = identity(path)
                    except (OSError, ValueError, TypeError, AttributeError):
                        raise RuntimeError('目标账号本地凭据无法读取；当前账号没有切换') from None
                    if not who or who.casefold() != email.casefold() or not account_id:
                        raise RuntimeError('目标账号本地凭据与账号不匹配；当前账号没有切换')
                    if not isinstance(token, str) or not token:
                        raise RuntimeError('目标账号登录信息不完整，请重新登录；当前账号没有切换')
                else:
                    # Relay still needs usable quota before replacing an account.
                    # The automatic path may check one alternate target when the
                    # first one fails for its own reasons alone.
                    queue = [email] + [item for item in alternates if item != email][:1]
                    for position, candidate in enumerate(queue):
                        try:
                            target = self._preflight_target(previous, candidate, automatic, cancel)
                            if automatic:
                                origin = next((a for a in self.state.get('cache')['accounts']
                                               if a.get('email') == previous), {})
                                if ((balance and not balance_target(origin, target, time.time(), self.model_relay))
                                        or (relay_plan(origin) == 'free' and not paid_target(target, time.time()))
                                        or (relay_plan(origin) == 'pro' and relay_plan(target) not in ('pro', 'plus'))):
                                    raise self._preflight_fault('目标账号已不符合接力条件', target=True)
                        except RuntimeError as error:
                            last = position + 1 >= len(queue)
                            if last or not getattr(error, 'target_scoped', False):
                                raise
                            if not self._fallback_allowed(previous, cancel, expected_auth):
                                raise
                            # The skipped target needs its own re-login; a marker
                            # pointing at the old source would outlive this round.
                            self._clear_target_reauth(candidate, previous)
                            self.log.info('relay_candidate_skipped code=%s round=1',
                                          safe_code(getattr(error, 'preflight_code', None)))
                            marks['alternate_at'] = time.time()
                            continue
                        if candidate != email:
                            self.log.info('relay_candidate_fallback position=%d', position + 1)
                            email = candidate
                            with self.lock:
                                if self.operation and self.operation.get('kind') == 'switch':
                                    self.operation['target'] = email
                            self.notify()
                        break
                if self.stop.is_set() or cancel.is_set():
                    raise RuntimeError('操作已取消；当前账号没有切换')
                # One gate serializes desktop continuation and account replacement.
                with self.desktop_gate:
                    if self.accounts.current() != previous:
                        raise RuntimeError('预检期间当前账号已变化；没有切换')
                    if relay_wait_id and not self._recovery_allowed(previous, target):
                        raise RuntimeError('当前 Pro 账号仍可用，已推迟接力')
                    if automatic and self.external_takeover():
                        raise RuntimeError('外部工具正在管理账号，已暂停接力')
                    if balance and not relay_idle(self.paths.home):
                        raise RuntimeError('当前有活跃对话，已推迟均衡')
                    before = fingerprint(self.paths.auth)
                    # The helper installs the snapshot's document, not its container:
                    # a protected snapshot must be hashed after unwrapping or the
                    # post-switch check can never match the live plaintext auth.json.
                    expected = content_fingerprint(self.paths.snapshot(email))
                    valid_events, batch, observed = self.resumer.validate_batch(
                        previous, source, failure_events, target=target if automatic else None)
                    if relay_wait_id:
                        # Cancellation remains effective during online preflight.
                        with self.lock:
                            waiting = self.state.get('relay_wait')
                            if (not waiting or waiting['id'] != relay_wait_id
                                    or waiting['email'] != email or waiting['origin'] != previous):
                                raise RuntimeError('恢复后接力已取消；当前账号没有切换')
                    if self.stop.is_set() or cancel.is_set():
                        raise RuntimeError('操作已取消；当前账号没有切换')
                    self.phase('保存当前账号 · 本地切换')
                    if automatic:
                        self._verify_automatic_relay(previous, email)
                        origin = next((a for a in self.state.get('cache')['accounts']
                                       if a.get('email') == previous), {})
                        if (not expected_auth or origin.get('quota_credential') != expected_auth
                                or fingerprint(self.paths.auth) != expected_auth
                                or (failure_events and not valid_events and not relay_exhaustion(origin))
                                or not fresh_windows(origin)
                                or not self._relay_still_needed(origin, target, balance, valid_events)):
                            raise RuntimeError('当前账号或额度已变化')
                        valid_until = min(
                            min(account['fetched_at'] + 600,
                                *(w['resets_at'] for w in account['windows']))
                            for account in (origin, target))
                        switch_started_at = time.time()
                        self.runner('-AutomaticFrom', previous, '-ExpectedAuth', expected_auth,
                                    '-ExpectedTarget', target['quota_credential'],
                                    '-QuotaValidUntil', str(int(valid_until)), '-To', email)
                    else:
                        switch_started_at = time.time()
                        self.runner('-To', email)
                    self.phase('核验本地凭据')
                    if self.accounts.current() != email:
                        raise RuntimeError('切换后账号身份未匹配；没有标记为成功')
                    operation = self.resumer.committed(previous, email, source, before, expected,
                                                       batch, balance,
                                                       switch_started_at=switch_started_at,
                                                       source_events=observed)
                    if self.state.get('settings')['task_continuation']:
                        self.operation['resume_session_id'] = operation
                    if automatic and batch:
                        self.model_relay.switched(batch)
                    if balance or (automatic and any(e.get('failure_kind') == 'model_not_supported'
                                                    for e in valid_events or ())):
                        self._balance_after['desktop'] = time.monotonic() + 600
                    self._observe_desktop_account()
                    self._record_current()
                    marks['cred_ready_at'] = time.time()
                    with self.lock:
                        if self.relay_pick == email:
                            self.relay_pick = None
                        self.state.change('relay_wait', lambda value:
                            None if value and value['email'] == email else
                            {**value, 'origin': email} if value else None)
                if source == 'auto' and exhaustion_key:
                    self.auto_relay_attempt = exhaustion_key
            finally:
                self._log_switch_timing(source, marks)
        result = self.begin('switch', email, work, cancel_event=cancel,
                            source=source, previous=previous)
        return result

    def _relay_still_needed(self, origin, target, balance, events):
        if balance:
            return balance_target(origin, target, time.time(), self.model_relay) and relay_idle(self.paths.home)
        if relay_plan(origin) == 'pro' and relay_plan(target) == 'plus' and not relay_exhaustion(origin):
            return False
        models = [e.get('rejected_model') for e in events
                  if e.get('failure_kind') == 'model_not_supported']
        if models:
            return (all(models) and not self.model_relay.global_capped() and self.model_relay.available(target, models)
                    and paid_target(target, time.time())
                    and not any(self.model_relay.capped(e['thread_id']) for e in events
                                if e.get('failure_kind') == 'model_not_supported'))
        if not self.model_relay.available(target):
            return False
        if relay_plan(origin) == 'free':
            return paid_target(target, time.time())
        if relay_plan(origin) == 'pro' and relay_plan(target) != 'pro':
            if relay_plan(target) != 'plus':
                return False
            # A target may have changed plan during its online check.
            ranked = relay_candidates(self.state.get('cache')['accounts'], origin['email'],
                                      self.state.get('settings')['auto_relay_excluded'])
            if any(relay_plan(a) == 'pro' for a in ranked):
                return False
        return bool(relay_exhaustion(origin)) or pro_limit(origin, events)

    def _recovery_allowed(self, previous, target):
        if not self.model_relay.available(target):
            return False
        # A deferred request may outlive both the original account and its plan.
        origin = next((a for a in self.state.get('cache')['accounts']
                       if a['email'] == previous), {})
        if relay_plan(origin) != 'pro' or relay_plan(target) == 'pro':
            return True
        return (fresh_windows(origin) and origin.get('quota_credential') == fingerprint(self.paths.auth)
                and self._relay_still_needed(origin, target, False, ()))

    def _log_switch_timing(self, source, marks):
        """Two local stage durations; no panel, setting or prompt is involved."""
        timings = stage_timings(marks)
        if not timings:
            return
        with self.lock:
            if self.operation and self.operation.get('kind') == 'switch':
                self.operation['timings'] = timings
        self.log.info('switch_timing source=%s event_to_preflight_ms=%s preflight_to_cred_ms=%s',
                      source or 'manual', timings.get('event_to_preflight_ms'),
                      timings.get('preflight_to_cred_ms'))

    def relay(self, email=None, source='relay'):
        """A deliberate relay action, kept distinct from a manual account switch."""
        data = self.get_data()
        target = email or data.get('relay_email')
        if not target or target != data.get('relay_email'):
            return {'ok': False, 'error': '下一棒已变化，请重新打开面板'}
        return self._switch(target, source)

    def relay_when_recovered(self):
        """Honor one explicit recovery request, independently of automatic rotation."""
        waiting = self.state.get('relay_wait')
        if not waiting:
            return {'ok': True, 'accepted': False, 'reason': 'no_request'}
        data = self.get_data()
        target = next((a for a in data['accounts'] if a['email'] == waiting['email']), None)
        if not target or relay_plan(target) == 'free' or data.get('current') == waiting['email']:
            with self.lock:
                self.state.change('relay_wait', lambda value:
                    None if value and value['id'] == waiting['id'] else value)
            self.notify()
            return {'ok': True, 'accepted': False, 'reason': 'request_obsolete'}
        if data.get('current') != waiting['origin']:
            request_id = waiting['id']
            with self.lock:
                waiting = self.state.change('relay_wait', lambda value:
                    {**value, 'origin': data['current']} if value and value['id'] == request_id else value)
            if not waiting or waiting['id'] != request_id:
                return {'ok': True, 'accepted': False, 'reason': 'no_request'}
        # The desktop is not required: a switch replaces the credential in place
        # and a closed client is never launched, so a pure CLI or Orca user can
        # still let a waited-for account take over.
        if (self.operation or data.get('adding') or data.get('reauth')
                or self.stop.is_set()):
            return {'ok': True, 'accepted': False, 'reason': 'busy'}
        if not self._relay_roster([target]) or not self._query_ready_or_known(waiting['email'], data['current'], target):
            return {'ok': True, 'accepted': False, 'reason': 'query_paused'}
        if not relay_candidates([target], None):
            if (not fresh_windows(target) and
                    time.monotonic() >= self._relay_wait_refresh_after):
                self._relay_wait_refresh_after = time.monotonic() + 60
                result = self.refresh(waiting['email'], background=True)
                return {'ok': True, 'accepted': False, 'reason':
                        'refreshing' if result.get('accepted') else 'waiting'}
            return {'ok': True, 'accepted': False, 'reason': 'waiting'}
        if not self._recovery_allowed(data['current'], target):
            return {'ok': True, 'accepted': False, 'reason': 'waiting'}
        if time.monotonic() < self._relay_wait_attempt_after:
            return {'ok': True, 'accepted': False, 'reason': 'cooldown'}
        self._relay_wait_attempt_after = time.monotonic() + 60
        return self._switch(waiting['email'], 'recovery', relay_wait_id=waiting['id'])

    def external_takeover(self):
        """One read-only decision: may automatic relay touch the credential now?

        Checked before any online quota read, prepared session or credential
        write, so standing aside never costs a request and never produces a
        failure record. A short silence keeps a repeated poll cheap.
        """
        now = time.monotonic()
        with self.lock:
            cached = self._external_takeover
            if cached is not None and now < self._external_takeover_until:
                return cached
        decision = takeover()
        with self.lock:
            self._external_takeover = decision
            self._external_takeover_until = now + 30
        if decision:
            self._terminal_notice_set('external', decision.notice)
        return decision

    def auto_relay_if_needed(self):
        """Prioritize Free exit and exhaustion over optional idle balancing."""
        event_at = time.time()
        data = self.get_data()
        settings = data.get('settings') or {}
        if (not settings.get('auto_relay') or self.operation or data.get('adding')
                or data.get('reauth')):
            return {'ok': True, 'accepted': False, 'reason': 'disabled_or_busy'}
        if time.monotonic() < self.auto_relay_retry_after:
            return {'ok': True, 'accepted': False, 'reason': 'cooldown'}
        current = data.get('current')
        if current != self.accounts.current():
            return {'ok': True, 'accepted': False, 'reason': 'current_changed'}
        if current in set(settings.get('auto_relay_excluded') or []):
            return {'ok': True, 'accepted': False, 'reason': 'excluded'}
        taken = self.external_takeover()
        if taken:
            return {'ok': True, 'accepted': False, 'reason': taken.reason}
        # Leave the choice to the limit watcher while it verifies a model
        # failure. The periodic balance check has no per-model evidence.
        if self.resumer.has_model_failure(current):
            return {'ok': True, 'accepted': False, 'reason': 'model_pending'}
        if self.refresh_stale_relay_accounts(data):
            return {'ok': True, 'accepted': False, 'reason': 'refreshing_candidates'}
        account = next((a for a in data['accounts'] if a['email'] == current), None)
        auth_digest = fingerprint(self.paths.auth)
        if (not account or not fresh_windows(account) or not auth_digest
                or account.get('quota_credential') != auth_digest):
            return {'ok': True, 'accepted': False, 'reason': 'quota_unavailable'}
        exhausted = relay_exhaustion(account)
        balance = not exhausted and relay_plan(account) != 'free'
        if balance:
            if refused(account):
                self._record_rejection(account)
                return {'ok': True, 'accepted': False, 'reason': 'source_rejected'}
            if time.monotonic() < self._balance_after.get('desktop', 0):
                return {'ok': True, 'accepted': False, 'reason': 'cooldown'}
        targets = automatic_targets(self._relay_roster(data['accounts']), current, settings, balance=balance,
                                    model_relay=self.model_relay)
        if not targets:
            return {'ok': True, 'accepted': False, 'reason': 'not_exhausted' if balance else 'no_candidate'}
        if balance and not relay_idle(self.paths.home):
            return {'ok': True, 'accepted': False, 'reason': 'active'}
        exhaustion_key = None
        if exhausted and relay_plan(account) != 'free':
            exhaustion_key = (current, tuple(sorted(
                (str(w.get('label')), int(w.get('resets_at'))) for w in exhausted)))
            if exhaustion_key == self.auto_relay_attempt:
                return {'ok': True, 'accepted': False, 'reason': 'already_attempted'}
        result = self._switch(targets[0], 'auto', exhaustion_key=exhaustion_key,
                              expected_current=current, expected_auth=auth_digest, balance=balance,
                              alternates=tuple(targets[1:]), event_at=event_at)
        if result.get('accepted') and exhaustion_key:
            result['exhaustion_key'] = exhaustion_key
        return result

    def _record_rejection(self, account):
        """Keep structured denial evidence locally; it never triggers a switch.

        A single 429, a dropped connection or a model capacity error is not
        exhaustion, so only the backend's own verdict is recorded here.
        """
        email = account.get('email')
        evidence = {'allowed': account.get('allowed'),
                    'limit_reached': account.get('limit_reached'),
                    'reason': account.get('reject_reason'),
                    'fetched_at': account.get('fetched_at'),
                    'window_exhausted': False}
        cache = self.state.get('cache')
        stored = next((a for a in cache.get('accounts', [])
                       if a.get('email') == email), {})
        if stored.get('denial') == evidence:
            return
        def merge(value):
            value['accounts'] = [{**a, 'denial': evidence}
                                 if a.get('email') == email else a
                                 for a in value.get('accounts', [])]
            return value
        self.state.change('cache', merge)
        self.log.info('source_rejected allowed=%s limit_reached=%s reason=%s windows=%d',
                      evidence['allowed'], evidence['limit_reached'],
                      evidence['reason'] or 'none', len(account.get('windows') or []))

    def refresh_stale_relay_accounts(self, data):
        """Refresh stale eligible accounts once, then let normal selection rerun."""
        if self.operation or data.get('adding') or data.get('reauth'):
            return False
        excluded = set((data.get('settings') or {}).get('auto_relay_excluded') or [])
        current = data.get('current')
        if current in excluded:
            return False
        now = time.time()
        auth_digest = fingerprint(self.paths.auth)
        targets = [a['email'] for a in data.get('accounts', [])
                   if a['email'] not in excluded and (not fresh_windows(a, now) or
                       (a['email'] == current and a.get('quota_credential') != auth_digest))
                   and self._query_ready(a['email'], current)]
        if not targets:
            return False
        # Failed requests must not create a refresh storm on every UI update.
        if time.monotonic() < getattr(self, '_relay_refresh_after', 0):
            return False
        self._relay_refresh_after = time.monotonic() + 60
        cancel = threading.Event()
        result = self.begin('refresh', None, lambda: self._refresh(targets, cancel),
                            background=True, interruptible=True, cancel_event=cancel)
        return bool(result.get('accepted'))

    def auto_relay_on_usage_limit(self, observed_current, events=()):
        """Verify the current account, then relay a quota or model refusal."""
        data = self.get_data()
        settings = data.get('settings') or {}
        if not settings.get('auto_relay'):
            return {'ok': True, 'accepted': False, 'reason': 'disabled'}
        if self.operation or data.get('adding') or data.get('reauth'):
            return {'ok': True, 'accepted': False, 'reason': 'busy'}
        if not observed_current or data.get('current') != observed_current or self.accounts.current() != observed_current:
            return {'ok': True, 'accepted': False, 'reason': 'current_changed'}
        if observed_current in set(settings.get('auto_relay_excluded') or []):
            return {'ok': True, 'accepted': False, 'reason': 'excluded'}
        if time.monotonic() < self.auto_relay_retry_after:
            return {'ok': True, 'accepted': False, 'reason': 'cooldown'}
        account = next((a for a in data['accounts'] if a['email'] == observed_current), None)
        events = list(events)
        models = set()
        for event in list(events):
            if event.get('failure_kind') != 'model_not_supported':
                continue
            model = event.get('rejected_model')
            if isinstance(model, str) and model:
                if self.model_relay.global_capped():
                    reason = 'model_switch_limit_global'
                elif not self.model_relay.capped(event['thread_id']):
                    models.add(model)
                    continue
                else:
                    reason = 'model_switch_limit'
            else:
                reason = 'model_unknown'
            self.resumer.retire_events([event], observed_current, reason)
            events.remove(event)
            if not events:
                return {'ok': True, 'accepted': False, 'reason': reason}
        if models:
            taken = self.external_takeover()
            if taken:
                self.resumer.note_external_avoidance(events, observed_current, taken.reason)
                return {'ok': True, 'accepted': False, 'reason': taken.reason}
            ranked = relay_candidates(self._relay_roster(data['accounts']), observed_current,
                                      settings.get('auto_relay_excluded') or ())
            compatible = [a for a in ranked if self.model_relay.available(a, models)
                          and paid_target(a, time.time())]
            compatible.sort(key=lambda a: (relay_plan(a) != 'pro', a['email'] != settings.get('relay_pick')))
            targets = [a['email'] for a in compatible[:2]]
            if not targets:
                stale = any(a['email'] != observed_current
                            and a['email'] not in (settings.get('auto_relay_excluded') or ())
                            and self.model_relay.available(a, models) and not fresh_windows(a)
                            for a in data['accounts'])
                if stale and not all(e.get('refreshed') for e in events):
                    return {'ok': True, 'accepted': False, 'reason': 'no_candidate'}
                self.resumer.retire_events([e for e in events if e.get('failure_kind') == 'model_not_supported'],
                                           observed_current, 'model_no_candidate')
                return {'ok': True, 'accepted': False, 'reason': 'model_no_candidate'}
        else:
            targets = automatic_targets(self._relay_roster(data['accounts']), observed_current, settings, model_relay=self.model_relay)
        observed_at = max((int(event.get('created_at') or 0) for event in events), default=0)
        auth_digest = fingerprint(self.paths.auth)
        confirmed = (account and fresh_windows(account) and auth_digest
                     and account.get('quota_credential') == auth_digest
                     and account['fetched_at'] >= observed_at)
        # A model refusal is independent of the source quota percentage.
        # Keep credential identity and quota freshness guards for every switch.
        exhausted = relay_exhaustion(account) if confirmed else []
        if confirmed and relay_plan(account) == 'pro' and not exhausted:
            peers = {a['email'] for a in data['accounts'] if relay_plan(a) == 'pro'}
            targets = [email for email in targets if email in peers]
        limited = confirmed and (bool(models) or exhausted or pro_limit(account, events) or relay_plan(account) == 'free')
        if confirmed and not limited and refused(account):
            self._record_rejection(account)
            return {'ok': True, 'accepted': False, 'reason': 'source_rejected'}
        if limited and targets:
            taken = None if models else self.external_takeover()
            if taken:
                # Another client already owns selection/credential: record the
                # avoidance once per turn and stop polling this origin. Never
                # re-arm retries for this turn.
                self.resumer.note_external_avoidance(events, observed_current, taken.reason)
                self.log.info('auto_relay_external_avoided reason=%s', taken.reason)
                return {'ok': True, 'accepted': False, 'reason': taken.reason}
            result = self._switch(targets[0], 'auto-limit', failure_events=events,
                                  expected_current=observed_current, expected_auth=auth_digest,
                                  alternates=tuple(targets[1:]),
                                  event_at=max(observed_at, 0) or None)
            if result.get('accepted'):
                self.log.info('auto_relay_limit_event')
            return result
        reset_confirmed = bool(not models and events and all(
            event.get('refreshed') and
            isinstance(event.get('account_reset_at'), (int, float)) and
            event['account_reset_at'] <= time.time() and
            isinstance((account or {}).get('fetched_at'), (int, float)) and
            account['fetched_at'] >= int(event.get('created_at', 0))
            for event in events))
        if reset_confirmed and confirmed and relay_candidates([account], None):
            if settings.get('task_continuation') and self.resumer.recover_current(observed_current):
                self.log.info('auto_relay_current_recovered')
                return {'ok': True, 'accepted': True, 'recovered_current': True}
            self.resumer.discard_origin(observed_current)
            return {'ok': True, 'accepted': False, 'reason': 'current_recovered'}
        if not limited:
            return {'ok': True, 'accepted': False, 'reason': 'confirm_quota' if not confirmed else 'quota_available'}
        return {'ok': True, 'accepted': False, 'reason': 'no_candidate'}

    def _terminal_notice_set(self, source, message):
        """Record the one hint the settings panel may show; nothing else leaks."""
        with self.lock:
            if self._terminal_notice == (source, message):
                return
            self._terminal_notice = (source, message)
        self.notify()

    def _terminal_notice_clear(self, source=None):
        with self.lock:
            if not self._terminal_notice or (source and self._terminal_notice[0] != source):
                return
            self._terminal_notice = None
        self.notify()

    def _terminal_accounts(self, selection):
        """Match the NX quota roster to this client's signed-in account and workspace."""
        desktop = self.accounts.current()
        available = {}
        for email in self.accounts.all():
            path = self.paths.auth if email == desktop else self.paths.snapshot(email)
            signed_in, workspace = identity(path)
            if not signed_in or signed_in.casefold() != email.casefold() or not workspace:
                continue
            matches = [login for login in selection.accounts if login.key == (email.casefold(), workspace)]
            if len(matches) == 1:
                available[email] = matches[0]
        return available

    def _terminal_scope_tick(self, client, enabled, connector):
        """Relay one terminal client, or stand aside when it selects accounts itself.

        Informational states stay internal: the panel only shows a conflict hint,
        so a quiet configuration stays quiet.
        """
        try:
            selection = connector.read()
        except SelfManaging as error:
            self._terminal_notice_set(client, str(error))
            return
        except ScopeUnavailable:
            return
        self._terminal_notice_clear(client)
        if not selection.current:
            return
        bindings = self._terminal_accounts(selection)
        origin = next((email for email, login in bindings.items() if login == selection.current), None)
        excluded = self.state.get('settings')['auto_relay_excluded']
        if not origin or origin in excluded:
            return
        now = time.monotonic()
        key = client, selection.scope, selection.current
        previous, retry_at = self._terminal_probe_after.get(client, (None, 0))
        if previous == key and now < retry_at:
            return
        cached = self.state.get('cache')['accounts']
        before = next((account for account in cached if account['email'] == origin), {})

        def targets_for(source):
            roster = [a for a in self.state.get('cache')['accounts'] if a['email'] in bindings]
            balance = relay_plan(source) != 'free' and not relay_exhaustion(source)
            if balance and time.monotonic() < self._balance_after.get(client, 0):
                return [], balance
            return automatic_targets(self._relay_roster(roster), origin, self.state.get('settings'), balance=balance, model_relay=self.model_relay), balance

        def idle():
            if not relay_idle(self.paths.home):
                return False
            return not isinstance(connector, TerminalProfiles) or relay_idle(
                connector.root / 'profiles' / selection.current.selector)

        if self.external_takeover():
            return
        if fresh_windows(before) and time.time() - before['fetched_at'] < 45:
            targets, balance = targets_for(before)
            if not targets or (balance and not idle()):
                return

        cancel = threading.Event()

        def still_enabled(target=None):
            settings = self.state.get('settings')
            return (not self.stop.is_set() and not cancel.is_set() and enabled() and settings.get('auto_relay')
                    and origin not in settings['auto_relay_excluded']
                    and target not in settings['auto_relay_excluded'])

        def work():
            source = self._refresh(origin, cancel).get(origin, {})
            if not still_enabled() or source.get('identity_verified') is not True or not fresh_windows(source):
                return
            targets, balance = targets_for(source)
            if not targets or (balance and not idle()):
                return
            email = targets[0]
            target = self._refresh(email, cancel).get(email, {})
            if not still_enabled(email) or target.get('identity_verified') is not True or not fresh_windows(target):
                return
            latest, _ = targets_for(source)
            if (not latest or latest[0] != email or self._terminal_accounts(selection) != bindings
                    or self.external_takeover() or (balance and not idle())):
                return
            if choose(connector, selection, bindings[email]):
                if balance:
                    self._balance_after[client] = time.monotonic() + 600
                self.log.info('terminal_account_selected client=%s', client)

        result = self.begin('terminal-relay', origin, work, background=True,
                            interruptible=True, cancel_event=cancel)
        if result.get('accepted'):
            self._terminal_probe_after[client] = (key, now + 60)

    def poll_terminal_relays(self):
        """Automatic relay also follows the standard ~/.codex/auth.json clients.

        The desktop transaction already replaces that credential, so a standard
        terminal needs no configuration. A custom profiles directory is optional,
        and an installed client that selects accounts itself is only observed.
        """
        settings = self.state.get('settings')
        if not settings.get('auto_relay'):
            return
        profiles = settings.get('terminal_profiles')
        if profiles:
            self._terminal_scope_tick(
                'terminal_profiles',
                lambda: self.state.get('settings').get('terminal_profiles') == profiles,
                TerminalProfiles(profiles, self.paths.auth))
        external = OrcaProfiles()
        if external.available():
            self._terminal_scope_tick(
                'external', lambda: bool(self.state.get('settings').get('auto_relay')), external)

    @staticmethod
    def _next_relay_reset_at(accounts, excluded=(), now=None):
        """Earliest known time when every exhausted window of one account resets."""
        now = time.time() if now is None else now
        resets = []
        def timestamp(value):
            return value if (isinstance(value, (int, float)) and
                             not isinstance(value, bool) and math.isfinite(value)) else 0
        for account in accounts:
            if account.get('email') in excluded:
                continue
            exhausted = [window for window in account.get('windows') or []
                         if isinstance(window.get('used'), (int, float))
                         and not isinstance(window['used'], bool) and window['used'] >= 100]
            if not exhausted or any(
                    not isinstance(window.get('resets_at'), (int, float)) or
                    isinstance(window['resets_at'], bool) or
                    not math.isfinite(window['resets_at']) for window in exhausted):
                continue
            reset_at = max(window['resets_at'] for window in exhausted)
            checked_at = max(timestamp(account.get('fetched_at')),
                             timestamp(account.get('attempted_at')))
            if reset_at > now:
                resets.append(reset_at)
            elif checked_at < reset_at:
                resets.append(now)
        return min(resets) if resets else None

    def _isolated_login_active(self):
        return self._isolated is not None

    def _relay_roster(self, accounts):
        flow = self._isolated
        if not flow or flow.kind != 'reauth':
            return accounts
        return [a for a in accounts if a['email'] != flow.email]

    def _activate_login(self, email):
        self.accounts.activate(email)
        # Participation is selected on first verified addition; the
        # global automation switches keep the user's existing values.
        def participate(settings):
            settings['auto_relay_excluded'] = [
                value for value in settings.get('auto_relay_excluded', []) if value != email]
            auth = claims(self.paths.snapshot(email)).get('https://api.openai.com/auth') or {}
            selected = list(settings.get('early_anchor_accounts') or [])
            if auth.get('chatgpt_plan_type') == 'plus' and email not in selected:
                selected.append(email)
            settings['early_anchor_accounts'] = selected
            return settings
        self.state.change('settings', participate)

    def _login_phase(self, flow, phase, message):
        self.state.update(login=dict(id=flow.id, mode='isolated', kind=flow.kind,
                                     email=flow.email, phase=phase))
        self.login_progress = dict(kind=flow.kind, status='retry' if flow.retry else phase, message=message)
        self.phase(message)

    def _end_isolated(self, flow):
        with self._login_commit:
            if flow is self._isolated:
                self._isolated = None
                self.login_progress = None
                try:
                    flow.session.close()
                finally:
                    self.state.update(login=None)

    def _login_target(self, email, *, allow_current=False):
        existing = next((a for a in self.accounts.all() if a.casefold() == email.casefold()), None)
        if existing and existing == self.accounts.current() and not allow_current:
            raise RuntimeError('这是当前账号，请使用重新登录')
        path = self.paths.snapshot(existing or email)
        digest = fingerprint(path)
        if path.exists() and (not existing or not digest):
            raise RuntimeError('账号快照已变化，请重试')
        return existing, digest, identity(path)

    def _start_isolated(self, kind, email, *, browser_mode='isolated', browser_opener=None):
        session = (Session(self.paths.data) if browser_mode == 'isolated' and browser_opener is None
                   else Session(self.paths.data, browser_mode=browser_mode, browser_opener=browser_opener))
        flow = IsolatedLoginFlow(kind, email, session)
        if email:
            flow.baseline = self._login_target(email, allow_current=(kind == 'reauth'))
            if kind == 'reauth':
                existing, digest, (who, workspace) = flow.baseline
                if not existing or not digest or not workspace or (who or '').casefold() != email.casefold():
                    raise RuntimeError('账号快照不完整，无法安全重新登录')
                if existing == self.accounts.current():
                    live_digest, live_identity = fingerprint(self.paths.auth), identity(self.paths.auth)
                    if (not live_digest or not all(live_identity)
                            or live_identity != identity(self.paths.snapshot(existing))):
                        raise RuntimeError('当前账号身份不一致，无法安全重新登录')
                    flow.live_baseline = (live_digest, live_identity)
        self._isolated = flow
        try:
            self._login_phase(flow, 'starting', '正在打开登录窗口')
            flow.session.start()
            self._login_phase(flow, 'waiting', '等待登录')
        except Exception as error:
            self._end_isolated(flow)
            if isinstance(error, RuntimeError):
                raise
            raise RuntimeError('无法打开登录窗口，请重试') from None

    def _cancel_isolated(self, flow):
        with self._login_commit:
            if flow is not self._isolated:
                return dict(ok=True, accepted=False)
            flow.cancel.set()
        return self.begin(flow.kind + '_cancel', flow.email, lambda: self._end_isolated(flow))

    def _finish_isolated(self, flow, automatic):
        if not flow.raw and not flow.failure:
            return dict(ok=False, error='尚未完成登录')

        def work():
            if flow is not self._isolated or (automatic and flow.retry):
                return
            flow.retry = False
            try:
                if flow.cancel.is_set():
                    return
                if flow.failure:
                    raise RuntimeError('登录未完成')
                self._login_phase(flow, 'checking', '正在验证…')
                try:
                    who, workspace = strict_login_identity(flow.raw)
                except (ValueError, OSError, TypeError):
                    raise RuntimeError('登录账号与目标账号不一致') from None
                if flow.email and who.casefold() != flow.email.casefold():
                    raise RuntimeError('登录账号与目标账号不一致')
                if flow.baseline is None:
                    flow.baseline = self._login_target(who)
                existing, _, (old_email, old_id) = flow.baseline
                email = existing or who
                if existing and ((old_email and old_email.casefold() != who.casefold())
                                 or (old_id and old_id != workspace)):
                    raise RuntimeError('账号信息与现有快照不一致')
                checked = self.query.verify_candidate(email, workspace, flow.raw, flow.cancel)
                if flow.cancel.is_set():
                    return
                if not (checked.get('ok') and checked.get('identity_verified') and checked.get('windows')):
                    code = checked.get('error_code')
                    if code in ('network', 'timeout', 429, 500, 502, 503, 504):
                        flow.retry = True
                        self._login_phase(flow, 'waiting', '验证未完成，请重试')
                        return
                    if code == 'identity_mismatch':
                        raise RuntimeError('登录账号与目标账号不一致')
                    raise RuntimeError('登录未完成')
                with self._login_commit:
                    self._commit_isolated(flow, email, checked, not existing)
            finally:
                if not flow.retry or flow.cancel.is_set():
                    self._end_isolated(flow)

        return self.begin(flow.kind + '_finish', flow.email, work, background=automatic,
                          interruptible=True, cancel_event=flow.cancel)

    def _commit_isolated(self, flow, email, checked, created):
        path = self.paths.snapshot(email)
        with credential_store_lock(self.paths.snapshots):
            if (flow is not self._isolated or flow.cancel.is_set() or self.stop.is_set()
                    or (self.state.get('login') or {}).get('id') != flow.id):
                return
            if flow.live_baseline is not None:
                if (self.accounts.current() != email
                        or (fingerprint(self.paths.auth), identity(self.paths.auth)) != flow.live_baseline):
                    raise RuntimeError('当前账号已变化，请重试')
            if self._login_target(email, allow_current=flow.live_baseline is not None) != flow.baseline:
                raise RuntimeError('账号快照已变化，请重试')
            with self.lock:
                self.operation['interruptible'] = False
            previous_snapshot = path.read_bytes() if path.exists() else None
            previous_live = None
            if flow.live_baseline is not None:
                previous_live = assert_safe_path(self.paths.auth).read_bytes()
                if (hashlib.sha256(previous_live).hexdigest(), identity(self.paths.auth)) != flow.live_baseline:
                    raise RuntimeError('当前账号已变化，请重试')
            write_credential_bytes(path, flow.raw)
            if read_credential_bytes(path) != flow.raw:
                raise RuntimeError('保存后的账号身份不一致')
            if flow.live_baseline is not None:
                try:
                    atomic_bytes(assert_safe_path(self.paths.auth), flow.raw)
                    if read_credential_bytes(self.paths.auth) != flow.raw:
                        raise RuntimeError('保存后的当前账号身份不一致')
                except Exception:
                    try:
                        if previous_snapshot is not None:
                            atomic_bytes(path, previous_snapshot)
                        if previous_live is not None:
                            atomic_bytes(self.paths.auth, previous_live)
                    except Exception:
                        pass
                    raise RuntimeError('保存当前账号新凭据失败，请重试') from None
        if created:
            self._activate_login(email)
        message = '登录已验证并保存'
        if flow.kind == 'add':
            message = '账号已添加' if created else '账号已在清单中，已更新。'
        quota_ok = True
        try:
            self.query.policy.succeeded(email, credential_fingerprint(flow.raw))
            checked.update(email=email, quota_credential=fingerprint(path), **credential_metadata(path))
            self._store_quota(checked)
        except Exception:
            quota_ok = False
            message = '登录已保存，额度待刷新'
        self.login_result = dict(id=flow.id, kind=flow.kind, email=email, created=created,
                                 updated=not created, quota_ok=quota_ok, message=message)
        self._end_isolated(flow)

    def reauth_start(self, email, browser_mode='isolated', browser_opener=None):
        if email not in self.accounts.all():
            return {'ok': False, 'error': '账号不在清单中'}
        options, error = self._browser_login_options(browser_mode, browser_opener)
        if error:
            return {'ok': False, 'error': error}
        pending = self.state.get('reauth')
        if pending and (pending.get('email') != email or pending.get('phase') != 'ready'):
            return {'ok': False, 'error': '已在重新登录流程中'}
        def work():
            if email not in self.accounts.all():
                raise RuntimeError('账号不在清单中')
            self.state.update(reauth=None)
            self._login_cancel.clear()
            return self._start_isolated('reauth', email, browser_mode=options['browser_mode'],
                                        browser_opener=options['browser_opener'])
        return self.begin('reauth_start', email,
                          work, allow_reauth=True)

    def reauth_cancel(self):
        flow = self._isolated
        if flow and flow.kind == 'reauth':
            return self._cancel_isolated(flow)
        with self._login_commit:
            self._login_cancel.set()
            pending = self.state.get('reauth')
        if not pending:
            return {'ok': True, 'accepted': False}
        if pending.get('phase') == 'ready':
            self.state.update(reauth=None)
            self.notify()
            return {'ok': True, 'accepted': False}
        def work():
            self.phase('恢复重新登录前的账号')
            previous = pending.get('previous')
            if previous:
                self.runner('-To', previous)
                if self.accounts.current() != previous:
                    raise RuntimeError('尚未恢复原账号；重新登录流程已保留')
            self.state.update(reauth=None)
            self._record_current()
        return self.begin('reauth_cancel', pending.get('email'),
                          lambda: self._serialize_desktop(work), allow_reauth=True)

    def reauth_finish(self, automatic=False):
        flow = self._isolated
        if flow and flow.kind == 'reauth':
            return self._finish_isolated(flow, automatic)
        pending = self.state.get('reauth')
        if not pending:
            return {'ok': False, 'error': '请先开始重新登录'}
        if pending.get('phase') != 'login':
            return {'ok': False, 'error': '登录窗口尚未准备完成'}
        target = pending.get('email')
        expected = identity(self.paths.snapshot(target))
        cancel = threading.Event()
        digest = fingerprint(self.paths.auth)
        def work():
            actual = identity(self.paths.auth)
            if not actual[0] or not actual[1]:
                raise RuntimeError('尚未完成登录；请先在 ChatGPT 中继续')
            if actual != expected:
                raise RuntimeError('登录的不是待修复账号；不会覆盖原账号快照')
            self._complete_login('reauth', pending, expected, digest, cancel)
        return self.begin('reauth_finish', target,
                          lambda: self._serialize_desktop(work), allow_reauth=True,
                          interruptible=True, cancel_event=cancel, source='login-auto' if automatic else 'manual')

    def add_start(self, email=None, browser_mode='isolated', browser_opener=None):
        target = str(email or '').strip()
        if target and target.casefold() == (self.accounts.current() or '').casefold():
            return dict(ok=False, error='这是当前账号，请使用重新登录')
        if target and (self.vault is None or self.vault.get(target) is None):
            return {'ok': False, 'error': '请先保存这个账号的登录资料'}
        options, error = self._browser_login_options(browser_mode, browser_opener)
        if error:
            return {'ok': False, 'error': error}
        return self.begin('add_start', target,
                          lambda: self._start_isolated('add', target or None,
                                                       browser_mode=options['browser_mode'],
                                                       browser_opener=options['browser_opener']))

    def _recommended_location(self):
        try:
            if Path('D:/').exists():
                return 'D:\\ChatGPTnx'
        except OSError:
            pass
        return str(Path.home() / 'ChatGPTnx')

    def _launcher(self):
        value = os.environ.get('CHATGPTNX_LAUNCHER_EXE')
        if value and Path(value).is_file():
            return Path(value)
        return None

    def _location_state(self):
        """The folder choice only exists in the temporary first-run bootstrap.

        Normal launches never ask: the launcher either finds a location marker or
        existing data, or runs the bootstrap with --location-setup."""
        if not self.location_setup:
            return None
        return {'current': str(self.location_root),
                'recommended': self._recommended_location(),
                'can_relocate': self._launcher() is not None}

    def location_bootstrap(self):
        """Initial UI payload for a bootstrap launch (injected before the first poll)."""
        return self._location_state()

    def _write_location_marker(self, folder, moved_to=None):
        """Atomically write one location marker, then prove it reads back valid.

        The marker is the only record that the folder choice happened. A torn or
        stale file would make a later launch treat the download folder as an
        install, so it is written through the shared atomic helper (temp file +
        fsync + os.replace) and validated before the app may restart on it."""
        document = {'schema': LOCATION_SCHEMA}
        if moved_to is not None:
            document['moved_to'] = str(moved_to)
        atomic_bytes(Path(folder) / LOCATION_MARKER,
                     json.dumps(document, ensure_ascii=False).encode('utf-8'))
        issue = location_marker_issue(folder)
        if issue:
            raise OSError(issue)

    def _host_temp(self):
        """Real host temp dir; never the private bootstrap temp."""
        value = os.environ.get(HOST_TEMP_ENV)
        if value:
            try:
                path = Path(value)
                if path.is_dir():
                    return str(path)
            except OSError:
                pass
        return tempfile.gettempdir()

    def _launch_environment(self):
        """Environment for the installed launcher, detached from the bootstrap.

        The launcher passes its real host temp through CHATGPTNX_HOST_TEMP, so
        the process that outlives this one does not keep TEMP inside the
        temporary setup directory the bootstrap is about to remove."""
        environment = dict(os.environ)
        host_temp = self._host_temp()
        environment['TEMP'] = environment['TMP'] = host_temp
        environment[HOST_TEMP_ENV] = host_temp
        environment['CHATGPTNX_SHOW'] = '1'  # the normal instance opens its panel
        # The target launcher derives its root, home, payload and private temp.
        for name in ('CHATGPTNX_LAUNCHER_EXE', 'CHATGPTNX_LAUNCHER_PID',
                     'CHATGPTNX_PAYLOAD_ID', 'CHATGPTNX_RUNTIME_ROOT'):
            environment.pop(name, None)
        return environment

    def _schedule_launch(self, executable):
        """Start the installed launcher directly and detached, from its folder.

        No cmd.exe timeout relay: `timeout` exits immediately without a console,
        so the old delay never existed and the old core kept the single-instance
        mutex. The target process now starts at once with its own folder as cwd
        (otherwise the bootstrap temp directory cannot be removed) and a host
        TEMP. A launcher that dies during startup raises here instead of leaving
        a closed panel with nothing running."""
        executable = Path(executable)
        flags = getattr(subprocess, 'DETACHED_PROCESS', 0) if os.name == 'nt' else 0
        process = subprocess.Popen(
            [str(executable)], cwd=str(executable.parent),
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            creationflags=flags, env=self._launch_environment())
        deadline = time.monotonic() + LAUNCH_VERIFY_SECONDS
        while time.monotonic() < deadline:
            time.sleep(LAUNCH_VERIFY_INTERVAL)
            if process.poll() is not None:
                raise RuntimeError('启动的程序没有保持运行')
        return process

    def _finish_location(self):
        self.stop.set()
        time.sleep(0.3)  # let the new core see this process release its handle
        os._exit(0)

    def _copy_launcher(self, launcher, executable):
        """Copy the launcher under a temporary name, then rename it into place.

        A copy interrupted mid-write must not leave a file named
        `ChatGPTnx.exe` in the chosen folder: a later setup run would read it as
        an existing install without `_data` and refuse the folder. The temporary
        file stays in the destination, so os.replace is an atomic same-volume
        rename and the visible name appears only after a complete copy."""
        temp = executable.with_name(f'.{executable.name}.{uuid.uuid4().hex}.tmp')
        try:
            shutil.copy2(launcher, temp)
            os.replace(temp, executable)
        except OSError:
            try:
                temp.unlink(missing_ok=True)
            except OSError:
                pass
            raise

    def _rollback_install(self, executable, destination, redirect_folder=None):
        """Remove only what a failed install transaction created, before launch.

        Never called after a confirmed launch: by then the target process owns
        its executable and the two markers *are* the installation. The caller
        passes redirect_folder only when this transaction wrote the redirect."""
        paths = [Path(destination) / LOCATION_MARKER, Path(executable)]
        if redirect_folder is not None:
            paths.append(Path(redirect_folder) / LOCATION_MARKER)
        for path in paths:
            try:
                path.unlink(missing_ok=True)
            except OSError:
                pass

    @staticmethod
    def _discard_location_marker(folder):
        """Forget one marker this transaction wrote; never touches an install."""
        try:
            (Path(folder) / LOCATION_MARKER).unlink(missing_ok=True)
        except OSError:
            pass

    def _restart_here(self, launcher, message):
        try:
            self._schedule_launch(launcher)
        except (OSError, RuntimeError):
            raise RuntimeError(message) from None

    def keep_current_location(self):
        """Confirm the current folder and restart the normal application there.

        The marker is written before the restart, so a launch that fails still
        leaves a valid confirmed location: the next manual open runs normally
        instead of returning to setup."""
        if not self.location_setup:
            return {'ok': False, 'error': '当前不在首次设置流程中'}
        launcher = self._launcher()
        if not launcher:
            return {'ok': False, 'error': '无法定位程序文件，请手动启动'}
        def work():
            self.phase('保存程序位置')
            try:
                self._write_location_marker(self.location_root)
            except OSError:
                raise RuntimeError('无法写入当前文件夹，请选择其他位置') from None
            self._restart_here(launcher, '无法从当前位置启动程序，请手动打开后重试')
            self._finish_location()
        return self.begin('location', None, work)

    def install_location(self, target):
        """Copy the portable EXE to the chosen folder, mark it, and restart there.

        Only the launcher is copied; the chosen folder materializes its own
        runtime and data. The transaction is ordered copy → target marker →
        redirect marker → launch: until the target is confirmed alive both
        markers are provisional and a failure rolls all of it back, so a later
        launch can never be sent to a half-written install. Once the launch is
        confirmed nothing is undone, because removing a running executable is
        both impossible and wrong."""
        if not self.location_setup:
            return {'ok': False, 'error': '当前不在首次设置流程中'}
        if not isinstance(target, str) or not target.strip():
            return {'ok': False, 'error': '请选择程序文件夹'}
        launcher = self._launcher()
        if not launcher:
            return {'ok': False, 'error': '无法定位程序文件，请手动移动程序文件夹'}
        current = self.location_root
        destination = Path(os.path.abspath(os.path.expanduser(target.strip())))
        same = same_folder(destination, current)
        def work():
            self.phase('准备程序文件夹')
            if same:
                try:
                    self._write_location_marker(current)
                except OSError:
                    raise RuntimeError('无法写入当前文件夹，请选择其他位置') from None
                self._restart_here(launcher, '无法从当前位置启动程序，请手动打开后重试')
                self._finish_location()
                return
            try:
                destination.mkdir(parents=True, exist_ok=True)
            except OSError:
                raise RuntimeError('无法创建所选文件夹，请选择其他位置') from None
            executable = destination / 'ChatGPTnx.exe'
            if executable.exists():
                if (destination / '_data').is_dir():
                    # A real existing install: redirect to it instead of making
                    # a second copy. An EXE without data stays rejected.
                    self.phase('连接到已有程序')
                    try:
                        self._write_location_marker(current, destination)
                    except OSError:
                        raise RuntimeError('无法写入当前文件夹，请选择其他位置') from None
                    try:
                        self._schedule_launch(executable)
                    except (OSError, RuntimeError):
                        # Only the redirect is ours here: the adopted folder
                        # already had its executable and data before this run.
                        self._discard_location_marker(current)
                        raise RuntimeError('无法启动已有程序，请手动打开后重试') from None
                    self._finish_location()
                    return
                raise RuntimeError('该文件夹已有 ChatGPTnx，请选择其他文件夹')
            self.phase('复制程序')
            try:
                self._copy_launcher(launcher, executable)
            except OSError:
                raise RuntimeError('无法写入所选文件夹，请选择其他位置') from None
            try:
                self._write_location_marker(destination)
            except OSError:
                self._rollback_install(executable, destination)
                raise RuntimeError('无法写入所选文件夹，请选择其他位置') from None
            try:
                self.phase('保存程序位置')
                self._write_location_marker(current, destination)
            except OSError:
                # Both markers are still provisional: undo everything before
                # anything starts, so the download folder never points at a
                # target that was never confirmed running.
                self._rollback_install(executable, destination, current)
                raise RuntimeError('无法保存当前位置；安装已撤销，请将程序移到可写文件夹后重试') from None
            self.phase('正在启动新位置')
            try:
                self._schedule_launch(executable)
            except (OSError, RuntimeError):
                self._rollback_install(executable, destination, current)
                raise RuntimeError('无法从新位置启动程序；安装已撤销，请重试或选择其他位置') from None
            self._finish_location()
        return self.begin('location', None, work)

    def _unreadable_live_credential(self):
        """Return (code, message) when auth.json exists but cannot be read.

        Kept localized to the first-run adoption path: a normal launch tolerates
        a transiently unreadable credential and recovers on the next refresh."""
        try:
            if not self.paths.auth.exists():
                return None
        except OSError:
            return None
        try:
            read_credential_bytes(self.paths.auth)
        except CredentialProtectionError:
            return 'protect', '当前 Windows 用户无法读取加密凭据'
        except (OSError, ValueError):
            return 'credential', '无法读取桌面端登录凭据；请重新登录 ChatGPT 后再保存'
        return None

    @staticmethod
    def _failure_job(message, code):
        """Run a precondition failure through begin() so the panel gets a code."""
        def work():
            raise SaveFailure(message, code)
        return work

    def adopt_current(self):
        """Onboarding: save the account currently logged into the ChatGPT
        desktop app as the first (or an extra) roster entry. Unlike add_start
        there is no previous account to park - nothing is at risk.

        The live credential is written through the same protected store used by
        add/reauth instead of the helper script: a first install must not fail
        because script execution is blocked, and the saved snapshot is decoded
        back and checked before the account joins the roster."""
        email, account_id = identity(self.paths.auth)
        if not email or not account_id:
            # identity() collapses OSError into "no login" by design; an auth
            # file that exists but cannot be decrypted is a protection problem,
            # not a prompt to log in, so classify it before showing that copy.
            problem = self._unreadable_live_credential()
            if problem:
                code, message = problem
                return self.begin('adopt', None, self._failure_job(message, code))
            return {'ok': False, 'error': '桌面端尚未登录；请先在 ChatGPT 桌面端完成登录'}
        if email in self.accounts.all():
            return {'ok': False, 'error': '这个账号已经在清单里'}
        def work():
            self.phase('保存当前登录的账号')
            try:
                verified = read_credential_bytes(self.paths.auth)
            except CredentialProtectionError:
                raise SaveFailure('当前 Windows 用户无法读取加密凭据', 'protect') from None
            except (OSError, ValueError):
                raise SaveFailure('无法读取桌面端登录凭据；请重新登录 ChatGPT 后再保存',
                                  'credential') from None
            if identity(self.paths.auth) != (email, account_id):
                raise SaveFailure('登录凭据正在更新；请稍后重试或重新登录 ChatGPT', 'credential')
            try:
                with credential_store_lock(self.paths.snapshots):
                    write_credential_bytes(self.paths.snapshot(email), verified)
                    if identity(self.paths.snapshot(email)) != (email, account_id):
                        raise SaveFailure('保存后的账号身份不一致；请重新登录 ChatGPT 后再保存',
                                          'credential')
                self.accounts.activate(email)
                self._record_current()
            except SaveFailure:
                raise
            except CredentialProtectionError:
                raise SaveFailure('当前 Windows 用户无法加密凭据', 'protect') from None
            except PermissionError:
                raise SaveFailure('程序文件夹无法写入；请换到本地可写位置后重试', 'write') from None
            except OSError:
                raise SaveFailure('程序文件夹暂时不可写；请稍后重试', 'write') from None
        return self.begin('adopt', email, lambda: self._serialize_desktop(work),
                          refresh_after=True)

    def add_cancel(self):
        flow = self._isolated
        if flow and flow.kind == 'add':
            return self._cancel_isolated(flow)
        with self._login_commit:
            self._login_cancel.set()
            pending = self.state.get('adding')
        if not pending:
            return {'ok': True, 'accepted': False}
        def work():
            self.phase('恢复添加前的账号')
            if pending.get('previous'):
                self.runner('-To', pending['previous'])
                if identity(self.paths.auth)[0] != pending['previous']:
                    raise RuntimeError('尚未恢复原账号；请保留添加流程并重试取消')
            self.state.update(adding=None)
            self._record_current()
        return self.begin('add_cancel', None, lambda: self._serialize_desktop(work),
                          allow_adding=True, refresh_after=True)

    def add_finish(self, automatic=False):
        flow = self._isolated
        if flow and flow.kind == 'add':
            return self._finish_isolated(flow, automatic)
        pending = self.state.get('adding')
        if not pending:
            return {'ok': False, 'error': '请先开始添加账号'}
        if pending.get('phase') != 'login':
            return {'ok': False, 'error': '登录窗口尚未准备完成，请先恢复原账号'}
        status = self._add_login_status(pending)
        if status == 'waiting':
            return {'ok': False, 'error': '尚未检测到完整登录，请先在 ChatGPT 中完成登录'}
        if status == 'unchanged':
            return {'ok': False, 'error': '当前仍是添加前的账号，请先登录新账号'}
        if status == 'existing':
            return {'ok': False, 'error': '这个账号已经在清单里，无需重复添加'}
        expected, digest = identity(self.paths.auth), fingerprint(self.paths.auth)
        cancel = threading.Event()
        def work():
            email, account_id = identity(self.paths.auth)
            if not email or not account_id:
                raise RuntimeError('未读取到完整登录凭据，请先在桌面端完成登录')
            self._complete_login('adding', pending, expected, digest, cancel)
        return self.begin('add_finish', None, lambda: self._serialize_desktop(work),
                          allow_adding=True, interruptible=True, cancel_event=cancel,
                          source='login-auto' if automatic else 'manual')

    def remove(self, email):
        def work():
            # Capture before the credential moves. Active identities always win on read.
            account = next(a for a in self.get_data()['accounts'] if a['email'] == email)
            snapshot = {k: account.get(k) for k in ('alias', 'plan', 'identity_key', 'activity_key',
                                                     'manual_subscription_date')}
            quota = next((a for a in self.state.get('cache')['accounts'] if a['email'] == email), {})
            usage = self.read_usage(email)
            if not self.paths.snapshot(email).exists() and usage and usage.get('identity_key'):
                snapshot['identity_key'] = usage['identity_key']
            snapshot.update(usage=usage, quota=quota)
            self.state.change('usage_archive', lambda rows: {**rows, email: snapshot})
            self.accounts.archive(email)
            self.cancel_relay_pick(email)
            self._record_current()
        return self.begin('remove', email, work)

    def restore(self, key):
        return self.begin('restore', None, lambda: self.accounts.restore(key), refresh_after=True)

    def get_archives(self):
        return self.accounts.archived()

    def _load_usage(self, targets, cancel=None):
        current = self.accounts.current()
        def query(email):
            value = self.query.run(email, email == current, usage=True, cancel=cancel)
            value['identity_key'] = account_identity_key(self.paths.auth if email == current else self.paths.snapshot(email), email)
            value['attempted_at'] = int(time.time())
            return value
        with ThreadPoolExecutor(max_workers=2) as pool:
            pending = {pool.submit(query, email): email for email in targets}
            for index, task in enumerate(as_completed(pending), 1):
                if cancel and cancel.is_set():
                    continue
                email = pending[task]
                try:
                    value = task.result()
                except Exception:
                    value = {'ok': False, 'err': '用量查询失败', 'attempted_at': int(time.time())}
                items = self.state.get('usage')
                from .usage import merge_activity
                items[email] = merge_activity(items.get(email), value)
                revision = int(self.state.get('usage_revision', 0) or 0) + 1
                self.state.update(usage=items, usage_revision=revision)
                self.phase(f'读取用量 {index}/{len(targets)}')
                self.notify()

    def get_usage(self, email, force=False):
        if email not in self.accounts.all():
            return {'ok': False, 'error': '账号不存在'}
        previous = self.state.get('usage').get(email)
        key = account_identity_key(self.paths.auth if self.accounts.current() == email else self.paths.snapshot(email), email)
        if (not force and previous and previous.get('identity_key') == key
                and 0 <= time.time() - previous.get('fetched_at', previous.get('attempted_at', 0)) < 600):
            return previous
        cancel = threading.Event()
        accepted = self.begin('usage', email, lambda: self._load_usage([email], cancel),
                              interruptible=True, cancel_event=cancel)
        return {**accepted, 'cached': previous}

    def read_usage(self, email):
        return self.state.get('usage').get(email)

    def read_usage_all(self, days=30):
        from .usage import aggregate, merge_activity
        accounts = self.get_data()['accounts']
        meta = self.state.get('account_meta', {})
        cache = self.state.get('usage')
        saved = self.state.get('usage_archive', {})
        quotas = {a['email']: a for a in self.state.get('cache')['accounts']}
        archived_emails = {a['email'].casefold() for a in accounts}
        archived_rows = {}
        for archived in self.accounts.archived():
            email = archived['email']
            if email.casefold() in archived_emails:
                continue
            archived_emails.add(email.casefold())
            path = self.paths.snapshots / 'removed' / archived['key']
            archived_auth = claims(path).get('https://api.openai.com/auth') or {}
            archived_plan = archived_auth.get('chatgpt_plan_type') if isinstance(archived_auth, dict) else None
            archived_rows[email] = {'email': email, 'alias': meta.get(email, {}).get('alias', ''),
                             'plan': archived_plan if isinstance(archived_plan, str) else 'unknown', 'archived': True,
                             'identity_key': account_identity_key(path, email),
                             'activity_key': activity_identity_key(path, email)}
        # Older archives may have only the identity-bound activity cache left.
        for email in dict.fromkeys([*archived_rows, *saved, *cache]):
            if email not in archived_rows and email.casefold() in archived_emails:
                continue
            archived_emails.add(email.casefold())
            record = saved.get(email, {})
            row = archived_rows.get(email, {})
            if row and record.get('identity_key') != row['identity_key']:
                record = {}
            usage = cache.get(email) or {}
            if record.get('usage'):
                frozen = record['usage']
                if usage.get('identity_key') == record.get('identity_key'):
                    frozen = merge_activity(frozen, usage)
                usage = cache[email] = frozen
            quota = record.get('quota') or quotas.get(email, {})
            key = row.get('identity_key') or record.get('identity_key') or usage.get('identity_key')
            if not row and not record and not (key and usage.get('ok')):
                continue
            plan = next((v for v in (record.get('plan'), row.get('plan'), quota.get('plan'))
                         if v and v != 'unknown'), 'unknown')
            accounts.append({'email': email, 'archived': True, 'identity_key': key,
                             'activity_key': row.get('activity_key') or record.get('activity_key') or key,
                             'alias': record.get('alias') or meta.get(email, {}).get('alias', ''),
                             'plan': plan,
                             'windows': quota.get('windows') or [], 'quota_at': quota.get('fetched_at')})
        return aggregate(accounts, cache, days=days)

    def get_usage_all(self, force=False):
        cache = self.state.get('usage')
        targets = []
        for account in self.get_data()['accounts']:
            email = account['email']
            old = cache.get(email) or {}
            age = time.time() - old.get('fetched_at', old.get('attempted_at', 0))
            # 10 minutes, not an hour: opening the usage page should refresh in
            # the background reasonably often, while repeated opens stay cheap
            # and always render the persisted state.json data first.
            if force or not old or old.get('identity_key') != account['identity_key'] or not 0 <= age < 600:
                targets.append(email)
        if not targets:
            return {'ok': True, 'accepted': False}
        current = self.accounts.current()
        targets.sort(key=lambda value: value != current)
        cancel = threading.Event()
        return self.begin('usage', None, lambda: self._load_usage(targets, cancel),
                          interruptible=True, cancel_event=cancel)

    def read_agent_usage(self, days=30, platform='all', account=None, force=False, include_activity=True):
        from .multi_agent_usage import combine_activity
        if not include_activity and account is None and self.multi_agent_usage.reports:
            return self.multi_agent_usage.cached_report(days, platform, force is True)
        report = self.multi_agent_usage.report(days, platform, None if include_activity and platform == 'codex' else account,
                                               force=force is True)
        if include_activity:
            activity = self.read_usage_all(days) if platform in ('all', 'codex') else None
            return combine_activity(report, activity, days=days, account=account)
        return report

    def refresh_usage_scope(self, email=None):
        targets = self.accounts.all()
        if email is not None:
            if email not in targets:
                return {'ok': False, 'error': '账号不存在'}
            targets = [email]
        cancel = threading.Event()

        def work():
            self._load_usage(targets, cancel)
            if not cancel.is_set():
                self._refresh(targets, cancel)

        return self.begin('usage', email, work, interruptible=True, cancel_event=cancel)

    def get_subscription(self, email, force=False):
        if email not in self.accounts.all():
            return {'ok': False, 'error': '账号不存在'}
        previous = self.state.get('subscriptions').get(email)
        current = self.accounts.current()
        auth_path = self.paths.auth if current == email else self.paths.snapshot(email)
        key = account_identity_key(auth_path, email)
        if (not force and previous and previous.get('identity_key') == key
                and 0 <= time.time() - (previous.get('checked_at') or 0) < 21600):
            return {'ok': True, 'accepted': False, 'subscription': previous}
        def work():
            from .subscription import from_credential
            self.phase('自动读取会员信息')
            result = self.query.run(email, current == email, subscription=True)
            if not result.get('ok'):
                result = from_credential(auth_path, checked_at=int(time.time()),
                    error=result.get('err') or '暂时无法核验账号')
            result['identity_key'] = key
            values = self.state.get('subscriptions')
            values[email] = result
            self.state.update(subscriptions=values)
        return self.begin('subscription', email, work)

    def set_preferences(self, changes):
        if not isinstance(changes, dict):
            return {'ok': False, 'error': '设置格式不合法'}
        writable = {'appearance', 'notify_low', 'notify_reset_expiry', 'notify_credential',
                    'auto_relay', 'early_anchor', 'task_continuation', 'resume_message',
                    'terminal_profiles'}
        if any(key not in writable or not valid_setting(key, value) for key, value in changes.items()):
            return {'ok': False, 'error': '设置项或值不合法'}
        allowed = changes
        if allowed.get('terminal_profiles'):
            try:
                root = Path(allowed['terminal_profiles'])
                resolved = root.resolve()
                if not root.is_absolute() or resolved == self.paths.home or self.paths.home in resolved.parents:
                    return {'ok': False, 'error': '请选择桌面端登录目录以外的终端配置目录'}
            except (OSError, ValueError):
                return {'ok': False, 'error': '终端配置目录无效'}
        with self.desktop_gate, self.lock:
            self.state.setting(**allowed)
            # A changed directory or a disabled switch invalidates the hint at once.
            if 'terminal_profiles' in allowed or allowed.get('auto_relay') is False:
                self._terminal_notice = None
        if allowed.get('task_continuation') is False:
            self.resumer.cancel_active()
        else:
            if allowed.get('task_continuation') is True:
                self.resumer.wake.set()
        if 'auto_relay' in allowed:
            settings = self.state.get('settings')
            self.resumer.set_auto_enabled(settings['auto_relay'],
                                          settings.get('auto_relay_excluded') or [])
        self.notify()
        return {'ok': True}

    def set_relay_pick(self, email=None):
        with self.lock:
            if email is not None and (email not in self.accounts.all() or email == self.accounts.current()):
                return {'ok': False, 'error': '这个账号不能设为下一棒'}
            busy = self.operation and not (self.operation.get('background') or self.operation.get('kind') == 'refresh')
            if email is not None and (busy or self.state.get('adding') or self.state.get('reauth')):
                return {'ok': False, 'error': '请先完成当前操作'}
            account = next((a for a in self.get_data()['accounts'] if a['email'] == email), None)
            if account and relay_plan(account) == 'free':
                return {'ok': False, 'error': '这个账号不能设为下一棒'}
            exhausted = bool(account and known_windows(account)
                             and any(w['used'] >= 100 for w in account['windows']))
            origin = self.accounts.current()
            if exhausted and not origin:
                return {'ok': False, 'error': '请先确认当前账号'}
            if exhausted:
                self.state.update(relay_wait={'id': uuid.uuid4().hex, 'email': email, 'origin': origin})
                self._relay_wait_refresh_after = self._relay_wait_attempt_after = 0.0
                if self.relay_pick == email:
                    self.relay_pick = None
            else:
                self.relay_pick = email
                self.state.change('relay_wait', lambda value:
                    None if value and (email is None or value['email'] == email) else value)
        self.notify()
        mode = 'waiting' if exhausted else 'picked' if email else 'cancelled'
        return {'ok': True, 'mode': mode, 'message': {
            'waiting': '已安排，额度恢复后自动接力', 'picked': '已设为下一棒', 'cancelled': '已取消'}[mode]}

    def cancel_relay_pick(self, email):
        with self.lock:
            if self.relay_pick == email:
                self.relay_pick = None
            self.state.change('relay_wait', lambda value:
                None if value and value['email'] == email else value)
        self.notify()
        return {'ok': True, 'message': '已取消'}

    def _record_reset_limits(self, value):
        self._store_quota(value)
        self.early_anchor.observe_limits(value)
        self.notify()

    def consume_reset(self, email, credit_id, request_id):
        if email not in self.accounts.all():
            return {'ok': False, 'error': '账号不在清单中'}
        def work():
            self.phase('正在核验重置次数')
            with self.desktop_gate:
                outcome = self.resetter.consume(email, credit_id, request_id)
            with self.lock:
                self.operation['message'] = RESET_MESSAGES[outcome]
        return self.begin('reset', email, work)

    def set_auto_relay_account(self, email, enabled):
        if email not in self.accounts.all() or not isinstance(enabled, bool):
            return {'ok': False, 'error': '自动接力账号设置不合法'}
        def toggle(settings):
            excluded = set(settings.get('auto_relay_excluded') or [])
            excluded.discard(email) if enabled else excluded.add(email)
            settings['auto_relay_excluded'] = sorted(excluded)
            return settings
        self.state.change('settings', toggle)
        if email == self.accounts.current():
            self.resumer.set_limit_enabled(email, enabled and
                                          self.state.get('settings').get('auto_relay'))
        self.notify()
        return {'ok': True}

    def set_early_anchor_account(self, email, enabled):
        if email not in self.accounts.all() or type(enabled) is not bool:
            return {'ok': False, 'error': '提前计时账号设置不合法'}
        auth = claims(self.paths.snapshot(email)).get('https://api.openai.com/auth') or {}
        if auth.get('chatgpt_plan_type') != 'plus':
            return {'ok': False, 'error': '提前计时适用于 Plus 账号'}
        def toggle(settings):
            selected = set(settings.get('early_anchor_accounts') or [])
            selected.add(email) if enabled else selected.discard(email)
            settings['early_anchor_accounts'] = sorted(selected)
            return settings
        with self.lock:
            self.state.change('settings', toggle)
        self.notify()
        return {'ok': True}

    def _anchor_allowed(self, email):
        settings = self.state.get('settings')
        return (not self.stop.is_set() and not self.operation and not self.desktop_transitioning()
                and settings.get('early_anchor')
                and email in (settings.get('early_anchor_accounts') or [])
                and email in self.accounts.all() and email != self.accounts.current()
                and self._query_ready(email, self.accounts.current()))

    @contextmanager
    def _anchor_dispatch(self, email):
        """Serialize the final POST write with switching and preference changes."""
        with self.lock:
            if not self._anchor_allowed(email) or not self.desktop_gate.acquire(blocking=False):
                yield False
                return
            try:
                yield True
            finally:
                self.desktop_gate.release()

    def _record_anchor_limits(self, value):
        self._store_quota(value, preserve_resets=True)
        self.notify()

    def resolved_hotkeys(self, emails=None):
        emails = emails or self.accounts.all()
        saved = self.state.get('hotkeys', {})
        saved = saved if isinstance(saved, dict) else {}
        result = {}
        for index, email in enumerate(emails):
            if email in saved:
                result[email] = saved[email]
            else:
                result[email] = f'ctrl+alt+{index + 1}' if index < 9 else None
        return result

    def set_account_hotkey(self, email, shortcut):
        if email not in self.accounts.all():
            return {'ok': False, 'error': '账号不存在'}
        shortcut = shortcut.lower() if isinstance(shortcut, str) else None
        if shortcut is not None and not re.fullmatch(r'(?:ctrl\+alt|ctrl\+shift|alt\+shift|ctrl\+alt\+shift)\+[1-9]', shortcut):
            return {'ok': False, 'error': '请使用两个以上修饰键加数字 1–9'}
        with self.state.lock:
            for other, value in self.resolved_hotkeys().items():
                if other != email and shortcut is not None and value == shortcut:
                    return {'ok': False, 'error': '这个快捷键已分配给其他账号'}
            self.state.change('hotkeys', lambda values: {**values, email: shortcut})
        self.notify()
        return {'ok': True}

    def set_account_meta(self, email, alias='', subscription_date=None):
        """Legacy full-form API; new inline editors use explicit field patches."""
        return self.update_account_meta(email, {'alias': alias, 'subscription_date': subscription_date})

    def update_account_meta(self, email, changes):
        if email not in self.accounts.all():
            return {'ok': False, 'error': '账号不存在'}
        from .account_meta import validate
        try:
            patch = validate(changes)
        except ValueError as error:
            return {'ok': False, 'error': str(error)}
        # State.change locks read/merge/write and publishes only after disk success.
        saved = self.state.change('account_meta', lambda meta: {**meta, email: {
            **meta.get(email, {}), **patch}})
        self.notify()
        return {'ok': True, 'meta': saved[email]}

    def _observe_desktop_account(self):
        origin = self.accounts.current()
        key = account_identity_key(self.paths.auth, origin) if origin else None
        with self.lock:
            if key != self._desktop_binding:
                first = self._desktop_binding is None
                self._desktop_binding = key
                self._desktop_binding_since = time.time()
                if first and origin and self.paths.auth.exists():
                    self._desktop_binding_since = self.paths.auth.stat().st_mtime
            return origin, self._desktop_binding_since

    def _record_usage_limit_events(self, events):
        with self.desktop_gate:
            self._record_current_events(events)

    def _record_current_events(self, events):
        settings = self.state.get('settings')
        origin, active_since = self._observe_desktop_account()
        owned, unknown, events = self._client_owned_events(events)
        if owned:
            # Never drive a task the owning client already continues by itself.
            self.resumer.note_external_avoidance(owned, origin, 'owned_by_orca_native')
        if unknown:
            # Fail closed when Orca dispatch ownership cannot be verified.
            self.resumer.note_external_avoidance(unknown, origin, 'orca_dispatch_unknown')
        if not events:
            return
        account = next((a for a in self.state.get('cache').get('accounts', [])
                        if a.get('email') == origin), None)
        exhausted = [w.get('resets_at') for w in (account or {}).get('windows') or []
                     if isinstance(w.get('used'), (int, float))
                     and w['used'] >= 100 and isinstance(w.get('resets_at'), (int, float))]
        if exhausted:
            events = [{**event, 'account_reset_at': max(exhausted)} for event in events]
        self.resumer.note_limit_events(
            events, origin,
            settings.get('auto_relay') and
            origin not in set(settings.get('auto_relay_excluded') or []),
            active_since=active_since)
        self.log.info('usage_limit_event_detected tasks=%d',
                      len(events))

    def _client_owned_events(self, events):
        """Split off limit failures owned by an externally managing client."""
        return split_client_owned_events(
            self.paths.home,
            events,
            has_takeover=takeover,
            get_selection_source=selection_source,
        )

    def _poll_usage_limit(self, watcher):
        details = None
        try:
            self._observe_desktop_account()
            watcher.poll(self._record_usage_limit_events)
            details = watcher.failure
            if details:
                raise RuntimeError('history_unavailable')
            if watcher.available:
                self.resumer.relay_due()
                self.diagnostics.monitor_ok()
            else:
                self.diagnostics.monitor_waiting()
            return 1
        except Exception as error:
            delay = self.diagnostics.monitor_failed(error, details)
            self.notify()
            return delay

    def start_poll(self):
        self.resumer.start()
        self.updater.start_monitor(self.stop)
        def watch_work():
            delay = 2
            while not self.stop.wait(delay):
                try:
                    results = self.early_anchor.tick(self.state.get('settings'), busy=bool(
                        self.operation or self.state.get('adding') or self.state.get('reauth')))
                    if any(r['status'] in ('started', 'sent', 'failed') for r in results):
                        self.log.info('early_anchor_batch sent=%d failed=%d',
                            sum(r['status'] in ('started', 'sent') for r in results),
                            sum(r['status'] == 'failed' for r in results))
                    delay = 2
                except Exception as error:
                    self.log.warning('early_anchor_watch_failed type=%s', type(error).__name__)
                    delay = 30
        threading.Thread(target=watch_work, name='nx-work-watch', daemon=True).start()
        def watch_login():
            """Complete an explicit login workflow even when its panel is hidden."""
            while not self.stop.wait(.5):
                try:
                    self.tick_login()
                except Exception:
                    # A partial desktop write is retried on the next observation.
                    # No raw paths, credentials or exception text enter logs.
                    self.log.warning('login_watch_failed')
                    self.stop.wait(2)
            with self.gate:
                if self._isolated:
                    self._end_isolated(self._isolated)
        threading.Thread(target=watch_login, name='nx-login-watch', daemon=True).start()

        def watch_usage_limit():
            from .turns import UsageLimitWatcher
            watcher = UsageLimitWatcher(self.paths.home, self.resumer.store)
            delay = 0
            while not self.stop.wait(delay):
                delay = self._poll_usage_limit(watcher)
        threading.Thread(target=watch_usage_limit, name='nx-limit-watch', daemon=True).start()

        def watch_terminals():
            while not self.stop.wait(15):
                try:
                    self.poll_terminal_relays()
                except (OSError, RuntimeError, ValueError) as error:
                    self.log.warning('terminal_relay_poll_failed type=%s', type(error).__name__)
        threading.Thread(target=watch_terminals, name='nx-terminal-watch', daemon=True).start()

        def loop():
            # Refresh the roster slowly. Near exhaustion, probe only the active
            # account each minute; exact task limit errors still take the 1 s path.
            last_current_probe = 0.0
            while not self.stop.is_set():
                settings = self.state.get('settings')
                interval = max(60, int(settings['poll_minutes']) * 60)
                cache = self.state.get('cache')
                current = self.accounts.current()
                account = next((a for a in cache.get('accounts', [])
                                if a.get('email') == current), None)
                now = time.time()
                self.relay_when_recovered()
                relay = self.auto_relay_if_needed() if settings.get('auto_relay') else {}
                if self.operation or relay.get('accepted') or relay.get('reason') == 'refreshing_candidates':
                    pass
                elif self._roster_due(interval, cache.get('updated')):
                    self.refresh(background=True)
                elif (settings.get('auto_relay') and account and account.get('ok')
                      and any(isinstance(w.get('used'), (int, float))
                              and w['used'] >= 80 and w.get('resets_at', 0) > now
                              for w in account.get('windows') or [])
                      and time.monotonic() - last_current_probe >= 60):
                    result = self.refresh(current, background=True)
                    if result.get('accepted'):
                        last_current_probe = time.monotonic()
                if self.stop.wait(15):
                    return
        threading.Thread(target=loop, name='nx-poll', daemon=True).start()



def relay_choices(accounts, current_email, settings, model_relay):
    picked = settings.get('relay_pick')
    excluded = set(settings.get('auto_relay_excluded') or [])
    ranked_auto = relay_candidates(accounts, current_email, excluded, model_relay)
    # The home page suggestion is an offer to act, so it never names an
    # account the user removed from automatic relay. An explicit pick is a
    # user choice and stays as it is.
    recommended = next((a for a in accounts if a['email'] == picked), None) if picked else (
        ranked_auto[0] if ranked_auto else None)
    automatic = automatic_targets(accounts, current_email, settings, ranked=ranked_auto)
    return recommended, automatic
