"""B-5 WebCodecs proof: decode real Rust sidecar H.264 in headless Chromium.

Requires NX_RUST_REMOTE=1, NX_CAPTURE_DLL (the same ABI 2 helper as the
benchmark) and Playwright with a local Chrome install. The script starts its
own visible synthetic animator window, captures fresh Annex B frames from
`nx-remote.exe --backend native`, converts them to avcC/AVCC for WebCodecs,
serves them over localhost, decodes them in headless Chromium's VideoDecoder,
checks decoded dimensions/pixels and saves a screenshot of one decoded frame.
"""
import argparse
import base64
import hashlib
import http.server
import json
import os
import platform
import re
import socketserver
import struct
import subprocess
import sys
import threading
import time
from pathlib import Path

START = re.compile(b"\x00\x00\x00?\x01")
FRAME_SIZE = (640, 480)
DEFAULT_CHROME = r"C:\Program Files\Google\Chrome\Application\chrome.exe"


def split_nals(payload):
    parts = START.split(payload)
    if parts[0]:
        raise ValueError("Annex B payload has no leading start code")
    return [part for part in parts[1:] if part]


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def build_avcc(payload, sps, pps):
    out = bytearray()
    for nal in split_nals(payload):
        if (nal[0] & 31) in (7, 8):
            continue
        out.extend(struct.pack(">I", len(nal)))
        out.extend(nal)
    return bytes(out)


