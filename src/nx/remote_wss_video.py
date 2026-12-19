"""Optional Annex B on the existing authenticated, encrypted frames channel."""
from collections import deque
from contextlib import ExitStack
import json
import os
import struct
import time

from .remote_control import State
from . import remote_media
from .remote_picker import frame_fields
from .remote_h264 import encoder, START, NO_SURFACE
from .remote_windows import Display, require, record_frame

FORMAT = 'avc1.42401F'
PROTOCOL = 'annexb-v1'
SIZE = (1056, 704)
# Reserve headroom for control on a 1.5 Mbit/s route. Include the AEAD tag.
RATE = 175000
FPS = 18
WINDOW = 3
# Keep displayed frame proofs fresh (<2 s) even when WGC stops producing.
HEARTBEAT = .70
REUSE_GRACE = .40


def offered(ws, hello):
    s = ws.session
    return (os.getenv('NX_WSS_H264', '1') == '1' and s.get('mode') == 'relay'
            and s.get('slot') is not None and getattr(ws, 'slot', None) is s['slot']
            and hello.get('video') == PROTOCOL and hello.get('codec') == FORMAT)


def access_unit(data):
    """normalize() prefixes SPS/PPS. WebCodecs expects AUD first, if present."""
    nals = data.split(START)
    require(not nals.pop(0) and nals and all(nals))
    kinds = [n[0] & 31 for n in nals]
    key = 5 in kinds
    require(key or 1 in kinds)
    if key:
        require(7 in kinds and 8 in kinds)
        require(nals[kinds.index(7)][1:4] == bytes.fromhex(FORMAT[5:]))
    if 9 in kinds:
        require(kinds.count(9) == 1)
        nals.insert(0,nals.pop(kinds.index(9)))
        data = START + START.join(nals)
    return key, data


