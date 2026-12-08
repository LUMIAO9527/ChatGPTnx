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

    def test_switch_quiesces_the_bridge_and_keeps_remote_settings(self):
        self.assertTrue(self.remote.request('toggle')['enabled'])
        with patch.object(self.remote, '_close_children') as stop_bridge:
            with self.remote.account_change():
                stop_bridge.assert_called_once_with()
                self.assertEqual(self.remote.request()['reason'], 'switching')
                self.assertIn('error', self.remote.request('pair'))
        self.assertNotEqual(self.remote.request()['reason'], 'switching')
        restarted = Remote(self.paths)
        self.assertTrue(restarted.enabled)
        self.assertEqual(restarted.port, self.remote.port)
        self.assertEqual(restarted.host_id, self.remote.host_id)

    def test_ordinary_desktop_reports_unshared_and_cannot_issue_a_ticket(self):
        self.assertTrue(self.remote.request('toggle')['enabled'])
        with patch.object(self.remote, '_admin', return_value={'accountReady':False,'devices':[]}) as admin:
            status = self.remote.request(desktop_running=True)
            self.assertEqual(status['desktop'],'unshared')
            self.assertEqual(set(status['routes']),{'tailscale','wifi'})
            self.assertIn('error',self.remote.request('pair',{'mode':'wifi'},desktop_running=True))
            self.assertFalse(any(call.args and call.args[0]=='/v1/pair' for call in admin.call_args_list))

    def test_new_pairing_always_follows_nx_account_switches(self):
        self.remote._origin = 'https://remote.example.invalid'
        with patch.object(self.remote, '_status', return_value={'reason': 'ready'}):
            with patch.object(self.remote, '_admin', return_value={'ticket': 'pair-ticket', 'expiresIn': 120}) as admin:
                self.remote._issue()
        admin.assert_called_once_with('/v1/pair', {'action': 'ticket', 'followAccount': True})
        self.assertEqual(self.remote._ticket['url'], 'https://remote.example.invalid/?pair=pair-ticket')
