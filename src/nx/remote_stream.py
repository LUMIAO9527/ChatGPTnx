"""Distinct control and frames WS threads. JPEG stop-and-wait, bounded H.264 ACKs."""
import io
from collections import deque
from queue import Empty
import threading
from contextlib import ExitStack
from .remote_control import State
from .remote_routes import session_fields
from .remote_observer import observe
import json
import struct
import time
from . import remote_input as inputs, remote_rtc as rtc
from .remote_capture import capture, supports_overlay
from . import remote_media, remote_wss_video, remote_picker, remote_cursor
from .remote_auth import token
from .remote_windows import require, geometry, catalogue, window_icon, Grant, unlocked, Display, FRAME_BINDING, record_frame, fresh_frame


def packet(image, header, edge, *, with_status=False):
    # Leave room for the authentication tag. Never queue a second frame.
    image = image.copy()
    for size, quality in ((edge,75), (min(edge,960),60), (720,48), (480,40)):
        image.thumbnail((size,size))
        out = io.BytesIO()
        image.save(out,'JPEG',quality=quality)
        meta = json.dumps(dict(header,version=2,encoded=image.size)).encode()
        data = struct.pack('!I',len(meta))+meta+out.getvalue()
        if len(data)+16 <= 256*1024:
            return (data,size==edge and quality==75) if with_status else data
    raise ValueError('frame budget')


def jpeg_ack(ws, g, binding, number, timeout, retired):
    """Only an outstanding ACK from a retired binding can be skipped, once."""
    deadline = time.monotonic()+timeout
    while True:
        remaining = deadline-time.monotonic()
        if remaining<=0:
            raise TimeoutError
        try:
            raw = ws.recv(timeout=min(.1,remaining) if getattr(g,'follow',None) else remaining)
        except (TimeoutError,Empty):
            if not getattr(g,'follow',None):
                raise
            if binding != (g.item,g.epoch,g.authority.protection):
                retired.append(number)
                return False
            continue
        msg = json.loads(raw)
        require(isinstance(msg,dict) and set(msg)=={'ack'} and type(msg['ack']) is int)
        if msg['ack']==number:
            return True
        require(msg['ack'] in retired)
        retired.remove(msg['ack'])


def window_rows(choices):
    """Phone-facing rows: friendly app name plus a stable suffix, never a path."""
    rows = []
    number = 0
    for key,item in choices.items():
        name = item[-2]
        if not isinstance(item[0],Display):
            number += 1
            name += ' · '+str(number)
        display = isinstance(item[0],Display)
        rows.append(dict(id=key,label=name,control=True,kind='display' if display else 'window',
                         primary=display and item[0].primary))
    return rows


def encode_control(message,active=None):
    """Fit optional class icons after status, labels and the relay AES-GCM tag."""
    raw = json.dumps(message)
    limit = 32768 - 16  # ensure_ascii=True makes characters equal to wire bytes
    if len(raw)<=limit or message.get('type')!='list':
        return raw
    rows = [dict(row) for row in message['windows']]
    size = len(raw)
    for row in reversed(rows):
        if 'iconPng' in row:
            icon = row.pop('iconPng')
            size -= len(json.dumps({'iconPng':icon}))  # braces replaced by comma and space
            if size<=limit:
                break
    if size<=limit:
        return json.dumps(dict(message,windows=rows))

    # A list can overflow even without icons. Keep complete records, including
    # the live window (its omission tells the client to leave the stream).
    envelope = dict(message,windows=[],truncated=True)
    if active:
        rows.sort(key=lambda row: row.get('id')!=active)
    budget = limit-len(json.dumps(envelope))
    if budget < (len(json.dumps(rows[0])) if rows else 0):
        # Never advertise a partial account for switching.
        status = dict(message.get('status',{}),accounts=[],usage=None,nextId=None)
        envelope['status'] = status
        budget = limit-len(json.dumps(envelope))
    for row in rows:
        cost = len(json.dumps(row)) + (2 if envelope['windows'] else 0)
        if cost<=budget:
            envelope['windows'].append(row)
            budget -= cost
    if budget<0:
        # Malformed/oversized mandatory status: clear stale choices, fail closed.
        note = 'stopped' if message.get('stopped') else 'error'
        return json.dumps(dict(type='list',windows=[],note=note,stopped=True))
    return json.dumps(envelope)


