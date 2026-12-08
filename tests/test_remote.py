from ipaddress import ip_network
from pathlib import Path
import os
import sys
import tempfile
from types import SimpleNamespace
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

    def test_legacy_bridge_needs_a_desktop_account_to_issue_a_ticket(self):
        self.assertTrue(self.remote.request('toggle')['enabled'])
        with patch.object(self.remote, '_admin', return_value={
                'accountReady': False, 'devices': [], 'ticketPending': False}) as admin:
            status = self.remote.request(desktop_running=True)
            self.assertEqual(status['desktop'],'unshared')
            self.assertTrue(status['deviceManagementReady'])
            self.assertFalse(status['pairingReady'])
            self.assertEqual(set(status['routes']),{'tailscale','wifi'})
            self.assertIn('error',self.remote.request('pair',{'mode':'wifi'},desktop_running=True))
            self.assertFalse(any(call.args and call.args[0]=='/v1/pair' for call in admin.call_args_list))

    def test_wifi_can_issue_a_host_ticket_without_a_desktop_account(self):
        self.assertTrue(self.remote.request('toggle')['enabled'])
        self.remote._wifi_reason = 'ready'
        self.remote._wifi = SimpleNamespace(origin='https://192.0.2.10:8767', subnet=ip_network('192.0.2.0/24'))
        state = {'accountReady': False, 'pairingReady': True, 'devices': [], 'ticketPending': True}
        ticket = {'ticket': 'pair-ticket', 'expiresIn': 120}
        with patch.object(self.remote, '_admin', side_effect=[state, ticket, state]) as admin:
            result = self.remote.request('pair', {'mode': 'wifi'}, desktop_running=True)
        admin.assert_any_call('/v1/pair', {'action': 'ticket', 'followAccount': True})
        self.assertEqual(result['desktop'], 'unshared')
        self.assertTrue(result['pairingReady'])
        self.assertEqual(result['pair']['url'], 'https://192.0.2.10:8767/?pair=pair-ticket&mode=wifi&prefix=24')
        self.assertTrue(result['pair']['qr'].startswith('data:image/png;base64,'))
