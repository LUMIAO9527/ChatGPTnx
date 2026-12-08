from pathlib import Path
import os
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
from nx.remote import Remote
from nx.storage import Paths


@unittest.skipUnless(os.name == 'nt', 'Windows Remote lifecycle')
class RemoteTests(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.TemporaryDirectory()
        self.addCleanup(self.root.cleanup)
        root = Path(self.root.name)
        self.paths = Paths(root, root / 'profile', root / 'resources')
        self.remote = Remote(self.paths)
        self.remote.adapter.parent.mkdir(parents=True)
        self.remote.adapter.touch()
        self.remote.launcher.touch()

    def test_switch_keeps_the_running_desktop_launch_mode_and_remote_settings(self):
        self.assertEqual(self.remote.switch_args(), [])
        self.assertTrue(self.remote.request('toggle')['enabled'])
        with self.remote.account_change() as arguments:
            self.assertEqual(arguments, [])
        with patch.object(self.remote, '_managed_runtime_running', return_value=True):
            with self.remote.account_change() as arguments:
                self.assertIn(str(self.remote.adapter), arguments)
                self.assertIn(str(self.remote.port), arguments)
                self.assertEqual(self.remote.request()['reason'], 'switching')
                self.assertIn('error', self.remote.request('pair'))
        self.assertNotEqual(self.remote.request()['reason'], 'switching')
        restarted = Remote(self.paths)
        self.assertTrue(restarted.enabled)
        self.assertEqual(restarted.port, self.remote.port)
        self.assertEqual(restarted.host_id, self.remote.host_id)

    def test_new_pairing_always_follows_nx_account_switches(self):
        self.remote._origin = 'https://remote.example.invalid'
        with patch.object(self.remote, '_status', return_value={'reason': 'ready'}):
            with patch.object(self.remote, '_admin', return_value={'ticket': 'pair-ticket', 'expiresIn': 120}) as admin:
                self.remote._issue()
        admin.assert_called_once_with('/v1/pair', {'action': 'ticket', 'followAccount': True})
        self.assertEqual(self.remote._ticket['url'], 'https://remote.example.invalid/?pair=pair-ticket')
