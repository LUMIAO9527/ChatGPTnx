"""Account selectors for clients that run independently of the desktop."""
from __future__ import annotations

from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess

from .history_store import read_only
from .storage import atomic_bytes, identity


PROFILE_NAME = re.compile(r'[A-Za-z0-9][A-Za-z0-9_.-]{0,63}\Z')


class ScopeUnavailable(RuntimeError):
    pass


SELF_MANAGING_NOTICE = '检测到外部工具正在自行选号，自动接力已避让'
SHARED_SERVERS_NOTICE = '外部工具的共享服务已开启，未自动切号'


class SelfManaging(ScopeUnavailable):
    """The client selects accounts itself; NX only observes and stands aside.

    Any client integration raises this when it detects that the client owns
    account selection, so automatic relay never writes over that choice and
    never starts a selection loop of its own.
    """

    def __init__(self, message=SELF_MANAGING_NOTICE):
        super().__init__(message)


@dataclass(frozen=True)
class Takeover:
    """A client already owning account selection or the shared credential."""

    reason: str
    notice: str


def takeover(client=None):
    """Whether another client already owns the shared credential, read-only.

    Automatic account replacement is skipped whenever this returns a value: the
    same credential would be rewritten behind a running client's back, or a
    shared server would keep serving its cached account.  An unreadable profile
    reports nothing, so a missing integration never blocks the automatic path.
    """
    client = client or OrcaProfiles()
    try:
        if not client.available():
            return None
        settings = client.profile_settings()
    except ScopeUnavailable:
        return None
    if settings.get('automaticAccountSwitching') is True:
        return Takeover('external_managed', SELF_MANAGING_NOTICE)
    if settings.get('experimentalSharedCodexServers') is True:
        return Takeover('system_credential_shared', SHARED_SERVERS_NOTICE)
    return None


def native_policy_enabled(settings):
    if settings.get('automaticAccountSwitching') is True:
        return True
    flag = settings.get('nativeChatAutoContinueAfterUsageLimit')
    return flag if type(flag) is bool else None


def selection_source(client=None):
    try:
        result = (client or OrcaProfiles()).run('account', 'list', '--agent', 'codex')
        host = result['activeAccountIdsByRuntime']['host']
        if host is None:
            return 'system'
        return 'managed' if isinstance(host, str) and host else 'unknown'
    except (ScopeUnavailable, TypeError, KeyError):
        return 'unknown'


def native_continuation(client=None):
    client = client or OrcaProfiles()
    try:
        return client.available() and native_policy_enabled(client.profile_settings()) is True
    except ScopeUnavailable:
        return False


@dataclass(frozen=True)
class Login:
    selector: str
    email: str
    workspace: str

    @property
    def key(self):
        return self.email.casefold(), self.workspace


@dataclass(frozen=True)
class Selection:
    scope: str
    current: Login | None
    accounts: tuple[Login, ...]


def choose(connector, expected, target):
    latest = connector.read()
    if latest.scope != expected.scope or latest.current != expected.current or target not in latest.accounts:
        return False
    try:
        connector.select(target.selector)
    except ScopeUnavailable:
        # A CLI response can be lost after the selection was applied.
        pass
    observed = connector.read()
    return observed.scope == expected.scope and observed.current == target


class TerminalProfiles:
    """Select a signed-in CODEX_HOME for future launches."""

    def __init__(self, root, desktop_auth):
        self.root = Path(root).resolve()
        self.desktop_auth = desktop_auth
        self.pointer = self.root / 'active-profile'

    def read(self):
        root = self.root / 'profiles'
        try:
            current_id = self.pointer.read_text(encoding='utf-8-sig').strip()
            directories = sorted(root.iterdir())
        except OSError:
            raise ScopeUnavailable('请先用终端启动脚本登录一个配置') from None
        logins = []
        for folder in directories:
            if not PROFILE_NAME.fullmatch(folder.name) or not folder.is_dir() or folder.resolve() != folder:
                continue
            auth = folder / 'auth.json'
            try:
                if auth.samefile(self.desktop_auth):
                    continue
            except OSError:
                pass
            email, workspace = identity(auth)
            if email and workspace:
                logins.append(Login(folder.name, email, workspace))
        current = next((a for a in logins if a.selector == current_id), None)
        return Selection(str(self.root), current, tuple(logins))

    def select(self, selector):
        atomic_bytes(self.pointer, (selector + '\n').encode('utf-8'))


