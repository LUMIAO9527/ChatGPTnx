"""One optional peer per grant. The JPEG thread owns all media transitions."""
import json
import os
import queue
import secrets
import struct
import subprocess
import threading
import time

import win32api
import win32job

from .remote_control import State
from . import remote_media
from .remote_picker import frame_fields
from .remote_h264 import encoder, NO_SURFACE
from .remote_windows import Display, require, geometry, record_frame

LOW = (1056,704)
HIGH = (1280,854)
REUSE_GRACE = .40


def worker(target):
    threading.Thread(target=target,daemon=True,name='nx-rtc').start()


def record(row, au=None):
    raw = json.dumps(row,separators=(',',':')).encode()
    require(0<len(raw)<=65536)
    data = struct.pack('!I',len(raw))+raw
    if au is not None:
        require(0<len(au)<=2<<20)
        data += struct.pack('!I',len(au))+au
    return data


def launch(exe):
    job = win32job.CreateJobObject(None,'')
    kind = win32job.JobObjectExtendedLimitInformation
    info = win32job.QueryInformationJobObject(job,kind)
    info['BasicLimitInformation']['LimitFlags'] |= win32job.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    win32job.SetInformationJobObject(job,kind,info)
    # Before assignment the helper can only wait on stdin. No offer, ICE
    # secret or media is written until the job is armed.
    proc = subprocess.Popen([str(exe.resolve())],stdin=subprocess.PIPE,stdout=subprocess.PIPE,
                            stderr=subprocess.DEVNULL,creationflags=subprocess.CREATE_NO_WINDOW)
    try:
        win32job.AssignProcessToJobObject(job,int(proc._handle))
    except Exception:
        proc.kill()
        proc.wait()
        raise
    return job,proc


