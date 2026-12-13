"""A batch is validated on the owning control thread immediately before dispatch."""
import ctypes as c
from ctypes import wintypes as w
import time
import win32api
import win32gui
from .remote_windows import u, require, physical_pixels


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


def hit(hwnd,point,client):
    x,y,width,height = client
    require(x<=point[0]<x+width and y<=point[1]<y+height)
    p = w.POINT(*point)
    require(u.MonitorFromPoint(p,0))
    require(u.GetAncestor(w.HWND(u.WindowFromPoint(p)),2)==hwnd)


def check(grant):
    grant.check()
    hwnd,tid = grant.item[:2]
    require(u.AreDpiAwarenessContextsEqual(w.HANDLE(u.GetThreadDpiAwarenessContext()),w.HANDLE(-4)))
    require(win32gui.GetForegroundWindow()==hwnd)
    info = GUI(c.sizeof(GUI))
    require(u.GetGUIThreadInfo(tid,c.byref(info)) and not info.flags & 30)
    for target in (info.active,info.focus,info.capture or hwnd):
        require(target and u.GetAncestor(w.HWND(target),2)==hwnd)
    require(not any(u.GetAsyncKeyState(k)&0x8000 for k in (1,2,4,16,17,18,91,92,67,8,9,13,27)))
    check_input_tick(grant)


def check_input_tick(grant):
    tick = win32api.GetLastInputInfo() & 0xffffffff
    if tick != grant.baseline:
        # Windows may publish our explicit INPUT.time after SendInput returns.
        pending = grant.pending_ticks
        require(tick in pending)
        del pending[:pending.index(tick)+1]
        grant.baseline = tick


def send(events):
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
        elif event.data.mouse.flags in (2,8):
            held.append(Input(0,Data(mouse=Mouse(0,0,0,event.data.mouse.flags*2))))
        elif event.data.mouse.flags in (4,16):
            held.pop()
    if held:
        inject(held[::-1])
    raise PermissionError


def keys(msg):
    if msg['type']=='text':
        text = msg['value']
        require(isinstance(text,str) and 0<len(text)<=256 and all(ch.isprintable() or ch=='\u200d' for ch in text))
        raw = text.encode('utf-16-le')
        return [Input(1,Data(key=Key(0,unit,flag))) for unit in memoryview(raw).cast('H') for flag in (4,6)]
    k = msg['value']
    codes = [17,67] if k=='Ctrl+C' else [{'Enter':13,'Esc':27,'Tab':9,'Backspace':8}[k]]
    return [Input(1,Data(key=Key(v,0,flag))) for flag,group in ((0,codes),(2,codes[::-1])) for v in group]


@physical_pixels
def execute(grant,msg):
    now = time.monotonic()
    require(grant.lease and msg['leaseId']==grant.lease and msg['epoch']==grant.epoch
            and msg['windowId']==grant.wid and msg['seq']==grant.seq+1
            and now-grant.frames[msg['frameId']]<2 and now-grant.used<60)
    hwnd, client = grant.item[0], grant.bounds[0]
    pos = win32gui.GetCursorPos()
    kind = msg['type']
    if kind=='move':
        dx,dy = msg['dx'],msg['dy']
        require(type(dx)==type(dy)==int)
        x,y,width,height = client
        pos = (max(x,min(x+width-1,pos[0]+dx)), max(y,min(y+height-1,pos[1]+dy)))
        ax,ay = absolute(*pos,[u.GetSystemMetrics(i) for i in range(76,80)])
        events = [Input(0,Data(mouse=Mouse(ax,ay,0,0xc001)))]
    elif kind=='tap':
        events = [Input(0,Data(mouse=Mouse(0,0,0,f))) for f in {'left':(2,4),'right':(8,16)}[msg['value']]]
    elif kind=='wheel':
        require(msg['value'] in (-1,1))
        events = [Input(0,Data(mouse=Mouse(0,0,120*msg['value'],0x800)))]
    else:
        require(kind in ('key','text'))
        events = keys(msg)
    check(grant)
    hit(hwnd,pos,client)
    if kind!='move':
        require(win32gui.GetCursorPos()==pos)
    tick = win32api.GetTickCount() & 0xffffffff or 1
    for event in events:
        (event.data.key if event.kind else event.data.mouse).time = tick
    dispatch(events)
    if tick != grant.baseline and tick not in grant.pending_ticks:
        grant.pending_ticks.append(tick)
    check_input_tick(grant)
    grant.seq += 1
    grant.used = now
    require(win32gui.GetForegroundWindow()==hwnd and win32gui.GetCursorPos()==pos)
