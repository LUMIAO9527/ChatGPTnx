"""Local release benchmark. Requires psutil, pywin32 and explicit bridge opt-in."""
import ctypes
import os
import threading
from pathlib import Path
from time import perf_counter

import psutil
import win32gui as gui

from nx.remote_rust import Client

TARGET = Path(os.getenv("CARGO_TARGET_DIR", Path(__file__).parent / "target"))


def measure(backend, count, window=None):
    start = perf_counter()
    with Client(TARGET / "release/nx-remote.exe", epoch=10, backend=backend, window=window) as client:
        connected = perf_counter()
        first = client.switch()
        received = perf_counter()
        samples = []
        heartbeat = received
        for _ in range(count):
            if perf_counter() - heartbeat > 1:
                client.heartbeat()
                heartbeat = perf_counter()
            before = perf_counter()
            client.presented()
            samples.append(1000 * (perf_counter() - before))
        if not client.input(1):
            raise RuntimeError("input rejected")
        peak = psutil.Process(client.process.pid).memory_info().peak_wset
        closing = perf_counter()
    teardown = 1000 * (perf_counter() - closing)
    samples.sort()
    print(f"{backend} n={count} cold_ms={1000*(connected-start):.2f} "
          f"first_ms={1000*(received-connected):.2f} bytes={len(first.payload)} "
          f"p50_ms={samples[count//2-1]:.2f} p95_ms={samples[count*95//100-1]:.2f} "
          f"peak_MiB={peak/1048576:.2f} revoke_ms={teardown:.2f}")


def paint(stop, ready, identity):
    # Non-activating, titled popup outside the visible desktop.
    hwnd = gui.CreateWindowEx(0x08000000, "STATIC", "NX test", 0x90000000,
                              -30000, -30000, 640, 480, 0, 0, 0, None)
    try:
        times = (ctypes.c_ulonglong * 4)()
        if not ctypes.windll.kernel32.GetProcessTimes(
            ctypes.c_void_p(-1), *[ctypes.byref(times, 8*i) for i in range(4)]
        ):
            raise ctypes.WinError()
        identity.extend((hwnd, os.getpid(), times[0]))
        ready.set()
        n = 0
        while not stop.wait(0.016):
            n += 1
            gui.SetWindowText(hwnd, f"NX test {n}")
            dc = gui.GetDC(hwnd)
            brush = gui.CreateSolidBrush(n * 577 % 0xffffff)
            try:
                gui.FillRect(dc, (0, 0, 640, 480), brush)
            finally:
                gui.DeleteObject(brush)
                gui.ReleaseDC(hwnd, dc)
            ctypes.windll.dwmapi.DwmFlush()
            gui.PumpWaitingMessages()
    finally:
        gui.DestroyWindow(hwnd)


if __name__ == "__main__":
    measure("synthetic", 100)
    if os.getenv("NX_CAPTURE_DLL"):
        stop, ready = threading.Event(), threading.Event()
        identity = []
        thread = threading.Thread(target=paint, args=(stop, ready, identity))
        thread.start()
        try:
            if not ready.wait(3):
                raise RuntimeError("offscreen window unavailable")
            measure("native", 20, identity)
        finally:
            stop.set()
            thread.join()
