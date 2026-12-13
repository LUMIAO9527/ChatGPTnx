import unittest
from unittest.mock import patch
import test_remote_routes
from nx.remote_windows import geometry
from ctypes.wintypes import RECT


class WindowTests(unittest.TestCase):
    def test_ambiguous_origin_and_negative_coordinates(self):
        with patch('nx.remote_windows.dwm',return_value=RECT(0,-300,300,0)),patch(
            'nx.remote_windows.gui.GetWindowRect',return_value=(1,-300,301,0)):
            with self.assertRaises(PermissionError):
                geometry(1,(300,300))
            with patch('nx.remote_windows.gui.GetClientRect',return_value=(0,0,200,200)),patch(
                'nx.remote_windows.gui.ClientToScreen',return_value=(5,-270)),patch(
                'nx.remote_windows.gui.GetWindowRect',return_value=(-2,-300,302,2)):
                self.assertEqual(geometry(1,(300,300))[1],(5,30,200,200))
