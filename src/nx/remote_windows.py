from contextlib import closing
"""Desktop-only catalogue. Public labels never include window captions."""
import ctypes as c
from ctypes import wintypes as w
import os
from pathlib import Path
import secrets
import threading
from functools import wraps
import win32api
import win32gui as gui
import win32process
import win32security
import win32ts

u = c.WinDLL('user32')
u.OpenInputDesktop.restype = w.HANDLE
u.GetThreadDpiAwarenessContext.restype = w.HANDLE
u.SetThreadDpiAwarenessContext.argtypes = [w.HANDLE]
u.SetThreadDpiAwarenessContext.restype = w.HANDLE
u.GetPropW.restype = w.HANDLE
u.GetAncestor.restype = w.HWND
u.WindowFromPoint.restype = w.HWND
APPS = {'orca.exe':'Orca','codex.exe':'Codex','windowsterminal.exe':'Terminal',
        'notepad.exe':'记事本','code.exe':'VS Code','chatgpt.exe':'ChatGPT',
        'cursor.exe':'Cursor','powershell.exe':'PowerShell','pwsh.exe':'PowerShell',
        'cmd.exe':'CMD','msedge.exe':'Edge','chrome.exe':'Chrome'}
AUTH_WORDS = ('sign in','sign-in','signin','log in','login','authentication','verification',
              'password','oauth','登录','验证','认证','密码')


def require(ok):
    if not ok:
        raise PermissionError


def unlocked():
    session = win32ts.ProcessIdToSessionId(os.getpid())
    require(win32ts.WTSQuerySessionInformation(0,session,win32ts.WTSConnectState)==win32ts.WTSActive)
    desktop = u.OpenInputDesktop(0,False,0x100|1)
    require(desktop)
    try:
        name = c.create_unicode_buffer(128)
        require(u.GetUserObjectInformationW(w.HANDLE(desktop),2,name,c.sizeof(name),c.byref(w.DWORD())))
        require(name.value.lower()=='default')
    finally:
        u.CloseDesktop(w.HANDLE(desktop))


def dwm(hwnd, key, obj):
    require(c.windll.dwmapi.DwmGetWindowAttribute(w.HWND(hwnd),key,c.byref(obj),c.sizeof(obj))==0)
    return obj


def identity(hwnd):
    require(gui.IsWindowVisible(hwnd) and not gui.IsIconic(hwnd) and gui.IsWindowEnabled(hwnd))
    require(not gui.GetWindowLong(hwnd,-20)&0x80 and not gui.GetWindow(hwnd,4))
    require(not dwm(hwnd,14,w.DWORD()).value)
    tid,pid = win32process.GetWindowThreadProcessId(hwnd)
    require(pid != os.getpid() and win32ts.ProcessIdToSessionId(pid)==win32ts.ProcessIdToSessionId(os.getpid()))
    with closing(win32api.OpenProcess(0x1000,False,pid)) as process:
        name = c.create_unicode_buffer(32768)
        require(c.windll.kernel32.QueryFullProcessImageNameW(w.HANDLE(int(process)),0,name,c.byref(w.DWORD(len(name)))))
        app = APPS[Path(name.value).name.lower()]
        caption = gui.GetWindowText(hwnd).casefold()
        require(caption and gui.GetClassName(hwnd) != '#32770')
        require(not any(word in caption for word in AUTH_WORDS))
        with closing(win32security.OpenProcessToken(process,8)) as token:
            require(not win32security.GetTokenInformation(token,win32security.TokenElevation))
            require(win32security.GetTokenInformation(token,win32security.TokenUser)[0] == win32security.LookupAccountName(None,win32api.GetUserName())[0])
        created = win32process.GetProcessTimes(process)['CreationTime']
    return hwnd,tid,pid,created,app


def physical_pixels(func):
    @wraps(func)
    def wrapped(*args, **kwargs):
        if threading.current_thread() is threading.main_thread():
            return func(*args, **kwargs)
        previous = u.SetThreadDpiAwarenessContext(-4)
        require(previous)
        try:
            return func(*args, **kwargs)
        finally:
            require(u.SetThreadDpiAwarenessContext(previous))
    return wrapped


@physical_pixels
def catalogue(previous):
    choices = {}
    reverse = {v:k for k,v in previous.items()}

    def add(hwnd,_):
        try:
            item = identity(hwnd)
            choices[reverse.get(item) or secrets.token_hex(12)] = item
        except Exception:
            pass
        return True
    gui.EnumWindows(add,None)
    return choices


@physical_pixels
def geometry(hwnd,size):
    rect = dwm(hwnd,9,w.RECT())
    matches = {(x,y) for x,y,r,b in (gui.GetWindowRect(hwnd), (rect.left,rect.top,rect.right,rect.bottom))
               if (r-x,b-y)==size}
    require(len(matches)==1)
    x,y = matches.pop()
    cx,cy = gui.ClientToScreen(hwnd,(0,0))
    _,_,width,height = gui.GetClientRect(hwnd)
    require(x<=cx and y<=cy and cx+width<=x+size[0] and cy+height<=y+size[1])
    return (cx,cy,width,height), (cx-x,cy-y,width,height), u.GetDpiForWindow(w.HWND(hwnd))


class Grant:
    def __init__(self, device, wid, item, control, deadline):
        self.device, self.wid, self.item = device, wid, item
        self.control, self.deadline = control, deadline
        self.marker = 'NX-'+secrets.token_hex(16)
        self.epoch = secrets.token_hex(12)
        self.size = self.bounds = self.lease = self.stream = None
        self.frames = {}
        require(identity(item[0])==item)
        require(u.SetPropW(w.HWND(item[0]),self.marker,1))

    def reset_geometry(self):
        self.epoch = secrets.token_hex(12)
        self.lease = self.bounds = self.size = None
        self.frames.clear()

    def refresh(self):
        self.check_identity()
        if self.bounds:
            try:
                if geometry(self.item[0],self.size)==self.bounds:
                    return
            except PermissionError:
                pass
            self.reset_geometry()

    def check_identity(self):
        unlocked()
        require(u.GetPropW(w.HWND(self.item[0]),self.marker)==1 and identity(self.item[0])==self.item)

    def check(self):
        self.check_identity()
        if self.bounds:
            require(geometry(self.item[0],self.size)==self.bounds)

    def close(self):
        u.RemovePropW(w.HWND(self.item[0]),self.marker)