class OrcaProfiles:
    """Use the installed Orca CLI for host-side managed Codex accounts."""

    def __init__(self, root=None, executable=None):
        self.root = Path(root or Path(os.environ.get('APPDATA', str(Path.home()))) / 'orca')
        bundled = Path(os.environ.get('LOCALAPPDATA', str(Path.home()))) / 'Programs/orca/resources/bin/orca.exe'
        self.executable = executable or shutil.which('orca.exe') or (str(bundled) if bundled.is_file() else None)

    def available(self):
        """Whether this client exists at all; absence stays silent in the UI."""
        return bool(self.executable) or (self.root / 'orca-profile-index.json').is_file()

    def _command(self, *args):
        if not self.executable:
            raise ScopeUnavailable('未找到 Orca CLI')
        env = {key: value for key, value in os.environ.items()
               if key not in ('ORCA_ENVIRONMENT', 'ORCA_PAIRING_CODE')}
        try:
            try:
                result = subprocess.run([str(self.executable), *args, '--json'],
                    env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                    timeout=8, creationflags=0x08000000 if os.name == 'nt' else 0)
                reply = json.loads(result.stdout)
                timeout_reply = False
                failed = result.returncode != 0
            except subprocess.TimeoutExpired as timeout:
                # A timed-out CLI may already have flushed its structured error.
                # Never infer an ID from a partial frame or free-form diagnostics.
                reply = json.loads(timeout.stdout or b'{}')
                failed = timeout_reply = True
            if not failed and args == ('agent-context',) and isinstance(reply, dict) and 'commands' in reply:
                return reply
            if failed or not isinstance(reply, dict) or reply.get('ok') is not True:
                if args[:2] == ('agent', 'send') and isinstance(reply, dict):
                    error = reply.get('error')
                    data = error.get('data') if isinstance(error, dict) else None
                    request = data.get('orchestrationRequestId') if isinstance(data, dict) else None
                    ambiguous = timeout_reply or isinstance(error, dict) and (
                        error.get('code') in ('operation_unknown', 'timeout', 'connection_lost')
                        or isinstance(data, dict) and data.get('reason') == 'operation_unknown')
                    if ambiguous and isinstance(request, str) and re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9_.:-]{0,127}', request):
                        failure = ScopeUnavailable('Orca send outcome unknown')
                        failure.request_id = request
                        raise failure
                raise ValueError('orca response')
            return reply.get('result')
        except (OSError, ValueError, subprocess.SubprocessError):
            raise ScopeUnavailable('Orca 账号接口暂不可用') from None

    def run(self, *args):
        """One read-only or explicitly requested Orca command, JSON validated."""
        return self._command(*args)

    def capability_registry(self):
        return self.run('agent-context')

    def profile_settings(self):
        """The active profile's settings document; read-only."""
        return self._profile_settings()[1]

    def _profile_settings(self):
        try:
            index = json.loads((self.root / 'orca-profile-index.json').read_text(encoding='utf-8-sig'))
            profile = index.get('activeProfileId')
            if not isinstance(profile, str) or not PROFILE_NAME.fullmatch(profile):
                raise ValueError('orca profile')
            with read_only(self.root / 'profiles' / profile / 'profile-state.db') as db:
                row = db.execute("SELECT payload FROM profile_state_documents WHERE domain='settings'").fetchone()
            settings = json.loads(row[0])
            if not isinstance(settings, dict) or type(settings.get('automaticAccountSwitching', False)) is not bool:
                raise ValueError('orca settings')
            return profile, settings
        except (AttributeError, OSError, sqlite3.Error, TypeError, ValueError):
            raise ScopeUnavailable('无法读取 Orca 的自动切换设置') from None

    def read(self):
        profile, settings = self._profile_settings()
        if settings.get('automaticAccountSwitching'):
            raise SelfManaging()
        result = self._command('account', 'list', '--agent', 'codex')
        if not isinstance(result, dict) or not isinstance(result.get('accounts'), list):
            raise ScopeUnavailable('Orca 未返回本机托管账号')
        runtime = result.get('activeAccountIdsByRuntime')
        if not isinstance(runtime, dict):
            raise ScopeUnavailable('Orca CLI 需要支持分别读取 Windows 与 WSL 账号')
        logins = []
        for entry in result['accounts']:
            if not isinstance(entry, dict) or entry.get('managedHomeRuntime') != 'host':
                continue
            selector, email = entry.get('id'), entry.get('email')
            workspace = entry.get('workspaceAccountId')
            if all(isinstance(value, str) and value for value in (selector, email, workspace)):
                logins.append(Login(selector, email, workspace))
        current = next((a for a in logins if a.selector == runtime.get('host')), None)
        return Selection(profile, current, tuple(logins))

    def select(self, selector):
        self._command('account', 'select', '--agent', 'codex', '--account', selector)
