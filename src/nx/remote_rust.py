"""Opt-in, single-caller Windows sidecar. Input receipts simulate execution."""
import os
import re
import struct
import subprocess
import threading
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

_HEADER = struct.Struct(">BBHI")
_META = struct.Struct(">QQQQIB")
_MAX = 8 << 20


def enabled():
    return os.environ.get("NX_RUST_REMOTE") == "1"


def _read(stream, size):
    data = bytearray()
    while len(data) < size:
        chunk = stream.read(size - len(data))
        if not chunk:
            raise EOFError("sidecar disconnected")
        data.extend(chunk)
    return bytes(data)


def _receive(stream, expected):
    version, kind, flags, size = _HEADER.unpack(_read(stream, 8))
    if (version, kind, flags) != (2, expected, 0):
        raise ValueError("unexpected v2 response")
    if kind == 5:
        if not _META.size < size <= _MAX + _META.size:
            raise ValueError("invalid frame length")
    elif size != {2: 10, 3: 8, 6: 25, 9: 8}.get(kind):
        raise ValueError("invalid control length")
    return _read(stream, size)


@dataclass(frozen=True)
class Frame:
    proof: tuple[int, int, int]
    sample_us: int
    config: int
    keyframe: bool
    payload: bytes


class Client:
    """Supply a trusted executable and, for native, (HWND, PID, creation FILETIME)."""

    def __init__(self, exe, *, epoch, backend="synthetic", window=None, timeout=5):
        if not enabled():
            raise RuntimeError("NX_RUST_REMOTE=1 required")
        if not 0 < epoch < 2**64 - 1 or not 0 < timeout <= 60:
            raise ValueError("invalid epoch or timeout")
        args = [str(Path(exe).resolve(strict=True)), "--private-stdio", "--backend", backend]
        if backend == "native" and window and len(window) == 3:
            args.extend(["--window", ",".join(map(str, window))])
            codec = 1
        elif backend == "synthetic" and window is None:
            codec = 1 << 31
        else:
            raise ValueError("invalid backend or window")
        self.timeout = timeout
        self.epoch = epoch
        self._proof = (epoch, 0, 0)
        self._pipe = None
        self._closed = False
        self.process = subprocess.Popen(
            args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, creationflags=subprocess.CREATE_NO_WINDOW,
        )
        with self._operation():
            boot = self.process.stdout
            name = boot.readline(80)
            if not re.fullmatch(rb"\\\\\.\\pipe\\nx-remote-[0-9a-f]{32}\n", name):
                raise EOFError("invalid sidecar bootstrap")
            nonce = _read(boot, 32)
            self._pipe = open(name[:-1].decode("ascii"), "r+b", buffering=0)
            self._write(nonce)
            self._echo(1, struct.pack(">BBII", 2, 0, codec, _MAX), 2)
            self._echo(3, struct.pack(">Q", epoch), 3)

    def _dispose(self):
        self._closed = True
        if self.process.poll() is None:
            self.process.kill()
        self.process.wait()
        if self._pipe:
            self._pipe.close()
        self.process.stdout.close()
        detail = self.process.stderr.read(1024).decode(errors="replace").strip()
        self.process.stderr.close()
        return detail

    @contextmanager
    def _operation(self):
        if self._closed:
            raise RuntimeError("closed sidecar")
        # Killing our peer also unblocks synchronous bootstrap and pipe I/O.
        expired = threading.Event()

        def abort():
            expired.set()
            self.process.kill()

        timer = threading.Timer(self.timeout, abort)
        try:
            timer.start()
            try:
                yield
            finally:
                timer.cancel()
                timer.join()
            if expired.is_set():
                raise TimeoutError()
        except BaseException as exc:
            if isinstance(exc, (EOFError, BrokenPipeError)):
                try:
                    self.process.wait(0.2)
                except subprocess.TimeoutExpired:
                    pass
            detail = self._dispose()
            if expired.is_set():
                raise TimeoutError("sidecar deadline") from exc
            if detail:
                raise RuntimeError(detail) from exc
            raise

    def _write(self, data):
        if self._pipe.write(data) != len(data):
            raise BrokenPipeError("short pipe write")

    def _send(self, kind, body):
        if len(body) > 4096:
            raise ValueError("oversized control")
        self._write(_HEADER.pack(2, kind, 0, len(body)) + body)

    def _echo(self, kind, body, expected):
        self._send(kind, body)
        if _receive(self._pipe, expected) != body:
            raise ValueError("sidecar echo mismatch")

    def heartbeat(self):
        with self._operation():
            self._echo(9, struct.pack(">Q", self.epoch), 9)

    def _frame(self, rev, seq):
        data = _receive(self._pipe, 5)
        epoch, target, number, sample, config, key = _META.unpack_from(data)
        if (epoch, target, number) != (self.epoch, rev, seq) or key > 1 or (seq == 1 and not key):
            raise ValueError("invalid frame metadata")
        self._proof = (epoch, target, number)
        return Frame(self._proof, sample, config, bool(key), data[_META.size:])

    def switch(self):
        with self._operation():
            rev = self._proof[1] + 1
            self._send(4, struct.pack(">QQ", self.epoch, rev))
            return self._frame(rev, 1)

    def presented(self):
        with self._operation():
            self._send(6, struct.pack(">QQQB", *self._proof, 3))
            return self._frame(self._proof[1], self._proof[2] + 1)

    def input(self, request_id):
        with self._operation():
            proof = struct.pack(">QQQ", *self._proof)
            self._send(7, proof + struct.pack(">QQ", request_id, self.epoch))
            ack = _receive(self._pipe, 6)
            if ack[:-1] != proof or ack[-1] not in (1, 4):
                raise ValueError("invalid input receipt")
            return ack[-1] == 4

    def close(self):
        if self._closed:
            return
        with self._operation():
            self._send(8, struct.pack(">Q", self.epoch))
            if self.process.wait():
                raise EOFError("revoke failed")
        self._dispose()

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()
