import unittest
from unittest.mock import patch
import test_remote_routes
from nx import remote_windows as rw
from nx.remote_capture import supported
from nx.remote_windows import (APPS, EXCLUDED, SENSITIVE_FOCUS, SKIP_CLASSES, catalogue,
                               focused_sensitive, geometry, hosted, label, sensitive, Grant)
from ctypes.wintypes import RECT


class WindowTests(unittest.TestCase):
    @patch("nx.remote_windows.displays",lambda:[])
    @patch("nx.remote_windows.focused_sensitive",lambda hwnd:False)
    def test_catalogue_without_frozen_win32timezone(self):
        # Synthetic HWND, real process handle and creation-time query.
        pid = rw.os.getpid()
        with (patch.dict('sys.modules', {'win32timezone': None}),
              patch.object(rw, 'gui') as gui,
              patch.object(rw, 'dwm') as dwm,
              patch.object(rw.os, 'getpid', return_value=rw.os.getppid()),
              patch.object(rw.win32process, 'GetWindowThreadProcessId', return_value=(1, pid)),
              patch.object(rw.win32security, 'GetTokenInformation', return_value=0) as info):
            sid = rw.win32security.LookupAccountName(None, rw.win32api.GetUserName())[0]
            info.side_effect = lambda _, key: (sid, 0) if key == rw.win32security.TokenUser else 0
            gui.EnumWindows.side_effect = lambda cb, arg: cb(42, arg)
            gui.IsIconic.return_value = False
            gui.GetWindowLong.return_value = gui.GetWindow.return_value = 0
            gui.GetClassName.return_value = 'Fixture'
            gui.GetWindowRect.return_value = (0,0,300,200)
            gui.GetWindowText.return_value = 'Document'
            dwm.return_value.value = 0
            first = catalogue({})
            self.assertEqual(len(first), 1)
            self.assertEqual(catalogue(first), first)
            gui.GetWindowText.return_value = '输入密码'
            self.assertFalse(catalogue({}))
            gui.GetWindowText.return_value = 'Document'
            gui.GetWindowRect.return_value = (0,0,0,200)
            self.assertFalse(catalogue({}))

    def test_pointer_overlay_needs_native_support_and_keeps_legacy_exports(self):
        from unittest.mock import Mock
        from nx import remote_capture as capture
        legacy = Mock(spec=['open','open_monitor'])
        with patch.object(capture,'library',return_value=legacy):
            self.assertFalse(capture.supports_overlay(None))
        capture.open_source(legacy,11,False,False)
        capture.open_source(legacy,12,True,False)
        legacy.open.assert_called_once_with(11)
        legacy.open_monitor.assert_called_once_with(12)
        current = Mock(spec=['open_without_cursor'])
        with patch.object(capture,'library',return_value=current):
            self.assertTrue(capture.supports_overlay(None))
        for monitor in (False,True):
            capture.open_source(current,13,monitor,True)
            current.open_without_cursor.assert_called_with(13,int(monitor))

    def test_optional_capture(self):
        import nx.remote_capture as capture
        for error in (OSError, AttributeError):
            capture._probe.clear()
            capture._probe_confirmed.clear()
            with patch('nx.remote_capture.library',side_effect=error):
                self.assertFalse(supported(None))
        capture._probe.clear()
        capture._probe_confirmed.clear()

    def test_window_hosts(self):
        for name in ('orca','codex','chatgpt','windowsterminal','code','cursor',
                     'powershell','pwsh','cmd','msedge','chrome'):
            self.assertIn(name+'.exe',APPS)
        for name in ('chatgptnx','winlogon','credentialuibroker','msedgewebview2'):
            self.assertNotIn(name+'.exe',APPS)
            self.assertIn(name+'.exe',EXCLUDED)

    def test_any_other_app_is_reachable_but_never_a_credential_surface(self):
        # The old shortlist silently hid real work windows; the policy is now a
        # denylist of surfaces that must never be shared.
        for name in ('wps.exe','weixin.exe','explorer.exe','someapp.exe'):
            self.assertNotIn(name,EXCLUDED)
        for name in ('1password.exe','keepass.exe','bitwarden.exe','consent.exe','lockapp.exe',
                     'logonui.exe','dwm.exe','textinputhost.exe','applicationframehost.exe',
                     'chatgptnx.core.exe','securityhealthsystray.exe'):
            self.assertIn(name,EXCLUDED)

    def test_labels_are_app_names_never_captions(self):
        self.assertEqual(label('notepad.exe'),'记事本')
        self.assertEqual(label('wps.exe'),'WPS')
        self.assertEqual(label('huawei cloud.exe'),'Huawei Cloud')
        self.assertEqual(label('weird_app-2.exe'),'Weird App 2')
        self.assertEqual(label('none'),'None')

    def test_dialog_and_shell_surfaces_are_skipped_by_class(self):
        for name in ('#32770','IME','MSCTFIME UI','Progman','WorkerW','Shell_TrayWnd',
                     'Windows.UI.Core.CoreWindow'):
            self.assertIn(name,SKIP_CLASSES)

    def test_uwp_frame_resolves_the_packaged_app(self):
        def children(hwnd,callback,_):
            callback(7,None)
        with patch('nx.remote_windows.gui.EnumChildWindows',children), patch(
                'nx.remote_windows.gui.GetClassName',return_value='Windows.UI.Core.CoreWindow'), patch(
                'nx.remote_windows.win32process.GetWindowThreadProcessId',return_value=(1,4242)):
            self.assertEqual(hosted(11),4242)
            self.assertEqual(hosted(11,4242),0)  # never the frame host itself
        with patch('nx.remote_windows.gui.EnumChildWindows',side_effect=lambda h,cb,_: cb(7,None)), patch(
                'nx.remote_windows.gui.GetClassName',return_value='ApplicationFrameInputSinkWindow'), patch(
                'nx.remote_windows.win32process.GetWindowThreadProcessId',return_value=(1,0)):
            self.assertEqual(hosted(11),0)

    def test_an_ambiguous_uwp_frame_is_refused(self):
        # Two packaged children, or a child owned by the frame host, would let
        # the checks run against the wrong application.
        pids = iter([4242, 4243])
        with patch('nx.remote_windows.gui.EnumChildWindows',
                   side_effect=lambda h,cb,_: [cb(7,None),cb(8,None)]), patch(
                'nx.remote_windows.gui.GetClassName',return_value='Windows.UI.Core.CoreWindow'), patch(
                'nx.remote_windows.win32process.GetWindowThreadProcessId',
                side_effect=lambda h: (1,next(pids))):
            self.assertEqual(hosted(11,999),0)
        with patch('nx.remote_windows.gui.EnumChildWindows',
                   side_effect=lambda h,cb,_: [cb(7,None),cb(8,None)]), patch(
                'nx.remote_windows.gui.GetClassName',return_value='Windows.UI.Core.CoreWindow'), patch(
                'nx.remote_windows.win32process.GetWindowThreadProcessId',return_value=(1,4242)):
            self.assertEqual(hosted(11,999),4242)

    def test_secret_surfaces_are_recognised_by_focus(self):
        with patch('nx.remote_windows.gui.GetClassName',return_value='Credential Dialog Xaml Host'):
            self.assertTrue(sensitive(7))
        with patch('nx.remote_windows.gui.GetClassName',return_value='#32770'):
            self.assertTrue(sensitive(7))
        with patch('nx.remote_windows.gui.GetClassName',return_value='Edit'), patch(
                'nx.remote_windows.gui.GetWindowLong',return_value=0x20):
            self.assertTrue(sensitive(7))
        with patch('nx.remote_windows.gui.GetClassName',return_value='Edit'), patch(
                'nx.remote_windows.gui.GetWindowLong',return_value=0):
            self.assertFalse(sensitive(7))
        with patch('nx.remote_windows.gui.GetClassName',return_value='Chrome_WidgetWin_1'):
            self.assertFalse(sensitive(7))

    def test_a_focused_password_field_stops_a_shared_window(self):
        import ctypes

        def focus_in(hwnd):
            def fill(tid,pointer):
                ctypes.cast(pointer,ctypes.POINTER(rw.GUI)).contents.focus = hwnd
                return 1
            return fill

        with patch('nx.remote_windows.win32process.GetWindowThreadProcessId',return_value=(1,2)), patch(
                'nx.remote_windows.u.GetGUIThreadInfo',side_effect=focus_in(7)), patch(
                'nx.remote_windows.gui.GetAncestor',return_value=11), patch(
                'nx.remote_windows.sensitive',return_value=True):
            self.assertTrue(focused_sensitive(11))
        with patch('nx.remote_windows.win32process.GetWindowThreadProcessId',return_value=(1,2)), patch(
                'nx.remote_windows.u.GetGUIThreadInfo',return_value=1), patch(
                'nx.remote_windows.gui.GetAncestor',return_value=99), patch(
                'nx.remote_windows.sensitive',return_value=True):
            self.assertFalse(focused_sensitive(11))  # focus lives in another window

    def test_grant_check_refuses_a_secret_focus(self):
        g = Grant.__new__(Grant)
        g.item = (11,1,2,3,'Orca',r'C:\Program Files\X\orca.exe')
        g.marker = 'NX-test'
        with patch('nx.remote_windows.unlocked'), patch('nx.remote_windows.identity',
                return_value=g.item), patch('nx.remote_windows.u.GetPropW',return_value=1), patch(
                'nx.remote_windows.focused_sensitive',return_value=True):
            with self.assertRaises(PermissionError):
                g.check_identity()
        with patch('nx.remote_windows.unlocked'), patch('nx.remote_windows.identity',
                return_value=g.item), patch('nx.remote_windows.u.GetPropW',return_value=1), patch(
                'nx.remote_windows.focused_sensitive',return_value=False):
            g.check_identity()

    def test_sensitive_titles_and_credential_apps_are_listed_as_sensitive(self):
        for word in ('vault','密码库','私钥','助记词','wallet','credential','keychain','authenticator'):
            self.assertIn(word,rw.AUTH_WORDS)
        for name in ('1password.exe','keepass.exe','bitwarden.exe'):
            self.assertIn(name,EXCLUDED)

    def test_unreadable_focus_state_fails_closed(self):
        with patch('nx.remote_windows.win32process.GetWindowThreadProcessId',return_value=(1,2)), patch(
                'nx.remote_windows.u.GetGUIThreadInfo',return_value=0):
            self.assertTrue(focused_sensitive(11))
        with patch('nx.remote_windows.win32process.GetWindowThreadProcessId',return_value=(0,0)):
            self.assertTrue(focused_sensitive(11))
        with patch('nx.remote_windows.win32process.GetWindowThreadProcessId',side_effect=OSError):
            self.assertTrue(focused_sensitive(11))

    def test_unreadable_control_class_fails_closed(self):
        with patch('nx.remote_windows.gui.GetClassName',side_effect=OSError):
            self.assertTrue(sensitive(7))

    def test_screen_identity_is_independent_of_password_but_not_lock_or_display(self):
        screen = rw.Display(1,(0,0,2880,1920),True)
        with patch.object(rw,'unlocked') as unlocked, patch.object(rw,'display',return_value=screen) as current, \
             patch.object(rw.gui,'GetForegroundWindow',return_value=42), \
             patch.object(rw,'focused_sensitive',return_value=False) as sensitive, \
             patch.object(rw.win32process,'GetWindowThreadProcessId',return_value=(1,2)), \
             patch.object(rw,'executable',return_value='Orca.exe') as exe, \
             patch.object(rw.gui,'GetClassName',return_value='App'), \
             patch.object(rw.gui,'GetWindowText',return_value='Document'):
            grant = Grant('d','w',(screen,),True,9999)
            sensitive.return_value = True
            grant.check_identity()
            with self.assertRaises(PermissionError):
                rw.safe_desktop_target(42)
            sensitive.return_value = False
            exe.return_value = 'CredentialUIBroker.exe'
            grant.check_identity()
            with self.assertRaises(PermissionError):
                rw.safe_desktop_target(42)
            exe.return_value = 'Orca.exe'
            current.return_value = None
            with self.assertRaises(PermissionError):
                grant.check()
            current.return_value = screen
            unlocked.side_effect = PermissionError
            with self.assertRaises(PermissionError):
                grant.check()

    def test_displays_are_first_and_stable(self):
        from nx.remote_stream import window_rows
        primary = rw.Display(1,(0,0,2880,1920),True)
        second = rw.Display(2,(303,-1440,2560,1440),False)
        with patch.object(rw.win32api,'EnumDisplayMonitors',return_value=[(2,0,0),(1,0,0)]), \
             patch.object(rw,'display',side_effect={1:primary,2:second}.__getitem__), \
             patch.object(rw.gui,'EnumWindows'):
            items = catalogue({})
            self.assertEqual(items,catalogue(items))
            self.assertEqual([row['label'] for row in window_rows(items)],
                             ['整个桌面 · 屏幕 1（主屏）','整个桌面 · 屏幕 2'])
            self.assertEqual(geometry(second,(2560,1440))[0],second.rect)
            with self.assertRaises(PermissionError):
                geometry(second,(2880,1920))

    @patch('nx.remote_windows.displays',lambda:[])
    @patch('nx.remote_windows.focused_sensitive',lambda hwnd:False)
    def test_catalogue_keeps_ids_stable_across_refresh(self):
        orca = r'C:\Users\someone\AppData\Local\Programs\orca\orca.exe'
        items = {1:(1,2,3,4,'Orca',orca), 2:(5,6,7,8,'ChatGPT',r'C:\Program Files\ChatGPT\ChatGPT.exe'),
                 3:(9,10,11,12,'WPS',r'C:\Program Files\WPS\wps.exe')}
        with patch('nx.remote_windows.identity',side_effect=lambda hwnd: items[hwnd]), patch(
                'nx.remote_windows.gui.EnumWindows',side_effect=lambda cb,_: [cb(h,None) for h in items]):
            first = catalogue({})
            second = catalogue(first)
        self.assertEqual(len(first),3)
        self.assertEqual(first,second)
        with patch('nx.remote_windows.identity',side_effect=lambda hwnd: items[hwnd]), patch(
                'nx.remote_windows.gui.EnumWindows',side_effect=lambda cb,_: [cb(h,None) for h in (1,3)]):
            self.assertEqual(sorted(catalogue(first).values()),[items[1],items[3]])

    def test_resize_invalidates_input_only(self):
        g = Grant.__new__(Grant)
        g.item, g.epoch, g.stream = (1,), 'old', 'stream'
        g.authority = rw.Authority()
        g.authority.issue(0,g.authority.protection,False)
        g.bounds, g.size, g.frames = ((0,0,200,200),), (200,200), {1:1}
        with patch.object(g,'check_identity'), patch('nx.remote_windows.geometry',side_effect=PermissionError):
            g.refresh()
        self.assertNotEqual(g.epoch,'old')
        self.assertIsNone(g.lease)
        self.assertEqual(g.frames,{})
        self.assertEqual(g.stream,'stream')

    def test_ambiguous_origin_and_negative_coordinates(self):
        with patch('nx.remote_windows.dwm',return_value=RECT(0,-300,300,0)),patch(
            'nx.remote_windows.gui.GetWindowRect',return_value=(1,-300,301,0)):
            with self.assertRaises(PermissionError):
                geometry(1,(300,300))
            with patch('nx.remote_windows.gui.GetClientRect',return_value=(0,0,200,200)),patch(
                'nx.remote_windows.gui.ClientToScreen',return_value=(5,-270)),patch(
                'nx.remote_windows.gui.GetWindowRect',return_value=(-2,-300,302,2)):
                self.assertEqual(geometry(1,(300,300))[1],(5,30,200,200))
