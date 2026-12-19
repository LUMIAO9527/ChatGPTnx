"""Grant-scoped Windows event sink. No polling for local input or input history."""
import ctypes as c
from ctypes import wintypes as w
import secrets
import threading
import win32api
import win32gui
from .remote_windows import u, require, safe_desktop_target, unlocked
from .remote_control import State

MARK = secrets.randbits(31) or 1
_registration = threading.Lock()  # only one raw sink per usage per process
WM_INPUT = 0xFF
WM_WTSSESSION_CHANGE = 0x2B1
EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_DESKTOPSWITCH, EVENT_OBJECT_FOCUS = 3, 0x20, 0x8005


class Device(c.Structure):
    _fields_ = [('page',w.WORD),('usage',w.WORD),('flags',w.DWORD),('target',w.HWND)]


class Header(c.Structure):
    _fields_ = [('kind',w.DWORD),('size',w.DWORD),('device',w.HANDLE),('param',w.WPARAM)]


class Mouse(c.Structure):
    _fields_ = [('flags',w.WORD),('padding',w.WORD),('buttons',w.WORD),('data',w.WORD),
                ('raw',w.DWORD),('x',w.LONG),('y',w.LONG),('extra',w.DWORD)]


class Keyboard(c.Structure):
    _fields_ = [('scan',w.WORD),('flags',w.WORD),('reserved',w.WORD),('vk',w.WORD),
                ('message',w.UINT),('extra',w.DWORD)]