class Peer:
    def __init__(self,owner,g):
        self.owner,self.g = owner,g
        self.id = secrets.token_urlsafe(18)
        self.binding = dict(type='rtc-v1',peer=self.id,windowId=g.wid,
                            epoch=g.epoch,generation=g.authority.generation)
        self.dead = threading.Event()
        self.connected = threading.Event()
        self.key = threading.Event()
        self.queue = queue.Queue(8)
        self.active = False
        self.channels = set()
        self.started = time.monotonic()
        self.parts = []
        self.seq = self.move = 0
        self.offered = False
        self.size = LOW
        self.mode = g.session["mode"]
        self.address = ""
        self.ice = []
        self.slot = g.session.get('slot')
        self.exe = owner.paths.resources/'nx-webrtc.exe'

    def notify(self,op,**fields):
        if not self.dead.is_set():
            self.g.session['notify'](dict(self.binding,op=op,**fields))

    def close(self):
        self.dead.set()

    def send(self,row,au=None,stamp=None):
        try:
            self.queue.put_nowait((record(row,au),stamp))
        except queue.Full:
            self.close()

    def drop_stale(self, protection):
        """Atomically discard queued video frames from an older proof."""
        with self.queue.mutex:
            keep = [item for item in self.queue.queue
                    if item[1] is None or item[1] == (protection,self.g.authority.media_reset)]
            dropped = len(self.queue.queue) - len(keep)
            if dropped:
                self.queue.queue.clear()
                self.queue.queue.extend(keep)
                self.key.set()

    def run(self):
        try:
            control = self.g.session['channels']['/v2/control']
            servers = json.loads(os.getenv('NX_ICE_SERVERS','[]'))
            require(isinstance(servers,list))
            phone = []
            if self.mode=='relay':
                require(self.slot is not None)
                self.ice,phone = control.link.turn(self.slot)
                self.ice = servers+self.ice
                phone = servers+phone
                require(self.ice and phone)
            elif self.mode=='wifi':
                self.address = str(self.owner.routes['wifi'].interface[0].ip)
                if self.address=='127.0.0.1':
                    self.mode = 'loopback'
            else:
                return
            if self.dead.is_set():
                return
            job,proc = launch(self.exe)
            try:
                worker(lambda:self.read(proc))
                self.notify('ready',ice=phone,relay=self.mode=='relay')
                while not self.dead.is_set():
                    if not self.active and time.monotonic()-self.started>12:
                        break
                    try:
                        data,stamp = self.queue.get(timeout=.1)
                    except queue.Empty:
                        continue
                    a = self.g.authority
                    with a.gate:
                        stale = stamp and (stamp != (a.protection,a.media_reset) or not a.protection.safe)
                    if stale:
                        self.key.set()
                        continue
                    proc.stdin.write(data)
                    proc.stdin.flush()
            finally:
                job.Close()
                proc.wait(timeout=2)
                proc.stdin.close()
                proc.stdout.close()
        except Exception:
            pass
        finally:
            self.close()

    def signal(self,msg):
        require(self.g.session.get('slot') is self.slot and not self.dead.is_set()
                and all(msg.get(k)==v for k,v in self.binding.items())
                and msg.get('serial')==self.seq+1)
        self.seq += 1
        op = msg['op']
        if op in ('end','restart'):
            self.restart = op=='restart'
            self.close()
        elif op=='offer':
            require(not self.offered and time.monotonic()-self.started<12
                    and len(self.parts)<10 and isinstance(msg['part'],str) and len(msg['part'])<=5000)
            self.parts.append(msg['part'])
            if msg.get('last'):
                self.offered = True
                self.size = HIGH if msg.get('high') else LOW
                self.send(dict(op='offer',mode=self.mode,address=self.address,sdp=''.join(self.parts),ice=self.ice,high=self.size==HIGH))
                self.parts.clear()
        elif op=='trickle':
            require(self.offered and isinstance(msg['candidate'],dict))
            self.send(dict(op='trickle',candidate=msg['candidate']))
        else:
            raise ValueError

    def read(self,proc):
        try:
            while not self.dead.is_set():
                row = json.loads(proc.stdout.readline(65536))
                op = row['op']
                if op=='answer':
                    self.notify('answer',sdp=row['sdp'])
                elif op=='trickle':
                    self.notify('trickle',candidate=row['candidate'])
                elif op=='open':
                    self.channels.add(row['channel'])
                    if self.channels=={'ctl','move'}:
                        self.connected.set()
                elif op=='idr':
                    self.key.set()
                elif op=='input':
                    self.input(row['channel'],row['data'])
                else:
                    break
        except Exception:
            pass
        finally:
            self.close()

    def input(self,channel,msg):
        r,g = self.owner,self.g
        if not isinstance(msg,dict) or msg.get('type') not in ('move','tap','wheel','text','key','resume','acquire',
                'mouse_down','mouse_up','double_click','triple_click','middle_click','xbutton'):
            return
        with r.lock:
            if r.grant is not g or g.peer is not self or not self.active or self.dead.is_set():
                return
            try:
                r.live(g.session)
                if channel=='move':
                    # Unordered moves carry absolute coordinates. They never
                    # consume the reliable sequence, even if a datagram is lost.
                    if (msg['type']!='move' or type(msg.get('moveId'))!=int or
                            msg['moveId']<=self.move or msg.get('leaseId')!=g.lease or not g.lease
                            or 'x' not in msg or 'y' not in msg):
                        return
                    self.move = msg['moveId']
                    msg['seq'] = g.seq+1
                elif channel!='ctl' or msg['type']=='move':
                    return
                elif type(msg.get('moveId'))==int and g.lease and msg.get('leaseId')==g.lease:
                    self.move = max(self.move,msg['moveId'])
                saved = getattr(g,'seq',0)
                answer = r.command(g.session,msg,peer=self)
                if channel=='move':
                    g.seq = saved
                else:
                    if answer['type']=='acquired':
                        self.move = 0
                    self.send(dict(op='reply',data=answer))
            except Exception:
                r.stop_window()

    def video(self):
        r,g = self.owner,self.g
        a = g.authority
        target = g.item[0]
        screen = isinstance(target,Display)
        count = 0
        with r.lock:
            require(r.grant is g and g.bounds and g.frames and g.epoch==self.binding['epoch'])
            size,bounds = g.size,g.bounds
            g.reset_geometry()
            g.size,g.bounds = size,bounds
            epoch = g.epoch
            self.active = True
        overlay = getattr(g,'overlay',False)
        while not self.dead.is_set():
            with r.lock:
                if r.grant is not g or g.epoch != epoch or g.item[0] != target:
                    return
                with a.gate:
                    gate = a.protection
                    media_reset = a.media_reset
            if not gate.safe:
                self.dead.wait(.03)
                continue
            with encoder(r.paths.resources,target.handle if screen else target,screen,self.size,overlay) as (read,rect):
                idle_aware = screen and getattr(read, 'wss_idle', False)
                last_ticks = last_sent = last_input = None
                changed_at = time.monotonic()
                fence = getattr(read,'fence',None)
                fence_active = False
                frame_version = gate.version
                frame_protection = gate
                frame_floor = 0
                fresh_deadline = None
                drop_stale = getattr(self,'drop_stale',None)
                if callable(drop_stale):
                    drop_stale(gate)
                next_frame = start = time.monotonic()
                while not self.dead.is_set():
                    with r.lock:
                        if r.grant is not g or g.epoch != epoch or g.item[0] != target or not g.bounds:
                            return
                        with a.gate:
                            cur = a.protection
                            reset = a.media_reset
                            floor = a.frame_floor_ns
                            state = a.state
                    require(state != State.TERMINATED)
                    if reset != media_reset:
                        # Hard boundary: exit and reopen capture/encoder.
                        break
                    if not cur.safe or cur.version != frame_version:
                        self.key.set()
                        if callable(drop_stale):
                            drop_stale(cur)
                        next_frame = time.monotonic()
                        if not cur.safe:
                            with a.gate:
                                a.gate.wait_for(lambda: a.protection != cur or a.media_reset != media_reset, .03)
                            continue
                        if not remote_media.set_fence(read, floor):
                            break  # old DLL or fence failure -> safe rebuild
                        frame_version = cur.version
                        frame_protection = cur
                        verified_ticks = None
                        frame_floor = floor
                        fence_active = True
                        fresh_deadline = time.monotonic() + REUSE_GRACE
                        start = next_frame = time.monotonic()
                        continue
                    # A focus event should interrupt cadence sleep immediately.
                    delay = next_frame - time.monotonic()
                    if delay > 0:
                        with a.gate:
                            a.gate.wait_for(lambda: a.protection != cur or a.media_reset != media_reset, delay)
                    if self.dead.is_set():
                        return
                    with r.lock:
                        if r.grant is not g or g.epoch != epoch or g.item[0] != target or not g.bounds:
                            return
                        with a.gate:
                            cur = a.protection
                            reset = a.media_reset
                    if reset != media_reset:
                        break
                    if (not cur.safe or cur.version != frame_version
                            or cur != frame_protection):
                        self.key.set()
                        continue
                    force = self.key.is_set()
                    self.key.clear()
                    if fence_active and fresh_deadline is not None:
                        force = True
                    started = time.monotonic()
                    # Keep full cadence during motion and the first half second
                    # of a still. The native poll still picks up every new surface.
                    used = getattr(g, 'used', None)
                    idle = (idle_aware and not force and last_ticks and last_sent is not None
                            and started - changed_at >= .5 and started - last_sent < .5
                            and used == last_input)
                    frame = read(force, repeat=False) if idle else read(force)
                    if frame is NO_SURFACE:
                        require(idle)
                        next_frame = max(next_frame + 1/30, time.monotonic())
                        continue
                    if not frame:
                        if fresh_deadline is not None and time.monotonic()>=fresh_deadline:
                            break  # no post-boundary frame -> rebuild
                        require(time.monotonic()-start<2)
                        remote_media.retry_empty(started, time)
                        continue
                    data,us = frame
                    if fence_active:
                        ticks = getattr(read,'ticks',None)
                        if not remote_media.valid_texture(ticks, frame_floor, verified_ticks):
                            break  # reopen on a timestamp fault
                        verified_ticks = ticks
                    # Resume cadence from the first valid surface. Catching up
                    # immediately can displace the IDR before its first paint.
                    now = time.monotonic()
                    next_frame = now + 1/30 if fresh_deadline is not None else max(next_frame+1/30,now)
                    with r.lock:
                        require(r.grant is g and not r.changes and time.monotonic()<g.deadline
                                and a.state!=State.TERMINATED)
                        r.live(g.session)
                        if getattr(g,'follow',None):
                            g.refresh()
                            if g.epoch!=epoch or g.item[0]!=target:
                                return
                        else:
                            g.check_identity()
                        with a.gate:
                            cur = a.protection
                            reset = a.media_reset
                        if reset != media_reset:
                            break
                        if not cur.safe or cur != frame_protection:
                            self.key.set()
                            continue
                        if screen and not g.current_focus(cur):
                            a.block(focus=True)
                            self.key.set()
                            continue
                        require(geometry(target,size)==bounds)
                        g.sync_pause()
                        g.bounds,g.size = bounds,size
                        count += 1
                        g.session['seen'] = time.time()
                        if not record_frame(g,count,time.monotonic(),frame_protection,60):
                            continue
                        meta = dict(epoch=g.epoch,frameId=count,size=size,client=bounds[1],
                                    mediaReset=media_reset,encoded=self.size,contentRect=rect,encodeUs=us,overlay=overlay,
                                    protection=frame_protection.version,confirm=a.confirm,
                                    **frame_fields(g,count))
                    # Revalidate immediately before enqueueing the frame.
                    with r.lock:
                        if r.grant is not g or g.epoch != epoch or g.item[0] != target:
                            return
                        with a.gate:
                            cur = a.protection
                            reset = a.media_reset
                        if reset != media_reset:
                            break
                        if not cur.safe or cur != frame_protection:
                            self.key.set()
                            continue
                        if screen and not g.current_focus(cur):
                            a.block(focus=True)
                            self.key.set()
                            continue
                    self.send(dict(op='frame',data=meta),data,(frame_protection,media_reset))
                    last_sent, last_input = time.monotonic(), used
                    ticks = getattr(read, 'ticks', None)
                    if ticks != last_ticks or fresh_deadline is not None:
                        last_ticks, changed_at = ticks, last_sent
                    fresh_deadline = None


def upgrade(owner,g,requested):
    if not requested or g.session.get("mode") not in ("relay","wifi") or not (owner.paths.resources/'nx-webrtc.exe').is_file():
        return
    g.peer = Peer(owner,g)
    worker(g.peer.run)


def transition(owner,g):
    peer = g.peer
    if not peer or not (peer.connected.is_set() or peer.dead.is_set()):
        return False
    try:
        if not peer.dead.is_set():
            peer.video()
    except Exception:
        pass
    finally:
        peer.close()
    with owner.lock:
        if owner.grant is not g:
            return True
        g.peer = None
        if peer.active:
            g.reset_geometry()
    g.session['notify'](dict(peer.binding,op='end'))
    if getattr(peer,'restart',False):
        upgrade(owner,g,True)
    return True
