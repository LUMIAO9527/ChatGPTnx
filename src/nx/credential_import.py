"""Review and import local ChatGPT OAuth snapshots without changing desktop auth."""
from collections.abc import Iterable
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path

from .backup import commit, dump, load
from .credentials import FORMAT_KEY, assert_safe_path, decode_credential_bytes, encode_credential_bytes
from .storage import _token_claims, account_identity_key, credential_identity_key, identity, safe_email

MAX_FILE_SIZE = 32 * 1024 * 1024
MAX_BATCH_SIZE = 32 * 1024 * 1024
MAX_ACCOUNTS = 500  # Fits the existing transfer journal.


class ImportProblem(ValueError):
    """An import message suitable for displaying in the panel."""


@dataclass(frozen=True)
class Credential:
    email: str
    source: str
    raw: bytes
    identity_key: str


def parse_account(document, source: str) -> Credential:
    if not isinstance(document, dict) or document.get('auth_mode') not in (None, 'chatgpt'):
        raise ImportProblem('需要 ChatGPT 登录凭据')
    tokens = document.get('tokens', document)
    fields = ('id_token', 'access_token', 'refresh_token')
    if not isinstance(tokens, dict) or any(
        not isinstance(tokens.get(key), str) or not tokens[key] or any(c.isspace() for c in tokens[key])
        for key in fields
    ):
        raise ImportProblem('缺少完整的登录令牌')
    claims = _token_claims({'tokens': tokens})
    if len(tokens['id_token'].split('.')) != 3:
        raise ImportProblem('身份令牌格式不合法')
    try:
        email = safe_email(claims.get('email'))
        declared = safe_email(document.get('email', email))
    except ValueError as error:
        raise ImportProblem('缺少有效的账号邮箱') from error
    if declared.casefold() != email.casefold():
        raise ImportProblem('邮箱与身份令牌不匹配')

    normalized = dict(tokens) if 'tokens' in document else {key: tokens[key] for key in fields}
    auth = claims.get('https://api.openai.com/auth')
    claim_workspace = auth.get('chatgpt_account_id') if isinstance(auth, dict) else None
    workspace = tokens.get('account_id') or document.get('account_id') or claim_workspace
    if workspace is not None:
        if not isinstance(workspace, str) or workspace.strip() != workspace or not workspace:
            raise ImportProblem('工作区标识不合法')
        normalized['account_id'] = workspace
    refreshed = document.get('last_refresh')
    if refreshed is not None:
        try:
            if datetime.fromisoformat(refreshed.replace('Z', '+00:00')).utcoffset() is None:
                raise ValueError()
        except (AttributeError, ValueError):
            raise ImportProblem('刷新时间格式不合法') from None
    raw = dump({'auth_mode': 'chatgpt', 'OPENAI_API_KEY': None, 'tokens': normalized,
                'last_refresh': refreshed or '1970-01-01T00:00:00Z'})
    if len(raw) > 2 * 1024 * 1024:
        raise ImportProblem('账号凭据过大')
    return Credential(email, source, raw, credential_identity_key(raw, email))


def issue(source: str, problem: str, email: str | None = None) -> dict[str, str | None]:
    return {'source': source, 'problem': problem, 'email': email}


def read_files(paths: Iterable[str | Path]) -> tuple[list[Credential], list[dict[str, str | None]]]:
    accounts: list[Credential] = []
    issues: list[dict[str, str | None]] = []
    total_bytes = 0
    for path in map(Path, paths):
        source = path.name
        try:
            if path.suffix.lower() != '.json':
                issues.append(issue(source, '请选择 JSON 文件'))
                continue
            path = assert_safe_path(path)
            remaining = min(MAX_FILE_SIZE, MAX_BATCH_SIZE - total_bytes)
            if path.stat().st_size > remaining:
                issues.append(issue(source, '超出凭据读取大小上限'))
                continue
            with path.open('rb') as stream:
                raw = stream.read(remaining + 1)
            if len(raw) > remaining:
                issues.append(issue(source, '超出凭据读取大小上限'))
                continue
            total_bytes += len(raw)
            document = load(raw)
            if isinstance(document, dict) and FORMAT_KEY in document:
                document = load(decode_credential_bytes(raw))
        except OSError:
            issues.append(issue(source, '无法读取文件或解密凭据'))
            continue
        except (ValueError, RecursionError):
            issues.append(issue(source, 'JSON 内容无效'))
            continue
        if isinstance(document, dict) and isinstance(document.get('accounts'), list):
            document = document['accounts']
        rows = document if isinstance(document, list) else [document]
        if not rows:
            issues.append(issue(source, '没有账号凭据'))
        for index, row in enumerate(rows, 1):
            label = f'{source} · 第 {index} 项' if isinstance(document, list) else source
            if len(accounts) >= MAX_ACCOUNTS or index > MAX_ACCOUNTS:
                issues.append(issue(source, '超出单次识别上限，其余条目可另行导入'))
                break
            try:
                accounts.append(parse_account(row, label))
            except ImportProblem as error:
                issues.append(issue(label, str(error)))
            except (ValueError, RecursionError):
                issues.append(issue(label, '账号凭据格式不合法'))
    return accounts, issues


class CredentialImport:
    def __init__(self, service):
        self.service = service
        self.pending: list[Credential] = []

    def clear(self):
        self.pending = []
        return {'ok': True}

    def _available(self, credentials):
        service = self.service
        emails = {email.casefold() for email in service.accounts.all()}
        identities = set()
        snapshots = service.paths.snapshots
        for path in (*snapshots.glob('*.json'), *(snapshots / 'removed').glob('*.json')):
            if path.parent == snapshots:
                emails.add(path.stem.casefold())
            email, _ = identity(path)
            if email:
                emails.add(email.casefold())
                identities.add(account_identity_key(path, email))

        available, issues = [], []
        seen = set()
        seen_identities = set()
        for item in credentials:
            folded = item.email.casefold()
            problem = None
            if folded in emails or item.identity_key in identities:
                problem = '此设备已保存该账号或同邮箱凭据'
            elif item.identity_key in seen_identities:
                problem = '本批次重复账号'
            elif folded in seen:
                problem = '本批次同邮箱凭据冲突，保留第一项'
            if problem:
                issues.append(issue(item.source, problem, item.email))
                continue
            seen.add(folded)
            seen_identities.add(item.identity_key)
            available.append(item)
        return available, issues

    def review(self, paths):
        self.clear()
        accounts, issues = read_files(paths)
        self.pending, skipped = self._available(accounts)
        return {'ok': True,
                'accounts': [{'email': item.email, 'source': item.source} for item in self.pending],
                'issues': issues + skipped}

    def save(self):
        if not self.pending:
            raise ImportProblem('请选择要导入的登录凭据')
        service = self.service
        with service.backups.exclusive():
            accounts, skipped = self._available(self.pending)
            if accounts:
                paths = service.paths
                writes = {paths.snapshot(item.email): encode_credential_bytes(item.raw) for item in accounts}
                order = service.accounts.all() + [item.email for item in accounts]
                writes[paths.order] = service.accounts.order_bytes(order)
                commit(paths, writes)
            self.clear()
        if accounts:
            service.notify()
        return {'ok': True, 'added': len(accounts), 'emails': [item.email for item in accounts],
                'issues': skipped}