PAGE = """<!doctype html><meta charset=utf-8>
<canvas id=c width=640 height=480></canvas><pre id=out></pre>
<script>
window.progress = 'start';
const DESCRIPTION = Uint8Array.from(atob(%s), c => c.charCodeAt(0));
async function run() {
  const cfg = {codec: %s, description: DESCRIPTION, optimizeForLatency: true,
               hardwareAcceleration: 'prefer-software'};
  window.progress = 'support';
  const support = await VideoDecoder.isConfigSupported(cfg);
  window.progress = 'fetch';
  const frames = await (await fetch('/frames.json')).json();
  window.progress = 'got ' + frames.length;
  const decoded = [];
  let error = null;
  const dec = new VideoDecoder({
    output(frame) { decoded.push(frame); },
    error(e) { error = String(e); window.progress = 'ERROR ' + error; }
  });
  dec.configure(cfg);
  window.progress = 'configured ' + dec.state;
  for (const f of frames) {
    const bin = atob(f.data);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    dec.decode(new EncodedVideoChunk({type: f.type, timestamp: f.timestamp,
                                      duration: 33333, data: bytes}));
  }
  window.progress = 'decoded calls, flushing, decoded=' + decoded.length + ' err=' + error;
  await dec.flush();
  window.progress = 'flushed ' + decoded.length + ' err=' + error;
  const canvas = document.getElementById('c');
  const ctx = canvas.getContext('2d', {willReadFrequently: true});
  let stats = null;
  const frameMeta = [];
  for (const fr of decoded) {
    frameMeta.push({ts: fr.timestamp, w: fr.displayWidth, h: fr.displayHeight, fmt: fr.format});
  }
  if (decoded.length) {
    const chosen = decoded[Math.min(decoded.length - 1, 5)];
    ctx.drawImage(chosen, 0, 0, canvas.width, canvas.height);
    const px = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
    let minLuma = 255, maxLuma = 0, sum = 0, nonzero = 0, colored = 0;
    const buckets = new Map();
    for (let i = 0; i < px.length; i += 4) {
      const luma = 0.2126*px[i] + 0.7152*px[i+1] + 0.0722*px[i+2];
      if (luma < minLuma) minLuma = luma;
      if (luma > maxLuma) maxLuma = luma;
      sum += luma;
      if (px[i] || px[i+1] || px[i+2]) nonzero++;
      if (Math.max(px[i], px[i+1], px[i+2]) - Math.min(px[i], px[i+1], px[i+2]) > 24) colored++;
      const key = (px[i]>>4 << 8) | (px[i+1]>>4 << 4) | (px[i+2]>>4);
      buckets.set(key, (buckets.get(key)||0)+1);
    }
    stats = {minLuma, maxLuma, meanLuma: sum/(px.length/4), nonzero,
             colored, total: px.length/4, distinctColorBuckets: buckets.size,
             chosenIndex: Math.min(decoded.length - 1, 5)};
  }
  return {support, error, decodedCount: decoded.length, frameMeta, stats,
          decoderState: dec.state, queueSize: dec.decodeQueueSize,
          progress: window.progress};
}
window.resultPromise = Promise.race([
  run().catch(e => ({exception: String(e), stack: e && e.stack, progress: window.progress})),
  new Promise(resolve => setTimeout(() => resolve({timeout: true, progress: window.progress}), 20000))
]);
</script>"""


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--frames", type=int, default=30)
    parser.add_argument("--chrome", default=os.getenv("B5_CHROME", DEFAULT_CHROME))
    parser.add_argument("--output", default=str(Path(__file__).resolve().parents[1] / "_wip/b5/webcodecs_decoded.png"))
    parser.add_argument("--json", default=str(Path(__file__).resolve().parents[1] / "_wip/b5/webcodecs.json"))
    args = parser.parse_args()
    if os.environ.get("NX_RUST_REMOTE") != "1":
        raise SystemExit("NX_RUST_REMOTE=1 required (explicit bridge opt-in)")
    dll = Path(os.environ["NX_CAPTURE_DLL"]).resolve()
    if not dll.is_file():
        raise SystemExit(f"NX_CAPTURE_DLL missing: {dll}")
    exe = Path(__file__).resolve().parent / "target/release/nx-remote.exe"
    if not exe.is_file():
        raise SystemExit(f"candidate executable missing: {exe}")
    repo_src = Path(__file__).resolve().parents[1] / "src"
    sys.path.insert(0, str(repo_src))
    from nx.remote_rust import Client
    from playwright.sync_api import sync_playwright

    bench = Path(__file__).resolve().parent / "bench_b5.py"
    animator = subprocess.Popen(
        [sys.executable, str(bench), "--animate"],
        stdout=subprocess.PIPE, text=True,
        creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
    try:
        identity_line = animator.stdout.readline()
        if not identity_line:
            raise RuntimeError("animator failed to start")
        identity = json.loads(identity_line)
        window = (identity["hwnd"], identity["pid"], identity["created"])
        time.sleep(0.3)
        frames = []
        with Client(exe, epoch=31337, backend="native", window=window) as client:
            first = client.switch()
            frames.append(first)
            for _ in range(args.frames - 1):
                frames.append(client.presented())
    finally:
        animator.terminate()
        try:
            animator.wait(timeout=3)
        except subprocess.TimeoutExpired:
            animator.kill()
            animator.wait()
        animator.stdout.close()

    if not frames[0].keyframe:
        raise RuntimeError("first captured frame is not an IDR")
    nals = [split_nals(frame.payload) for frame in frames]
    types = [[nal[0] & 31 for nal in group] for group in nals]
    if not (7 in types[0] and 8 in types[0] and 5 in types[0]):
        raise RuntimeError(f"first IDR lacks SPS/PPS/IDR: {types[0]}")
    if not all(1 in group for group in types[1:]):
        raise RuntimeError("a steady frame lacked a coded slice")
    sps = next(nal for nal in nals[0] if (nal[0] & 31) == 7)
    pps = next(nal for nal in nals[0] if (nal[0] & 31) == 8)
    codec = f"avc1.{sps[1]:02x}{sps[2]:02x}{sps[3]:02x}"
    avcc = (bytes([1, sps[1], sps[2], sps[3], 0xFF, 0xE1])
            + struct.pack(">H", len(sps)) + sps
            + bytes([1]) + struct.pack(">H", len(pps)) + pps)
    base_ts = frames[0].sample_us
    payload = [
        {"type": "key" if frame.keyframe else "delta",
         "timestamp": frame.sample_us - base_ts,
         "data": base64.b64encode(build_avcc(frame.payload, sps, pps)).decode()}
        for frame in frames
    ]
    page_bytes = (PAGE % (json.dumps(base64.b64encode(avcc).decode()),
                          json.dumps(codec))).encode()

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass
        def do_GET(self):
            if self.path == "/":
                body, ctype = page_bytes, "text/html"
            elif self.path == "/frames.json":
                body, ctype = json.dumps(payload).encode(), "application/json"
            elif self.path == "/favicon.ico":
                self.send_response(204)
                self.end_headers()
                return
            else:
                self.send_response(404)
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    server = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Handler)
    port = server.server_address[1]
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        with sync_playwright() as p:
            browser = p.chromium.launch(executable_path=args.chrome, headless=True,
                                        args=["--no-sandbox"])
            page = browser.new_page(viewport={"width": 800, "height": 600})
            page.set_default_timeout(30000)
            console = []
            page.on("console", lambda msg: console.append(f"{msg.type}: {msg.text}"))
            page.goto(f"http://127.0.0.1:{port}/", wait_until="domcontentloaded")
            result = page.evaluate("window.resultPromise")
            if result.get("decodedCount"):
                Path(args.output).parent.mkdir(parents=True, exist_ok=True)
                page.locator("#c").screenshot(path=args.output)
            version = browser.version
            browser.close()
    finally:
        server.shutdown()
        server.server_close()

    stats = result.get("stats") or {}
    frame_meta = result.get("frameMeta") or []
    checks = {
        "supported": bool((result.get("support") or {}).get("supported")),
        "no_decoder_error": result.get("error") is None and "exception" not in result
                            and "timeout" not in result,
        "all_frames_decoded": result.get("decodedCount") == len(frames),
        "all_dimensions_640x480": bool(frame_meta) and all(
            item["w"] == FRAME_SIZE[0] and item["h"] == FRAME_SIZE[1] for item in frame_meta),
        "non_blank_pixels": stats.get("maxLuma", 0) - stats.get("minLuma", 0) > 100
                            and stats.get("colored", 0) > 10000
                            and stats.get("distinctColorBuckets", 0) > 16
                            and stats.get("nonzero", 0) > stats.get("total", 1) // 10,
    }
    passed = all(checks.values())
    summary = {
        "timestamp": time.strftime("%Y-%m-%d %H:%M:%S"),
        "platform": platform.platform(),
        "exe": str(exe),
        "exe_sha256": sha256(exe),
        "dll": str(dll),
        "dll_sha256": sha256(dll),
        "chrome_version": version,
        "hardware_acceleration": "prefer-software",
        "codec": codec,
        "avcc_hex": avcc.hex(),
        "captured_frames": len(frames),
        "idr_frames": sum(1 for frame in frames if frame.keyframe),
        "delta_frames": sum(1 for frame in frames if not frame.keyframe),
        "first_nals": types[0],
        "sample_nals": types[1] if len(types) > 1 else [],
        "first_timestamp_span_us": frames[-1].sample_us - frames[0].sample_us,
        "decoder_support": result.get("support"),
        "decoded_count": result.get("decodedCount"),
        "decoder_error": result.get("error"),
        "decoder_state": result.get("decoderState"),
        "decoded_dimensions": sorted({(item["w"], item["h"]) for item in frame_meta}),
        "decoded_formats": sorted({item["fmt"] for item in frame_meta}),
        "pixel_stats": stats,
        "console": console,
        "checks": checks,
        "passed": passed,
        "screenshot": str(Path(args.output).resolve()) if Path(args.output).is_file() else None,
        "screenshot_bytes": Path(args.output).stat().st_size if Path(args.output).is_file() else None,
        "screenshot_sha256": sha256(args.output) if Path(args.output).is_file() else None,
    }
    Path(args.json).parent.mkdir(parents=True, exist_ok=True)
    Path(args.json).write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(summary, indent=2))
    if not passed:
        raise SystemExit(1)


if __name__ == "__main__":
    main()