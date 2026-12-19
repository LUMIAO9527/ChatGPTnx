import threading
import ctypes as c
from contextlib import contextmanager
from pathlib import Path
from PIL import Image


def library(resources):
    lib = c.CDLL(str((resources / 'nx_capture.dll').resolve()))
    if lib.abi_version() != 2 or c.sizeof(c.c_void_p) != 8:
        raise OSError('capture ABI')
    for entry in (lib.open,lib.open_monitor):
        entry.argtypes = [c.c_void_p]
        entry.restype = c.c_void_p
    lib.read_latest.argtypes = [c.c_void_p, c.c_void_p, c.c_size_t, c.POINTER(c.c_int),
                                c.POINTER(c.c_int), c.POINTER(c.c_int64)]
    if hasattr(lib, 'capture_set_fence'):
        lib.capture_set_fence.argtypes = [c.c_void_p, c.c_int64]
        lib.capture_set_fence.restype = c.c_int
    lib.close.argtypes = [c.c_void_p]
    lib.close.restype = None
    return lib


def supports_overlay(resources):
    try:
        return hasattr(library(resources), 'open_without_cursor')
    except (OSError, AttributeError):
        return False


def open_source(lib, target, monitor, overlay):
    if overlay:
        entry = lib.open_without_cursor
        entry.argtypes = [c.c_void_p, c.c_int]
        entry.restype = c.c_void_p
        return entry(target, int(monitor))
    return (lib.open_monitor if monitor else lib.open)(target)


_probe = {}
_probe_confirmed = []
_probe_lock = threading.Lock()


def supported(resources):
    """Probe the capture library once per process.

    The WinRT check initialises and tears down an apartment around a cached
    activation factory: repeating it in one process has crashed natively, and
    the answer is the same for every copy of the library. Only a failed probe
    is retried (a missing or incompatible DLL may be replaced), and a path
    alias can never trigger a second successful probe.
    """
    try:
        key = str((resources/'nx_capture.dll').resolve()) if resources is not None else ''
    except OSError:
        key = str(resources)
    with _probe_lock:
        if _probe_confirmed:
            return _probe_confirmed[0]
        if key not in _probe:
            try:
                _probe[key] = bool(library(resources).capability())
            except (OSError, AttributeError):
                # Optional DLL missing, incompatible, or missing an export.
                _probe[key] = False
            if _probe[key]:
                _probe_confirmed.append(True)
        return _probe[key]


@contextmanager
def capture(resources, hwnd, *, monitor=False, overlay=False):
    if threading.current_thread() is threading.main_thread():
        raise RuntimeError("capture requires a worker thread")
    lib = library(resources)
    handle = open_source(lib,hwnd,monitor,overlay)
    if not handle:
        raise OSError('capture')
    try:
        buffer = (c.c_byte * (4096 * 2304 * 4))()
        w, h, ticks = c.c_int(), c.c_int(), c.c_int64()

        def latest():
            rc = lib.read_latest(handle, buffer, len(buffer), w, h, ticks)
            if rc < 0:
                raise OSError('capture stopped')
            if rc:
                return Image.frombytes('RGB', (w.value, h.value), buffer, 'raw', 'BGRX'), ticks.value
        fence = getattr(lib, 'capture_set_fence', None)
        if fence is not None:
            def set_fence(ticks):
                return fence(handle, int(ticks)) == 0
            latest.fence = set_fence
        yield latest
    finally:
        lib.close(handle)
