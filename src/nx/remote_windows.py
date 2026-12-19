from contextlib import closing
"""Desktop-only catalogue. Public labels never include window captions."""
import ctypes as c
from ctypes import wintypes as w
import os
import base64
import io
from PIL import Image
from pathlib import Path
import secrets
import threading
from typing import NamedTuple
from functools import wraps
import win32api
import win32gui as gui
import win32process
import win32security
import win32ts
from .remote_control import Authority, State

u = c.WinDLL('user32')
u.GetClassLongPtrW.restype = w.HANDLE
u.OpenInputDesktop.restype = w.HANDLE
u.GetThreadDpiAwarenessContext.restype = w.HANDLE
u.SetThreadDpiAwarenessContext.argtypes = [w.HANDLE]
u.SetThreadDpiAwarenessContext.restype = w.HANDLE
u.GetPropW.restype = w.HANDLE
u.GetAncestor.restype = w.HWND
u.GetWindow.restype = w.HWND
u.WindowFromPoint.restype = w.HWND
# Unknown applications use their executable stem, never a window caption.
APPS = {'orca.exe':'Orca','codex.exe':'Codex','windowsterminal.exe':'Terminal',
        'notepad.exe':'记事本','code.exe':'VS Code','chatgpt.exe':'ChatGPT',
        'cursor.exe':'Cursor','powershell.exe':'PowerShell','pwsh.exe':'PowerShell',
        'cmd.exe':'CMD','msedge.exe':'Edge','chrome.exe':'Chrome'}
ALIASES = {'explorer.exe':'文件资源管理器','wps.exe':'WPS','weixin.exe':'微信','wechat.exe':'微信',
           'qq.exe':'QQ','electron.exe':'Electron','idea64.exe':'IntelliJ IDEA',
           'pycharm64.exe':'PyCharm','devenv.exe':'Visual Studio','notion.exe':'Notion',
           'obsidian.exe':'Obsidian','telegram.exe':'Telegram','discord.exe':'Discord',
           'spotify.exe':'Spotify','figma.exe':'Figma','slack.exe':'Slack','zoom.exe':'Zoom',
           'typora.exe':'Typora','wpp.exe':'WPS 演示','et.exe':'WPS 表格','foxitreader.exe':'Foxit',
           'acrobat.exe':'Acrobat','photoshop.exe':'Photoshop','excel.exe':'Excel',
           'winword.exe':'Word','powerpnt.exe':'PowerPoint','outlook.exe':'Outlook'}
# Never share these: security prompts, credential surfaces, the input host and
# the shell chrome that has no capturable content. Matching is by executable
# name, so a renamed browser helper stays excluded too.
EXCLUDED = frozenset({
    'chatgptnx.exe','chatgptnx.core.exe','chatgptnx.update.exe','msedgewebview2.exe',
    'winlogon.exe','logonui.exe','consent.exe','credentialuibroker.exe','lockapp.exe',
    'userinit.exe','wininit.exe','csrss.exe','dwm.exe','smss.exe','lsass.exe',
    'searchhost.exe','shellexperiencehost.exe','startmenuexperiencehost.exe',
    'textinputhost.exe','tabtip.exe','inputapp.exe','applicationframehost.exe',
    '1password.exe','agilebits.exe','bitwarden.exe','keepass.exe','keepassxc.exe',
    'lastpass.exe','dashlane.exe','nordpass.exe','roboform.exe','keeper.exe',
    'securityhealthsystray.exe','securityhealthservice.exe','runtimebroker.exe',
    'sihost.exe','taskhostw.exe','ctfmon.exe','widgets.exe','widgetservice.exe',
})
# Window classes that carry no capturable surface or belong to the desktop.
SKIP_CLASSES = frozenset({'IME','MSCTFIME UI','#32770','Progman','WorkerW','Shell_TrayWnd','Shell_SecondaryTrayWnd',
                          'Windows.UI.Core.CoreWindow','ApplicationFrameInputSinkWindow'})
