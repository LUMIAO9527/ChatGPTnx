"""Optional hardware encoder ABI. No image ever passes through Pillow here."""
from contextlib import contextmanager
import ctypes as c
from ctypes import wintypes as w
import re

from .remote_capture import library, open_source
from .remote_windows import require

START = b'\x00\x00\x00\x01'


NO_SURFACE = object()


class AccessUnits:
    def __init__(self, level):
        self.level = level
        self.params = {}
        self.started = False

    def normalize(self, data, force=False):
        # Cache the unmodified parameter sets. Quick Sync can omit the SPS
        # on a forced IDR and send PPS alone on ordinary P frames.
        nals = re.split(b'\x00\x00\x00?\x01',data)
        require(not nals.pop(0))
        video = []
        idr = False
        for nal in nals:
            require(nal)
            kind = nal[0]&31
            if kind==7:
                require(len(nal)>=4 and nal[1]==66 and nal[2]&64 and nal[3]<=self.level)
            if kind in (7,8):
                self.params[kind] = START+nal
            else:
                idr |= kind==5
                video.append(START+nal)
        require(idr or (self.started and not force))
        self.started = True
        return (self.params[7]+self.params[8] if idr else b'') + b''.join(video)


@contextmanager
def encoder(resources, target, monitor, size, overlay=False):
    lib = library(resources)
    fence_fn = getattr(lib, 'capture_set_fence', None)
    if fence_fn is not None:
        fence_fn.argtypes = [c.c_void_p, c.c_int64]
        fence_fn.restype = c.c_int
    ticks_fn = getattr(lib, 'h264_last_ticks', None)
    if ticks_fn is not None:
        ticks_fn.argtypes = [c.c_void_p]
        ticks_fn.restype = c.c_int64
    ptr = c.c_void_p
    lib.h264_open.argtypes = [ptr,c.c_int,c.c_int,c.POINTER(w.RECT),c.POINTER(c.c_long)]
    lib.h264_open.restype = ptr
    lib.h264_read.argtypes = [ptr,ptr,ptr,c.c_int,c.c_int,c.POINTER(c.c_int64)]
    lib.h264_close.argtypes = [ptr]
    lib.h264_close.restype = None
    handle = open_source(lib,target,monitor,overlay)
    require(handle)
    codec = None
    try:
        rect,error = w.RECT(),c.c_long()
        codec = lib.h264_open(handle,*size,rect,error)
        if not codec:
            raise OSError('H264 init %08x'%(error.value & 0xffffffff))
        storage = c.create_string_buffer(2<<20)
        units = AccessUnits(31 if size[0]==1056 else 32)
        wss = getattr(lib,'h264_read_wss',None)
        if wss is not None:
            wss.argtypes = [*lib.h264_read.argtypes,c.c_int,c.POINTER(c.c_int)]
            wss.restype = c.c_int
        def read(force=False, *, repeat=None):
            us = c.c_int64()
            args = handle,codec,storage,len(storage),force,us
            if repeat is None or wss is None:
                n = lib.h264_read(*args)
            else:
                idle = c.c_int()
                n = wss(*args,repeat,idle)
                if idle.value:
                    require(idle.value==1 and not n and not force and not repeat and units.started)
                    return NO_SURFACE
            if n<0:
                raise OSError('H264 read %08x'%(n & 0xffffffff))
            if n:
                read.ticks = ticks_fn(codec) if ticks_fn is not None else None
                return units.normalize(storage[:n],force),us.value
        lib.h264_name.argtypes = [ptr]
        lib.h264_name.restype = c.c_wchar_p
        read.wss_idle = wss is not None
        read.encoder_name = lib.h264_name(codec)
        read.ticks = None
        if fence_fn is not None:
            def set_fence(ticks):
                return fence_fn(handle, int(ticks)) == 0
            read.fence = set_fence
        yield read, (rect.left,rect.top,rect.right-rect.left,rect.bottom-rect.top)
    finally:
        if codec:
            lib.h264_close(codec)
        lib.close(handle)
