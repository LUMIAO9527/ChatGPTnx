import unittest
from unittest.mock import patch
import test_remote_routes
from nx import remote_windows as rw
from nx.remote_capture import supported
from nx.remote_windows import APPS, EXCLUDED, SKIP_CLASSES, catalogue, geometry, hosted, label, Grant
from ctypes.wintypes import RECT


class WindowTests(unittest.TestCase):
    def test_optional_capture(self):
        for error in (OSError, AttributeError):
            with patch('nx.remote_capture.library',side_effect=error):
                self.assertFalse(supported(None))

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
        with patch('nx.remote_windows.gui.EnumChildWindows',side_effect=lambda h,cb,_: cb(7,None)), patch(
                'nx.remote_windows.gui.GetClassName',return_value='ApplicationFrameInputSinkWindow'), patch(
                'nx.remote_windows.win32process.GetWindowThreadProcessId',return_value=(1,0)):
            self.assertEqual(hosted(11),0)

    def test_catalogue_keeps_ids_stable_across_refresh(self):
        items = {1:(1,2,3,4,'Orca'), 2:(5,6,7,8,'ChatGPT'), 3:(9,10,11,12,'WPS')}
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
        g.item, g.epoch, g.lease, g.stream = (1,), 'old', 'lease', 'stream'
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