"""B-5 same-window A/B benchmark: v2.3.2 Python/C++ capture path vs Rust sidecar.

Run from the repository root with NX_RUST_REMOTE=1 and NX_CAPTURE_DLL pointing
at the trusted ABI 2 nx_capture.dll build. The script creates its own visible,
actively animating window so it never captures a real application window.
"""
import argparse
import ctypes
import hashlib
import json
import math
import os
import platform
import struct
import subprocess
import sys
import threading
import time
from pathlib import Path

FRAME_MAGIC = 1
FRAME_HEADER = struct.Struct(">BIqBI")
FRAME_SIZE = (640, 480)
ANIMATOR_TITLE = "NX-B5 Synthetic Animator"
WINDOW_FLAGS = subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0


def percentile(sorted_values, fraction):
    if not sorted_values:
        return None
    index = max(0, min(len(sorted_values) - 1, math.ceil(fraction * len(sorted_values)) - 1))
    return sorted_values[index]


def read_exact(stream, size):
    data = bytearray()
    while len(data) < size:
        chunk = stream.read(size - len(data))
        if not chunk:
            raise EOFError("worker disconnected")
        data.extend(chunk)
    return bytes(data)


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


# ---------------------------------------------------------------------------
# Visible synthetic animator process
# ---------------------------------------------------------------------------

