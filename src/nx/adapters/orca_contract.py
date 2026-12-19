"""Read-only Orca contracts. Re-probe on every inspection, including after claim."""
import json
from typing import NamedTuple

from ..history_store import read_only
from ..relay_scope import native_policy_enabled


class Excluded(Exception):
    pass


def json_document(raw, expected=dict, *, nullable=False):
    try:
        value = json.loads(raw)
    except (TypeError, ValueError):
        raise Excluded('orca_schema_drift') from None
    if not (isinstance(value, expected) or nullable and value is None):
        raise Excluded('orca_schema_drift')
    return value


def require(db, tables):
    for name, fields in tables.items():
        if not db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?", (name,)).fetchone():
            raise Excluded('orca_schema_drift')
        columns = {r[1] for r in db.execute(f'PRAGMA table_info({name})')}
        if not set(fields.split()) <= columns:
            raise Excluded('orca_schema_drift')


DOMAIN = {
    'agent_session_records': 'session_id record_json',
    'agent_session_tabs': 'session_id',
    'agent_session_background': 'session_id',
    'journal_chat_state': 'session_id epoch queue_manual_stop_json queue_latest_stop_json',
    'journal_items': ('session_id epoch item_id kind ordinal provider_turn_id owner_fence root hidden '
                      'lifecycle_state message_role live_work unverified_end payload_json'),
    'journal_submission_attempts': ('session_id epoch item_id message_id ordinal current dispatch_state '
                                    'dispatch_fence codex_thread_id codex_turn_id accepted_sequence'),
    'journal_queue_cards': 'session_id epoch state message_id',
    'agent_session_command_receipts': 'session_id operation_id caller_key status',
    'journal_connector_replies': 'session_id sent_at',
}

ACTIVE_DISPATCH = ('pending', 'dispatched', 'circuit_broken')
TERMINAL_DISPATCH = ('completed', 'failed', 'cancelled', 'canceled',
                     'stopped', 'abandoned', 'done')


def capabilities(client):
    commands = {c['command']: c for c in client.capability_registry()['commands']}
    for name, flags, args in (
            ('account list', {'agent'}, []), ('agent list', set(), []),
            ('agent show', set(), ['id']), ('agent send', {'retry-request'}, ['id', 'text'])):
        cmd = commands.get(name, {})
        actual = cmd.get('positionalArgs')
        if (not (flags | {'json'}) <= set(cmd.get('flags', []))
                or not isinstance(actual, list) or actual[:len(args)] != args):
            raise Excluded('orca_schema_drift')
    with read_only(client.root / 'agent-session-domain.db') as db:
        require(db, DOMAIN)


def continuation_surface(client):
    """Read-only probe for a supported same-session usage-limit Continue."""
    capabilities(client)
    commands = client.capability_registry().get('commands') or []
    send = next((c for c in commands if c.get('command') == 'agent send'), {})
    flags = set(send.get('flags') or ())
    explicit = sorted(flags & {'usage-limit-continuation-of-turn-item-id',
                               'usage-limit-continuation-of-turn',
                               'continue-interrupted'})
    related = sorted(c.get('command') for c in commands
                     if isinstance(c.get('command'), str)
                     and any(word in c['command'].lower()
                             for word in ('continue', 'usage-limit')))
    return {
        'available': bool(explicit),
        'flags': explicit,
        'related_commands': related,
        'method': 'agent send --usage-limit-continuation-of-turn-item-id' if explicit else None,
        'reason': None if explicit else 'no_public_continue_command',
    }


def dispatch_ownership(db, sid):
    """Return managed, inactive, or unknown for this session's dispatch data."""
    columns = {row[1] for row in db.execute('PRAGMA table_info(dispatch_contexts)')}
    if not {'assignee_orca_session_id', 'status', 'completed_at'} <= columns:
        return 'unknown'
    rows = db.execute("""
        SELECT COALESCE(status,''), completed_at FROM dispatch_contexts
        WHERE assignee_orca_session_id=?
    """, (sid,)).fetchall()
    if not rows:
        return 'inactive'
    if any(completed is None and status in ACTIVE_DISPATCH for status, completed in rows):
        return 'managed'
    if any(completed is None and status not in TERMINAL_DISPATCH for status, completed in rows):
        return 'unknown'
    return 'inactive'


