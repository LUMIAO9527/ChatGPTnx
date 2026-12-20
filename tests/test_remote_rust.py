import io
import json
import os
import struct
import subprocess
import unittest
from pathlib import Path
from unittest.mock import patch

from nx import remote_rust as remote

ROOT = Path(__file__).resolve().parents[1]
EXE = Path(os.getenv("CARGO_TARGET_DIR", ROOT / "rust/target")) / "release/nx-remote.exe"


class Wire(unittest.TestCase):
    def test_explicit_opt_in(self):
        with patch.dict(os.environ, {}, clear=True):
            self.assertFalse(remote.enabled())
            for value in ("true", "yes", "0", " 1"):
                os.environ["NX_RUST_REMOTE"] = value
                with self.assertRaises(RuntimeError):
                    remote.Client(EXE, epoch=1)
            os.environ["NX_RUST_REMOTE"] = "1"
            self.assertTrue(remote.enabled())

    def test_header_rejected_before_reading_body(self):
        for version, kind, flags, size in [
            (2, 5, 0, (8 << 20) + 38), (2, 5, 0, 37), (2, 6, 0, 4097),
            (3, 6, 0, 25), (2, 6, 1, 25), (2, 6, 0, 24),
        ]:
            stream = io.BytesIO(struct.pack(">BBHI", version, kind, flags, size))
            with self.assertRaises(ValueError):
                remote._receive(stream, kind)

    def test_truncation_and_wrong_reply(self):
        packet = bytes.fromhex("0203000000000008 0000000000000001")
        for n in range(len(packet)):
            with self.assertRaises(EOFError):
                remote._receive(io.BytesIO(packet[:n]), 3)
        with self.assertRaises(ValueError):
            remote._receive(io.BytesIO(packet), 9)


@unittest.skipUnless(os.name == "nt" and EXE.is_file(), "build Windows release sidecar")
@patch.dict(os.environ, NX_RUST_REMOTE="1")
class Pipe(unittest.TestCase):
    def test_session(self):
        with remote.Client(EXE, epoch=42) as client:
            first = client.switch()
            self.assertTrue(first.keyframe)
            self.assertEqual(first.proof, (42, 1, 1))
            second = client.presented()
            self.assertEqual(second.payload, struct.pack(">QQ", 1, 2))
            self.assertTrue(client.input(5))
            self.assertFalse(client.input(5))
            client.heartbeat()
            self.assertEqual(client.switch().proof, (42, 2, 1))
            self.assertFalse(client.input(5))
            self.assertTrue(client.input(6))
        client.close()
        self.assertEqual(client.process.poll(), 0)

    def test_context_exception(self):
        with self.assertRaisesRegex(RuntimeError, "caller"):
            with remote.Client(EXE, epoch=1) as client:
                raise RuntimeError("caller")
        self.assertEqual(client.process.poll(), 0)

    def test_bad_order_reaps(self):
        client = remote.Client(EXE, epoch=2)
        with self.assertRaisesRegex(RuntimeError, "InvalidData"):
            client.presented()
        self.assertIsNotNone(client.process.poll())

    def test_timeout_reaps_blocked_read(self):
        client = remote.Client(EXE, epoch=3)
        client.timeout = 0.05
        with patch.object(client, "_send"):
            with self.assertRaises(TimeoutError):
                client.heartbeat()
        self.assertIsNotNone(client.process.poll())

    def test_bad_metadata_reaps(self):
        client = remote.Client(EXE, epoch=4)
        with patch.object(remote, "_receive", return_value=bytes(38)):
            with self.assertRaises(ValueError):
                client.switch()
        self.assertIsNotNone(client.process.poll())

    def test_native_missing_dll(self):
        children = []
        spawn = subprocess.Popen

        def record(*args, **kwargs):
            children.append(spawn(*args, **kwargs))
            return children[-1]

        with patch.dict(os.environ, NX_CAPTURE_DLL="relative.dll"), patch.object(subprocess, "Popen", record):
            with self.assertRaises(RuntimeError) as error:
                remote.Client(EXE, epoch=1, backend="native", window=(1, 2, 3))
        self.assertIn("DLL unavailable", json.loads(str(error.exception))["detail"])
        self.assertIsNotNone(children[0].poll())

    @unittest.skipUnless(os.getenv("NX_CAPTURE_DLL"), "requires trusted ABI 2 build")
    def test_native_invalid_window(self):
        with remote.Client(EXE, epoch=1, backend="native", window=(0, 0, 0)) as client:
            with self.assertRaisesRegex(RuntimeError, "window identity unavailable"):
                client.switch()
        self.assertIsNotNone(client.process.poll())