def run_animator(position, size, stats):
    import tkinter as tk
    from ctypes import wintypes

    user32 = ctypes.WinDLL("user32", use_last_error=True)
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    user32.GetAncestor.argtypes = [wintypes.HWND, ctypes.c_uint]
    user32.GetAncestor.restype = wintypes.HWND
    user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    user32.GetWindowThreadProcessId.restype = wintypes.DWORD
    x, y = map(int, position.split(","))
    width, height = map(int, size.split(","))

    root = tk.Tk()
    root.title(ANIMATOR_TITLE)
    root.overrideredirect(True)
    root.geometry(f"{width}x{height}+{x}+{y}")
    root.attributes("-topmost", True)
    canvas = tk.Canvas(root, width=width, height=height, highlightthickness=0, bd=0, bg="black")
    canvas.pack(fill="both", expand=True)
    root.update_idletasks()
    root.update()
    hwnd = user32.GetAncestor(root.winfo_id(), 2)
    # Tk's overrideredirect popup carries WS_EX_TOOLWINDOW. Clear that bit so
    # the real production window catalog can enumerate this normal window.
    ex_style = user32.GetWindowLongW(hwnd, -20)
    user32.SetWindowLongW(hwnd, -20, ex_style & ~0x80)
    pid = wintypes.DWORD()
    user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
    times = (ctypes.c_ulonglong * 4)()
    if not kernel32.GetProcessTimes(
        ctypes.c_void_p(-1), *[ctypes.byref(times, 8 * i) for i in range(4)]
    ):
        raise ctypes.WinError()
    print(json.dumps({"hwnd": hwnd, "pid": pid.value, "created": times[0],
                      "size": [width, height]}), flush=True)

    palette = ["#ffffff", "#000000", "#ff2020", "#20ff20", "#2040ff", "#ffff20"]
    blocks = [(0, 0, width // 2, height // 2), (width // 2, 0, width, height // 2),
              (0, height // 2, width // 2, height), (width // 2, height // 2, width, height)]
    state = {"counter": 0, "last": time.perf_counter(), "stats": 0}
    start = state["last"]

    def tick():
        state["counter"] += 1
        n = state["counter"]
        canvas.delete("all")
        canvas.create_rectangle(0, 0, width, height, fill=palette[n % len(palette)], outline="")
        for i, (x0, y0, x1, y1) in enumerate(blocks):
            cx, cy = (x0 + x1) // 2, (y0 + y1) // 2
            dx = int((width // 4 - 40) * math.sin(n * 0.21 + i * 1.7))
            dy = int((height // 4 - 40) * math.cos(n * 0.17 + i * 1.1))
            color = palette[(n + i * 2 + 2) % len(palette)]
            canvas.create_rectangle(cx + dx - 55, cy + dy - 45, cx + dx + 55, cy + dy + 45,
                                    fill=color, outline="#000000", width=3)
        canvas.create_text(width // 2, height // 2, text=str(n),
                           fill=palette[(n + 3) % len(palette)],
                           font=("Segoe UI", 150, "bold"))
        root.update_idletasks()
        root.update()
        now = time.perf_counter()
        if stats and n - state["stats"] >= 30:
            state["stats"] = n
            with open(stats, "w", encoding="ascii") as handle:
                handle.write(f"{n} {now - start:.6f}\n")
        wait = state["last"] + 1.0 / 30.0 - now
        if wait < 0:
            state["last"] = now
            wait = 0
        else:
            state["last"] += 1.0 / 30.0
        root.after(max(1, int(wait * 1000)), tick)

    root.after(1, tick)
    root.mainloop()


# ---------------------------------------------------------------------------
# v2.3.2 Python capture/encode worker (uses the production remote_h264 module)
# ---------------------------------------------------------------------------

def is_keyframe(data):
    start = b"\x00\x00\x00\x01"
    parts = data.split(start)
    return any(part and (part[0] & 31) == 5 for part in parts[1:])


def run_baseline_worker(window, resources):
    repo_src = Path(__file__).resolve().parents[1] / "src"
    sys.path.insert(0, str(repo_src))
    from contextlib import ExitStack
    from nx import remote_capture, remote_media
    from nx.remote_h264 import NO_SURFACE, encoder

    hwnd = int(window)
    resources = Path(resources)
    # Mirror sidecar startup: load the helper DLL and probe capture support
    # before reporting ready; the capture/encoder opens on the first request.
    remote_capture.library(resources)
    if not remote_capture.supported(resources):
        raise RuntimeError("WGC unsupported")
    out, inp = sys.stdout.buffer, sys.stdin.buffer
    out.write(b"R")
    out.flush()
    with ExitStack() as stack:
        read, _rect = stack.enter_context(
            encoder(resources, hwnd, False, FRAME_SIZE, False))
        idle_aware = getattr(read, "wss_idle", False) is True
        force = True
        sent_at = None
        used = 0
        sent_input = None
        seq = 0
        while True:
            cmd = inp.read(1)
            if not cmd or cmd == b"Q":
                break
            if cmd not in (b"S", b"P"):
                raise RuntimeError("bad worker command")
            started = time.monotonic()
            while True:
                captured = time.monotonic()
                repeat = (force or (sent_at is not None and captured - sent_at >= 0.70)
                          or used != sent_input)
                frame = read(force, repeat=repeat) if idle_aware else read(force)
                if frame is None:
                    if time.monotonic() - started >= 2.0:
                        raise TimeoutError("capture/encode timeout")
                    remote_media.retry_empty(captured, time)
                    continue
                if frame is NO_SURFACE:
                    if not idle_aware or repeat:
                        raise RuntimeError("unexpected idle result")
                    if time.monotonic() - started >= 2.0:
                        raise TimeoutError("capture/encode timeout")
                    # Same ~5 ms empty poll backoff as production retry_empty;
                    # the WSS 18 fps pacer is intentionally excluded here.
                    remote_media.retry_empty(captured, time)
                    continue
                data, _encode_us = frame
                key = is_keyframe(data)
                ticks = getattr(read, "ticks", None)
                sample_us = ticks // 10 if isinstance(ticks, int) and ticks > 0 else 0
                sent_at = time.monotonic()
                sent_input = used
                force = False
                seq += 1
                out.write(FRAME_HEADER.pack(FRAME_MAGIC, seq, sample_us, int(key), len(data)))
                out.write(data)
                out.flush()
                break


# ---------------------------------------------------------------------------
# Trials and comparison
# ---------------------------------------------------------------------------

def read_worker_frame(stream):
    head = read_exact(stream, FRAME_HEADER.size)
    magic, seq, sample_us, key, length = FRAME_HEADER.unpack(head)
    if magic != FRAME_MAGIC or key not in (0, 1) or length <= 0 or length > (8 << 20):
        raise ValueError("invalid worker frame")
    return {"seq": seq, "sample_us": sample_us, "key": key == 1,
            "payload": read_exact(stream, length)}


def run_baseline(identity, resources, frames, run_index):
    latencies, stale = [], 0
    args = [sys.executable, str(Path(__file__).resolve()), "--worker", "--window",
            str(identity[0]), "--resources", str(resources)]
    env = os.environ.copy()
    env.pop("NX_RUST_REMOTE", None)
    start = time.perf_counter()
    process = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               stderr=subprocess.PIPE, env=env,
                               creationflags=WINDOW_FLAGS, bufsize=0)
    watchdog = threading.Timer(60, process.kill)
    watchdog.start()
    try:
        ready = read_exact(process.stdout, 1)
        if ready != b"R":
            raise RuntimeError("baseline worker handshake failed")
        cold_ms = 1000 * (time.perf_counter() - start)
        switch_at = time.perf_counter()
        process.stdin.write(b"S")
        process.stdin.flush()
        first = read_worker_frame(process.stdout)
        first_ms = 1000 * (time.perf_counter() - switch_at)
        if not first["key"]:
            raise ValueError("first baseline frame is not an IDR")
        import psutil
        ps = psutil.Process(process.pid)
        cpu0 = ps.cpu_times()
        loop0 = time.perf_counter()
        prev_sample = first["sample_us"]
        keys = 0
        for expected in range(2, frames + 2):
            begin = time.perf_counter()
            process.stdin.write(b"P")
            process.stdin.flush()
            frame = read_worker_frame(process.stdout)
            latencies.append(1000 * (time.perf_counter() - begin))
            if frame["seq"] != expected:
                raise ValueError("baseline sequence mismatch")
            if frame["sample_us"] == prev_sample:
                stale += 1
            prev_sample = frame["sample_us"]
            keys += int(frame["key"])
        loop1 = time.perf_counter()
        cpu1 = ps.cpu_times()
        cpu_percent = 100 * ((cpu1.user - cpu0.user) + (cpu1.system - cpu0.system)) / (loop1 - loop0)
        peak = ps.memory_info().peak_wset
        rate = frames / (loop1 - loop0)
        close0 = time.perf_counter()
        process.stdin.write(b"Q")
        process.stdin.flush()
        code = process.wait(timeout=10)
        teardown_ms = 1000 * (time.perf_counter() - close0)
        if code != 0:
            detail = process.stderr.read(1024).decode(errors="replace")
            raise RuntimeError(f"baseline worker exit {code}: {detail}")
        return {"backend": "baseline", "run": run_index, "cold_ms": cold_ms,
                "first_idr_ms": first_ms, "latencies_ms": latencies,
                "stale_samples": stale, "keys_after_first": keys,
                "peak_wset": peak, "peak_mib": peak / 1048576,
                "cpu_percent": cpu_percent, "fps": rate,
                "teardown_ms": teardown_ms, "first_bytes": len(first["payload"]),
                "failed": 0}
    except BaseException:
        if process.poll() is None:
            process.kill()
        raise
    finally:
        watchdog.cancel()
        if process.poll() is None:
            process.kill()
        process.wait()
        for stream in (process.stdin, process.stdout, process.stderr):
            try:
                stream.close()
            except Exception:
                pass


def run_candidate(frames, run_index, client, cold_ms):
    switch_at = time.perf_counter()
    first = client.switch()
    first_ms = 1000 * (time.perf_counter() - switch_at)
    if not first.keyframe:
        raise ValueError("first candidate frame is not an IDR")
    ps = __import__("psutil").Process(client.process.pid)
    cpu0 = ps.cpu_times()
    loop0 = time.perf_counter()
    latencies, stale = [], 0
    prev_sample = first.sample_us
    keys = 0
    for expected in range(2, frames + 2):
        begin = time.perf_counter()
        frame = client.presented()
        latencies.append(1000 * (time.perf_counter() - begin))
        if frame.proof[2] != expected:
            raise ValueError("candidate sequence mismatch")
        if frame.sample_us == prev_sample:
            stale += 1
        prev_sample = frame.sample_us
        keys += int(frame.keyframe)
    loop1 = time.perf_counter()
    cpu1 = ps.cpu_times()
    cpu_percent = 100 * ((cpu1.user - cpu0.user) + (cpu1.system - cpu0.system)) / (loop1 - loop0)
    peak = ps.memory_info().peak_wset
    rate = frames / (loop1 - loop0)
    close0 = time.perf_counter()
    client.close()
    teardown_ms = 1000 * (time.perf_counter() - close0)
    return {"backend": "candidate", "run": run_index, "cold_ms": cold_ms,
            "first_idr_ms": first_ms, "latencies_ms": latencies,
            "stale_samples": stale, "keys_after_first": keys,
            "peak_wset": peak, "peak_mib": peak / 1048576,
            "cpu_percent": cpu_percent, "fps": rate,
            "teardown_ms": teardown_ms, "first_bytes": len(first.payload),
            "failed": 0}


def summarize(trials, backend, frames):
    rows = [t for t in trials if t["backend"] == backend]
    samples = sorted(v for row in rows for v in row["latencies_ms"])
    delivered = sum(len(row["latencies_ms"]) for row in rows)
    return {
        "backend": backend,
        "trials": len(rows),
        "frames_requested": frames * len(rows),
        "frames_delivered": delivered,
        "failed_frames": sum(row["failed"] for row in rows),
        "stale_samples": sum(row["stale_samples"] for row in rows),
        "keys_after_first": sum(row["keys_after_first"] for row in rows),
        "cold_ms": [round(row["cold_ms"], 3) for row in rows],
        "first_idr_ms": [round(row["first_idr_ms"], 3) for row in rows],
        "p50_ms": percentile(samples, 0.50),
        "p95_ms": percentile(samples, 0.95),
        "p99_ms": percentile(samples, 0.99),
        "min_ms": samples[0] if samples else None,
        "max_ms": samples[-1] if samples else None,
        "mean_ms": sum(samples) / len(samples) if samples else None,
        "peak_mib": [round(row["peak_mib"], 2) for row in rows],
        "cpu_percent": [round(row["cpu_percent"], 2) for row in rows],
        "fps": [round(row["fps"], 2) for row in rows],
        "teardown_ms": [round(row["teardown_ms"], 2) for row in rows],
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--animate", action="store_true")
    parser.add_argument("--worker", action="store_true")
    parser.add_argument("--position", default="180,120")
    parser.add_argument("--size", default="640,480")
    parser.add_argument("--stats")
    parser.add_argument("--window")
    parser.add_argument("--resources")
    parser.add_argument("--frames", type=int, default=100)
    parser.add_argument("--trials", type=int, default=3)
    parser.add_argument("--exe", default=str(Path(__file__).resolve().parent / "target/release/nx-remote.exe"))
    parser.add_argument("--json")
    args = parser.parse_args()
    if args.animate:
        run_animator(args.position, args.size, args.stats)
        return
    if args.worker:
        run_baseline_worker(args.window, args.resources)
        return
    if os.environ.get("NX_RUST_REMOTE") != "1":
        raise SystemExit("NX_RUST_REMOTE=1 required (explicit bridge opt-in)")
    dll = Path(os.environ["NX_CAPTURE_DLL"]).resolve()
    if not dll.is_file():
        raise SystemExit(f"NX_CAPTURE_DLL missing: {dll}")
    resources = dll.parent
    exe = Path(args.exe).resolve()
    if not exe.is_file():
        raise SystemExit(f"candidate executable missing: {exe}")
    repo_src = Path(__file__).resolve().parents[1] / "src"
    sys.path.insert(0, str(repo_src))
    from nx.remote_rust import Client

    stats_path = Path(args.stats) if args.stats else Path(__file__).resolve().parents[1] / "_wip/b5/animator.stats"
    stats_path.parent.mkdir(parents=True, exist_ok=True)
    if stats_path.exists():
        stats_path.unlink()
    animator = subprocess.Popen(
        [sys.executable, str(Path(__file__).resolve()), "--animate",
         "--position", args.position, "--size", args.size, "--stats", str(stats_path)],
        stdout=subprocess.PIPE, text=True, creationflags=WINDOW_FLAGS)
    trials = []
    try:
        identity_line = animator.stdout.readline()
        if not identity_line:
            raise RuntimeError("animator failed to start")
        identity = json.loads(identity_line)
        window = (identity["hwnd"], identity["pid"], identity["created"])
        print("animator:", identity_line.strip(), flush=True)
        time.sleep(0.4)
        # Balanced order across paired runs: B C, C B, B C ...
        order = []
        for i in range(args.trials):
            order.extend(["baseline", "candidate"] if i % 2 == 0 else ["candidate", "baseline"])
        for index, backend in enumerate(order):
            if backend == "baseline":
                trial = run_baseline(window, resources, args.frames, index)
            else:
                start = time.perf_counter()
                client = Client(exe, epoch=2000 + index, backend="native", window=window)
                cold_ms = 1000 * (time.perf_counter() - start)
                try:
                    trial = run_candidate(args.frames, index, client, cold_ms)
                except BaseException:
                    try:
                        client.close()
                    except Exception:
                        pass
                    raise
            trials.append(trial)
            print(f"run {index} {backend}: cold={trial['cold_ms']:.2f}ms "
                  f"first={trial['first_idr_ms']:.2f}ms p50={percentile(sorted(trial['latencies_ms']), .5):.2f} "
                  f"p95={percentile(sorted(trial['latencies_ms']), .95):.2f} "
                  f"peak={trial['peak_mib']:.2f}MiB cpu={trial['cpu_percent']:.1f}% "
                  f"fps={trial['fps']:.2f} teardown={trial['teardown_ms']:.2f}ms "
                  f"stale={trial['stale_samples']}", flush=True)
    finally:
        animator.terminate()
        try:
            animator.wait(timeout=3)
        except subprocess.TimeoutExpired:
            animator.kill()
            animator.wait()
        animator.stdout.close()

    baseline = [t for t in trials if t["backend"] == "baseline"]
    candidate = [t for t in trials if t["backend"] == "candidate"]
    for side in (baseline, candidate):
        samples = sorted(v for t in side for v in t["latencies_ms"])
        print(f"\n{side[0]['backend'].upper()} n={len(samples)} "
              f"p50={percentile(samples, .5):.2f}ms p95={percentile(samples, .95):.2f}ms "
              f"p99={percentile(samples, .99):.2f}ms min={samples[0]:.2f} max={samples[-1]:.2f}")
        print("  cold_ms:", [round(t["cold_ms"], 2) for t in side])
        print("  first_idr_ms:", [round(t["first_idr_ms"], 2) for t in side])
        print("  peak_mib:", [round(t["peak_mib"], 2) for t in side])
        print("  cpu_percent:", [round(t["cpu_percent"], 2) for t in side])
        print("  fps:", [round(t["fps"], 2) for t in side])
        print("  teardown_ms:", [round(t["teardown_ms"], 2) for t in side])
        print("  stale_samples:", [t["stale_samples"] for t in side],
              "keys_after_first:", [t["keys_after_first"] for t in side])
    animator_fps = None
    if stats_path.exists():
        try:
            text = stats_path.read_text().strip().split()
            if len(text) == 2 and float(text[1]) > 0:
                animator_fps = int(text[0]) / float(text[1])
        except Exception:
            pass
    print(f"animator derived fps={animator_fps}")
    result = {
        "timestamp": time.strftime("%Y-%m-%d %H:%M:%S"),
        "platform": platform.platform(),
        "python": sys.version.split()[0],
        "exe": str(exe),
        "exe_sha256": sha256(exe),
        "dll": str(dll),
        "dll_sha256": sha256(dll),
        "frames_per_trial": args.frames,
        "trials_per_backend": args.trials,
        "animator": {**identity, "derived_fps": animator_fps},
        "trials": [{k: v for k, v in t.items() if k != "latencies_ms"} for t in trials],
        "raw_latencies_ms": {str(t["backend"] + str(t["run"])): t["latencies_ms"] for t in trials},
        "summary": summarize(trials, "baseline", args.frames),
        "candidate_summary": summarize(trials, "candidate", args.frames),
    }
    if args.json:
        Path(args.json).parent.mkdir(parents=True, exist_ok=True)
        Path(args.json).write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
        print("json:", args.json)


if __name__ == "__main__":
    main()