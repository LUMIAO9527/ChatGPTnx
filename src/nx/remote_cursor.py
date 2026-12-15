"""Optional cursor receipts on the ordered, authenticated relay control channel."""
import time

from . import remote_input as inputs
from .remote_control import State
from .remote_picker import fields
from .remote_windows import Display, physical_pixels, require, fresh_frame

PROTOCOL = 'cursor-v1'


def negotiate(g, ws, hello):
    s = ws.session
    slot = s.get('slot')
    control = s.get('channels', {}).get('/v2/control')
    if (hello.get('cursor') == PROTOCOL and g.overlay and s.get('mode') == 'relay'
            and slot is not None and getattr(ws, 'slot', None) is slot
            and getattr(control, 'slot', None) is slot):
        return control


def receipt(g, ws, msg, reply):
    # Called under Remote.lock, AFTER command has completed on the same
    # ordered socket. No RTC move can borrow this reliable sequence.
    if not g or getattr(g, 'cursor_channel', None) is not ws or g.peer is not None:
        return
    try:
        initial = reply['type'] == 'acquired'
        if not initial and (reply['type'] != 'ack' or msg['type'] not in ('move','tap','wheel')):
            return
        s, a = ws.session, g.authority
        require(s is g.session and s['write'] and s['mode']=='relay' and not s.get('windowsStopped')
                and g.control and g.overlay and g.stream and g.stream.session is s
                and s['channels']['/v2/frames'] is g.stream and s['channels']['/v2/control'] is ws
                and ws.slot is not None and ws.slot is s['slot'] is g.stream.slot
                and ws.current() and g.stream.current())
        lease, generation, protection = g.lease, a.generation, a.protection
        require(lease and protection.safe and a.state == State.CONTROLLING
                and msg['windowId']==g.wid and msg['epoch']==g.epoch
                and (not g.follow or g.follow.matches(msg)))
        if initial:
            require(g.seq==0 and reply['leaseId']==lease and reply['generation']==generation
                    and reply['protection']==protection.version)
        else:
            require(g.seq==reply['seq']==msg['seq'] and msg['leaseId']==lease
                    and msg['generation']==generation and msg['protection']==protection.version)
        now = time.monotonic()
        require(now < g.deadline and fresh_frame(g,msg,protection,now))
        x, y = sample(g, msg, initial, (lease,generation,protection))
        with a.gate:
            require((lease,generation,protection)==(g.lease,a.generation,a.protection)
                    and a.state==State.CONTROLLING and time.monotonic()<g.deadline)
            reply['cursor'] = dict(protocol=PROTOCOL,x=x,y=y,seq=g.seq,leaseId=lease,
                                   windowId=g.wid,epoch=g.epoch,generation=generation,
                                   protection=protection.version,**fields(g))
    except Exception:
        # An uncertain sample must neither leak coordinates nor change the ACK.
        return


@physical_pixels
def sample(g, msg, initial, stamp):
    a = g.authority
    target, client = g.item[0], g.bounds[0]
    foreground = stamp[2].foreground if isinstance(target,Display) else target
    pos = inputs.win32gui.GetCursorPos()
    # SendInput can return before the cursor moves. Never label a preceding
    # position with a newer command number. No extrapolation or edge clamping.
    if not initial:
        require(pos == inputs.point(msg['x'],msg['y'],client))
    hit = inputs.hit(target,pos,client,foreground)
    require(hit[1]==foreground)
    inputs.check(g)
    with a.gate:
        require(stamp==(g.lease,a.generation,a.protection) and a.state==State.CONTROLLING
                and inputs.win32gui.GetForegroundWindow()==foreground
                and inputs.hit(target,pos,client,foreground)==hit
                and inputs.win32gui.GetCursorPos()==pos)
        left,top,w,h = client
        return (pos[0]-left+.5)/w, (pos[1]-top+.5)/h
