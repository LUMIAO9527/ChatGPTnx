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
    return abs(now - ticks * TICK_NS) <= CLOCK_TOLERANCE_NS


def set_fence(owner, floor_ns):
    """Apply a frame floor when supported; old readers return False."""
    fence = getattr(owner, 'fence', None)
    if not callable(fence):
        return False
    try:
        return fence(floor_ticks(floor_ns)) is not False
    except Exception:
        return False