class Streams:
    def live(self, session):
        self.auth.expire()
        require(any(s is session for s in self.auth.sessions.values()))
        if self.grant and self.grant.session is session:
            require(session.get('write') is True)

    def stop_window(self):
        grant,self.grant = self.grant,None
        if grant:
            grant.authority.terminate()
            if grant.peer:
                grant.peer.close()
                grant.peer = None
            grant.close()

    def monitor(self):
        g = self.grant
        if g:
            try:
                self.live(g.session)
                require(not self.changes and time.monotonic()<g.deadline)
                g.refresh()
                require(g.authority.state != State.TERMINATED)
                if isinstance(g.item[0],Display):
                    g.authority.watchdog()
                else:
                    g.authority.drag_watchdog()
                if g.lease:
                    require(time.monotonic()-g.used<60)
                    if not isinstance(g.item[0],Display):
                        try:
                            inputs.check(g)
                        except (PermissionError,inputs.win32gui.error):
                            if not getattr(g,'follow',None):
                                raise
                            g.refresh()
                            if g.lease:
                                raise
            except Exception:
                self.stop_window()

    def stream(self, ws):
        session = ws.session
        channel = ws.request.path
        try:
            hello = json.loads(ws.recv(timeout=4))
            with self.lock:
                self.live(session)
                require(getattr(ws,'current',lambda:True)())
                require(hello['csrf']==session['csrf'] and channel not in session['channels'])
                session['channels'][channel] = ws
            if channel=='/v2/control':
                self.control(ws)
            else:
                self.frames(ws,hello)
        except Exception:
            pass
        finally:
            with self.lock:
                if session['channels'].get(channel) is ws:
                    del session['channels'][channel]
                    if channel=='/v2/control':
                        session.pop('notify',None)
                    g = self.grant
                    if g and g.session is session and (channel=='/v2/control' or g.stream is ws):
                        self.stop_window()

    def control(self, ws):
        s = ws.session
        # Relay encryption increments a per-channel nonce on every send.
        writer = threading.Lock()
        def send(message,active=None):
            with writer:
                ws.send(encode_control(message,active))

        last = None
        refresh = scan = 0
        with self.lock:
            s['notify'] = send
            s.pop('icons',None)
            s.pop('choices',None)
            s.pop('windowsNote',None)
        while True:
            with self.lock:
                self.live(s)
                require(s['channels'].get('/v2/control') is ws)
                g = self.grant
                shared = g and g.session is s
                choices = s.get('choices',{})
                # Enumeration is cheap enough for a phone list but not free:
                # refresh it while the list is open and never mid-stream.
                if 'choices' in s and not (shared and g.stream) and time.monotonic() >= scan:
                    choices = self.window_choices(s)
                    scan = time.monotonic()+3
                rows = window_rows(choices)
                for row in rows:
                    if icon := s.get('icons',{}).get(row['id']):
                        row['iconPng'] = icon
                state = dict(type='list', **session_fields(s.get('mode')), windows=rows, autoEnter=s['autoEnter'],
                             supported=self.supported, controlled=bool(shared and g.lease),
                             stopped=bool(s.get('windowsStopped')),
                             note='' if rows else s.get('windowsNote') or 'unknown')
                if s.pop('refresh',False):
                    last = None
            if time.monotonic() >= refresh:
                status = self.bridge.status()
                refresh = time.monotonic()+1
            key = (state,status['revision'])
            if key!=last:
                send(dict(state,status=status),g.wid if shared else None)
                last = key
            try:
                msg = json.loads(ws.recv(timeout=6))
            except (ValueError,TypeError):
                send(dict(type='rejected'))
                continue
            with self.lock:
                self.live(s)
                require(s['channels'].get('/v2/control') is ws)
                try:
                    answer = self.command(s,msg)
                    remote_cursor.receipt(self.grant,ws,msg,answer)
                except Exception:
                    if self.grant and self.grant.session is s:
                        self.stop_window()
                    answer = dict(type='revoked')
            send(answer)

    def notify_control(self,g):
        a = g.authority
        while True:
            a.changed.clear()
            with self.lock:
                if self.grant is not g:
                    return
                try:
                    self.live(g.session)
                    require(not self.changes and time.monotonic()<g.deadline)
                    if getattr(g,'follow',None):
                        g.refresh()
                    else:
                        g.check_identity()
                    with a.gate:
                        g.sync_pause()
                        require(a.state != State.TERMINATED)
                        a.ready()
                        status = a.status()
                    push = g.session['notify']
                    message = dict(type='authority',windowId=g.wid,epoch=g.epoch,**remote_picker.fields(g),**status)
                except Exception:
                    self.stop_window()
                    return
            try:
                push(message)
            except Exception:
                with self.lock:
                    if self.grant is g:
                        self.stop_window()
                return
            # A deferred mouse UP completes independently of this thread.
            retry = status['masked'] and getattr(g,'follow',None) or (
                status['state'] == State.LOCAL_BUSY and not status['held'] and not status['masked'])
            a.changed.wait(.055 if retry else None)

    def window_choices(self,s):
        """Refresh the phone's window list. Never raise: the phone must see why.

        Every gate is reported as a short code so an empty list is explainable
        instead of an unexplained "no windows".
        """
        choices, note = {}, ''
        try:
            if not self.supported:
                note = 'console_only'
            elif not s.get('write'):
                note = 'readonly'
            elif self.changes:
                note = 'busy'
            elif s.get('windowsStopped'):
                note = 'stopped'
            else:
                unlocked()
                choices = catalogue(s.get('choices',{}))
                note = '' if choices else 'empty'
        except PermissionError:
            choices, note = {}, 'locked'
        except Exception:
            choices, note = {}, 'error'
        # Bound the encrypted list size and never retain withdrawn targets.
        icons, budget = {}, 32768
        for key,item in choices.items():
            if not isinstance(item[0],Display) and budget>=3200:
                icon = s.get('icons',{}).get(key) or window_icon(item)
                if icon and len(icon)<=3200:
                    icons[key] = icon
                    budget -= len(icon)
        s['icons'] = icons
        s['choices'], s['windowsNote'] = choices, note
        return choices

    def command(self,s,msg,peer=None):
        if not isinstance(msg,dict) or not isinstance(msg.get('type'),str):
            return dict(type='rejected')
        kind = msg['type']
        if kind=='hideWindows':
            s.pop('icons',None)
            s.pop('choices',None)
            s.pop('windowsNote',None)
            return dict(type='pong')
        if kind=='windows':
            self.window_choices(s)
            s['refresh'] = True
            return dict(type='pong')
        if kind=='ping':
            return dict(type='pong')
        g = self.grant
        if kind=='leave' and (not g or g.session is not s):
            return dict(type='released',left=True)
        if not g or g.session is not s:
            return dict(type='busy')
        # Cleanup cannot depend on a current frame, focus or transport.
        if kind=='mouse_up':
            a = g.authority
            token = msg.get('gestureId')
            with a.gate:
                if (not g.lease or msg.get('leaseId')!=g.lease or not token or
                        token != (a.drag.token if a.drag else a.last_up)):
                    return dict(type='rejected',error='gesture',seq=g.seq)
                if not a.end_drag():
                    return dict(type='rejected',error='cleanup_pending',seq=g.seq)
                if type(msg.get('seq')) is int and msg['seq']==g.seq+1:
                    g.seq += 1
                return dict(type='ack',gestureId=token,seq=g.seq,generation=a.generation,leaseId=g.lease)
        follow = getattr(g,'follow',None)
        if kind in ('release','leave'):
            if kind=='release':
                if (follow and not follow.matches(msg) or 'epoch' in msg and msg['epoch']!=g.epoch
                        or 'windowId' in msg and msg['windowId']!=g.wid):
                    return dict(type='rejected')
                if not g.authority.release(cancel=True, lease=msg.get('leaseId'), bound=bool(follow)):
                    return dict(type='rejected')
            else:
                g.authority.release()
            if kind=='leave':
                # Detach before the client closes this channel. Unexpected
                # disconnects still invalidate the entire grant in stream().
                if s.get('channels',{}).get('/v2/frames') is g.stream:
                    s.get('channels',{}).pop('/v2/frames',None)
                g.stream = None
                g.frames.clear()
                self.stop_window()
            return dict(type='released',left=kind=='leave')
        if kind=='rtc-v1':
            if g.peer:
                try:
                    g.peer.signal(msg)
                    return dict(type='pong')
                except (ValueError,KeyError,TypeError,PermissionError):
                    pass
            return dict(type='rejected')
        if g.peer and g.peer.active and g.peer is not peer:
            return dict(type='rejected')
        a = g.authority
        automatic = msg.get('automatic') is True
        def reject(reason):
            return dict(type='rejected',windowId=g.wid,epoch=g.epoch,
                        error=reason,seq=getattr(g,'seq',0),requestGeneration=msg.get('generation'),
                        **remote_picker.fields(g),**a.status())

        require(not self.changes and time.monotonic()<g.deadline and g.control and g.stream
                and not s.get('windowsStopped') and a.state != State.TERMINATED)
        if follow:
            g.refresh()
            if (not follow.matches(msg) or not a.protection.safe or msg.get('epoch')!=g.epoch
                    or msg.get('generation')!=a.generation or msg.get('protection')!=a.protection.version):
                return reject('stale')
        else:
            g.check_identity()
        g.sync_pause()
        screen = isinstance(g.item[0],Display)
        if kind in ('acquire','resume'):
            resume = kind=='resume'
            with a.gate:
                a.ready()
                generation, protection = a.generation, a.protection
                if (not fresh_frame(g,msg,protection,time.monotonic(),claim=True)
                        or (follow and not follow.shown(msg)) or msg.get('epoch') != g.epoch
                        or msg.get('windowId',g.wid if resume else None) != g.wid
                        or (resume or a.confirm or 'generation' in msg) and msg.get('generation') != generation
                        or a.state != (State.LOCAL_READY if resume else State.VIEWING)):
                    return reject('unavailable')
            try:
                if automatic:
                    # Never activate a window or reposition a physical cursor
                    # during a retry or after desktop focus returns.
                    require(not resume or a.auto_resume and not a.confirm)
                    require(not a.confirm or not resume and (follow or g.frame_binding))
                    inputs.check(g)
                else:
                    inputs.acquire(g,(generation,protection))
            except Exception:
                if automatic or screen or resume or follow:
                    return reject('focus')
                return dict(type='focus',windowId=g.wid,epoch=msg['epoch'],generation=generation)
            lease = a.issue(generation,protection,resume,automatic=automatic)
            if not lease:
                return reject('changed')
            with a.gate:
                if not a.lease or lease != a.lease.id:
                    return reject('changed')
                g.seq,g.used = 0,time.monotonic()
                if follow:
                    follow.started = True
                return dict(type='acquired',leaseId=lease,windowId=g.wid,epoch=g.epoch,inputAck='lease-v1',
                            **remote_picker.fields(g),**a.status())
        if kind=='mouse_down':
            with a.gate:
                drag = a.drag
                if (drag and msg.get('seq')==drag.seq and msg.get('gestureId')==drag.token
                        and msg.get('button')==drag.button and msg.get('leaseId')==g.lease
                        and msg.get('epoch')==g.epoch and msg.get('windowId')==g.wid
                        and msg.get('protection')==a.protection.version
                        and msg.get('mask_rev',a.protection.version)==a.protection.version
                        and fresh_frame(g,msg,a.protection,time.monotonic())):
                    return dict(type='ack',gestureId=drag.token,seq=drag.seq,generation=a.generation,leaseId=g.lease)
        if (not g.lease or msg.get('leaseId') != g.lease or msg.get('epoch') != g.epoch
                or msg.get('windowId') != g.wid or type(msg.get('seq')) != int
                or msg['seq'] != g.seq+1):
            return reject('stale')
        require(time.monotonic()-g.used<60)
        if kind=='text' and not inputs.valid_text(msg.get('value')):
            g.seq = msg['seq']
            return reject('invalid_text')
        receipt = (dict(windowId=g.wid,epoch=g.epoch,leaseId=g.lease,generation=a.generation,
                        **follow.fields()) if follow else dict(generation=a.generation,leaseId=g.lease))
        try:
            if kind=='mouse_down':
                receipt['gestureId'] = msg.get('gestureId')
            trigger = follow.before(msg) if follow else None
            if inputs.execute(g,msg) is False:
                return dict(type='obscured',seq=g.seq,**receipt)
            if follow:
                follow.after(trigger)
        except (KeyError,TypeError,ValueError,OverflowError,PermissionError,OSError,inputs.win32gui.error) as error:
            if follow:
                g.refresh()
                if follow.waiting or not follow.matches(msg):
                    return reject('changed')
            if kind=='move' and a.drag and a.drag.token==msg.get('gestureId'):
                a.end_drag()
            elif not screen and a.state == State.CONTROLLING and not (
                    a.drag or 'gestureId' in msg or
                    (kind=='key' and isinstance(error,(KeyError,TypeError))) or
                    kind in ('wheel','mouse_down','middle_click',
                                                            'double_click','triple_click','xbutton')):
                raise
            g.check_identity()
            g.seq = msg['seq']
            return reject('denied')
        s['seen'] = time.time()
        return dict(type='ack',seq=g.seq,**receipt)

    def frames(self,ws,hello):
        with self.lock:
            g = self.grant
            if not g:
                s, wid = ws.session, hello['windowId']
                self.live(s)
                require(self.supported and s['write'] and not self.changes and not s.get('windowsStopped')
                        and '/v2/control' in s['channels'] and s['channels'].get('/v2/frames') is ws)
                unlocked()
                g = Grant(s['device'],wid,s['choices'][wid],True,float('inf'))
                g.session, g.stream = s, ws
                self.grant = g
            require(g.session is ws.session and hello['windowId']==g.wid
                    and '/v2/control' in ws.session['channels'] and (not g.stream or g.stream is ws))
            if (hello.get('follow')==remote_picker.PROTOCOL and not isinstance(g.item[0],Display)
                    and not getattr(g,'follow',None)):
                channel = hello.get('followId')
                require(isinstance(channel,str) and len(channel)==32 and all(c in '0123456789abcdef' for c in channel))
                g.follow = remote_picker.Follow(g,channel)
            g.refresh()
            g.stream = ws
            g.frame_binding = hello.get('frameBinding')==FRAME_BINDING and not getattr(g,'follow',None)
            g.epoch = token()
        start = time.monotonic()
        edge, counter = 960,0
        retired = deque(maxlen=4)
        screen = isinstance(g.item[0],Display)
        cached = None
        a = g.authority
        observe(a,screen)
        threading.Thread(target=self.notify_control,args=(g,),daemon=True,name='nx-notify').start()
        source = None
        reusable = False
        capture_version = None
        capture_floor = None
        fresh_wait = None
        video = remote_wss_video.offered(ws,hello)
        # A negotiated encrypted relay stream can start after the JPEG ACK.
        # Choose once so a codec failure falls straight back to JPEG.
        attempt = not video and hello.get('rtc')=='rtc-v1'
        # Both ends must agree before removing the OS pointer from any transport.
        g.overlay = hello.get('pointer')=='overlay-v1' and supports_overlay(self.paths.resources)
        g.cursor_channel = remote_cursor.negotiate(g,ws,hello)
        with ExitStack() as stack:
            while True:
                peer = g.peer
                if isinstance(peer,rtc.Peer) and (peer.dead.is_set() or peer.connected.is_set()):
                    stack.close()
                    rtc.transition(self,g)
                    source = cached = None
                    reusable, capture_version, capture_floor, fresh_wait = False, None, None, None
                    start = time.monotonic()
                    continue
                with self.lock:
                    if self.grant is not g or g.stream is not ws:
                        return
                    self.live(ws.session)
                    g.refresh()
                    require(a.state != State.TERMINATED)
                    g.sync_pause()
                    with a.gate:
                        protection = a.protection
                        media_reset = a.media_reset
                        floor_ns = a.frame_floor_ns
                    item,epoch = g.item,g.epoch
                    target = item[0]
                    require(isinstance(target,Display)==screen)
                if not protection.safe:
                    key = (item,epoch,media_reset) if screen else None
                    keep = screen and reusable and source == key
                    if not keep:
                        stack.close()
                        source = cached = None
                        reusable, capture_version, capture_floor, fresh_wait = False, None, None, None
                    start = time.monotonic()
                    with a.gate:
                        a.gate.wait_for(lambda:a.protection.safe or a.media_reset!=media_reset
                                        or a.state==State.TERMINATED,.5)
                    continue
                try:
                    # A dialog may disappear during either open or read.
                    key = (item,epoch,media_reset) if screen else (item,epoch,media_reset,protection.version)
                    if source != key or (screen and not reusable and capture_version != protection.version):
                        stack.close()
                        cached = None
                        latest = stack.enter_context(capture(self.paths.resources,
                            target.handle if screen else target,monitor=screen,overlay=g.overlay))
                        source = key
                        reusable = screen and callable(getattr(latest,'fence',None))
                        capture_version = protection.version
                        capture_floor = None
                        fresh_wait = None
                        start = time.monotonic()
                    elif reusable and capture_version != protection.version:
                        # Ordinary focus proof boundary: keep WGC open, fence
                        # the pool, and require a frame captured after safe.
                        cached = None
                        if not remote_media.set_fence(latest,floor_ns):
                            stack.close()
                            source = cached = None
                            reusable, capture_version, capture_floor, fresh_wait = False, None, None, None
                            start = time.monotonic()
                            continue
                        capture_version = protection.version
                        capture_floor = floor_ns
                        fresh_wait = time.monotonic()
                        start = time.monotonic()
                    frame = latest()
                except OSError:
                    if not getattr(g,'follow',None):
                        raise
                    with self.lock:
                        require(self.grant is g and g.stream is ws)
                        g.refresh()
                        if (item,epoch,protection)==(g.item,g.epoch,a.protection):
                            raise
                    continue
                if frame:
                    image,ticks = frame
                    size = image.size
                    if capture_floor is not None and (
                            not remote_media.frame_is_fresh(ticks,capture_floor)
                            or not remote_media.clock_plausible(ticks)):
                        frame = None
                    elif fresh_wait is not None:
                        fresh_wait = None
                if not frame and cached and cached[0]==epoch and time.monotonic()-start>=.75:
                    # WGC produces no new surface on a static desktop. Keep
                    # the ACK and input freshness clocks live at low rate.
                    _,image,ticks,size = cached
                elif not frame:
                    if fresh_wait is not None and time.monotonic()-fresh_wait>=.4:
                        # No post-boundary frame arrived (static display or
                        # incompatible clock); rebuild rather than reuse an
                        # unproven old texture.
                        stack.close()
                        source = cached = None
                        reusable, capture_version, capture_floor, fresh_wait = False, None, None, None
                        start = time.monotonic()
                        continue
                    require(time.monotonic()-start<3)
                    time.sleep(.015)
                    continue
                with self.lock:
                    require(self.grant is g and g.stream is ws)
                    if (item,epoch,protection) != (g.item,g.epoch,a.protection) or media_reset != a.media_reset:
                        continue
                    try:
                        bounds = geometry(target,size)
                    except PermissionError:
                        # A queued frame may still have the pre-resize dimensions.
                        require(time.monotonic()-start<3)
                        continue
                    if g.bounds and (g.size != size or g.bounds != bounds):
                        g.reset_geometry()
                        continue
                    g.bounds,g.size = bounds,size
                    counter += 1
                    extra = remote_picker.frame_fields(g,counter)
                data = packet(image,dict(epoch=epoch,frameId=counter,size=size,overlay=g.overlay,
                                        client=bounds[1],timestamp=ticks,protection=protection.version,
                                        confirm=a.confirm,**extra),edge)
                with self.lock:
                    require(self.grant is g and g.stream is ws and not self.changes)
                    self.live(ws.session)
                    g.refresh()
                    if (protection != a.protection or media_reset != a.media_reset
                            or a.state == State.TERMINATED or g.pause != a.pause):
                        continue
                    if screen and not g.current_focus(protection):
                        a.block(focus=True)
                        continue
                    if item != g.item or epoch != g.epoch:
                        require(time.monotonic()-start<3)
                        continue
                    start = time.monotonic()
                    ws.session["seen"] = time.time()
                    if not record_frame(g,counter,start,protection,12):
                        continue
                    cached = epoch,image,ticks,size
                    # Revalidate immediately before network I/O as well.
                    if ((item,epoch,protection) != (g.item,g.epoch,a.protection)
                            or media_reset != a.media_reset or g.pause != a.pause
                            or a.state == State.TERMINATED):
                        continue
                    if screen and not g.current_focus(protection):
                        a.block(focus=True)
                        continue
                ws.send(data)
                if not jpeg_ack(ws,g,(item,epoch,protection),counter,6+len(data)/131072,retired):
                    continue
                if attempt:
                    attempt = False
                    with self.lock:
                        if self.grant is g and epoch==g.epoch:
                            rtc.upgrade(self,g,True)
                if video and g.peer is None and self.grant is g and g.stream is ws:
                    stack.close()
                    source = cached = None
                    reusable, capture_version, capture_floor, fresh_wait = False, None, None, None
                    counter, video = remote_wss_video.Video(self,g,ws,counter).run()
                    start = time.monotonic()
                    continue
                elapsed = time.monotonic()-start
                edge = 720 if elapsed>.5 else 960 if elapsed>.15 or len(data)>200000 else (1280 if counter>45 else 960)
                time.sleep(max(0,(.125 if elapsed>.15 else .065)-elapsed))
