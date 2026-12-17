"""A batch is validated on the owning control thread immediately before dispatch."""
import ctypes as c
from ctypes import wintypes as w
import time
from .remote_observer import MARK
from .remote_control import Drag, cleanup_pending

BUTTONS = {'left':(1,2), 'right':(2,8), 'middle':(4,32)}
CHORDS = {'Enter':[13],'Esc':[27],'Tab':[9],'Backspace':[8],'Delete':[46],
          'Home':[36],'End':[35],'PageUp':[33],'PageDown':[34],'ArrowLeft':[37],
          'ArrowUp':[38],'ArrowRight':[39],'ArrowDown':[40],'Alt+Tab':[18,9],
          **{'Ctrl+'+k:[17,ord(k)] for k in 'CVZYASX'}}
POINTER = ('move','tap','wheel','mouse_down','middle_click','double_click','triple_click','xbutton')
import win32gui
from .remote_windows import u, require, physical_pixels, Display, safe_desktop_target, fresh_frame


class GUI(c.Structure):
    _fields_ = [('size',w.DWORD),('flags',w.DWORD)] + [(k,w.HWND) for k in
        ('active','focus','capture','menu','move','caret')] + [('rect',w.RECT)]


class Mouse(c.Structure):
    _fields_ = [('x',w.LONG),('y',w.LONG),('data',w.DWORD),('flags',w.DWORD),
                ('time',w.DWORD),('extra',c.c_size_t)]


class Key(c.Structure):
    _fields_ = [('vk',w.WORD),('scan',w.WORD),('flags',w.DWORD),('time',w.DWORD),('extra',c.c_size_t)]


class Data(c.Union):
    _fields_ = [('mouse',Mouse),('key',Key)]


class Input(c.Structure):
    _fields_ = [('kind',w.DWORD),('data',Data)]


def absolute(x,y,desktop):
    a,b,width,height = desktop
    require(a<=x<a+width and b<=y<b+height)
    return int((x-a+.5)*65536/width), int((y-b+.5)*65536/height)


def hit(hwnd,point,client,foreground=None):
    x,y,width,height = client
    require(x<=point[0]<x+width and y<=point[1]<y+height)
    p = w.POINT(*point)
    require(u.MonitorFromPoint(p,0))
    leaf = u.WindowFromPoint(p)
    target = u.GetAncestor(w.HWND(leaf),2)
    if isinstance(hwnd,Display):
        require(target)
        if target != foreground:
            safe_desktop_target(target)
    else:
        require(target==hwnd or (target and win32gui.GetClassName(target)=='#32768'
                                 and u.GetAncestor(w.HWND(target),3)==hwnd))
    return leaf,target


@physical_pixels
def check(grant):
    require(not cleanup_pending())
    grant.check()
    hwnd,tid = grant.item[:2]
    require(u.AreDpiAwarenessContextsEqual(w.HANDLE(u.GetThreadDpiAwarenessContext()),w.HANDLE(-4)))
    if not isinstance(hwnd,Display):
        require(win32gui.GetForegroundWindow()==hwnd)
        info = GUI(c.sizeof(GUI))
        require(u.GetGUIThreadInfo(tid,c.byref(info)) and not info.flags & 2)
        for target in (info.active,info.focus,info.capture):
            if target:
                require(u.GetAncestor(w.HWND(target),2)==hwnd or
                        (info.flags & 28 and u.GetAncestor(w.HWND(target),3)==hwnd))
    drag = grant.authority.drag
    owned = BUTTONS[drag.button][0] if drag else None
    require(not any(u.GetAsyncKeyState(k)&0x8000 for k in (1,2,4,5,6,16,17,18,91,92,67,8,9,13,27)
                    if k != owned))


def send(events):
    for event in events:
        (event.data.key if event.kind else event.data.mouse).extra = MARK
    return u.SendInput(len(events),(Input*len(events))(*events),c.sizeof(Input))


