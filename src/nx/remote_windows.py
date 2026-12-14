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
# Friendly labels for the apps people control most. Anything outside this map
# still appears, named after its executable: the allowlist is a denylist of
# apps that must never be exposed, not a shortlist of apps we support.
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
SKIP_CLASSES = frozenset({'IME','MSCTFIME UI','#32770','Progman','WorkerW','Shell_TrayWnd',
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


# Curated mainstream apps are offered to the phone without a prompt. Any other
# executable must be approved once on the desktop, because a rename hides what
# an application really is.
KNOWN_APPS = frozenset(APPS) | frozenset(ALIASES)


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
    """Normalized full image path. Trust is keyed on this, never on a name."""
    with closing(win32api.OpenProcess(0x1000,False,pid)) as process:
        name = c.create_unicode_buffer(32768)
        require(c.windll.kernel32.QueryFullProcessImageNameW(w.HANDLE(int(process)),0,name,
                                                             c.byref(w.DWORD(len(name)))))
        return normalize(name.value)


def basename(path):
    return Path(path).name.lower()


_roots = []


def install_roots():
    """Directories only an installer or an administrator can write to.

    A trusted app name outside these roots proves nothing: a copy dropped in a
    download folder can carry the same file name.
    """
    if not _roots:
        # Only directories a normal user cannot write to. Per-user install
        # roots (LOCALAPPDATA\Programs, LOCALAPPDATA\Microsoft\WindowsApps) are
        # deliberately absent: anything there needs one explicit approval.
        candidates = [os.environ.get(key) for key in
                      ('ProgramW6432','ProgramFiles','ProgramFiles(x86)','SystemRoot','WINDIR')]
        _roots.extend(normalize(root)+os.sep for root in candidates
                      if root and os.path.isdir(root))
    return tuple(_roots)


def installed(path):
    """True when the image lives under a system-managed install root."""
    path = normalize(path)
    return any(path.startswith(root) for root in install_roots())


def trusted_app(path, name=None):
    """A mainstream app is trusted only by name *and* installed location.

    Both sides are normalized here, so a caller cannot pass a mixed-case or
    aliased path that compares differently from the enumerated identity.
    """
    path = normalize(path)
    return basename(path) in KNOWN_APPS and installed(path)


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


def identity(hwnd):
    """Identity of a shareable window: label plus normalized image path."""
    require(gui.IsWindowVisible(hwnd) and not gui.IsIconic(hwnd) and gui.IsWindowEnabled(hwnd))
    require(not gui.GetWindowLong(hwnd,-20)&0x80 and not gui.GetWindow(hwnd,4))
    require(not dwm(hwnd,14,w.DWORD()).value)
    require(gui.GetClassName(hwnd) not in SKIP_CLASSES)
    tid,pid = win32process.GetWindowThreadProcessId(hwnd)
    path = executable(pid)
    name = basename(path)
    if name == UWP_HOST:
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
        require(caption and gui.GetClassName(hwnd) != '#32770')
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


def sensitive(control):
    """True for a focused control that may show or accept a secret."""
    try:
        name = gui.GetClassName(control)
        if name in SENSITIVE_FOCUS:
            return True
        if name in PASSWORD_STYLES:
            return bool(gui.GetWindowLong(control,-16) & ES_PASSWORD)
        return False
    except Exception:
        # Unknown control: fail closed rather than stream a possible secret.
        return True


def focused_sensitive(hwnd):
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
            if target and gui.GetAncestor(target,2)==hwnd and sensitive(target):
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
        # A dialog or password field inside the shared window is a secret
        # surface: capture and input stop until it is gone.
        require(not focused_sensitive(self.item[0]))

    def check(self):
        self.check_identity()
        if self.bounds:
            require(geometry(self.item[0],self.size)==self.bounds)

    def close(self):
        u.RemovePropW(w.HWND(self.item[0]),self.marker)