def active_managed(db, sid):
    """True only for a currently live, recognized dispatch assignment."""
    return dispatch_ownership(db, sid) == 'managed'


def role(client, sid, record):
    """Return factual Orca session role and workspace sleep state.

    Ownership policy is enforced centrally in ``nx.continuation.ownership``:
    only ``structworker`` (active managed dispatch assignee) remains native to
    Orca. Unknown dispatch state fails closed with ``orca_dispatch_unknown``.
    """
    with read_only(client.root / 'orchestration.db') as db:
        require(db, {'dispatch_contexts': 'assignee_orca_session_id', 'bot_conversation_acts_for': 'session_id'})
        ownership = dispatch_ownership(db, sid)
        if ownership == 'unknown':
            raise Excluded('orca_dispatch_unknown')
        managed = ownership == 'managed'
        acts = db.execute('SELECT 1 FROM bot_conversation_acts_for WHERE session_id=?', (sid,)).fetchone()
    profile, _ = client._profile_settings()
    with read_only(client.root / 'profiles' / profile / 'profile-state.db') as db:
        require(db, {'profile_state_documents': 'domain payload'})
        docs = {name: json_document(raw, list if name in ('bots', 'folderWorkspaces') else dict)
                for name, raw in db.execute(
            "SELECT domain,payload FROM profile_state_documents WHERE domain IN "
            "('bots','folderWorkspaces','worktreeMeta','worktreeMetaByIdentity')")}
    if not {'bots', 'folderWorkspaces', 'worktreeMeta'} <= docs.keys():
        raise Excluded('orca_schema_drift')
    folders = {'folder:' + f['id']: f for f in docs['folderWorkspaces']}
    spaces = [*folders.items(), *docs['worktreeMeta'].items(), *docs.get('worktreeMetaByIdentity', {}).items()]
    workspace = record['location'].get('workspaceId')
    asleep = any(w.get('isSleeping') or w.get('isArchived') or w.get('workspaceStatus') in ('sleeping', 'asleep')
                 for key, w in spaces if key == workspace or w.get('id') == workspace)
    if managed:
        return 'structworker', asleep
    links = [link for _, w in spaces for link in w.get('externalConversations', [])
             if link['sessionId'] == sid]
    with read_only(client.root / 'agent-session-domain.db') as db:
        pending = db.execute('SELECT 1 FROM journal_connector_replies WHERE session_id=? AND sent_at IS NULL',
                             (sid,)).fetchone()
    if pending or record.get('connectorClaim') or any((l.get('bot') or {}).get('kind') != 'bot-chat' for l in links):
        return 'external_bot_thread', asleep
    homes = [b for b in docs['bots'] if b.get('chatSessionId') == sid]
    if homes or acts or links:
        # A local Home can have no externalConversations entry. Require both
        # the profile pointer and the host's positive, open Home association.
        if len(homes) == 1 and homes[0].get('hostId') == 'local' and all(
                (l.get('bot') or {}).get('botId') == homes[0]['id'] for l in links):
            chats = client.run('bot', 'chats', '--bot', homes[0]['id'], '--all')['chats']
            hits = [c for c in chats if c['id'] == sid]
            if len(hits) == 1 and hits[0]['home'] is True and hits[0]['closed'] is False:
                return 'local_bot_home', asleep
        return 'bot_thread', asleep
    return 'ordinary_chat', asleep


class Plan(NamedTuple):
    turn: str
    native_enabled: bool | None
    native_state: str
    effective_deadline_ms: int
    cancelled: bool
    chain: int
    asleep: bool
    visible: bool


def millis(value):
    if type(value) is not int or not 10**12 <= value < 10**13:
        raise Excluded('orca_limit_unverified')
    return value


