"""One input authority per share. Never take Remote.lock inside the gate."""
from dataclasses import dataclass
from enum import Enum
from typing import Callable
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


@dataclass
class Drag:
    token: str
    button: str
    release: Callable[[], None]
    touched: int
    seq: int


# A failed UP can outlive a grant (e.g. a desktop transition). Serialize
# cleanup with lease issuance across grants and retry without Remote.lock.
_cleanup = threading.Lock()
_pending = set()


def cleanup_pending():
    with _cleanup:
        return bool(_pending)


def retry_up(release):
    with _cleanup:
        try:
            release()
        except (PermissionError, OSError):
            _pending.add(release)
            retry = threading.Timer(.5, retry_up, (release,))
            retry.daemon = True
            retry.start()
        else:
            _pending.discard(release)


class Authority:
    def __init__(self, clock=time.monotonic_ns, frame_clock=None):
        self.clock = clock
        self.frame_clock = frame_clock or time.monotonic_ns
        self.gate = threading.Condition()
        self.changed = threading.Event()
        self.inspect = threading.Event()
        self.state = State.VIEWING
        self.generation = 0
        self.lease = None
        self.held = set()
        # Capture/encoder reuse is limited to ordinary focus checks on the
        # same display. Any hard boundary advances media_reset, and every safe
        # proof records the frame-clock floor below which WGC frames cannot be
        # trusted as belonging to the new proof.
        self.media_reset = 0
        self.frame_floor_ns = 0
        self.auto_resume = False
        self.paused_lease = None
        self.checking = False
        self.protection = Protection(0, True)
        self.reason = ''
        self.confirm = False
        self.revision = 0
        self.wake = None
        self.pause = 0
        self.checked = clock()
        self.drag = None
        self.gestures = set()
        self.last_up = None
        self.wheel_at = None

    def end_drag(self):
        with self.gate:
            if self.drag:
                drag,self.drag = self.drag,None
                self.last_up = drag.token
                retry_up(drag.release)
            return not cleanup_pending()

    def drag_watchdog(self):
        with self.gate:
            if self.drag and self.clock()-self.drag.touched >= 9_000_000_000:
                self.end_drag()

    def update(self, state):
        self.state = state
        self.revision += 1
        self.changed.set()
        self.gate.notify_all()

    def invalidate(self, state):
        self.end_drag()
        self.generation += 1
        self.media_reset += 1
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

    def release(self, *, cancel=False, lease=None, bound=False):
        with self.gate:
            paused = self.state in (State.LOCAL_BUSY, State.LOCAL_READY) and self.auto_resume
            if cancel:
                # A release can cross the physical revocation of its lease,
                # including an automatic resume that already issued a new one.
                current = self.lease.id if self.lease else None
                if lease is not None:
                    if lease != current and lease != self.paused_lease:
                        return False
                elif bound and current:
                    return False
            if self.state == State.CONTROLLING:
                if cancel:
                    self.auto_resume = False
                    self.paused_lease = None
                self.invalidate(State.VIEWING)
            elif cancel and paused:
                self.auto_resume = False
                self.paused_lease = None
                self.invalidate(self.state)
            elif cancel:
                self.paused_lease = None
            return True

    def physical(self, changes=(), unknown=False):
        with self.gate:
            if self.state == State.TERMINATED:
                return
            for key, down in changes:
                if down:
                    self.held.add(key)
                else:
                    self.held.discard(key)
            if self.state == State.CONTROLLING:
                self.paused_lease = self.lease.id
            self.auto_resume = not unknown and (
                self.state == State.CONTROLLING or
                self.state in (State.LOCAL_BUSY, State.LOCAL_READY) and self.auto_resume)
            self.reason = 'source' if unknown else ''
            self.invalidate(State.PROTECTED_PAUSE if self.state == State.PROTECTED_PAUSE
                            else State.LOCAL_BUSY)

    def ready(self):
        if (self.state == State.LOCAL_BUSY and self.protection.safe
                and not self.held and not cleanup_pending()):
            self.update(State.LOCAL_READY)

    def block(self, *, focus=False):
        with self.gate:
            if self.state == State.TERMINATED:
                return
            self.end_drag()
            if not focus:
                # Startup, watchdog and privacy/follow stops are hard media
                # boundaries; only an ordinary focus event may reuse media.
                self.media_reset += 1
            # Only an ordinary focus event may keep the last authorized
            # still visible. Startup, watchdog and privacy stops stay opaque.
            self.checking = focus and (self.checking or self.protection.safe)
            self.protection = Protection(self.protection.version+1, False)
            self.update(self.state)
            self.inspect.set()

    def publish(self, version, foreground, safe):
        with self.gate:
            if self.state == State.TERMINATED or self.protection.version != version:
                return
            self.checked = self.clock()
            self.checking = False
            if self.protection == Protection(version,safe,foreground) and safe:
                return
            if not safe or foreground != self.protection.foreground:
                self.end_drag()
            if not safe and self.protection.safe:
                version += 1
            self.protection = Protection(version, safe, foreground)
            if not safe:
                if self.state != State.PROTECTED_PAUSE:
                    self.pause += 1
                    self.confirm = True
                    self.invalidate(State.PROTECTED_PAUSE)
            elif self.state == State.PROTECTED_PAUSE:
                self.frame_floor_ns = self.frame_clock()
                self.update(State.LOCAL_BUSY if self.held else State.VIEWING)
            else:
                self.frame_floor_ns = self.frame_clock()
                self.update(self.state)

    def watchdog(self):
        with self.gate:
            self.drag_watchdog()
            if self.clock()-self.checked >= 1_500_000_000 and (self.protection.safe or self.checking):
                self.block()

    def issue(self, generation, protection, resume, automatic=False):
        with self.gate:
            self.ready()
            if (self.protection != protection or not protection.safe or self.held
                    or generation != self.generation
                    or self.state != (State.LOCAL_READY if resume else State.VIEWING)):
                return None
            if self.drag or cleanup_pending():
                return None
            self.generation += 1
            # Only an automatic resume inherits the pre-pause lease binding;
            # a manual resume must not let that stale lease revoke its own.
            if not (resume and automatic and self.auto_resume):
                self.auto_resume = False
                self.paused_lease = None
            self.gestures.clear()
            self.last_up = None
            self.lease = Lease(secrets.token_urlsafe(32), self.generation)
            self.confirm = False
            self.reason = ''
            self.update(State.CONTROLLING)
            return self.lease.id

    def reject_resume(self, automatic=False):
        with self.gate:
            # A rejected automatic resume while ready ends that pause attempt.
            if automatic and self.state == State.LOCAL_READY:
                self.auto_resume = False
                self.paused_lease = None

    def status(self):
        with self.gate:
            return dict(state=self.state.value, generation=self.generation,
                        revision=self.revision, protection=self.protection.version, mediaReset=self.media_reset,
                        masked=not self.protection.safe, confirm=self.confirm,
                        checking=self.checking and self.state != State.TERMINATED,
                        autoResume=self.auto_resume and self.state == State.LOCAL_READY and not self.confirm,
                        remainingMs=0, held=bool(self.held), reason=self.reason)