UWP_HOST = 'applicationframehost.exe'
UWP_CHILD = ('Windows.UI.Core.CoreWindow','ApplicationFrameInputSinkWindow')
# Focused controls that mean "do not stream or type into this window".
SENSITIVE_FOCUS = frozenset({'#32770','Credential Dialog Xaml Host','CredentialUIBroker',
                             'SAS Window','LogonUI','Windows.UI.Core.CoreWindow'})
PASSWORD_STYLES = frozenset({'Edit','RichEdit20W','RichEdit50W','RICHEDIT','EDIT'})
ES_PASSWORD = 0x20
AUTH_WORDS = ('sign in','sign-in','signin','log in','login','authentication','verification',
              'password','oauth','登录','验证','认证','密码','密码库','口令','私钥','助记词',
              '钱包','支付','银行','验证码','认证器','令牌','凭据','credential','credentials',
              'wallet','banking','seed','pin code','安全密钥','密钥','insurance','保险',
              'keychain','passphrase','seed phrase','private key','recovery code',
              'authenticator','one-time code','vault')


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


class GUI(c.Structure):
    _fields_ = [('size',w.DWORD),('flags',w.DWORD)] + [(k,w.HWND) for k in
                ('active','focus','capture','menu','move','caret')] + [('rect',w.RECT)]


def dwm(hwnd, key, obj):
    require(c.windll.dwmapi.DwmGetWindowAttribute(w.HWND(hwnd),key,c.byref(obj),c.sizeof(obj))==0)
    return obj


def normalize(path):
    """One identity per file: lower case, symlinks and junctions resolved."""
    return os.path.normcase(os.path.realpath(path))


def executable(pid):
    """Normalized full image path used to revalidate window identity."""
    with closing(win32api.OpenProcess(0x1000,False,pid)) as process:
        name = c.create_unicode_buffer(32768)
        require(c.windll.kernel32.QueryFullProcessImageNameW(w.HANDLE(int(process)),0,name,
                                                             c.byref(w.DWORD(len(name)))))
        return normalize(name.value)


def basename(path):
    return Path(path).name.lower()


def hosted(hwnd, host_pid=0):
    """Resolve the packaged app inside a shell-hosted frame, or 0.

    The frame must own exactly one packaged process. Anything ambiguous (no
    child, several different children, or the frame host itself) is refused
    rather than guessed: a guessed pid would apply the security checks of the
    wrong application.
    """
    found = set()

    def visit(child,_):
        if gui.GetClassName(child) in UWP_CHILD:
            pid = win32process.GetWindowThreadProcessId(child)[1]
            if pid:
                found.add(pid)
        return True
    try:
        gui.EnumChildWindows(hwnd,visit,None)
    except Exception:
        return 0
    if len(found)!=1:
        return 0
    pid = found.pop()
    return 0 if pid==host_pid or pid==os.getpid() else pid


def label(name):
    if name in APPS:
        return APPS[name]
    if name in ALIASES:
        return ALIASES[name]
    stem = Path(name).stem.replace('_',' ').replace('-',' ').strip()
    return ' '.join(part if not part.isascii() else part[:1].upper()+part[1:]
                    for part in stem.split()) or '窗口'


def identity(hwnd, *, ancestor=False, picker=False):
    """Identity of a shareable window: label plus normalized image path."""
    require(gui.IsWindowVisible(hwnd) and not gui.IsIconic(hwnd) and (ancestor or gui.IsWindowEnabled(hwnd)))
    require(not gui.GetWindowLong(hwnd,-20)&0x80)
    left,top,right,bottom = gui.GetWindowRect(hwnd)
    require(right>left and bottom>top)
    require(not dwm(hwnd,14,w.DWORD()).value)
    return _window_identity(hwnd,picker)