class Video:
    """One writer/reader. No encoded queue, at most three unpainted messages."""
    def __init__(self, owner, grant, ws, counter):
        self.owner, self.g, self.ws = owner, grant, ws
        self.counter = counter
        self.pending = deque()
        self.force = True
        self.last_key = counter
        self.failed = False

    def receive(self, wait=None):
        number, sent = self.pending[0]
        try:
            raw = self.ws.recv(timeout=wait if wait is not None else max(.01,3+sent-time.monotonic()))
        except TimeoutError:
            if wait is None:
                raise
            return False
        reply = json.loads(raw)
        require(isinstance(reply,dict) and type(reply.get('ack')) is int and reply['ack']==number)
        self.pending.popleft()
        action = reply.get('video')
        require(action in (None,'idr','jpeg'))
        if action == 'jpeg' or time.monotonic()-sent > 1.5:
            self.failed = True
        elif action == 'idr' and number >= self.last_key:
            self.force = True
        return True

    def run(self):
        self.stream()
        # Drain sent frames only on a normal media transition. Invalid ACKs,
        # authentication errors and socket failures must close the stream.
        while self.pending and self.owner.grant is self.g and self.g.stream is self.ws:
            self.receive()
        return self.counter, not self.failed

    def stream(self):
        r, g, ws = self.owner, self.g, self.ws
        a = g.authority
        with r.lock, a.gate:
            target = g.item[0]
            screen = isinstance(target, Display)
            gate, epoch = a.protection, g.epoch
            media_reset = a.media_reset
        overlay = getattr(g,'overlay',False)
        if not gate.safe or not g.bounds:
            return
        next_frame = paid = start = time.monotonic()
        with ExitStack() as stack:
            try:
                read, rect = stack.enter_context(encoder(
                    r.paths.resources, target.handle if screen else target, screen, SIZE, overlay))
            except Exception:
                self.failed = True
                return
            idle_aware = getattr(read,'wss_idle',False) is True
            fence = getattr(read,'fence',None)
            fence_active = False
            frame_version = gate.version
            frame_protection = gate
            frame_floor = 0
            fresh_deadline = None
            boundary_since = None
            sent_input = None
            while not self.failed:
                with r.lock:
                    if r.grant is not g or g.stream is not ws:
                        return
                    with a.gate:
                        cur = a.protection
                        reset = a.media_reset
                        floor = a.frame_floor_ns
                        state = a.state
                if reset != media_reset or state == State.TERMINATED:
                    return
                if g.epoch != epoch or target != g.item[0] or not g.bounds:
                    return
                if not cur.safe or cur.version != frame_version:
                    # Protection boundary: stop encoding and drain pending old
                    # messages while the phone resets its decoder.
                    self.force = True
                    if boundary_since is None:
                        boundary_since = time.monotonic()
                    if self.pending:
                        if time.monotonic() - boundary_since > 3:
                            raise TimeoutError
                        self.receive(wait=.02)
                        continue
                    if not cur.safe:
                        next_frame = time.monotonic()
                        time.sleep(.005)
                        continue
                    if not remote_media.set_fence(read, floor):
                        return  # old DLL or rejected fence -> safe rebuild
                    frame_version = cur.version
                    frame_protection = cur
                    verified_ticks = None
                    frame_floor = floor
                    fence_active = True
                    fresh_deadline = time.monotonic() + REUSE_GRACE
                    boundary_since = None
                    sent_input = None
                    start = next_frame = paid = time.monotonic()
                    continue
                if len(self.pending) >= WINDOW:
                    self.receive()
                    continue
                delay = next_frame-time.monotonic()
                if self.pending and delay>0 and self.receive(delay):
                    continue
                delay = max(0, next_frame-time.monotonic())
                if screen and delay:
                    # Never use the previous screen's cadence as a barrier
                    # to inspecting an authority change.
                    with a.gate:
                        a.gate.wait_for(lambda: a.protection != cur or a.media_reset != media_reset, delay)
                else:
                    time.sleep(delay)
                with r.lock:
                    if r.grant is not g or g.stream is not ws:
                        return
                    with a.gate:
                        cur = a.protection
                        reset = a.media_reset
                    if (reset != media_reset or not cur.safe or cur != frame_protection
                            or g.epoch != epoch or target != g.item[0]):
                        continue
                if r.grant is not g or g.stream is not ws:
                    return
                captured = time.monotonic()
                try:
                    used = getattr(g,'used',None)
                    repeat = self.force or captured-start>=HEARTBEAT or used!=sent_input
                    fresh = fence_active and fresh_deadline is not None
                    actual_repeat = repeat and not fresh
                    if idle_aware:
                        frame = read(self.force, repeat=actual_repeat)
                    else:
                        frame = read(self.force)
                    if frame is None:
                        if fresh and time.monotonic() >= fresh_deadline:
                            return  # no post-boundary frame; rebuild safely
                        require(time.monotonic()-start < 1)
                        remote_media.retry_empty(captured, time)
                        continue
                    if frame is NO_SURFACE:
                        require(idle_aware and not actual_repeat)
                    else:
                        data, us = frame
                        if fence_active:
                            ticks = getattr(read,'ticks',None)
                            if not remote_media.valid_texture(ticks, frame_floor, verified_ticks):
                                return  # reopen on a timestamp fault
                            verified_ticks = ticks
                        key, data = access_unit(data)
                        require(key or not self.force)
                except Exception:
                    self.failed = True
                    return
                with r.lock:
                    if r.grant is not g or g.stream is not ws:
                        return
                    r.live(ws.session)
                    require(not r.changes and time.monotonic()<g.deadline and a.state!=State.TERMINATED
                            and ws.session['slot'] is ws.slot and not ws.session.get('windowsStopped'))
                    g.refresh()
                    g.sync_pause()
                    with a.gate:
                        cur = a.protection
                        reset = a.media_reset
                    if (target != g.item[0] or reset != media_reset or g.epoch != epoch
                            or not g.bounds):
                        return
                    if not cur.safe or cur != frame_protection:
                        self.force = True
                        continue
                    if screen and not g.current_focus(cur):
                        a.block(focus=True)
                        continue
                    # Keep normal authorization, geometry and protection checks
                    # at poll cadence. Skips issue no proof and consume no ID.
                    if frame is NO_SURFACE:
                        next_frame = captured+1/FPS
                        continue
                    number = self.counter+1
                    meta = dict(version=2,video=PROTOCOL,codec=FORMAT,key=key,frameId=number,
                                epoch=epoch,protection=frame_protection.version,confirm=a.confirm,
                                size=g.size,client=g.bounds[1],encoded=SIZE,contentRect=rect,encodeUs=us,
                                overlay=overlay,**frame_fields(g,number))
                    header = json.dumps(meta,separators=(',',':')).encode()
                    packet = struct.pack('!I',len(header))+header+data
                    cost = len(packet)+16
                    if cost > 256*1024:
                        self.failed = True
                        return
                    start = time.monotonic()
                    if not record_frame(g,number,start,frame_protection,12):
                        return
                    ws.session['seen'] = time.time()
                with r.lock:
                    if r.grant is not g or g.stream is not ws:
                        return
                    with a.gate:
                        cur = a.protection
                        reset = a.media_reset
                    if (not cur.safe or cur != frame_protection or reset != media_reset
                            or epoch != g.epoch or target != g.item[0]
                            or a.state == State.TERMINATED or r.changes
                            or time.monotonic() >= g.deadline):
                        continue
                    if screen and not g.current_focus(cur):
                        a.block(focus=True)
                        continue
                ws.send(packet)
                self.pending.append((number,start))
                self.counter = number
                if key:
                    self.last_key = number
                sent_input = used  # sampled before encode, never swallow a concurrent action
                self.force = False
                fresh_deadline = None
                # Bound both cadence and bytes. Never catch up by bursting.
                paid = max(start-.20,paid) + cost/RATE
                next_frame = max(captured+1/FPS,paid)
