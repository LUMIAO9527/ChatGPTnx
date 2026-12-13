import unittest
from unittest.mock import patch
import test_remote_routes
from nx.remote_capture import supported
from nx.remote_windows import geometry, Grant, APPS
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
