"""Single continuation ownership classifier shared by core, scheduler, and adapters.

Product rule (owner mandate):
- ONLY Orca-managed child tasks (`structworker` / active `dispatch_contexts`
  assignee) stay native to Orca (plus Orca events when Orca itself owns
  account selection or shared credential management).
- Everything else — Bot Home (`local_bot_home`), other Bot threads
  (`bot_thread`, `external_bot_thread` without active managed dispatch),
  ordinary project chats (`ordinary_chat`), Desktop, and CLI — is owned and
  automatically resumed by NX.
"""
from __future__ import annotations

from dataclasses import dataclass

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


def is_native_role(orca_role: str | None) -> bool:
    """True strictly for Orca-managed child tasks (`structworker`)."""
    return orca_role in NATIVE_ROLES


def is_nx_orca_role(orca_role: str | None) -> bool:
    """True for every non-managed Orca conversation role resumed by NX."""
    return orca_role in NX_ORCA_ROLES


def classify_ownership(route: str | None, orca_role: str | None = None, *,
                       external_managed: bool = False) -> OwnershipDecision:
    """Classify continuation ownership for any route and Orca role."""
    if route == 'orca':
        if external_managed:
            return OwnershipDecision(
                Ownership.ORCA_NATIVE,
                role=orca_role,
                reason=ReasonCode.OWNED_BY_ORCA_NATIVE.value,
            )
        if is_native_role(orca_role):
            return OwnershipDecision(
                Ownership.ORCA_NATIVE,
                role=orca_role,
                reason=ReasonCode.OWNED_BY_ORCA_NATIVE.value,
            )
        return OwnershipDecision(Ownership.NX, role=orca_role)
    return OwnershipDecision(Ownership.NX, role=None)


def is_orca_originator(info: dict | None) -> bool:
    originator = (info or {}).get('originator') or ''
    return isinstance(originator, str) and originator.casefold().startswith('orca')


def split_client_owned_events(home, events, *, has_takeover, get_selection_source):
    """Split events already owned by an externally managing Orca host at ingestion.

    When Orca manages credentials itself (automaticAccountSwitching, shared
    servers, or managed account selection), Orca usage-limit events are split
    into ``owned`` so NX avoids driving system credential switches for them.
    When Orca uses the system account, all events remain in ``nx_events`` and
    per-session role classification delegates only ``structworker``.
    """
    info = task_metadata(home, [event['thread_id'] for event in events])
    orca_candidates = [
        event for event in events
        if event.get('failure_kind') == 'usage_limit'
        and is_orca_originator(info.get(event['thread_id']))
    ]
    if not orca_candidates:
        return [], list(events)
    external_managed = bool(has_takeover()) or get_selection_source() == 'managed'
    if not external_managed:
        return [], list(events)
    owned = [
        event for event in orca_candidates
        if classify_ownership('orca', external_managed=True).is_native
    ]
    owned_ids = {id(event) for event in owned}
    return owned, [event for event in events if id(event) not in owned_ids]
