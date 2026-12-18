"""Timestamp fences for safely reusing capture/encoder objects across focus checks."""
import time

TICK_NS = 100
# WGC SystemRelativeTime and Python's monotonic clock are both QPC-derived on
# Windows. A large divergence means an older/incompatible capture library or a
# clock-domain mismatch, so reuse must fail closed.
CLOCK_TOLERANCE_NS = 5_000_000_000


def floor_ticks(floor_ns):
    if not floor_ns:
        return 0
    return max(0, int(floor_ns) // TICK_NS)


def frame_is_fresh(ticks, floor_ns):
    if type(ticks) is not int or ticks <= 0:
        return False
    return ticks > floor_ticks(floor_ns)


def clock_plausible(ticks, now_ns=None):
    if type(ticks) is not int or ticks <= 0:
        return False
    now = time.monotonic_ns() if now_ns is None else now_ns
    # WGC can timestamp a frame at the upcoming DWM presentation.
    # Wait out a bounded lead instead of reopening a healthy capture.
    lead = ticks * TICK_NS - now
    if now_ns is None and 0 < lead <= 20_000_000:
        time.sleep(lead / 1e9)
        now = time.monotonic_ns()
    return 0 <= now - ticks * TICK_NS <= CLOCK_TOLERANCE_NS


def valid_texture(ticks, floor_ns, previous):
    """Only a previously verified, unchanged texture can outlive the age limit."""
    if not frame_is_fresh(ticks, floor_ns):
        return False
    if previous is not None:
        if ticks == previous:
            return True
        if ticks < previous:
            return False
    return clock_plausible(ticks)


def retry_empty(started, clock=time):
    """Throttle fast empty reads without sleeping again after a native wait."""
    remaining = .005 - (clock.monotonic() - started)
    if remaining > 0:
        clock.sleep(remaining)


def set_fence(owner, floor_ns):
    """Apply a frame floor when supported; old readers return False."""
    fence = getattr(owner, 'fence', None)
    if not callable(fence):
        return False
    try:
        return fence(floor_ticks(floor_ns)) is not False
    except Exception:
        return False
