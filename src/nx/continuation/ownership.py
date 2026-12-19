"""Single continuation ownership classifier shared by core, scheduler, and adapters.

Product rule (owner mandate):
- ONLY Orca-managed child tasks (`structworker` / active `dispatch_contexts`
  assignee) stay native to Orca.
- Unknown/unverified Orca dispatch ownership fails closed as `Ownership.UNKNOWN`
  (`orca_dispatch_unknown`) rather than silently dropping or blindly claiming.
- Everything else — Bot Home (`local_bot_home`), other Bot threads
  (`bot_thread`, `external_bot_thread` without active managed dispatch),
  ordinary project chats (`ordinary_chat`), Desktop, and CLI — is owned and
  automatically resumed by NX.
"""
from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import sqlite3

from .. import relay_scope
from ..adapters.orca_contract import dispatch_ownership
from ..history_store import read_only
from ..task_metadata import task_metadata
from .model import NATIVE_ROLES, NX_ORCA_ROLES, Ownership, ReasonCode


@dataclass(frozen=True)
class OwnershipDecision:
    ownership: Ownership
    role: str | None = None
    reason: str | None = None

    @property
    def is_native(self) -> bool:
        return self.ownership is Ownership.ORCA_NATIVE

    @property
    def is_unknown(self) -> bool:
        return self.ownership is Ownership.UNKNOWN


def is_native_role(orca_role: str | None) -> bool:
    """True strictly for Orca-managed child tasks (`structworker`)."""
    return orca_role in NATIVE_ROLES


def is_nx_orca_role(orca_role: str | None) -> bool:
    """True for every non-managed Orca conversation role resumed by NX."""
    return orca_role in NX_ORCA_ROLES


def classify_ownership(route: str | None, orca_role: str | None = None) -> OwnershipDecision:
    """Classify continuation ownership for any route and Orca role."""
    if route == 'orca':
        if is_native_role(orca_role):
            return OwnershipDecision(
                Ownership.ORCA_NATIVE,
                role=orca_role,
                reason=ReasonCode.OWNED_BY_ORCA_NATIVE.value,
            )
        if is_nx_orca_role(orca_role):
            return OwnershipDecision(Ownership.NX, role=orca_role)
        return OwnershipDecision(
            Ownership.UNKNOWN,
            role=orca_role,
            reason=ReasonCode.ORCA_DISPATCH_UNKNOWN.value,
        )
    return OwnershipDecision(Ownership.NX, role=None)


def is_orca_originator(info: dict | None) -> bool:
    originator = (info or {}).get('originator') or ''
    return isinstance(originator, str) and originator.casefold().startswith('orca')


def _resolve_orca_role(event: dict, *, root: Path | None = None) -> str:
    """Resolve factual Orca dispatch ownership from read-only SQLite state.

    Returns ``'structworker'`` only for an active ``dispatch_contexts`` assignee,
    a known NX role when dispatch ownership is confirmed ``'inactive'``, and
    ``'unknown'`` on any missing/ambiguous binding or dispatch DB read error.
    """
    explicit = event.get('orca_role')
    thread_id = event.get('thread_id')
    turn_id = event.get('turn_id')
    if not thread_id or not turn_id:
        return 'unknown'
    try:
        orca_root = Path(root) if root is not None else Path(relay_scope.OrcaProfiles().root)
        with read_only(orca_root / 'agent-session-domain.db') as db:
            rows = db.execute("""
                SELECT DISTINCT a.session_id
                FROM journal_submission_attempts a
                JOIN journal_chat_state USING(session_id, epoch)
                JOIN agent_session_records r USING(session_id)
                WHERE a.codex_thread_id=? AND a.codex_turn_id=?
                  AND a.current=1 AND a.dispatch_state='accepted'
            """, (thread_id, turn_id)).fetchall()
        if len(rows) != 1:
            return 'unknown'
        sid = rows[0][0]
        with read_only(orca_root / 'orchestration.db') as db:
            ownership = dispatch_ownership(db, sid)
    except (OSError, sqlite3.Error, ValueError, TypeError):
        return 'unknown'
    if ownership == 'managed':
        return 'structworker'
    if ownership == 'inactive':
        return explicit if is_nx_orca_role(explicit) else 'ordinary_chat'
    return 'unknown'


def split_client_owned_events(
    home,
    events,
    *,
    has_takeover,
    get_selection_source,
    resolve_role=None,
):
    """Split Orca quota events at ingestion strictly by the single ownership rule.

    Returns ``(owned, unknown, nx_events)``:
    - ``owned``: active Orca-managed child tasks (``structworker``) when the host
      manages credentials externally.
    - ``unknown``: Orca quota events whose dispatch ownership cannot be confirmed
      while the host manages credentials (fail-closed).
    - ``nx_events``: all non-managed Orca roles (``ordinary_chat``,
      ``local_bot_home``, ``bot_thread``, ``external_bot_thread``), non-Orca
      routes, and all events when Orca uses the system account.
    """
    info = task_metadata(home, [event['thread_id'] for event in events])
    orca_candidates = [
        event for event in events
        if event.get('failure_kind') == 'usage_limit'
        and is_orca_originator(info.get(event['thread_id']))
    ]
    if not orca_candidates:
        return [], [], list(events)
    external_managed = bool(has_takeover()) or get_selection_source() == 'managed'
    if not external_managed:
        return [], [], list(events)
    resolver = resolve_role or _resolve_orca_role
    owned, unknown = [], []
    for event in orca_candidates:
        decision = classify_ownership('orca', resolver(event))
        if decision.is_native:
            owned.append(event)
        elif decision.is_unknown:
            unknown.append(event)
    handled_ids = {id(event) for event in owned} | {id(event) for event in unknown}
    return owned, unknown, [event for event in events if id(event) not in handled_ids]