def dispatch(events, inject=send):
    n = inject(events)
    if n==len(events):
        return
    held = []
    for event in events[:n]:
        if event.kind:
            key = event.data.key
            if key.flags&2:
                held.pop()
            else:
                held.append(Input(1,Data(key=Key(key.vk,key.scan,key.flags|2))))
        elif event.data.mouse.flags in (2,8,32,128):
            held.append(Input(0,Data(mouse=Mouse(0,0,event.data.mouse.data,event.data.mouse.flags*2))))
        elif event.data.mouse.flags in (4,16,64,256):
            held.pop()
    if held:
        inject(held[::-1])
    raise PermissionError


def valid_text(text):
    return isinstance(text,str) and 0<len(text)<=256 and all(ch.isprintable() or ch=='\u200d' for ch in text)


def keys(msg):
    if msg['type']=='text':
        text = msg['value']
        require(valid_text(text))
        raw = text.encode('utf-16-le')
        return [Input(1,Data(key=Key(0,unit,flag))) for unit in memoryview(raw).cast('H') for flag in (4,6)]
    k = msg['value']
    codes = CHORDS[k]
    return [Input(1,Data(key=Key(v,0,flag | int(33<=v<=46)))) for flag,group in ((0,codes),(2,codes[::-1])) for v in group]


@physical_pixels
def execute(grant,msg):
    now = time.monotonic()
    guard = grant.authority
    stamp = guard.generation, guard.protection
    require(msg.get('generation',stamp[0]) == stamp[0] and
            msg.get('protection',stamp[1].version) == stamp[1].version)
    require(grant.lease and msg['leaseId']==grant.lease and msg['epoch']==grant.epoch
            and msg['windowId']==grant.wid and msg['seq']==grant.seq+1
            and fresh_frame(grant,msg,stamp[1],now) and now-grant.used<60)
    hwnd, client = grant.item[0], grant.bounds[0]
    pos = win32gui.GetCursorPos()
    pointer = None
    kind = msg['type']
    token = msg.get('gestureId')
    drag = guard.drag
    if kind=='mouse_down' or drag or 'gestureId' in msg:
        require(isinstance(token,str) and 0<len(token)<=64 and
                type(msg.get('protection')) is int and
                type(msg.get('mask_rev',0)) is int and msg.get('mask_rev',stamp[1].version)==stamp[1].version)
        if kind=='mouse_down':
            require(msg['button'] in BUTTONS and 'x' in msg and 'y' in msg)
            if drag:
                require((drag.token,drag.button)==(token,msg['button']))
                grant.seq += 1
                return True
            require(token not in guard.gestures and len(guard.gestures)<65536)
        else:
            require(kind=='move' and drag and drag.token==token)
    if kind in ('key','text'):
        events = keys(msg)
        check(grant)
    else:
        require(kind in POINTER)
        events = []
        if 'x' in msg or 'y' in msg:
            pos = point(msg['x'],msg['y'],client)
            events.append(move_to(pos))
        elif kind=='move':
            dx,dy = msg['dx'],msg['dy']
            require(type(dx)==type(dy)==int)
            x,y,width,height = client
            pos = (max(x,min(x+width-1,pos[0]+dx)), max(y,min(y+height-1,pos[1]+dy)))
            events.append(move_to(pos))
        if kind=='tap':
            events.extend(Input(0,Data(mouse=Mouse(0,0,0,f))) for f in {'left':(2,4),'right':(8,16)}[msg['value']])
        elif kind=='mouse_down':
            events.append(mouse(BUTTONS[msg['button']][1]))
        elif kind in ('middle_click','double_click','triple_click'):
            flag,count = {'middle_click':(32,1),'double_click':(2,2),'triple_click':(2,3)}[kind]
            events.extend(mouse(f) for f in (flag,2*flag)*count)
        elif kind=='xbutton':
            data = {'back':1,'forward':2}[msg['value']]
            events.extend(mouse(f,data) for f in (128,256))
        elif kind=='wheel':
            value = msg['value']
            require(type(value) is int and 1<=abs(value)<=4)
            flag = {'vertical':0x800,'horizontal':0x1000}[msg.get('axis','vertical')]
            events.append(mouse(flag,120*value))
        check(grant)
        try:
            target = hit(hwnd,pos,client,stamp[1].foreground)
            pointer = pos,client,target
        except PermissionError:
            # Occlusion is transient. Drop this event, never inject through
            # another window, and keep the next sequence number usable.
            grant.seq += 1
            return False
    sent = inject(grant,events,stamp,msg=msg,pointer=pointer)
    grant.seq += 1
    if sent:
        grant.used = now
    return sent