def _window_identity(hwnd,picker):
    """Identity only. Hidden closing windows are never shareable."""
    cls = gui.GetClassName(hwnd)
    require(cls=='#32770' if picker else cls not in SKIP_CLASSES)
    tid,pid = win32process.GetWindowThreadProcessId(hwnd)
    path = executable(pid)
    name = basename(path)
    if name == UWP_HOST:
        require(not picker)
        # The frame host owns the HWND; the security checks must follow the
        # packaged app behind it, and the frame host itself is never shared.
        pid = hosted(hwnd,pid)
        require(pid)
        path = executable(pid)
        name = basename(path)
    require(pid != os.getpid() and name not in EXCLUDED)
    require(win32ts.ProcessIdToSessionId(pid)==win32ts.ProcessIdToSessionId(os.getpid()))
    with closing(win32api.OpenProcess(0x1000,False,pid)) as process:
        caption = gui.GetWindowText(hwnd).casefold()
        require(caption and (picker or gui.GetClassName(hwnd) != '#32770'))
        require(not any(word in caption for word in AUTH_WORDS))
        with closing(win32security.OpenProcessToken(process,8)) as token:
            require(not win32security.GetTokenInformation(token,win32security.TokenElevation))
            require(win32security.GetTokenInformation(token,win32security.TokenUser)[0]
                    == win32security.LookupAccountName(None,win32api.GetUserName())[0])
        # Identity needs raw FILETIME ticks. pywin32's datetime conversion
        # dynamically imports win32timezone, absent in frozen builds.
        start, end, kernel, user = (w.FILETIME() for _ in range(4))
        require(c.windll.kernel32.GetProcessTimes(
            w.HANDLE(int(process)), c.byref(start), c.byref(end), c.byref(kernel), c.byref(user)))
        created = (start.dwHighDateTime << 32) | start.dwLowDateTime
    return hwnd,tid,pid,created,label(name),path


def sensitive(control, desktop=False):
    """True for a focused control that may show or accept a secret."""
    try:
        name = gui.GetClassName(control)
        if name in SENSITIVE_FOCUS and not (desktop and name in ('#32770','Windows.UI.Core.CoreWindow')):
            return True
        if name in PASSWORD_STYLES:
            return bool(gui.GetWindowLong(control,-16) & ES_PASSWORD)
        return False
    except Exception:
        # Unknown control: fail closed rather than stream a possible secret.
        return True


def focused_sensitive(hwnd, desktop=False):
    """True when the shared window cannot be proven free of a secret surface.

    Any failure to read the focus state (protected or cross-session threads,
    an API error) refuses capture and input instead of guessing.
    """
    try:
        tid = win32process.GetWindowThreadProcessId(hwnd)[0]
        require(tid)
        info = GUI(c.sizeof(GUI))
        require(u.GetGUIThreadInfo(tid,c.byref(info)))
        for target in (info.focus,info.active):
            if target and gui.GetAncestor(target,2)==hwnd and sensitive(target,desktop):
                return True
        return False
    except Exception:
        return True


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


class Display(NamedTuple):
    handle: int
    rect: tuple
    primary: bool


class MonitorInfo(c.Structure):
    _fields_ = [('size',w.DWORD),('screen',w.RECT),('work',w.RECT),('flags',w.DWORD)]


@physical_pixels
def display(handle):
    info = MonitorInfo(c.sizeof(MonitorInfo))
    require(u.GetMonitorInfoW(w.HANDLE(handle),c.byref(info)))
    r = info.screen
    require(r.right>r.left and r.bottom>r.top)
    return Display(handle,(r.left,r.top,r.right-r.left,r.bottom-r.top),bool(info.flags & 1))


@physical_pixels
def displays():
    result = []
    for handle,_,_ in win32api.EnumDisplayMonitors():
        try:
            result.append(display(int(handle)))
        except PermissionError:
            continue  # display removed during enumeration
    return sorted(result,key=lambda d:(not d.primary,d.rect))