def failure(db, sid, epoch, thread, provider_turn, required=None, *, bounds=False):
    columns = {r[1] for r in db.execute('PRAGMA table_info(journal_submission_attempts)')}
    rank = ['ordinal'] + [k for k in ('attempt_sequence', 'attempt_index') if k in columns]

    def ordering(alias):
        return ','.join(alias + '.' + column for column in rank)

    rows = db.execute(f"""
        SELECT t.item_id,t.owner_fence,s.owner_fence,s.root,s.hidden,s.payload_json,a.dispatch_fence,t.ordinal,s.ordinal
        FROM journal_items t JOIN journal_items s USING(session_id,epoch)
        JOIN journal_submission_attempts a USING(session_id,epoch)
        WHERE t.session_id=? AND t.epoch=? AND t.provider_turn_id=?
          AND t.kind='turn' AND t.lifecycle_state='completed' AND t.root=1 AND t.hidden=0
          AND a.codex_thread_id=? AND a.codex_turn_id=t.provider_turn_id
          AND a.current=1 AND a.dispatch_state='accepted'
          AND NOT EXISTS(SELECT 1 FROM journal_submission_attempts b
            WHERE b.session_id=a.session_id AND b.epoch=a.epoch AND b.codex_thread_id=a.codex_thread_id
            AND b.codex_turn_id=a.codex_turn_id AND b.current=1 AND b.dispatch_state='accepted'
            AND ({ordering('b')}) > ({ordering('a')}))
          AND s.kind='status' AND s.ordinal>t.ordinal
          AND json_extract(s.payload_json,'$.turnScope.turnItemId')=t.item_id
          AND json_extract(s.payload_json,'$.body.failure.kind')='usageLimitReached'
    """, (sid, epoch, provider_turn, thread)).fetchall()
    facts = set()
    for turn, owner, status_owner, root, hidden, raw, accepted, _, _ in rows:
        if (not turn or type(owner) is not int or owner <= 0 or type(status_owner) is not int
                or type(accepted) is not int or owner != status_owner or owner != accepted
                or required is not None and owner != required):
            raise Excluded('orca_limit_unverified')
        limit = json_document(raw)
        for key in ('body', 'failure', 'usageLimit'):
            limit = limit.get(key)
            if not isinstance(limit, dict):
                raise Excluded('orca_schema_drift')
        facts.add((turn, owner, millis(limit.get('resetsAt'))))
    if len(facts) != 1 or not any(r[3:5] == (1, 0) for r in rows):
        raise Excluded('orca_limit_unverified')
    cut = facts.pop()
    if bounds:
        # Duplicate status projections cannot extend the input window.
        return cut[0], rows[0][-2], min(r[-1] for r in rows)
    return cut


def provider_switch_after(record, owner):
    """True only when a recorded provider switch happened after this turn.

    A missing fence is only safe when no switch is recorded at all; null,
    invalid, or switch evidence without a fence is pending/unknown and never
    allowed to clear a native schedule.
    """
    if 'providerSwitchedAtFence' not in record:
        if record.get('providerSwitchDivider') is not None:
            raise Excluded('orca_native_pending')
        return False
    fence = record.get('providerSwitchedAtFence')
    if fence is None or type(fence) is not int or fence < 0:
        raise Excluded('orca_native_pending')
    return fence > owner


def decode(settings, record, cut, asleep, visible, plan=None):
    turn, owner, reset = cut
    plan = plan or record.get('usageLimitContinue') or {}
    flag = native_policy_enabled(settings)
    cancel = record.get('usageLimitContinueCancel') or {}
    cancelled = cancel.get('turnItemId') == turn
    chain = plan.get('chain', 0)
    deadline = plan.get('continueAt')
    switched_after = provider_switch_after(record, owner)
    if (plan.get('turnItemId', turn) != turn or millis(plan.get('resetsAt', reset)) != reset
            or type(chain) is not int or chain < 0 or cancelled and millis(cancel.get('resetsAt')) != reset):
        raise Excluded('orca_native_unknown')
    # agent show may omit the in-memory timer. Reconstruct eligibility from
    # the latest root cut, native receipts, workspace, and cancellation evidence.
    state = plan.get('state', 'scheduled')
    if cancelled:
        state = 'cancelled'
    elif (flag is None or plan.get('unknownReset') or plan.get('awaitingRoom')
          or state not in ('scheduled', 'off', 'failed', 'cancelled')):
        state = 'unknown'
    elif state == 'scheduled' and (not flag or chain >= 5 or asleep or not visible or record.get('ephemeralSession')
          or switched_after or record.get('supersededRun')):
        state = 'off'
    return Plan(turn, flag, state, reset if deadline is None else millis(deadline), cancelled, chain, asleep, visible)