def mouse(flag,data=0):
    return Input(0,Data(mouse=Mouse(0,0,data,flag)))


def inject(grant,events,stamp,*,msg=None,pointer=None):
    guard = grant.authority
    grant.check()
    with guard.gate:
        require(not cleanup_pending())
        require(stamp == (guard.generation,guard.protection) and guard.protection.safe)
        hwnd = grant.item[0]
        if pointer:
            pos,client,target = pointer
            try:
                require(hit(hwnd,pos,client,stamp[1].foreground)==target)
            except PermissionError:
                return False
            if msg and msg['type']!='move' and 'x' not in msg:
                require(win32gui.GetCursorPos()==pos)
        # Only the zero-distance activation move may precede foreground ownership.
        if msg or pointer:
            expected = stamp[1].foreground if isinstance(hwnd,Display) else hwnd
            require(expected and win32gui.GetForegroundWindow()==expected)
        if msg:
            now = time.monotonic()
            require(grant.lease and msg['leaseId']==grant.lease and msg['epoch']==grant.epoch
                    and fresh_frame(grant,msg,stamp[1],now) and now-grant.used<60)
        kind = msg and msg['type']
        if kind=='wheel':
            require(guard.wheel_at is None or now-guard.wheel_at>=.016)
            guard.wheel_at = now
        if kind=='mouse_down':
            require(not guard.drag and msg['gestureId'] not in guard.gestures)
            button = msg['button']
            up = mouse(BUTTONS[button][1]*2)
            drag = Drag(msg['gestureId'],button,lambda: dispatch([up]),guard.clock(),msg['seq'])
        elif guard.drag or (msg and 'gestureId' in msg):
            require(kind=='move' and guard.drag and guard.drag.token==msg.get('gestureId'))
        dispatch(events)
        if kind=='mouse_down':
            guard.drag = drag
            guard.gestures.add(drag.token)
        elif guard.drag:
            guard.drag.touched = guard.clock()
        return True


def point(x,y,rect):
    require(all(type(v) in (int,float) and 0<=v<=1 for v in (x,y)))
    left,top,width,height = rect
    return left+min(width-1,int(x*width)),top+min(height-1,int(y*height))


def move_to(pos):
    ax,ay = absolute(*pos,[u.GetSystemMetrics(i) for i in range(76,80)])
    return Input(0,Data(mouse=Mouse(ax,ay,0,0xc001)))


@physical_pixels
def acquire(grant,stamp=None):
    grant.check()
    guard = grant.authority
    stamp = stamp or (guard.generation, guard.protection)
    target = grant.item[0]
    if not isinstance(target,Display) and win32gui.GetForegroundWindow()!=target:
        require(not getattr(grant,'follow',None) or not grant.follow.started)
        # Windows restricts activation to the most recent input recipient.
        # The authorized selection is a zero-distance move, never a click.
        inject(grant,[Input(0,Data(mouse=Mouse(0,0,0,1)))],stamp)
        require(u.SetForegroundWindow(w.HWND(target)))
        for _ in range(20):
            if win32gui.GetForegroundWindow()==target:
                break
            time.sleep(.01)
    check(grant)
    client = grant.bounds[0]
    x,y,width,height = client
    pos = win32gui.GetCursorPos()
    try:
        hit(target,pos,client,stamp[1].foreground)
    except PermissionError:
        # A partially covered or off-screen window may have its center
        # outside the visible region. Only move to a verified client pixel.
        for a,b in ((.5,.5),(.25,.25),(.75,.25),(.25,.75),(.75,.75)):
            pos = point(a,b,client)
            try:
                touched = hit(target,pos,client,stamp[1].foreground)
            except PermissionError:
                continue
            check(grant)
            require(inject(grant,[move_to(pos)],stamp,pointer=(pos,client,touched)))
            return
        raise
