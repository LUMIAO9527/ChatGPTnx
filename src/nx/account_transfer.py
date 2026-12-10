"""Import and export one saved account, from that account's detail page.

Two shapes, both already known to the rest of the product:

* the standard login document ``导入已有凭据`` already reads, written as plain
  JSON so it still imports on another machine, and
* the ``email----password----2FA`` line ``account_vault.parse_line`` reads.

Nothing here invents a second format. An account is only ever touched by
itself: a line or a file that carries a different e-mail is refused instead of
being written to the account the page belongs to.
"""
from __future__ import annotations

import json
import re
from datetime import date

from .account_vault import VaultError, parse_line
from .backup import commit
from .credential_import import ImportProblem, parse_account, read_files
from .credentials import assert_safe_path, encode_credential_bytes, read_credential_bytes
from .totp import TotpError, looks_like_secret, normalize_secret

SEPARATOR = re.compile(r'-{4,}|\||\t+')
MAX_TEXT = 8192


class TransferError(ValueError):
    """Safe to show: describes the shape of the problem, never a value."""


def _account(service, email):
    if not isinstance(email, str) or not email.strip():
        raise TransferError('请先选择一个账号')
    for item in service.accounts.all():
        if item.casefold() == email.strip().casefold():
            return item
    raise TransferError('这个账号已不在列表中')


def filename(email, suffix):
    safe = re.sub(r'[^A-Za-z0-9._-]+', '-', str(email)).strip('-')[:64] or 'account'
    return f'ChatGPTnx-{safe}-{date.today().isoformat()}.{suffix}'


# ---- export ------------------------------------------------------------
def credential_text(service, email):
    """The portable login document for one account, in the standard format."""
    account = _account(service, email)
    path = assert_safe_path(service.paths.snapshot(account))
    try:
        document = json.loads(read_credential_bytes(path).decode('utf-8-sig'))
    except FileNotFoundError:
        raise TransferError('这个账号缺少可导出的登录凭据') from None
    except (OSError, ValueError, UnicodeError):
        raise TransferError('这个账号的登录凭据无法读取') from None
    try:
        credential = parse_account(document, path.name)
    except ImportProblem:
        raise TransferError('这个账号缺少可导出的登录凭据') from None
    if credential.email.casefold() != account.casefold():
        raise TransferError('登录凭据与这个账号不一致')
    return json.dumps(json.loads(credential.raw.decode('utf-8')), ensure_ascii=False, indent=2) + '\n'


def login_line(service, email):
    """``email----password----2FA`` with only the material that is saved."""
    account = _account(service, email)
    entry = service.vault.get(account) if service.vault is not None else None
    password = entry.password if entry else ''
    secret = entry.secret if entry else ''
    if password and secret:
        return f'{account}----{password}----{secret}'
    if password:
        return f'{account}----{password}'
    if secret:
        # The empty password keeps its column, so the shared parser still reads
        # the seed as 2FA instead of a password.
        return f'{account}||{secret}'
    raise TransferError('这个账号还没有录入密码与 2FA')


# ---- import ------------------------------------------------------------
def parse_login(text, email):
    """Read the one line the fill page accepts for a known account."""
    if not isinstance(text, str):
        raise TransferError('请粘贴账号资料')
    if len(text) > MAX_TEXT:
        raise TransferError('粘贴内容过长')
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    if not lines:
        raise TransferError('请粘贴账号资料')
    if len(lines) > 1:
        raise TransferError('请只粘贴一行账号资料')
    line = lines[0]
    values = [part.strip() for part in SEPARATOR.split(line)] if SEPARATOR.search(line) else [line]
    if '@' in values[0]:
        if values[0].casefold() != email.casefold():
            raise TransferError('邮箱与当前账号不一致')
        values = values[1:]
        if not values:
            raise TransferError('请填写密码或 2FA')
    elif len(values) == 1 and looks_like_secret(values[0]):
        return {'password': '', 'secret': normalize_secret(values[0])}
    if not 1 <= len(values) <= 3:
        raise TransferError('请使用密码、2FA 资料和可选兑换链接')
    try:
        # The account is the page's account; its column is added back for the
        # shared parser and never taken from the pasted text.
        fields = parse_line('|'.join([email] + values))
    except (VaultError, TotpError) as error:
        raise TransferError(str(error)) from None
    return _login_fields(fields)


def _login_fields(fields):
    if fields.get('exchange_code') or fields.get('exchange_url'):
        raise TransferError('第 3 项不是 2FA 密钥')
    password = fields.get('password') or ''
    secret = fields.get('secret') or ''
    if not password and not secret:
        raise TransferError('请填写密码或 2FA')
    return {'password': password, 'secret': secret}


def import_login(service, email, text):
    """Write the pasted password and 2FA seed onto this one account."""
    account = _account(service, email)
    if service.vault is None:
        raise TransferError(service.vault_error or '账号库不可用')
    fields = parse_login(text, account)
    try:
        service.vault.put(account, password=fields['password'] or None,
                          secret=fields['secret'] or None)
    except (VaultError, TotpError) as error:
        raise TransferError(str(error)) from None
    except OSError:
        raise TransferError('账号库保存失败，请重试') from None
    service.notify()
    return {'ok': True, 'password': bool(fields['password']), 'secret': bool(fields['secret'])}


def import_credential(service, email, paths):
    """Replace one account's saved login document after the e-mail matches."""
    account = _account(service, email)
    if not isinstance(paths, list) or len(paths) != 1:
        raise TransferError('请选择一个 JSON 文件')
    accounts, issues = read_files(paths)
    if issues:
        raise TransferError(issues[0]['problem'])
    if len(accounts) != 1:
        raise TransferError('请选择单个账号的登录凭据')
    credential = accounts[0]
    if credential.email.casefold() != account.casefold():
        raise TransferError('所选凭据与当前账号不一致')
    with service.backups.exclusive():
        commit(service.paths, {service.paths.snapshot(account):
                               encode_credential_bytes(credential.raw)})
    service.notify()
    return {'ok': True, 'email': account}