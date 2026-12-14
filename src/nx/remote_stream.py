"""Control and frames use distinct WS threads. No input replay or frame queue."""
import io
import json
import struct
import time
from . import remote_input as inputs
from .remote_capture import capture
from .remote_auth import token
from .remote_windows import require, geometry, catalogue, Grant, unlocked, Display


def packet(image, header, edge):
    # Leave room for the authentication tag. Never queue a second frame.
    for size, quality in ((edge,75), (min(edge,960),60), (720,48), (480,40)):
        image.thumbnail((size,size))
        out = io.BytesIO()
        image.save(out,'JPEG',quality=quality)
        meta = json.dumps(dict(header,version=2,encoded=image.size)).encode()
        data = struct.pack('!I',len(meta))+meta+out.getvalue()
        if len(data)+16 <= 256*1024:
            return data
    raise ValueError('frame budget')


def window_rows(choices):
    """Phone-facing rows: friendly app name plus a stable suffix, never a path."""
    rows = []
    number = 0
    for key,item in choices.items():
        name = item[-2]
        if not isinstance(item[0],Display):
            number += 1
            name += ' · '+str(number)
        rows.append(dict(id=key,label=name,control=True))
    return rows


class Streams:
    def live(self, session):
        self.auth.expire()
        require(any(s is session for s in self.auth.sessions.values()))

    def stop_window(self):
        grant,self.grant = self.grant,None
        if grant:
            grant.close()

    def monitor(self):
        g = self.grant
        if g:
            try:
                self.live(g.session)
                require(not self.changes and time.monotonic()<g.deadline)
                g.refresh()
                if g.lease:
                    require(time.monotonic()-g.used<60)
                    inputs.check(g)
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
                    g = self.grant
                    if g and g.session is session and (channel=='/v2/control' or g.stream is ws):
                        self.stop_window()

    def control(self, ws):
        s = ws.session
        last = None
        refresh = scan = 0
        with self.lock:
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
                state = dict(type='list', windows=rows, autoEnter=s['autoEnter'],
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
                ws.send(json.dumps(dict(state,status=status)))
                last = key
            msg = json.loads(ws.recv(timeout=6))
            with self.lock:
                self.live(s)
                require(s['channels'].get('/v2/control') is ws)
                try:
                    answer = self.command(s,msg)
                except Exception:
                    if self.grant and self.grant.session is s:
                        self.stop_window()
                    answer = dict(type='revoked')
            ws.send(json.dumps(answer))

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
        s['choices'], s['windowsNote'] = choices, note
        return choices

    def command(self,s,msg):
        kind = msg['type']
        if kind=='hideWindows':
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
        if kind in ('release','leave'):
            g.lease = None
            if kind=='leave':
                # Detach before the client closes this channel. Unexpected
                # disconnects still invalidate the entire grant in stream().
                if s.get('channels',{}).get('/v2/frames') is g.stream:
                    s.get('channels',{}).pop('/v2/frames',None)
                g.stream = None
                g.frames.clear()
                self.stop_window()
            return dict(type='released',left=kind=='leave')
        require(not self.changes and time.monotonic()<g.deadline and g.control and g.stream)
        if kind=='acquire':
            require(not g.lease and g.frames and msg['windowId']==g.wid)
            try:
                inputs.acquire(g)
            except Exception:
                return dict(type='focus')
            g.lease,g.seq,g.used = token(),0,time.monotonic()
            return dict(type='acquired',leaseId=g.lease,windowId=g.wid,epoch=g.epoch)
        if inputs.execute(g,msg) is False:
            return dict(type='obscured',seq=g.seq)
        s['seen'] = time.time()
        return dict(type='ack',seq=g.seq)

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
            g.refresh()
            g.stream = ws
            g.epoch = token()
        start = time.monotonic()
        edge, counter = 960,0
        target = g.item[0]
        screen = isinstance(target,Display)
        cached = None
        with capture(self.paths.resources,target.handle if screen else target,monitor=screen) as latest:
            while True:
                with self.lock:
                    if self.grant is not g or g.stream is not ws:
                        return
                    self.live(ws.session)
                    g.refresh()
                frame = latest()
                if frame:
                    image,ticks = frame
                    size = image.size
                elif cached and cached[0]==g.epoch and time.monotonic()-start>=.75:
                    # WGC produces no new surface on a static desktop. Keep
                    # the ACK and input freshness clocks live at low rate.
                    _,image,ticks,size = cached
                else:
                    require(time.monotonic()-start<3)
                    time.sleep(.015)
                    continue
                with self.lock:
                    require(self.grant is g and g.stream is ws)
                    try:
                        bounds = geometry(g.item[0],size)
                    except PermissionError:
                        # A queued frame may still have the pre-resize dimensions.
                        require(time.monotonic()-start<3)
                        continue
                    if g.bounds and (g.size != size or g.bounds != bounds):
                        g.reset_geometry()
                    g.bounds,g.size = bounds,size
                    epoch = g.epoch
                cached = epoch,image,ticks,size
                counter += 1
                data = packet(image,dict(epoch=epoch,frameId=counter,size=size,
                                        client=bounds[1],timestamp=ticks),edge)
                with self.lock:
                    require(self.grant is g and g.stream is ws and not self.changes)
                    self.live(ws.session)
                    g.refresh()
                    if epoch != g.epoch:
                        require(time.monotonic()-start<3)
                        continue
                    start = time.monotonic()
                    ws.session["seen"] = time.time()
                    g.frames[counter] = start
                    g.frames.pop(counter-12,None)
                ws.send(data)
                require(json.loads(ws.recv(timeout=6+len(data)/131072))=={'ack':counter})
                elapsed = time.monotonic()-start
                edge = 720 if elapsed>.5 else 960 if elapsed>.15 or len(data)>200000 else (1280 if counter>45 else 960)
                time.sleep(max(0,(.125 if elapsed>.15 else .065)-elapsed))
