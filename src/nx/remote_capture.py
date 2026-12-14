import threading
import ctypes as c
from contextlib import contextmanager
from pathlib import Path
from PIL import Image


def library(resources):
    lib = c.CDLL(str((resources / 'nx_capture.dll').resolve()))
    if lib.abi_version() != 2 or c.sizeof(c.c_void_p) != 8:
        raise OSError('capture ABI')
    lib.open.argtypes = [c.c_void_p]
    lib.open.restype = c.c_void_p
    lib.read_latest.argtypes = [c.c_void_p, c.c_void_p, c.c_size_t, c.POINTER(c.c_int),
                                c.POINTER(c.c_int), c.POINTER(c.c_int64)]
    lib.close.argtypes = [c.c_void_p]
    lib.close.restype = None
    return lib


_probe = {}
_probe_lock = threading.Lock()


def supported(resources):
    """Probe once per payload directory.

    The WinRT check initialises and tears down an apartment around a cached
    activation factory, so it is not safe to repeat in one process.
    """
    key = str(resources) if resources is not None else ''
    with _probe_lock:
        if key not in _probe:
            try:
                _probe[key] = bool(library(resources).capability())
            except (OSError, AttributeError):
                # Optional DLL missing, incompatible, or missing an export.
                _probe[key] = False
        return _probe[key]


@contextmanager
def capture(resources, hwnd):
    if threading.current_thread() is threading.main_thread():
        raise RuntimeError("capture requires a worker thread")
    lib = library(resources)
    handle = lib.open(hwnd)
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
        yield latest
    finally:
        lib.close(handle)