DESKTOP_EXCLUDED = EXCLUDED - {
    'chatgptnx.exe','chatgptnx.core.exe','msedgewebview2.exe','searchhost.exe',
    'shellexperiencehost.exe','startmenuexperiencehost.exe','applicationframehost.exe',
    'textinputhost.exe','sihost.exe','runtimebroker.exe','widgets.exe'
}


def safe_desktop_target(hwnd):
    require(hwnd and not focused_sensitive(hwnd,desktop=True))
    _,pid = win32process.GetWindowThreadProcessId(hwnd)
    require(basename(executable(pid)) not in DESKTOP_EXCLUDED)
    require(not sensitive(hwnd,desktop=True))
    caption = gui.GetWindowText(hwnd).casefold()
    require(not any(word in caption for word in AUTH_WORDS))


@physical_pixels
def window_icon(item):
    """Use only the registered application class icon, never dynamic document thumbnails."""
    hwnd = item[0]
    try:
        require(identity(hwnd)==item and not focused_sensitive(hwnd))
        # GCLP_HICON / GCLP_HICONSM are borrowed handles. Do not destroy them.
        icon = u.GetClassLongPtrW(w.HWND(hwnd), -14) or u.GetClassLongPtrW(w.HWND(hwnd), -34)
        require(icon)
        pixels = c.create_string_buffer(24*24*4)
        bitmap = gui.CreateBitmap(24,24,1,32,None)
        dc = gui.CreateCompatibleDC(0)
        try:
            old = gui.SelectObject(dc,bitmap)
            try:
                gui.FillRect(dc,(0,0,24,24),gui.GetStockObject(0))
                gui.DrawIconEx(dc,0,0,icon,24,24,0,0,3)
            finally:
                gui.SelectObject(dc,old)
            require(c.windll.gdi32.GetBitmapBits(w.HBITMAP(int(bitmap)),len(pixels),pixels)==len(pixels))
            image = Image.frombytes('RGB',(24,24),pixels.raw,'raw','BGRX')
            buf = io.BytesIO()
            image.save(buf,format='PNG')
            require(identity(hwnd)==item and not focused_sensitive(hwnd))
            return base64.b64encode(buf.getvalue()).decode('ascii')
        finally:
            gui.DeleteDC(dc)
            gui.DeleteObject(bitmap)
    except Exception:
        return None


@physical_pixels
def catalogue(previous):
    choices = {}
    reverse = {v:k for k,v in previous.items()}

    for index,screen in enumerate(displays(),1):
        name = f'整个桌面 · 屏幕 {index}' + ('（主屏）' if screen.primary else '')
        item = (screen,None,None,None,name,None)
        choices[reverse.get(item) or secrets.token_hex(12)] = item

    def add(hwnd,_):
        try:
            item = identity(hwnd)
            require(not focused_sensitive(hwnd))
            choices[reverse.get(item) or secrets.token_hex(12)] = item
        except Exception:
            pass
        return True
    gui.EnumWindows(add,None)
    return choices


@physical_pixels
def geometry(hwnd,size):
    if isinstance(hwnd,Display):
        require(display(hwnd.handle)==hwnd and hwnd.rect[2:]==size)
        return hwnd.rect,(0,0,*size),96
    rect = dwm(hwnd,9,w.RECT())
    matches = {(x,y) for x,y,r,b in (gui.GetWindowRect(hwnd), (rect.left,rect.top,rect.right,rect.bottom))
               if (r-x,b-y)==size}
    require(len(matches)==1)
    x,y = matches.pop()
    cx,cy = gui.ClientToScreen(hwnd,(0,0))
    _,_,width,height = gui.GetClientRect(hwnd)
    require(x<=cx and y<=cy and cx+width<=x+size[0] and cy+height<=y+size[1])
    return (cx,cy,width,height), (cx-x,cy-y,width,height), u.GetDpiForWindow(w.HWND(hwnd))