def raw(authority, device, event):
    if not device and event.extra == MARK:
        return
    changes = []
    if isinstance(event,Mouse):
        if not (event.x or event.y or event.buttons & 0xfff):
            return
        for bit in range(10):
            if event.buttons & (1<<bit):
                changes.append(((device,'mouse',bit//2),not bit%2))
    elif event.vk != 255:
        changes.append(((device,'key',event.scan or event.vk,event.flags & 6),not event.flags & 1))
    authority.physical(changes, unknown=not device)


def read_input(authority, handle):
    size = w.UINT()
    args = w.HANDLE(handle), 0x10000003  # RID_INPUT
    require(u.GetRawInputData(*args,None,c.byref(size),c.sizeof(Header)) == 0)
    require(c.sizeof(Header) <= size.value <= 4096)
    data = c.create_string_buffer(size.value)
    require(u.GetRawInputData(*args,data,c.byref(size),c.sizeof(Header)) == len(data))
    header = Header.from_buffer(data)
    require(header.size == len(data) and header.kind in (0,1))
    raw(authority,header.device,(Mouse,Keyboard)[header.kind].from_buffer(data,c.sizeof(Header)))


# UIAutomationClient.h: IUIAutomation::GetFocusedElement (8) and
# IUIAutomationElement::GetCurrentPropertyValue (10). Only request IsPassword.
def password():
    from uuid import UUID
    ole = c.oledll.ole32
    ptr = c.c_void_p
    def method(obj, index, *types):
        table = c.cast(obj,c.POINTER(c.POINTER(ptr))).contents
        return c.WINFUNCTYPE(c.HRESULT,ptr,*types)(table[index])
    def guid(value):
        return c.create_string_buffer(UUID(value).bytes_le)
    client, element = ptr(), ptr()
    ole.CoCreateInstance(guid('ff48dba4-60ef-4201-aa87-54103eef594e'),None,1,
                         guid('30cbe57d-d9d0-452a-ab13-7ac5ac4825ee'),c.byref(client))
    try:
        method(client,8,ptr)(client,c.byref(element))
        require(element.value)
        value = (c.c_short * 12)()  # VARIANT on x64
        try:
            method(element,10,c.c_int,ptr)(element,30019,c.byref(value))
            require(value[0] == 11)  # VT_BOOL
            return bool(value[4])
        finally:
            c.windll.oleaut32.VariantClear(c.byref(value))
    finally:
        for obj in (element,client):
            if obj.value:
                method(obj,2)(obj)


def inspect_focus(authority):
    import pythoncom
    pythoncom.CoInitializeEx(pythoncom.COINIT_MULTITHREADED)
    try:
        if getattr(authority,'follow',None):
            authority.follow.inspect(password)
            return
        while authority.state != State.TERMINATED:
            retry = authority.inspect.wait(.5)
            authority.inspect.clear()
            if authority.state == State.TERMINATED:
                break
            previous = authority.protection
            hwnd = win32gui.GetForegroundWindow()
            if not hwnd:
                if previous.safe:
                    authority.block(focus=True)
                continue
            if not retry and previous.safe and previous.foreground != hwnd:
                authority.block(focus=True)
                continue
            try:
                unlocked()
            except Exception:
                authority.terminate()
                break
            try:
                safe_desktop_target(hwnd)
                safe = not password()
            except Exception:
                safe = False
            if hwnd != win32gui.GetForegroundWindow():
                authority.block(focus=True)
            else:
                authority.publish(previous.version,hwnd,safe)
    finally:
        pythoncom.CoUninitialize()


Hook = c.WINFUNCTYPE(None,w.HANDLE,w.DWORD,w.HWND,w.LONG,w.LONG,w.DWORD,w.DWORD)
u.SetWinEventHook.restype = w.HANDLE


def observe(authority, screen):
    if screen:
        authority.block()
    started = threading.Event()
    def pump():
        with _registration:
            try:
                sink(authority,screen,started)
            finally:
                authority.terminate()
                started.set()
    threading.Thread(target=pump,daemon=True,name='nx-raw-input').start()
    require(started.wait(3) and authority.state != State.TERMINATED)


def sink(authority,screen,started):
    hooks = []
    wts = c.windll.wtsapi32
    @Hook
    def event(hook,kind,hwnd,obj,child,tid,tick):
        if kind == EVENT_SYSTEM_DESKTOPSWITCH:
            authority.terminate()
        elif screen:
            authority.block(focus=True)
        elif getattr(authority,'follow',None):
            authority.follow.event(kind==EVENT_SYSTEM_FOREGROUND)

    def message(hwnd,msg,wp,lp):
        if msg == WM_INPUT:
            try:
                read_input(authority,lp)
            except Exception:
                authority.physical(unknown=True)
        elif msg == WM_WTSSESSION_CHANGE and wp in (2,4,6,7):
            authority.terminate()
        return win32gui.DefWindowProc(hwnd,msg,wp,lp)

    wc = win32gui.WNDCLASS()
    wc.hInstance = win32api.GetModuleHandle(None)
    wc.lpszClassName = 'NX-Input-'+secrets.token_hex(8)
    wc.lpfnWndProc = message
    atom = win32gui.RegisterClass(wc)
    hwnd = win32gui.CreateWindow(atom,'',0,0,0,0,0,0,0,wc.hInstance,None)
    def register(flags,target):
        devices = (Device*2)(Device(1,2,flags,target),Device(1,6,flags,target))
        return u.RegisterRawInputDevices(devices,2,c.sizeof(Device))
    try:
        require(register(0x100,hwnd))  # RIDEV_INPUTSINK
        require(wts.WTSRegisterSessionNotification(w.HWND(hwnd),0))
        for kind in (EVENT_SYSTEM_FOREGROUND,EVENT_OBJECT_FOCUS,EVENT_SYSTEM_DESKTOPSWITCH):
            hook = u.SetWinEventHook(kind,kind,None,event,0,0,0)
            require(hook)
            hooks.append(w.HANDLE(hook))
        if screen or getattr(authority,'follow',None):
            threading.Thread(target=inspect_focus,args=(authority,),daemon=True,name='nx-focus').start()
        with authority.gate:
            authority.wake = lambda: u.PostMessageW(w.HWND(hwnd),0,0,0)
        started.set()
        while authority.state != State.TERMINATED:
            msg = w.MSG()
            if u.GetMessageW(c.byref(msg),None,0,0) <= 0:
                break
            u.DispatchMessageW(c.byref(msg))
    finally:
        with authority.gate:
            authority.wake = None
        for hook in hooks:
            u.UnhookWinEvent(hook)
        wts.WTSUnRegisterSessionNotification(w.HWND(hwnd))
        register(1,None)
        win32gui.DestroyWindow(hwnd)
        win32gui.UnregisterClass(atom,wc.hInstance)
