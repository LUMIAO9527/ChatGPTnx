"""Grant-local, opt-in native file picker following. Never enumerate a new share."""
import ctypes as c
from ctypes import wintypes as wt
from dataclasses import dataclass
from pathlib import Path
import secrets
import time
from uuid import UUID

from . import remote_windows as win
from .remote_control import State
from .remote_windows import require

PROTOCOL = 'picker-v1'
MAX_DEPTH = 3
GRACE = 2.0


def system_host(path):
    """Only Windows Resource Protection files at exact system paths, signed offline."""
    system = Path(win.win32api.GetSystemDirectory())
    require(path in {win.normalize(system.parent/'explorer.exe'), win.normalize(system/'PickerHost.exe')})
    require(c.windll.sfc.SfcIsFileProtected(None, wt.LPCWSTR(path)))

    class File(c.Structure):
        _fields_ = [('size',wt.DWORD),('path',wt.LPCWSTR),('file',wt.HANDLE),('subject',c.c_void_p)]

    class Trust(c.Structure):
        _fields_ = [('size',wt.DWORD),('policy',c.c_void_p),('sip',c.c_void_p),
                    ('ui',wt.DWORD),('revoke',wt.DWORD),('choice',wt.DWORD),('file',c.POINTER(File)),
                    ('action',wt.DWORD),('state',wt.HANDLE),('url',wt.LPCWSTR),
                    ('flags',wt.DWORD),('context',wt.DWORD),('signature',c.c_void_p)]

    file = File(c.sizeof(File),path)
    data = Trust(c.sizeof(Trust),None,None,2,0,1,c.pointer(file))
    data.flags = 0x1000  # WTD_CACHE_ONLY_URL_RETRIEVAL
    action = c.create_string_buffer(UUID('00aac56b-cd44-11d0-8cc2-00c04fc295ee').bytes_le)
    require(c.windll.wintrust.WinVerifyTrust(wt.HWND(-1),action,c.byref(data))==0)


def structure(hwnd):
    """Require the native shell file view, file-name edit and standard actions."""
    gui = win.gui
    roles = set()
    def visit(child,_):
        cls = gui.GetClassName(child)
        if cls in win.PASSWORD_STYLES:
            require(not win.sensitive(child))
        else:
            require(cls not in win.SENSITIVE_FOCUS)
        if not gui.IsWindowVisible(child):
            return True
        if cls=='SHELLDLL_DefView':
            roles.add('view')
        elif cls=='Button' and gui.GetDlgCtrlID(child) in (1,2):
            roles.add(gui.GetDlgCtrlID(child))
        elif cls=='Edit':
            part = child
            for _ in range(4):
                if not part or part==hwnd:
                    break
                if gui.GetDlgCtrlID(part) in (1148,1152):
                    roles.add('name')
                    break
                part = gui.GetParent(part)
        return True
    gui.EnumChildWindows(hwnd,visit,None)
    require(roles=={'view','name',1,2})


def focus(item):
    hwnd,tid = item[:2]
    info = win.GUI(c.sizeof(win.GUI))
    require(win.u.GetGUIThreadInfo(tid,c.byref(info)) and info.active==hwnd and info.focus)
    for child in (info.focus,info.capture):
        if child and child!=hwnd:
            require(win.gui.GetAncestor(child,2)==hwnd and not win.sensitive(child))
    return info.focus


def marked(entry):
    return win.u.GetPropW(wt.HWND(entry.item[0]),entry.marker)==1


def remove(entry):
    if marked(entry):
        win.u.RemovePropW(wt.HWND(entry.item[0]),entry.marker)


@dataclass(frozen=True)
class Entry:
    item: tuple
    marker: str
    view: str


def ident():
    return secrets.token_hex(16)


def fields(g):
    follow = getattr(g,'follow',None)
    return follow.fields() if isinstance(follow,Follow) else {}


def frame_fields(g,number):
    meta = fields(g)
    if getattr(g,'frame_binding',False):
        return dict(frameBinding=win.FRAME_BINDING)
    if meta:
        follow = g.follow
        if follow.waiting:
            return {}
        receipt = ident()
        generation = g.authority.generation
        follow.receipts[number] = (receipt,generation)
        while len(follow.receipts)>60:
            del follow.receipts[next(iter(follow.receipts))]
        meta.update(shown=receipt,generation=generation)
    return meta