FRAME_BINDING = 'protection-v1'


def sync_frames(g,version):
    # Remote.lock serializes all frame ledger writers. A transient focus
    # barrier invalidates frame references, not the lease or reliable sequence.
    if getattr(g,'frame_version',0)!=version:
        if g.frames:
            g.frame_boundary = True
            g.frames.clear()
        g.frame_version = version


def record_frame(g,number,when,protection,limit):
    a = g.authority
    with a.gate:
        if not protection.safe or protection!=a.protection or a.state==State.TERMINATED:
            return False
        sync_frames(g,protection.version)
        g.frames[number] = when
        while len(g.frames)>limit:
            del g.frames[next(iter(g.frames))]
        return True


def fresh_frame(g,msg,protection,now,*,claim=False):
    version = protection.version
    bound = getattr(g,'frame_binding',False)
    if not protection.safe or getattr(g,'frame_version',0)!=version or not g.frames:
        return False
    if 'protection' in msg or bound:
        if type(msg.get('protection')) is not int or msg['protection']!=version:
            return False
    if claim and 'frameId' not in msg:
        # A legacy claim cannot distinguish two sets of frames in one epoch.
        return not bound and not g.frame_boundary and now-max(g.frames.values())<2
    n = msg.get('frameId')
    return type(n) is int and n in g.frames and now-g.frames[n]<2


class Grant:
    frame_binding = False
    frame_boundary = False
    frame_version = 0
    follow = None
    peer = None
    pause = 0

    def sync_pause(self):
        with self.authority.gate:
            sync_frames(self,self.authority.protection.version)
            if self.pause != self.authority.pause:
                self.pause = self.authority.pause
                self.reset_geometry()

    @property
    def lease(self):
        lease = self.authority.lease
        return lease.id if lease else None

    def __init__(self, device, wid, item, control, deadline):
        self.device, self.wid, self.item = device, wid, item
        self.control, self.deadline = control, deadline
        self.marker = 'NX-'+secrets.token_hex(16)
        self.epoch = secrets.token_hex(12)
        self.authority = Authority()
        self.size = self.bounds = self.stream = None
        self.frames = {}
        if isinstance(item[0],Display):
            self.check_identity()
            return
        require(identity(item[0])==item)
        require(u.SetPropW(w.HWND(item[0]),self.marker,1))

    def reset_geometry(self):
        self.epoch = secrets.token_hex(12)
        with self.authority.gate:
            self.authority.release()
            # A fallback can rotate the epoch after manual consent was
            # requested. The old button must not claim a different epoch.
            if self.authority.confirm and self.authority.state == State.VIEWING:
                self.authority.update(State.VIEWING)
        self.bounds = self.size = None
        self.frames.clear()
        self.frame_boundary = False
        self.frame_version = self.authority.protection.version
        if self.follow:
            self.follow.rotate()

    def refresh(self):
        if self.follow:
            if not self.follow.poll():
                return
        else:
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
        if self.follow:
            return self.follow.verify()
        if isinstance(self.item[0],Display):
            require(display(self.item[0].handle)==self.item[0])
            return
        require(u.GetPropW(w.HWND(self.item[0]),self.marker)==1 and identity(self.item[0])==self.item)
        require(not focused_sensitive(self.item[0]))

    @staticmethod
    def current_focus(protection):
        return protection.safe and protection.foreground == gui.GetForegroundWindow()

    def check(self):
        self.check_identity()
        if isinstance(self.item[0],Display):
            require(self.current_focus(self.authority.protection))
        if self.bounds:
            require(geometry(self.item[0],self.size)==self.bounds)

    def close(self):
        self.authority.terminate()
        if self.follow:
            self.follow.close()
            return
        if not isinstance(self.item[0],Display):
            u.RemovePropW(w.HWND(self.item[0]),self.marker)
