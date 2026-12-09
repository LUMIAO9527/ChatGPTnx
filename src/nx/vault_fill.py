"""Fill missing passwords and TOTP secrets for saved accounts, matched by e-mail.

Lines are parsed by ``account_vault.parse_line`` - the same parser behind the
clipboard refill and the "导入账号密码" batch - so a pasted
``email----password----2FA`` list behaves identically in every entry point.

Only accounts already saved on this machine are touched, an existing password or
secret is preserved unless the caller explicitly asks to replace it, and the
whole batch lands through one encrypted vault replacement. Values never leave
this module: the review rows the panel receives are booleans only.
"""
from __future__ import annotations

from .account_vault import VaultError, parse_line
from .totp import TotpError

MAX_TEXT = 64 * 1024
MAX_LINES = 200  # Matches account_vault.MAX_ENTRIES.

FIELDS = ('password', 'secret')


class FillError(ValueError):
    """Safe to show: describes the shape of the input, never a value."""


def read_records(text: object):
    """Parse every non-empty line; the first line for an e-mail wins."""
    if not isinstance(text, str):
        raise FillError('请粘贴账号资料')
    if len(text) > MAX_TEXT:
        raise FillError('粘贴内容过长，请分批补全')
    records, errors, seen = [], [], set()
    for number, line in enumerate(text.splitlines(), 1):
        line = line.strip()
        if not line:
            continue
        if len(records) >= MAX_LINES:
            raise FillError('单次最多补全 %d 个账号，请分批处理' % MAX_LINES)
        try:
            fields = parse_line(line)
        except (VaultError, TotpError) as error:
            errors.append({'line': number, 'problem': str(error)})
            continue
        email = fields['email']
        if email.casefold() in seen:
            errors.append({'line': number, 'email': email, 'problem': '同一邮箱重复，保留第一行'})
            continue
        seen.add(email.casefold())
        records.append({'line': number, 'email': email,
                        'password': fields.get('password') or '',
                        'secret': fields.get('secret') or '',
                        # A third column that is not a TOTP seed is redemption
                        # material; the batch that only fills logins leaves it be.
                        'redemption': bool(fields.get('exchange_code') or fields.get('exchange_url'))})
    return records, errors


def review(text: object, *, accounts, vault, replace: bool = False):
    """Match parsed lines against saved accounts. Returns (rows, errors, writes).

    ``writes`` still carries the values and stays inside the backend; ``rows`` is
    what the panel may render.
    """
    roster = {email.casefold(): email for email in accounts}
    records, errors = read_records(text)
    rows, writes = [], []
    for record in records:
        saved = roster.get(record['email'].casefold())
        if saved is None:
            rows.append({'line': record['line'], 'email': record['email'], 'account': False,
                         'fills': [], 'kept': [], 'problem': '没有这个账号',
                         'has_password': False, 'has_secret': False})
            continue
        entry = vault.get(saved)
        has_password = bool(entry and entry.password)
        has_secret = bool(entry and entry.secret)
        fills, kept = [], []
        for field in FIELDS:
            if not record[field]:
                continue
            if field == 'password' and has_password and not replace:
                kept.append(field)
            elif field == 'secret' and has_secret and not replace:
                kept.append(field)
            else:
                fills.append(field)
        problem = ''
        if record['redemption'] and not record['secret'] and not has_secret:
            problem = '第 3 项不是 2FA 密钥'
        row = {'line': record['line'], 'email': saved, 'account': True, 'fills': fills,
               'kept': kept, 'problem': problem,
               'has_password': has_password, 'has_secret': has_secret}
        rows.append(row)
        if fills:
            write = {'email': saved}
            for field in fills:
                write[field] = record[field]
            writes.append(write)
    return rows, errors, writes


def totals(rows):
    matched = [row for row in rows if row['account']]
    filling = [row for row in matched if row['fills']]
    return {'matched': len(matched), 'unmatched': len(rows) - len(matched),
            'filling': len(filling), 'complete': len(matched) - len(filling),
            'password': sum('password' in row['fills'] for row in filling),
            'secret': sum('secret' in row['fills'] for row in filling)}


def fill(text: object, *, accounts, vault, replace: bool = False, commit: bool = False):
    """Review a pasted batch and, when asked, write it in one transaction."""
    rows, errors, writes = review(text, accounts=accounts, vault=vault, replace=replace)
    if not rows and not errors:
        raise FillError('请粘贴账号资料')
    summary = totals(rows)
    if commit:
        if not writes:
            raise FillError('没有可以补全的资料')
        try:
            vault.put_many(writes)
        except (OSError, ValueError):
            raise FillError('账号库保存失败，请重试') from None
    return {'ok': True, 'rows': rows, 'errors': errors, 'replace': bool(replace),
            'written': len(writes) if commit else 0, **summary}