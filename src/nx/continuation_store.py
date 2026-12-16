"""Process-serialized writer. The append-only ledger wins over the JSON projection."""
import copy
import hashlib
import json
import os
import re
import threading
import time
import uuid
from contextlib import contextmanager

from .storage import atomic_bytes, load_owned_document

LOCK = threading.RLock()


@contextmanager
def exclusive(path):
    with path.open('a+b') as stream:
        stream.seek(0)
        if os.name == 'nt':
            import msvcrt
            msvcrt.locking(stream.fileno(), msvcrt.LK_LOCK, 1)
        else:
            import fcntl
            fcntl.flock(stream, fcntl.LOCK_EX)
        yield  # Closing the descriptor releases the lock even on exceptions.


def claim_key(row):
    return tuple(row.get('cut_key') or (row['thread_id'], row['turn_id']))


def digest(turn):
    return hashlib.sha256(turn.encode()).hexdigest()


def stamp(row, **changes):
    # Scheduling and display changes do not revoke a source checked by preflight.
    if changes.keys() - {'wake_at', 'refreshed', 'scheduled_at', 'seen', 'note'} or 'revision' not in row:
        row['revision'] = uuid.uuid4().hex
    row.update(changes, updated_at=time.time())


class Store:
    def __init__(self, folder):
        self.path = folder / 'continuation.json'
        self.ledger = folder / 'send_once.jsonl'
        self.blocked = False
        self.data = dict(version=1, work={}, history=[], switches=[], legacy=[], size=0)
        self.recovery_path = None
        self.claims = {}
        self.aliases = {}
        self.lock_path = folder / 'continuation.lock'
        self.depth = 0
        with self._locked():
            try:
                saved, self.recovery_path = load_owned_document(self.path)
                if self.recovery_path:
                    raise ValueError()
                if self.path.exists():
                    if saved['version'] != 1 or not self.ledger.exists():
                        raise ValueError()
                    required = set(self.data)
                    if not required <= saved.keys() or not isinstance(saved['work'], dict):
                        raise ValueError()
                    if 'archive' in saved:
                        archive = (folder/'resume.legacy.json').read_bytes()
                        if hashlib.sha256(archive).hexdigest() != saved['archive']:
                            raise ValueError()
                        if not set(json.loads(archive.decode('utf-8-sig')).get('claims', [])) <= set(saved['legacy']):
                            raise ValueError()
                    self.data.update(saved)
                else:
                    self._migrate(folder)
                with self.transaction():
                    self._read()
                    for row in self.data['work'].values():
                        key = claim_key(row)
                        # A crash between ledger fsync and projection replacement
                        # leaves a queued row with only the old provider IDs.
                        if 'cut_key' not in row and key in self.aliases:
                            key = self.aliases[key]
                            row['cut_key'] = list(key)
                        if row['state'] == 'sending' or (
                                row['state'] == 'queued' and key in self.claims):
                            stamp(row, state='failed', note='发送结果待核实', unresolved=True,
                                  claim=self.claims.get(key))
            except (ValueError, TypeError, KeyError, OSError, AttributeError):
                self.data.update(work={}, history=[], switches=[])
                self.blocked = True
                self.recovery_path = self.recovery_path or self.path

    def _migrate(self, folder):
        old = folder / 'resume.json'
        saved, recovery = load_owned_document(old)
        if recovery or saved.get('blocked') or self.ledger.exists() and self.ledger.stat().st_size:
            raise ValueError()
        claims = saved.get('claims', [])
        if not isinstance(claims, list) or any(not re.fullmatch('[0-9a-f]{64}', v) for v in claims):
            raise ValueError()
        if old.exists():
            raw = old.read_bytes()
            archive = folder / 'resume.legacy.json'
            if not archive.exists():
                atomic_bytes(archive, raw)
            if archive.read_bytes() != raw:
                raise ValueError()
            archive.chmod(0o444)
            self.data['archive'] = hashlib.sha256(raw).hexdigest()
        legacy = set(claims)
        for session in saved.get('sessions', []) + [dict(items=saved.get('pending', []))]:
            for item in session['items']:
                if item.get('state') in ('acting', 'done', 'failed') or item.get('attempts') or item.get('reason') in (
                        'action_outcome_unknown','start_not_observed','orca_unconfirmed','orca_chat_queued'):
                    legacy.add(digest(item['turn_id']))
                if item.get('thread_id'):
                    self.data['history'].append(dict(thread_id=item['thread_id'], state='blocked',
                        updated_at=session.get('updated_at') or time.time(), revision=uuid.uuid4().hex,
                        note='旧版记录 · ' + ('已接续' if item.get('state') == 'done' else '请查看原任务')))
        self.data['legacy'] = sorted(legacy)
        self.ledger.touch()

    def _read(self):
        raw = self.ledger.read_bytes()
        self.end = raw.rfind(b'\n') + 1
        if self.end < self.data['size']:
            raise ValueError()
        self.claims.clear()
        self.aliases.clear()
        for line in raw[:self.end].splitlines():
            event = json.loads(line)
            key = tuple(event.get('cut_key') or (event['thread_id'], event['failed_turn_id']))
            alias = event['thread_id'], event['failed_turn_id']
            if event['cause'] in ('manual_ack', 'pre_send_abort'):
                if self.claims.get(key) != event['claim']:
                    raise ValueError()
                del self.claims[key]
                if self.aliases.get(alias) == key:
                    del self.aliases[alias]
            else:
                self.claims[key] = event['claim']
                if event.get('cut_key'):
                    self.aliases[alias] = key
        self.data['size'] = self.end

    @contextmanager
    def _locked(self):
        with LOCK:
            if self.depth:
                yield True
                return
            with exclusive(self.lock_path):
                self.depth += 1
                try:
                    yield False
                finally:
                    self.depth -= 1

    @contextmanager
    def transaction(self):
        with self._locked() as nested:
            if not nested and self.path.exists():
                saved, recovery = load_owned_document(self.path)
                if recovery or saved.get('version') != 1:
                    self.blocked = True
                elif saved != self.data:
                    self.data.update(saved)
                    self._read()
            if self.blocked:
                raise RuntimeError('continuation storage')
            previous = copy.deepcopy(self.data)
            try:
                yield self.data
                if previous != self.data or not self.path.exists():
                    atomic_bytes(self.path, json.dumps(self.data, ensure_ascii=False).encode())
            except BaseException:
                self.data = previous
                raise

    def cursor(self, value):
        with self.transaction() as data:
            data['cursor'] = value

    def consumed(self, row):
        return (digest(row['turn_id']) in self.data['legacy']
                or claim_key(row) in self.claims or (row['thread_id'], row['turn_id']) in self.claims)

    def append(self, row, *, ack=False, aborted=False, reason=None):
        """Call inside transaction. A crash after fsync can only lose a send."""
        self._read()
        key = claim_key(row)
        if ack or aborted:
            if not row.get('claim') or self.claims.get(key) != row['claim']:
                return False
        elif self.consumed(row):
            return False
        claim = row['claim'] if ack or aborted else uuid.uuid4().hex
        event = dict(thread_id=row['thread_id'], failed_turn_id=row['turn_id'], cut_key=row.get('cut_key'), occupied_at=time.time(),
                     claim=claim, cause='pre_send_abort' if aborted else 'manual_ack' if ack else row['failure_kind'])
        if aborted and reason:
            event['reason'] = reason
        try:
            with self.ledger.open('r+b') as stream:
                stream.seek(self.end)
                stream.truncate()  # discard only an incomplete trailing record
                stream.write(json.dumps(event).encode() + b'\n')
                stream.flush()
                os.fsync(stream.fileno())
            self._read()
        except Exception:
            self.blocked = True
            raise
        row['claim'] = claim
        return True