class Follow:
    """All stack operations under Streams.lock. Observer only invalidates proofs."""
    def __init__(self,g,channel=None):
        self.g = g
        self.channel = channel or ident()
        self.stack = [Entry(g.item,g.marker,ident())]
        self.rev = 0
        self.started = self.waiting = False
        self.return_depth = None
        self.retiring = self.hidden = False
        self.armed = self.pending = self.vanished = None
        self.proof = self.request = self.candidate = None
        self.rotate()
        g.authority.follow = self

    def rotate(self):
        self.rev += 1
        self.target = ident()
        self.receipts = {}
        self.armed = None
        a = self.g.authority
        with a.gate:
            a.update(a.state)

    def fields(self):
        return dict(followId=self.channel,targetId=self.target,targetRev=self.rev,viewId=self.stack[-1].view,
                    depth=len(self.stack)-1)

    def matches(self,msg):
        return (msg.get('followId')==self.channel and msg.get('targetId')==self.target
                and msg.get('targetRev')==self.rev)

    def shown(self,msg):
        n = msg.get('frameId')
        return (type(n)==int and n in self.g.frames and n in self.receipts
                and time.monotonic()-self.g.frames[n]<2
                and (msg.get('shown'),self.g.authority.generation)==self.receipts[n])

    def before(self,msg):
        if not (msg['type']=='tap' and msg.get('value')=='left' or
                msg['type']=='key' and msg.get('value')=='Enter'):
            return None
        # Existing owned windows cannot become eligible merely by gaining focus.
        parent = self.g.item[0]
        existing = set()
        def add(hwnd,_):
            if win.u.GetWindow(wt.HWND(hwnd),4)==parent:
                existing.add(hwnd)
            return True
        win.gui.EnumWindows(add,None)
        return (time.monotonic()+GRACE,self.g.authority.generation,existing)

    def after(self,trigger):
        if trigger and self.g.lease and trigger[1]==self.g.authority.generation:
            self.armed = trigger

    def event(self,foreground):
        a = self.g.authority
        with a.gate:
            if self.started and (foreground or len(self.stack)>1 or self.waiting):
                self.proof = self.request = None
                a.block()

    def probe(self,hwnd):
        """Only use a UIA assertion for this foreground, focus and event version."""
        a = self.g.authority
        thread = win.win32process.GetWindowThreadProcessId(hwnd)
        info = win.GUI(c.sizeof(win.GUI))
        require(win.u.GetGUIThreadInfo(thread[0],c.byref(info)) and info.active==hwnd and info.focus)
        with a.gate:
            key = (hwnd,thread,info.focus,a.protection.version)
            if self.proof and self.proof[0]==key and time.monotonic()-self.proof[1]<1.5:
                require(self.proof[2])
                return True
            if self.request!=key:
                self.request = key
                a.inspect.set()
            return False

    def inspect(self,password):
        a = self.g.authority
        while a.state!=State.TERMINATED:
            a.inspect.wait(.5)
            a.inspect.clear()
            key = self.request
            if key is None or a.state==State.TERMINATED:
                continue
            try:
                safe = (win.gui.GetForegroundWindow()==key[0] and not password()
                        and win.gui.GetForegroundWindow()==key[0])
            except Exception:
                safe = False
            with a.gate:
                if self.request==key:
                    self.proof = key,time.monotonic(),safe
                    if not safe:
                        a.block()
                        self.request = None
                        if win.gui.GetForegroundWindow()==key[0]:
                            a.terminate()
                    a.changed.set()

    def suspend(self):
        if self.waiting:
            return
        g,a = self.g,self.g.authority
        with a.gate:
            trigger = self.armed
            eligible = trigger and g.lease and trigger[1]==a.generation
            self.waiting = True
            self.until = time.monotonic()+GRACE
            a.block()
            g.reset_geometry()
            self.pending = (trigger[0],a.generation,trigger[2]) if eligible else None
            self.proof = self.request = None
        if g.peer:
            g.peer.close()

    def validate_chain(self,depth,*,closing_parent=False):
        for index,entry in enumerate(self.stack[:depth+1]):
            hwnd = entry.item[0]
            require(marked(entry))
            require(win.identity(hwnd,ancestor=index<depth or closing_parent,picker=index>0)==entry.item)
            if index<depth:
                require(not win.gui.IsWindowEnabled(hwnd))
            if index:
                require(win.u.GetWindow(wt.HWND(hwnd),4)==self.stack[index-1].item[0])

    def validate(self,depth):
        self.validate_chain(depth)
        item = self.stack[depth].item
        if depth:
            structure(item[0])
            focus(item)
        else:
            require(not win.focused_sensitive(item[0]))

    def verify(self):
        require(not self.waiting and self.g.authority.protection.safe)
        require(self.stack[-1].item==self.g.item)
        if self.started:
            require(win.gui.GetForegroundWindow()==self.g.item[0])
        self.validate(len(self.stack)-1)
        if len(self.stack)>1:
            require(self.probe(self.g.item[0]))

    def return_target(self,fg):
        """Keep the stack intact until its nearest surviving owner has fresh proof."""
        gui,a = win.gui,self.g.authority
        top = len(self.stack)-1
        depth = top
        while depth:
            live = gui.IsWindow(self.stack[depth].item[0])
            if live:
                break
            require(live==0)
            depth -= 1
        # A previously destroyed HWND must never rejoin the chain.
        require(self.return_depth is None or depth<=self.return_depth)
        entry = self.stack[depth]
        hwnd = entry.item[0]
        require(gui.IsWindow(hwnd))
        parent = self.stack[depth-1].item[0] if depth else None
        visible = gui.IsWindowVisible(hwnd)
        retiring = depth and (depth==top or not visible or gui.IsWindowEnabled(parent))
        if depth!=self.return_depth or (retiring and not self.retiring):
            with a.gate:
                self.return_depth = depth
                self.retiring = retiring
                self.hidden = False
                self.pending = self.proof = self.request = None
                a.block()
        if self.retiring:
            require(fg in (0,hwnd,parent))
            require(not (depth<top and fg==parent and visible))
            self.validate_chain(depth-1,closing_parent=True)
            if fg==parent and depth==1:
                require(not win.focused_sensitive(parent))
            require(not (visible and self.hidden))
            self.hidden = not visible
            require(marked(entry) and win._window_identity(hwnd,True)==entry.item)
            require(win.u.GetWindow(wt.HWND(hwnd),4)==parent)
            return False
        self.validate_chain(depth,closing_parent=True)
        if fg!=hwnd:
            require(not fg or any(e.item[0]==fg for e in self.stack[depth+1:]))
            return False
        return True

    def poll(self):
        g,a = self.g,self.g.authority
        win.unlocked()
        require(a.state!=State.TERMINATED and marked(self.stack[0]))
        gui = win.gui
        hwnd = g.item[0]
        fg = gui.GetForegroundWindow()
        if not self.started:
            self.verify()
            return True
        depth = len(self.stack)-1
        parent = self.stack[-2].item[0] if depth else None
        if (not self.waiting and a.protection.safe and fg==hwnd and gui.IsWindowEnabled(hwnd)
                and gui.IsWindowVisible(hwnd) and marked(self.stack[-1])
                and not (depth and gui.IsWindowEnabled(parent))):
            try:
                self.verify()
                return True
            except Exception:
                self.suspend()
                return False
        self.suspend()
        require(time.monotonic()<self.until)
        if depth and (self.return_depth is not None or gui.IsWindowEnabled(parent)
                      or not gui.IsWindowVisible(hwnd)):
            require(self.vanished is None and self.candidate is None)
            if not self.return_target(fg):
                return False
        if not fg:
            return False
        # Never reinterpret a reused handle as one of our ancestors.
        index = next((i for i,e in enumerate(self.stack) if e.item[0]==fg),None)
        if self.vanished is not None:
            require(gui.IsWindow(self.vanished)==0)
            if fg==self.vanished:
                return False
            require(index is not None)
            for old in self.stack[index+1:]:
                require(gui.IsWindow(old.item[0])==0)
        if index is not None:
            require(marked(self.stack[index]))
            if not gui.IsWindowEnabled(fg):
                return False
            if index<depth:
                require(index==self.return_depth)
            self.validate(index)
        else:
            if not self.pending or time.monotonic()>self.pending[0]:
                a.confirm = True
                return False
            deadline,generation,existing = self.pending
            if (generation!=a.generation or fg in existing or len(self.stack)>MAX_DEPTH
                    or gui.IsWindowEnabled(hwnd) or win.u.GetWindow(wt.HWND(fg),4)!=hwnd
                    or gui.GetClassName(fg)!='#32770'):
                self.pending = None
                a.confirm = True
                return False
            if not gui.IsWindowVisible(fg) or not gui.IsWindowEnabled(fg):
                return False
            item = win.identity(fg,picker=True)
            if self.candidate:
                require(self.candidate.item==item and marked(self.candidate))
            else:
                if item[2:4]!=g.item[2:4]:
                    system_host(item[-1])
                marker = 'NX-'+ident()
                if not win.u.SetPropW(wt.HWND(fg),marker,1):
                    # The modal can close during host verification. Only a destroyed
                    # HWND permits retrying the existing stack, still masked.
                    require(gui.IsWindow(fg)==0)
                    with a.gate:
                        self.vanished = fg
                        self.pending = self.armed = self.proof = self.request = None
                        a.block()
                    return False
                self.candidate = Entry(item,marker,ident())
            try:
                structure(fg)
                focus(item)
            except (PermissionError,win.gui.error):
                return False
        if not self.probe(fg):
            return False
        with a.gate:
            if a.state==State.TERMINATED or not self.probe(fg) or gui.GetForegroundWindow()!=fg:
                return False
            if index is None:
                if generation!=a.generation or time.monotonic()>deadline:
                    return False
                require(marked(self.candidate))
                self.stack.append(self.candidate)
                self.candidate = None
            else:
                if self.candidate:
                    remove(self.candidate)
                    self.candidate = None
                for old in self.stack[index+1:]:
                    require(gui.IsWindow(old.item[0])==0)
                    remove(old)
            target = len(self.stack)-1 if index is None else index
            self.validate(target)
            require(gui.GetForegroundWindow()==fg)
            if self.vanished is not None:
                require(gui.IsWindow(self.vanished)==0)
                self.vanished = None
            self.pending = None
            if self.return_depth is not None:
                require(target==self.return_depth and self.probe(fg))
                for old in self.stack[target+1:]:
                    require(gui.IsWindow(old.item[0])==0)
                require(gui.GetForegroundWindow()==fg and time.monotonic()<self.until)
            del self.stack[target+1:]
            g.item = self.stack[-1].item
            self.waiting = False
            self.return_depth = None
            g.reset_geometry()
            a.publish(a.protection.version,fg,True)
        return True

    def close(self):
        if self.candidate:
            remove(self.candidate)
        for entry in reversed(self.stack):
            remove(entry)
