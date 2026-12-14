"""One input authority per share. Never take Remote.lock inside the gate."""
from dataclasses import dataclass
from enum import Enum
import secrets
import threading
import time


class State(str, Enum):
    VIEWING = 'VIEWING'
    CONTROLLING = 'CONTROLLING'
    PROTECTED_PAUSE = 'PROTECTED_PAUSE'
    LOCAL_BUSY = 'LOCAL_BUSY'
    LOCAL_READY = 'LOCAL_READY'
    TERMINATED = 'TERMINATED'


@dataclass(frozen=True)
class Lease:
    id: str
    generation: int


@dataclass(frozen=True)
class Protection:
    version: int
    safe: bool
    foreground: int = 0


class Authority:
    def __init__(self, clock=time.monotonic_ns):
        self.clock = clock
        self.gate = threading.Condition()
        self.changed = threading.Event()
        self.inspect = threading.Event()
        self.state = State.VIEWING
        self.generation = 0
        self.lease = None
        self.held = set()
        self.last = None
        self.protection = Protection(0, True)
        self.reason = ''
        self.confirm = False
        self.revision = 0
        self.wake = None
        self.pause = 0
        self.checked = clock()

    def update(self, state):
        self.state = state
        self.revision += 1
        self.changed.set()
        self.gate.notify_all()

    def invalidate(self, state):
        self.generation += 1
        self.lease = None
        self.update(state)

    def terminate(self):
        with self.gate:
            if self.state == State.TERMINATED:
                return
            self.invalidate(State.TERMINATED)
            if self.wake:
                self.wake()
                self.wake = None
            self.held.clear()
            self.inspect.set()

    def release(self):
        with self.gate:
            if self.state == State.CONTROLLING:
                self.invalidate(State.VIEWING)

    def physical(self, changes=(), unknown=False):
        with self.gate:
            if self.state == State.TERMINATED:
                return
            for key, down in changes:
                if down:
                    self.held.add(key)
                else:
                    self.held.discard(key)
            self.last = self.clock()
            self.reason = 'source' if unknown else ''
            self.invalidate(State.PROTECTED_PAUSE if self.state == State.PROTECTED_PAUSE
                            else State.LOCAL_BUSY)

    def remaining(self):
        if self.last is None:
            return 0
        return max(0, (2_000_000_000 - (self.clock()-self.last) + 999_999)//1_000_000)

    def ready(self):
        if (self.state == State.LOCAL_BUSY and self.protection.safe
                and not self.held and not self.remaining()):
            self.update(State.LOCAL_READY)

    def block(self):
        with self.gate:
            if self.state == State.TERMINATED:
                return
            self.protection = Protection(self.protection.version+1, False)
            self.update(self.state)
            self.inspect.set()

    def publish(self, version, foreground, safe):
        with self.gate:
            if self.state == State.TERMINATED or self.protection.version != version:
                return
            self.checked = self.clock()
            if self.protection == Protection(version,safe,foreground) and safe:
                return
            if not safe and self.protection.safe:
                version += 1
            self.protection = Protection(version, safe, foreground)
            if not safe:
                if self.state != State.PROTECTED_PAUSE:
                    self.pause += 1
                    self.confirm = True
                    self.invalidate(State.PROTECTED_PAUSE)
            elif self.state == State.PROTECTED_PAUSE:
                self.update(State.LOCAL_BUSY if self.held or self.remaining() else State.VIEWING)
            else:
                self.update(self.state)

    def watchdog(self):
        with self.gate:
            if self.clock()-self.checked >= 1_500_000_000 and self.protection.safe:
                self.block()

    def issue(self, generation, protection, resume):
        with self.gate:
            self.ready()
            if (self.protection != protection or not protection.safe or self.held
                    or generation != self.generation or self.remaining()
                    or self.state != (State.LOCAL_READY if resume else State.VIEWING)):
                return None
            self.generation += 1
            self.lease = Lease(secrets.token_urlsafe(32), self.generation)
            self.confirm = False
            self.reason = ''
            self.update(State.CONTROLLING)
            return self.lease.id

    def status(self):
        with self.gate:
            return dict(state=self.state.value, generation=self.generation,
                        revision=self.revision, protection=self.protection.version,
                        masked=not self.protection.safe, confirm=self.confirm,
                        remainingMs=self.remaining(), held=bool(self.held), reason=self.reason)
