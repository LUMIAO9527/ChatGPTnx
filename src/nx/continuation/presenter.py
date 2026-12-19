"""Read-only UI projections for continuation groups, summary, and items.

Explicitly separates the intended switch ``target`` from any verified executed
account so UI and callers never misrepresent an unverified turn's account.
"""
from __future__ import annotations

import time

from ..quota_policy import number
from ..task_metadata import task_metadata
from .model import ACTIVE, DELEGATED, _code, _legacy_native


def uncertain_accounts(rows, switches) -> set[str]:
    """Revisions whose executed account cannot be proven to match ``target``.

    A released turn can be observed after switching away and back. The intended
    switch target alone cannot prove which account actually ran the turn.
    """
    anchors = {
        fact['operation_id']: (fact, switches[i + 1] if i + 1 < len(switches) else None)
        for i, fact in enumerate(switches)
        if fact.get('operation_id')
    }
    uncertain: set[str] = set()
    linked: set[tuple[str, str]] = set()
    for row in rows:
        if (row.get('channel') != 'orca' and row.get('route') != 'orca'
                or row['state'] not in ('done', 'failed', 'sent')):
            continue
        fact, following = anchors.get(row.get('operation_id') or row.get('reset_operation'), ({}, None))
        began = following.get('switch_started_at') if following else None
        if (row.get('target') and fact.get('target') == row['target'] and fact.get('target_auth_sha')
                and (row['state'] != 'done' or row.get('linked'))
                and fact['target_auth_sha'] == row.get('target_auth_sha')
                and (not following or number(began) and began > row['updated_at'])):
            continue
        uncertain.add(row['revision'])
        if row.get('linked'):
            linked.add((row['thread_id'], row['linked']))
    # The watcher can also create a separate blocked row for this failure.
    uncertain.update(
        r['revision'] for r in rows
        if r['state'] == 'blocked' and (r['thread_id'], r.get('turn_id')) in linked
    )
    return uncertain


def display_item(row: dict, info: dict, *, retry_ready, uncertain: bool = False) -> dict:
    """Project one persisted row into a read-only UI item dictionary."""
    state = row['state']
    thread = row['thread_id']
    sub = info.get('kind') == 'subagent'
    route = row.get('channel') or row.get('route')
    open_target = info.get('parent_id') if sub and route != 'orca' else thread
    retry = None
    if state == 'blocked' and (row.get('target') or row.get('retry_source')) and not sub:
        try:
            if retry_ready(row):
                retry = 'retry'
        except Exception:
            pass
    intended_target = row.get('target')
    verified_account = None
    if state == 'done' and intended_target and not uncertain:
        if (row.get('channel') or row.get('route')) != 'orca' or row.get('linked'):
            verified_account = intended_target
    item = dict(
        thread_id=thread,
        route=route,
        revision=row['revision'],
        state=state,
        reason=_code(row.get('reason')),
        note=row['note'],
        title=info.get('title'),
        is_subagent=sub,
        parent_thread_id=info.get('parent_id'),
        open_target=open_target,
        retry_action=retry,
        can_ack=bool(row.get('unresolved')),
        remaining=max(0, 3 - len(row.get('chain', []))),
        intended_target=intended_target,
        verified_account=verified_account,
    )
    if uncertain:
        item['account_unverified'] = True
        if state == 'done':
            if row.get('linked'):
                item['note'] = '原线程已启动，账号未核实'
            else:
                item.update(start_unverified=True, note='原线程启动情况及账号未核实')
        elif state == 'failed':
            item['note'] = f"{item['note']}，账号未核实"
    return item


def build_groups(home, rows, switches, *, details: bool = False, retry_ready=None) -> list[dict]:
    """Group persisted rows by operation/revision for summary or detail display."""
    uncertain = uncertain_accounts(rows, switches) if details else set()
    meta = task_metadata(home, [r['thread_id'] for r in rows]) if details else {}
    grouped: dict[str, dict] = {}
    for row in sorted(rows, key=lambda r: r['updated_at'], reverse=True):
        if _legacy_native(row):
            row = dict(row, **DELEGATED)
        key = row.get('operation_id', row['revision'])
        group = grouped.setdefault(
            key,
            dict(
                id=key,
                origin=row.get('origin'),
                target=row.get('target'),
                intended_target=row.get('target'),
                verified_account=None,
                scheduled_at=row.get('scheduled_at'),
                updated_at=row['updated_at'],
                total=0,
                done=0,
                failed=0,
                blocked=0,
                delegated=0,
                waiting=0,
                items=[],
                seen=row.get('seen'),
            ),
        )
        group['total'] += 1
        group['waiting' if row['state'] in ACTIVE else row['state']] += 1
        if details:
            item = display_item(
                row,
                meta.get(row['thread_id'], {}),
                retry_ready=retry_ready or (lambda _row: False),
                uncertain=row['revision'] in uncertain,
            )
            group['items'].append(item)
    for group in grouped.values():
        group['phase'] = (
            ('resuming' if group['target'] else 'queued')
            if group['waiting']
            else ('failed' if group['failed'] or group['blocked'] else 'done')
        )
        if details and group['target']:
            verified = [i['verified_account'] for i in group['items'] if i['state'] == 'done']
            if verified and all(v == group['target'] for v in verified):
                group['verified_account'] = group['target']
    return list(grouped.values())


def build_summary(groups: list[dict], unavailable_origin=None) -> dict | None:
    """Pick the active or recently completed non-delegated continuation summary."""
    visible = [dict(g) for g in groups if g['total'] > g['delegated']]
    for g in visible:
        g['total'] -= g['delegated']
    for g in visible:
        if g['waiting']:
            if g['phase'] == 'queued':
                if not unavailable_origin or g['origin'] != unavailable_origin or g['seen']:
                    continue
                g['phase'] = 'waiting_account'
            return g
    if visible and not visible[0]['waiting'] and not visible[0]['seen'] and time.time() - visible[0]['updated_at'] < 300:
        return visible[0]
    return None
