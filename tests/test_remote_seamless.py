"""Isolated seamless focus-reuse tests with a fixed incrementing frame source."""
import io
import json
import threading
import time
import unittest
from collections import deque
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

from PIL import Image

from test_remote_routes import fixture
from nx import remote_media as media
from nx import remote_input as inputs
from nx import remote_rtc as rtc
from nx import remote_stream as stream
from nx import remote_windows as windows
from nx import remote_wss_video as wss
from nx.remote_control import Authority, State
from nx.remote_h264 import START, NO_SURFACE
from nx.remote_stream import Streams


def wait_for(fn, timeout=3.0, message='timeout'):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if fn():
            return
        time.sleep(.005)
    raise AssertionError(message)


def marker_color(marker, secret=False):
    return (marker % 220 + 20, 230 if secret else 30, 40)


def image_marker(image):
    r, g, b = image.getpixel((image.width // 2, image.height // 2))
    return (r, g)


class FixedSource:
    """A screen whose content is a monotonically increasing traceable marker."""
    def __init__(self):
        self.serial = 0
        self.secret = False
        self.lock = threading.Lock()
        self.captures = []

    def make(self, secret=None):
        if secret is None:
            secret = self.secret
        with self.lock:
            self.serial += 1
            marker = self.serial
        ticks = time.monotonic_ns() // 100
        image = Image.new('RGB', (400, 300), marker_color(marker, secret))
        return dict(marker=marker, secret=secret, ticks=ticks, image=image)

    def produce(self, secret=None):
        frame = self.make(secret)
        with self.lock:
            for ctx in self.captures:
                ctx['pool'].append(frame)
        return frame


class FakeCapture:
    """A tiny WGC-like pool: draining returns the latest frame past the fence."""
    def __init__(self, source, *, monitor):
        self.source = source
        self.monitor = monitor
        self.opens = 0
        self.contexts = []

    @contextmanager
    def __call__(self, resources, target, *, monitor=False, overlay=False):
        self.opens += 1
        assert monitor
        ctx = dict(id=self.opens, pool=deque(), fence=0, closed=False)
        # WGC open starts from the current screen content, not an old pool.
        ctx['pool'].append(self.source.make())
        self.contexts.append(ctx)
        with self.source.lock:
            self.source.captures.append(ctx)

        def fence(ticks):
            ctx['fence'] = max(0, int(ticks))
            return 0

        def latest():
            frames = []
            while ctx['pool']:
                frames.append(ctx['pool'].popleft())
            fresh = [f for f in frames if f['ticks'] > ctx['fence']]
            if not fresh:
                return None
            frame = fresh[-1]
            return frame['image'], frame['ticks']

        latest.fence = fence
        try:
            yield latest
        finally:
            ctx['closed'] = True
            with self.source.lock:
                if ctx in self.source.captures:
                    self.source.captures.remove(ctx)


class FrameSocket:
    def __init__(self):
        self.sent = []
        self.acked = 0
        self.cv = threading.Condition()
        self.closed = False

    def send(self, data):
        length = int.from_bytes(data[:4], 'big')
        meta = json.loads(data[4:4 + length])
        image = Image.open(io.BytesIO(data[4 + length:]))
        self.sent.append(dict(meta=meta, marker=image_marker(image),
                              image=image.copy(), when=time.monotonic()))
        with self.cv:
            self.cv.notify_all()

    def recv(self, timeout=None):
        end = time.monotonic() + (timeout if timeout is not None else 10)
        with self.cv:
            while self.acked >= len(self.sent):
                if self.closed:
                    raise TimeoutError
                remaining = end - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError
                self.cv.wait(remaining)
            meta = self.sent[self.acked]['meta']
            self.acked += 1
            return json.dumps({'ack': meta['frameId']})


def au(*nals):
    return b''.join(START + nal for nal in nals)


SPS = bytes.fromhex('2742401f95b0')
PPS = bytes.fromhex('28ce3c80')
AUD = bytes.fromhex('0910')


def key_payload(marker):
    return au(SPS, PPS, AUD, bytes.fromhex('2588') + b'M' + str(marker).encode())


def delta_payload(marker):
    return au(AUD, bytes.fromhex('41a1') + b'M' + str(marker).encode())


class FakeEncoder:
    """WGC-like encoder context with native fence semantics and traceable payloads."""
    def __init__(self, source):
        self.source = source
        self.opens = 0
        self.contexts = []

    @contextmanager
    def __call__(self, resources, target, monitor, size, overlay=False):
        self.opens += 1
        ctx = dict(id=self.opens, pool=deque(), fence=0, closed=False,
                   last=None, last_ticks=0, index=0)
        ctx['pool'].append(self.source.make())
        self.contexts.append(ctx)
        with self.source.lock:
            self.source.captures.append(ctx)

        def fence(ticks):
            ctx['fence'] = max(0, int(ticks))
            return 0

        def read(force=False, *, repeat=None):
            frames = []
            while ctx['pool']:
                frames.append(ctx['pool'].popleft())
            fresh = [f for f in frames if f['ticks'] > ctx['fence']]
            if fresh:
                frame = fresh[-1]
                ctx['last'] = frame
                ctx['last_ticks'] = frame['ticks']
                ctx['index'] += 1
                key = bool(force) or ctx['index'] == 1
                read.ticks = frame['ticks']
                return (key_payload(frame['marker']) if key
                        else delta_payload(frame['marker'])), frame['marker']
            if ctx['last'] is None:
                return None
            if ctx['fence'] and ctx['last_ticks'] <= ctx['fence']:
                return None
            if repeat is False and not force:
                return NO_SURFACE
            ctx['index'] += 1
            key = bool(force)
            read.ticks = ctx['last_ticks']
            return (key_payload(ctx['last']['marker']) if key
                    else delta_payload(ctx['last']['marker'])), ctx['last']['marker']

        read.fence = fence
        read.ticks = None
        read.wss_idle = True
        read.encoder_name = 'fake'
        try:
            yield read, (0, 0, 1056, 704)
        finally:
            ctx['closed'] = True
            with self.source.lock:
                if ctx in self.source.captures:
                    self.source.captures.remove(ctx)


class WssSocket:
    def __init__(self):
        self.session = dict(mode='relay', slot=object(),
                            channels={'/v2/control': object()})
        self.slot = self.session['slot']
        self.sent = []
        self.acked = 0
        self.cv = threading.Condition()
        self.closed = False
        self.hold = False
        self.action = None
        self.bad_ack = False

    def send(self, data):
        length = int.from_bytes(data[:4], 'big')
        meta = json.loads(data[4:4 + length])
        self.sent.append(dict(meta=meta, data=data, when=time.monotonic()))
        with self.cv:
            self.cv.notify_all()

    def recv(self, timeout=None):
        end = time.monotonic() + (timeout if timeout is not None else 10)
        with self.cv:
            while self.acked >= len(self.sent) or self.hold:
                if self.closed:
                    raise TimeoutError
                remaining = end - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError
                self.cv.wait(remaining)
            meta = self.sent[self.acked]['meta']
            self.acked += 1
            ack = meta['frameId'] + (1 if self.bad_ack else 0)
            return json.dumps({'ack': ack,
                               'video': self.action})

    def close(self):
        with self.cv:
            self.closed = True
            self.cv.notify_all()


class EmptyReadTests(unittest.TestCase):
    def test_native_wait_counts_toward_retry_interval(self):
        with patch.object(media.time, 'monotonic', return_value=.024), patch.object(media.time, 'sleep') as sleep:
            media.retry_empty(0)
            sleep.assert_not_called()
            media.retry_empty(.023)
            sleep.assert_called_once()
            self.assertAlmostEqual(sleep.call_args.args[0], .004)


class SeamlessScreenTests(unittest.TestCase):
    def setUp(self):
        self.active = {'hwnd': 101}
        self.screen = windows.Display(1, (0, 0, 400, 300), True)
        self.r = self.enterContext(fixture())
        self.enterContext(patch.object(windows, 'unlocked'))
        self.enterContext(patch.object(windows, 'display', return_value=self.screen))
        self.enterContext(patch.object(windows.gui, 'GetForegroundWindow',
                                       side_effect=lambda: self.active['hwnd']))
        self.enterContext(patch.object(inputs, 'acquire'))
        self.enterContext(patch.object(inputs, 'check'))
        self.enterContext(patch.object(inputs, 'dispatch'))
        self.s = s = dict(mode='wifi', device='test', write=True, seen=time.time(),
                          end=time.time() + 100, channels={'/v2/control': object()})
        self.r.auth.sessions['test'] = s
        self.g = g = windows.Grant('test', 'w', (self.screen, None), True, float('inf'))
        g.session, g.stream = s, None
        g.check = Mock()
        g.control = True
        g.seq, g.used = 0, time.monotonic()
        g.size = (400, 300)
        self.bounds = ((0, 0, 400, 300), (0, 0, 400, 300), 96)
        g.bounds = self.bounds
        self.enterContext(patch.object(windows, 'geometry', return_value=self.bounds))
        self.enterContext(patch.object(stream, 'geometry', return_value=self.bounds))
        self.enterContext(patch.object(stream, 'observe'))
        self.enterContext(patch.object(Streams, 'notify_control', lambda self, grant: None))
        self.r.grant = g
        self.source = FixedSource()
        self.capture = FakeCapture(self.source, monitor=True)
        self.enterContext(patch.object(stream, 'capture', self.capture))
        self.ws = ws = FrameSocket()
        ws.session = s
        s['channels']['/v2/frames'] = ws
        g.stream = ws
        self.enterContext(patch.object(self.r, 'live'))
        self.a = g.authority
        self.a.publish(0, self.active['hwnd'], True)
        self.assertIsNotNone(self.a.issue(0, self.a.protection, False))
        self.g.seq, self.g.used = 0, time.monotonic()
        self.errors = []

    def test_fallback_after_sensitive_return_republishes_manual_epoch(self):
        a = self.a
        a.block(focus=True)
        a.publish(a.protection.version, 102, False)
        a.block(focus=True)
        a.publish(a.protection.version, 101, True)
        self.g.sync_pause()
        previous = self.g.epoch
        revision = a.revision
        a.changed.clear()
        self.g.reset_geometry()
        self.assertNotEqual(previous, self.g.epoch)
        self.assertTrue(a.changed.is_set())
        self.assertGreater(a.revision, revision)
        self.assertTrue(a.confirm)
        self.assertIsNone(a.lease)
        self.assertEqual(State.VIEWING, a.state)

    def start(self):
        def run():
            try:
                Streams.frames(self.r, self.ws, dict(windowId='w',
                                                     frameBinding='protection-v1'))
            except Exception as exc:
                self.errors.append(exc)
        self.thread = threading.Thread(target=run, daemon=True)
        self.thread.start()
        wait_for(lambda: self.ws.sent, 3, 'initial frame not sent')
        self.addCleanup(self.stop)

    def stop(self):
        with self.r.lock:
            self.r.grant = None
            self.a.terminate()
        self.ws.closed = True
        self.thread.join(2)
        # Detaching a live grant can make the worker's own lock checks fail
        # closed; that is expected teardown, not a test failure.
        self.errors[:] = [e for e in self.errors if not isinstance(e, PermissionError)]
        self.assertFalse(self.errors)
        self.assertFalse(self.thread.is_alive())

    def sent_markers(self):
        return [row['marker'] for row in self.ws.sent]

    def wait_frame_marker(self, marker, timeout=2):
        wait_for(lambda: any(f['marker'][0] == marker % 220 + 20
                             for f in self.ws.sent), timeout,
                 'frame marker %d not sent: %r' % (marker, self.sent_markers()))

    def produce_until_sent(self, before, timeout=2):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            self.source.produce()
            if len(self.ws.sent) > before:
                return self.ws.sent[before]
            time.sleep(.01)
        raise AssertionError('no frame sent after safe publish: %r' % (self.sent_markers(),))

    def test_fixed_source_incrementing_frames_reuse_capture_on_ordinary_focus(self):
        self.start()
        self.assertEqual(self.source.serial, 1)
        for index in range(4):
            before = len(self.ws.sent)
            previous = self.ws.sent[-1]['marker'] if self.ws.sent else None
            self.active['hwnd'] = 201 + index
            self.a.block(focus=True)
            self.active['hwnd'] = 301 + index
            self.a.publish(self.a.protection.version, self.active['hwnd'], True)
            row = self.produce_until_sent(before)
            self.assertLess(row['marker'][1], 100)
            self.assertNotEqual(row['marker'], previous)
            self.assertGreater(row['meta']['protection'],
                               self.ws.sent[before - 1]['meta']['protection'] if before else -1)
        self.assertEqual(self.capture.opens, 1,
                         'ordinary focus rebuilds WGC capture')
        markers = [m[0] for m in self.sent_markers()]
        self.assertEqual(len(markers), len(set(markers)),
                         'incrementing frame markers repeated')

    def test_fast_a_sensitive_a_discards_secret_pool_frame_with_fence(self):
        self.start()
        self.active['hwnd'] = 401
        self.a.block(focus=True)
        before = len(self.ws.sent)
        # A sensitive window flashes while checking; WGC captures a frame in
        # the still-open pool, but it must never be encoded/sent as safe.
        self.source.produce(secret=True)
        self.active['hwnd'] = 402
        self.a.publish(self.a.protection.version, self.active['hwnd'], True)
        time.sleep(.15)
        self.assertFalse(any(f['marker'][1] > 150 for f in self.ws.sent),
                         'secret frame leaked after fast A->sensitive->A')
        row = self.produce_until_sent(before)
        self.assertLess(row['marker'][1], 100)
        self.assertFalse(any(f['marker'][1] > 150 for f in self.ws.sent))
        self.assertEqual(self.capture.opens, 1)

    def test_sensitive_publish_rebuilds_media_and_stays_clean(self):
        self.start()
        before = len(self.ws.sent)
        self.active['hwnd'] = 411
        self.a.block(focus=True)
        secret = self.source.produce(secret=True)
        self.a.publish(self.a.protection.version, 412, False)
        self.assertEqual(self.a.state, State.PROTECTED_PAUSE)
        self.assertIsNone(self.g.lease)
        time.sleep(.1)
        self.assertFalse(any(f['marker'][1] > 150 for f in self.ws.sent))
        self.assertTrue(self.capture.contexts == [] or
                        self.capture.contexts[0]['closed'])
        self.active['hwnd'] = 413
        self.a.publish(self.a.protection.version, 413, True)
        row = self.produce_until_sent(before)
        self.assertLess(row['marker'][1], 100)
        self.assertFalse(any(f['marker'][1] > 150 for f in self.ws.sent))
        self.assertGreaterEqual(self.capture.opens, 2)
        self.assertTrue(self.ws.sent[-1]['meta']['protection'] >
                        self.ws.sent[0]['meta']['protection'])

    def test_stale_tap_during_focus_reuse_is_rejected_then_new_proof_works(self):
        self.start()
        initial = self.ws.sent[0]['meta']
        old_lease = self.g.lease
        self.active['hwnd'] = 421
        self.a.block(focus=True)
        msg = dict(type='key', value='Enter', seq=self.g.seq + 1,
                   leaseId=old_lease, windowId=self.g.wid, epoch=self.g.epoch,
                   generation=self.a.generation,
                   protection=initial['protection'], frameId=initial['frameId'])
        with self.r.lock:
            reply = self.r.command(self.s, msg)
        self.assertEqual(reply['type'], 'rejected')
        self.assertEqual(inputs.dispatch.call_count, 0)
        self.active['hwnd'] = 422
        self.a.publish(self.a.protection.version, self.active['hwnd'], True)
        row = self.produce_until_sent(1)
        self.assertTrue(row['meta']['frameId'] > initial['frameId'])
        msg.update(seq=self.g.seq + 1,
                   protection=row['meta']['protection'],
                   frameId=row['meta']['frameId'])
        with self.r.lock:
            reply = self.r.command(self.s, msg)
        self.assertEqual(reply['type'], 'ack')
        self.assertEqual(inputs.dispatch.call_count, 1)

    def test_physical_priority_hard_resets_capture_and_revokes_lease(self):
        self.start()
        self.assertEqual(self.capture.opens, 1)
        old_lease = self.g.lease
        self.active['hwnd'] = 431
        self.a.block(focus=True)
        self.a.publish(self.a.protection.version, self.active['hwnd'], True)
        self.produce_until_sent(1)
        reset = self.a.media_reset
        self.a.physical([('key', True)])
        self.assertGreater(self.a.media_reset, reset)
        self.assertIsNone(self.g.lease)
        self.assertNotEqual(self.g.lease, old_lease)
        self.assertEqual(self.a.state, State.LOCAL_BUSY)
        wait_for(lambda: self.capture.opens >= 2, 2,
                 'physical priority did not rebuild capture')
        self.a.physical([('key', False)])
        with self.a.gate:
            self.a.ready()
        self.assertEqual(self.a.state, State.LOCAL_READY)
        self.assertTrue(self.a.status()['autoResume'])

    def test_no_post_boundary_frame_rebuilds_instead_of_freezing_old_texture(self):
        self.start()
        old = self.ws.sent[-1]['marker']
        self.active['hwnd'] = 441
        self.a.block(focus=True)
        self.active['hwnd'] = 442
        self.a.publish(self.a.protection.version, self.active['hwnd'], True)
        # No new source frame is produced after the safe proof: the stream
        # must not re-label the old frame/texture; it falls back to a rebuild.
        before = len(self.ws.sent)
        wait_for(lambda: len(self.ws.sent) > before, 2,
                 'no fallback fresh frame after missing post-boundary frame')
        self.assertNotEqual(self.ws.sent[before]['marker'], old)
        self.assertGreaterEqual(self.capture.opens, 2)

    def test_capture_without_fence_export_rebuilds_like_old_dll(self):
        source, opens = self.source, self.capture
        @contextmanager
        def old_capture(resources, target, *, monitor=False, overlay=False):
            with opens(resources, target, monitor=monitor, overlay=overlay) as latest:
                def read():
                    return latest()
                yield read
        self.enterContext(patch.object(stream, 'capture', old_capture))
        self.start()
        before = len(self.ws.sent)
        self.active['hwnd'] = 451
        self.a.block(focus=True)
        self.active['hwnd'] = 452
        self.a.publish(self.a.protection.version, self.active['hwnd'], True)
        row = self.produce_until_sent(before)
        self.assertLess(row['marker'][1], 100)
        self.assertGreaterEqual(opens.opens, 2,
                                'old DLL path did not rebuild capture')

    def test_active_target_switch_rebuilds_and_does_not_reuse_old_pixels(self):
        self.start()
        old_epoch = self.g.epoch
        old = self.ws.sent[-1]
        other = windows.Display(2, (0, 0, 400, 300), False)
        self.enterContext(patch.object(windows, 'display', return_value=other))
        self.g.item = (other, None)
        self.g.epoch = old_epoch + '-target'
        row = self.produce_until_sent(len(self.ws.sent))
        self.assertNotEqual(row['meta']['epoch'], old['meta']['epoch'])
        self.assertGreaterEqual(self.capture.opens, 2)

    def test_device_revocation_during_reuse_stops_and_closes_media(self):
        self.start()
        old_lease = self.g.lease
        self.r.live = Streams.live.__get__(self.r)
        self.r.devices['test'] = dict(id='test', name='phone')
        self.r.request('revoke', dict(deviceId='test'))
        self.assertEqual(self.a.state, State.TERMINATED)
        self.assertIsNone(self.g.lease)
        wait_for(lambda: not self.thread.is_alive(), 2,
                 'revoked stream did not stop')
        self.assertTrue(all(ctx['closed'] for ctx in self.capture.contexts))
        before = len(self.ws.sent)
        self.source.produce()
        time.sleep(.1)
        self.assertEqual(len(self.ws.sent), before)
        msg = dict(type='key', value='Enter', seq=1, leaseId=old_lease,
                   windowId=self.g.wid, epoch=self.g.epoch,
                   generation=self.a.generation, protection=0, frameId=1)
        with self.r.lock:
            self.assertEqual(self.r.command(self.s, msg)['type'], 'busy')
        self.assertEqual(inputs.dispatch.call_count, 0)


class SeamlessWssTests(unittest.TestCase):
    def setUp(self):
        self.active = {'hwnd': 501}
        self.screen = windows.Display(1, (0, 0, 400, 300), True)
        self.ws = ws = WssSocket()
        self.a = a = Authority()
        a.publish(0, self.active['hwnd'], True)
        self.assertIsNotNone(a.issue(0, a.protection, False))
        g = self.g = SimpleNamespace(
            authority=a, stream=ws, epoch='test', item=(self.screen,),
            size=(400, 300), bounds=((),(0, 0, 400, 300)), frames={},
            frame_version=0, frame_boundary=False, pause=0, follow=None,
            peer=None, deadline=time.monotonic() + 100, wid='w',
            session=ws.session, overlay=True, used=None,
            refresh=lambda: None, check_identity=lambda: None,
            sync_pause=lambda: windows.sync_frames(g, a.protection.version),
            current_focus=lambda protection: (
                protection.safe and
                protection.foreground == self.active['hwnd']))
        self.assertTrue(windows.record_frame(g, 1, time.monotonic(), a.protection, 12))
        self.owner = SimpleNamespace(
            lock=threading.Lock(), changes=0, grant=g,
            paths=SimpleNamespace(resources=Path('_wip/build/resources')),
            live=lambda s: None)
        self.source = FixedSource()
        self.encoder = FakeEncoder(self.source)
        self.producing = True
        self.errors = []
        self.enterContext(patch.object(wss, 'encoder', self.encoder))
        self.enterContext(patch.object(windows.gui, 'GetForegroundWindow',
                                       side_effect=lambda: self.active['hwnd']))
        self.addCleanup(self.stop)

    def produce(self):
        try:
            while self.producing:
                self.source.produce()
                time.sleep(.01)
        except Exception as exc:
            self.errors.append(exc)

    def start(self):
        producer = threading.Thread(target=self.produce, daemon=True)
        def video():
            try:
                wss.Video(self.owner, self.g, self.ws, 0).run()
            except Exception as exc:
                self.errors.append(exc)
        self.video_thread = threading.Thread(target=video, daemon=True)
        self.video_thread.start()
        self.producer = producer
        producer.start()
        wait_for(lambda: self.ws.sent, 4, 'no WSS frame')

    def stop(self):
        self.producing = False
        self.owner.grant = None
        self.a.terminate()
        self.ws.close()
        if hasattr(self, 'video_thread'):
            self.video_thread.join(2)
        self.errors[:] = [e for e in self.errors if not isinstance(e, PermissionError)]
        self.assertFalse(self.errors)

    def test_ordinary_focus_reuses_wss_encoder_and_fences_secret(self):
        self.start()
        initial = self.ws.sent[0]['meta']['protection']
        for index in range(3):
            before = len(self.ws.sent)
            self.active['hwnd'] = 601 + index
            self.a.block(focus=True)
            secret = self.source.produce(secret=True)
            time.sleep(.06)
            self.active['hwnd'] = 701 + index
            self.a.publish(self.a.protection.version, self.active['hwnd'], True)
            wait_for(lambda: len(self.ws.sent) > before, 3,
                     'no WSS frame after safe publish')
            fresh = [row for row in self.ws.sent[before:]
                     if row['meta']['protection'] == self.a.protection.version]
            self.assertTrue(fresh, 'no new-protection WSS frame')
            first = fresh[0]['meta']
            self.assertTrue(first['key'], 'first post-boundary WSS frame was not IDR')
            self.assertNotEqual(first['encodeUs'], secret['marker'],
                                'secret frame was encoded/sent')
            self.assertGreater(first['protection'], initial)
            self.assertFalse(any(row['meta'].get('encodeUs') == secret['marker']
                                 for row in self.ws.sent))
        self.assertEqual(self.encoder.opens, 1,
                         'ordinary focus rebuilt WSS capture/encoder')

    def test_pending_old_protection_is_drained_before_new_keyframe(self):
        self.start()
        self.ws.hold = True
        wait_for(lambda: self.ws.sent, 2)
        before = len(self.ws.sent)
        self.active['hwnd'] = 811
        self.a.block(focus=True)
        self.ws.action = 'idr'
        self.ws.hold = False
        time.sleep(.08)
        self.active['hwnd'] = 812
        self.a.publish(self.a.protection.version, self.active['hwnd'], True)
        wait_for(lambda: len(self.ws.sent) > before, 3,
                 'new keyframe not sent after draining pending')
        fresh = [r for r in self.ws.sent[before:]
                 if r['meta']['protection'] == self.a.protection.version]
        self.assertTrue(fresh)
        self.assertTrue(fresh[0]['meta']['key'])
        for row in self.ws.sent[before:]:
            if row['meta']['protection'] == self.a.protection.version:
                break
        self.assertGreaterEqual(self.ws.acked, before)
        self.assertEqual(self.encoder.opens, 1)

    def test_a_sensitive_a_rebuilds_wss_and_never_sends_secret(self):
        self.start()
        before = len(self.ws.sent)
        active = self.active
        active['hwnd'] = 821
        self.a.block(focus=True)
        secret = self.source.produce(secret=True)
        self.a.publish(self.a.protection.version, 822, False)
        self.assertEqual(self.a.state, State.PROTECTED_PAUSE)
        wait_for(lambda: not self.video_thread.is_alive(), 2,
                 'WSS encoder did not stop on sensitive boundary')
        self.assertTrue(all(ctx['closed'] for ctx in self.encoder.contexts))
        self.assertFalse(any(r['meta'].get('encodeUs') == secret['marker']
                             for r in self.ws.sent))
        active['hwnd'] = 823
        self.a.publish(self.a.protection.version, 823, True)
        old = self.ws.sent[-1]['meta']['frameId']
        self.ws.hold = False
        def video():
            try:
                wss.Video(self.owner, self.g, self.ws, old).run()
            except Exception as exc:
                self.errors.append(exc)
        self.video_thread = threading.Thread(target=video, daemon=True)
        self.video_thread.start()
        wait_for(lambda: any(r['meta']['protection'] == self.a.protection.version
                             for r in self.ws.sent[before:]), 3,
                 'no WSS frame after manual resume')
        fresh = [r for r in self.ws.sent[before:]
                 if r['meta']['protection'] == self.a.protection.version]
        self.assertTrue(fresh[0]['meta']['key'])
        self.assertFalse(any(r['meta'].get('encodeUs') == secret['marker']
                             for r in self.ws.sent))
        self.assertGreaterEqual(self.encoder.opens, 2)

    def test_out_of_order_ack_during_boundary_fails_closed(self):
        self.start()
        self.ws.hold = True
        wait_for(lambda: len(self.ws.sent) >= 2, 2, 'no pending WSS frames')
        self.ws.bad_ack = True
        self.ws.hold = False
        self.active['hwnd'] = 831
        self.a.block(focus=True)
        wait_for(lambda: not self.video_thread.is_alive(), 2,
                 'WSS stream kept running after out-of-order ACK')
        self.assertTrue(any(isinstance(e, PermissionError) for e in self.errors),
                        self.errors)
        self.errors.clear()


class TextureTests(unittest.TestCase):
    def test_retained_heartbeat_is_valid_after_five_seconds_only_for_same_fence(self):
        old = (time.monotonic_ns() - 6_000_000_000) // 100
        floor = (old - 1) * 100
        self.assertTrue(media.valid_texture(old, floor, old))
        self.assertFalse(media.valid_texture(old, floor, None))
        self.assertFalse(media.valid_texture(old, old * 100, old))
        self.assertFalse(media.valid_texture(old, floor, old + 1))
        self.assertFalse(media.valid_texture(old + 1, floor, old))

    def test_clock_rejects_future_and_equal_floor(self):
        self.assertFalse(media.clock_plausible(51, 5000))
        self.assertFalse(media.frame_is_fresh(50, 5000))
        self.assertTrue(media.frame_is_fresh(51, 5099))


class SeamlessRtcTests(unittest.TestCase):
    def setUp(self):
        self.active = {'hwnd': 901}
        self.screen = windows.Display(1, (0, 0, 400, 300), True)
        a = self.a = Authority()
        a.publish(0, self.active['hwnd'], True)
        self.assertIsNotNone(a.issue(0, a.protection, False))
        self.source = FixedSource()
        self.encoder = FakeEncoder(self.source)
        self.producing = True
        self.errors = []
        g = self.g = SimpleNamespace(
            authority=a, epoch='test', wid='w', item=(self.screen,),
            size=(400, 300), bounds=((),(0, 0, 400, 300)), frames={1: time.monotonic()},
            frame_version=0, frame_boundary=False, pause=0, follow=None,
            peer=None, overlay=True, deadline=time.monotonic() + 100,
            session=dict(mode='wifi', slot=None), used=None,
            refresh=lambda: None, check_identity=lambda: None,
            sync_pause=lambda: windows.sync_frames(g, a.protection.version),
            current_focus=lambda protection: (
                protection.safe and
                protection.foreground == self.active['hwnd']))
        self.owner = SimpleNamespace(
            lock=threading.Lock(), changes=0, grant=g,
            paths=SimpleNamespace(resources=Path('_wip/build/resources')),
            live=lambda s: None)
        self.peer = rtc.Peer(self.owner, g)
        self.enterContext(patch.object(rtc, 'encoder', self.encoder))
        self.enterContext(patch.object(rtc, 'geometry', lambda target, size: g.bounds))
        self.enterContext(patch.object(windows.gui, 'GetForegroundWindow',
                                       side_effect=lambda: self.active['hwnd']))
        self.addCleanup(self.stop)

    def reset_geometry(self):
        self.g.epoch = 'rtc-epoch'
        self.a.release()
        self.g.frames.clear()
        self.g.frame_boundary = False
        self.g.frame_version = self.a.protection.version

    def producer(self):
        while self.producing:
            self.source.produce()
            time.sleep(.01)

    def start(self):
        g = self.g
        g.reset_geometry = self.reset_geometry
        def video():
            try:
                self.peer.video()
            except Exception as exc:
                self.errors.append(exc)
        self.video_thread = threading.Thread(target=video, daemon=True)
        self.video_thread.start()
        self.make_producer = threading.Thread(target=self.producer, daemon=True)
        self.make_producer.start()
        wait_for(lambda: self.peer.queue.qsize() > 0, 4, 'no RTC frame')

    def stop(self):
        self.producing = False
        self.owner.grant = None
        self.a.terminate()
        self.peer.close()
        if hasattr(self, 'video_thread'):
            self.video_thread.join(2)
        self.errors[:] = [e for e in self.errors if not isinstance(e, PermissionError)]
        self.assertFalse(self.errors)

    def frames(self):
        rows = []
        with self.peer.queue.mutex:
            items = list(self.peer.queue.queue)
        for data, stamp in items:
            if not isinstance(data, (bytes, bytearray)) or len(data) < 4:
                continue
            length = int.from_bytes(data[:4], 'big')
            try:
                row = json.loads(data[4:4 + length])
            except Exception:
                continue
            if row.get('op') == 'frame':
                au_off = 4 + length
                rows.append((row['data'], stamp[0],
                             data[au_off + 4:]))
        return rows

    def test_static_rtc_keeps_heartbeat_and_polls_for_motion(self):
        self.g.reset_geometry = self.reset_geometry
        now = start = time.monotonic()
        sent, polls = [], []

        @contextmanager
        def encoder(*args):
            def read(force, *, repeat=None):
                polls.append(now)
                if now - start > 5:
                    read.ticks = 2
                elif repeat is False:
                    return NO_SURFACE
                return b'frame', 1
            read.wss_idle = True
            read.ticks = 1
            yield read, (0, 0, 400, 300)

        def wait(predicate, delay):
            nonlocal now
            if not predicate():
                now += delay

        def send(row, data, stamp):
            sent.append(now)
            if now - start > 5:
                self.peer.close()

        clock = SimpleNamespace(monotonic=lambda: now, time=time.time)
        with patch.object(rtc, 'time', clock), patch.object(rtc, 'encoder', encoder), \
                patch.object(self.a.gate, 'wait_for', wait), patch.object(self.peer, 'send', send):
            self.peer.video()
        self.assertLess(len(sent), 30)
        self.assertGreaterEqual(len(polls), 150)
        self.assertLess(max(b-a for a,b in zip(sent, sent[1:])), .55)
        self.assertLess(sent[-1] - start, 5.034)

    def test_first_post_fence_idr_is_not_immediately_replaced(self):
        # Advance the producer clock deterministically without sleeping.
        self.g.reset_geometry = self.reset_geometry
        now = time.monotonic()
        emitted = []

        @contextmanager
        def encoder(*args):
            def read(force):
                nonlocal now
                if len(emitted) == 1:
                    self.assertTrue(force)
                    now += .10  # a fence delayed the IDR by three intervals
                read.ticks = time.monotonic_ns() // 100
                return b'frame', 1
            read.fence = lambda ticks: True
            yield read, (0, 0, 400, 300)

        def wait(predicate, delay):
            nonlocal now
            if not predicate():
                now += delay

        def send(row, data, stamp):
            emitted.append(now)
            if len(emitted) == 1:
                self.a.block(focus=True)
                self.a.publish(self.a.protection.version, self.active['hwnd'], True)
            elif len(emitted) == 3:
                self.peer.close()

        clock = SimpleNamespace(monotonic=lambda: now, time=time.time)
        with patch.object(rtc, 'time', clock), patch.object(rtc, 'encoder', encoder), \
                patch.object(self.a.gate, 'wait_for', wait), patch.object(self.peer, 'send', send):
            self.peer.video()
        self.assertEqual(len(emitted), 3)
        self.assertAlmostEqual(emitted[2] - emitted[1], 1/30)

    def test_same_protection_reset_drops_old_queued_au(self):
        proof = self.a.protection
        reset = self.a.media_reset
        self.peer.queue.put((b'old', (proof, reset)))
        self.a.media_reset += 1
        self.peer.queue.put((b'new', (proof, self.a.media_reset)))
        self.peer.queue.put((b'control', None))
        self.peer.drop_stale(proof)
        self.assertEqual([row[0] for row in self.peer.queue.queue], [b'new', b'control'])
        self.assertTrue(self.peer.key.is_set())

    def test_ordinary_focus_reuses_rtc_encoder_and_purges_old_queue(self):
        self.start()
        initial = self.a.protection.version
        old_stamp = self.a.protection
        for index in range(3):
            before = len(self.frames())
            self.active['hwnd'] = 1001 + index
            self.a.block(focus=True)
            secret = self.source.produce(secret=True)
            # A stale queued frame from the previous proof must be discarded.
            self.peer.queue.put((b'stale-frame', old_stamp))
            time.sleep(.06)
            self.active['hwnd'] = 1101 + index
            self.a.publish(self.a.protection.version, self.active['hwnd'], True)
            wait_for(lambda: any(stamp == self.a.protection
                                 for _, stamp, _ in self.frames()), 3,
                     'no RTC frame for new protection')
            rows = self.frames()
            fresh = [(m, data) for m, stamp, data in rows
                     if stamp == self.a.protection]
            self.assertTrue(fresh)
            first_meta, first_au = fresh[0]
            self.assertNotEqual(first_meta['encodeUs'], secret['marker'])
            self.assertIn(bytes.fromhex('2588'), first_au,
                          'first resumed RTC frame was not a keyframe')
            self.assertFalse(any(m.get('encodeUs') == secret['marker']
                                 for m, _, _ in rows))
            self.assertNotIn(b'stale-frame', [item[0] for item in
                             self.peer.queue.queue])
            self.assertGreater(self.a.protection.version, initial)
            old_stamp = self.a.protection
        self.assertEqual(self.encoder.opens, 1,
                         'ordinary focus rebuilt RTC capture/encoder')

    def test_a_sensitive_a_rebuilds_rtc_and_never_queues_secret(self):
        self.start()
        active = self.active
        active['hwnd'] = 1201
        self.a.block(focus=True)
        secret = self.source.produce(secret=True)
        self.a.publish(self.a.protection.version, 1202, False)
        self.assertEqual(self.a.state, State.PROTECTED_PAUSE)
        wait_for(lambda: all(ctx['closed'] for ctx in self.encoder.contexts), 2,
                 'RTC encoder did not close for sensitive boundary')
        self.assertFalse(any(m.get('encodeUs') == secret['marker']
                             for m, _, _ in self.frames()))
        active['hwnd'] = 1203
        self.a.publish(self.a.protection.version, 1203, True)
        wait_for(lambda: any(stamp == self.a.protection
                             for _, stamp, _ in self.frames()), 3,
                 'no RTC frame after manual resume')
        rows = self.frames()
        fresh = [(m, data) for m, stamp, data in rows
                 if stamp == self.a.protection]
        self.assertTrue(fresh)
        self.assertIn(bytes.fromhex('2588'), fresh[0][1])
        self.assertFalse(any(m.get('encodeUs') == secret['marker']
                             for m, _, _ in rows))
        self.assertGreaterEqual(self.encoder.opens, 2)


if __name__ == '__main__':
    unittest.main(verbosity=2)
