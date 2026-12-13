from ipaddress import IPv4Address, ip_network
import json
from pathlib import Path
import os
import sys
import tempfile
from types import SimpleNamespace
import time
import unittest
from unittest.mock import Mock, patch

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
        link = SimpleNamespace(ip=IPv4Address('192.0.2.10'), network=ip_network('192.0.2.0/24'))
        self.remote._wifi_link = link
        self.remote._wifi = SimpleNamespace(origin='https://192.0.2.10:8767', subnet=link.network,
                                            server_address=('192.0.2.10', 8767))
        self.remote._wifi_reason = 'ready'
        state = {'accountReady': False, 'pairingReady': True, 'devices': [], 'ticketPending': True}
        ticket = {'ticket': 'pair-ticket', 'expiresIn': 120}
        with patch.object(self.remote, '_admin', side_effect=[state, ticket, state]) as admin:
            result = self.remote.request('pair', {'mode': 'wifi'}, desktop_running=True)
        admin.assert_any_call('/v1/pair', {'action': 'ticket', 'followAccount': True})
        self.assertEqual(result['desktop'], 'unshared')
        self.assertTrue(result['pairingReady'])
        self.assertEqual(result['pair']['url'], 'https://192.0.2.10:8767/?pair=pair-ticket&mode=wifi&prefix=24')
        self.assertTrue(result['pair']['qr'].startswith('data:image/png;base64,'))


@unittest.skipUnless(os.name == 'nt', 'Windows Remote lifecycle')
class LanListenerTests(unittest.TestCase):
    """Windows asks for a firewall rule whenever a new build listens on a LAN
    address, so the LAN port may only open for a phone that pairs over Wi-Fi."""

    def setUp(self):
        self.root = tempfile.TemporaryDirectory()
        self.addCleanup(self.root.cleanup)
        root = Path(self.root.name)
        self.paths = Paths(root, root / 'profile', root / 'resources')
        self.remote = Remote(self.paths)
        self.remote.adapter.parent.mkdir(parents=True)
        self.remote.adapter.touch()
        self.link = SimpleNamespace(ip=IPv4Address('192.0.2.10'),
                                    network=ip_network('192.0.2.0/24'))
        self.assertTrue(self.remote.request('toggle')['enabled'])

    def poll(self):
        with patch('nx.remote.wifi_interface', return_value=self.link), \
                patch.object(self.remote, '_bridge_port', return_value=45123), \
                patch.object(self.remote, '_listen_wifi') as listen:
            self.remote._next_aux = 0.
            self.remote._poll_aux()
        return listen

    def listen_fake(self):
        """A stand-in listener with a recording close(), as PairProxy provides."""
        closed = Mock()
        self.remote._wifi = SimpleNamespace(close=closed, server_address=('192.0.2.10', 8767),
                                           subnet=self.link.network)
        return closed

    @staticmethod
    def authority(*devices, pending=False, account_ready=True):
        return {'accountReady': account_ready, 'pairingReady': True, 'ticketPending': pending,
                'devices': [{'id': name, 'name': name} for name in devices]}

    def test_startup_without_a_wifi_phone_never_binds_the_lan_port(self):
        self.poll().assert_not_called()
        status = self.remote.request()
        self.assertFalse(status['wifiListening'])
        self.assertEqual(status['routes']['wifi'], 'ready')
        self.assertFalse(self.remote._wifi_demand())

    def test_an_explicit_wifi_code_opens_the_port_and_a_lapsed_one_closes_it(self):
        self.remote._wifi_want_until = time.monotonic() + 60
        self.poll().assert_called_once_with(self.link, 45123)
        self.assertTrue(self.remote._wifi_demand())
        # A code the person asked for keeps the port; once it lapses, the next
        # sweep closes the listener instead of binding it again.
        self.remote._wifi_want_until = time.monotonic() - 1
        closed = Mock()
        self.remote._wifi = SimpleNamespace(close=closed, server_address=('192.0.2.10', 8767),
                                            subnet=self.link.network)
        self.assertFalse(self.remote._wifi_demand())
        self.poll().assert_not_called()
        closed.assert_called_once_with()
        self.assertIsNone(self.remote._wifi)

    def test_a_wifi_paired_phone_is_remembered_across_restarts(self):
        self.remote._ticket = {'mode': 'wifi', 'expiresAt': int(time.time()) + 100}
        self.remote._set_devices({'devices': [{'id': 'pad', 'name': '平板'}], 'ticketPending': False})
        self.assertEqual(self.remote._wifi_devices, {'pad'})
        restarted = Remote(self.paths)
        self.assertEqual(restarted._wifi_devices, {'pad'})
        with patch('nx.remote.wifi_interface', return_value=self.link), \
                patch.object(restarted, '_bridge_port', return_value=45123), \
                patch.object(restarted, '_listen_wifi') as listen:
            restarted._next_aux = 0.
            restarted._poll_aux()
        listen.assert_called_once_with(self.link, 45123)

    def test_a_tailscale_only_pairing_never_marks_a_lan_device(self):
        self.remote._ticket = {'mode': 'tailscale', 'expiresAt': int(time.time()) + 100}
        self.remote._set_devices({'devices': [{'id': 'phone', 'name': '手机'}], 'ticketPending': False})
        self.assertEqual(self.remote._wifi_devices, set())
        saved = json.loads(self.remote.settings.read_text(encoding='utf-8'))
        self.assertEqual(saved['wifiDevices'], [])
        self.poll().assert_not_called()

    def test_revoking_the_last_wifi_phone_closes_the_lan_port(self):
        self.remote._wifi_devices = {'pad'}
        closed = Mock()
        self.remote._wifi = SimpleNamespace(close=closed, server_address=('192.0.2.10', 8767),
                                           subnet=self.link.network)
        self.remote._ticket = None
        self.remote._set_devices({'devices': [], 'ticketPending': False})
        self.assertEqual(self.remote._wifi_devices, set())
        self.poll().assert_not_called()
        closed.assert_called_once_with()
        self.assertIsNone(self.remote._wifi)

    def test_recheck_clears_the_backoff_and_keeps_the_port_closed(self):
        self.remote._retry_at = time.monotonic() + 60
        self.remote._wifi_check_at = time.monotonic() + 60
        self.remote._next_aux = time.monotonic() + 60
        result = self.remote.request('recheck')
        self.assertEqual(self.remote._retry_at, 0.)
        self.assertEqual(self.remote._wifi_check_at, 0.)
        self.assertEqual(self.remote._next_aux, 0.)
        self.assertFalse(result['wifiListening'])

    def test_disabling_remote_releases_every_wifi_listener(self):
        self.remote._wifi_devices = {'pad'}
        self.poll()
        closed = Mock()
        self.remote._wifi = SimpleNamespace(close=closed, server_address=('192.0.2.10', 8767),
                                           subnet=self.link.network)
        self.remote._ticket = None
        self.assertFalse(self.remote.request('toggle')['enabled'])
        closed.assert_called_once_with()
        # The roster survives: re-enabling must be able to listen for the phone
        # that paired over Wi-Fi without pairing it again.
        self.assertEqual(self.remote._wifi_devices, {'pad'})
        self.assertFalse(Remote(self.paths).wifi_listening())

    def test_revoking_the_last_wifi_phone_closes_the_lan_port_at_once(self):
        self.remote._wifi_devices = {'pad'}
        closed = self.listen_fake()
        with patch.object(self.remote, '_admin', return_value=self.authority()):
            result = self.remote.request('revoke', {'deviceId': 'pad'})
        closed.assert_called_once_with()
        self.assertFalse(result['wifiListening'])
        self.assertTrue(result['deviceManagementReady'])
        self.assertEqual(self.remote._wifi_devices, set())
        self.assertEqual(json.loads(self.remote.settings.read_text(encoding='utf-8'))['wifiDevices'], [])

    def test_revoking_one_of_two_wifi_phones_keeps_listening(self):
        self.remote._wifi_devices = {'pad', 'phone'}
        closed = self.listen_fake()
        with patch.object(self.remote, '_admin', return_value=self.authority('phone')):
            result = self.remote.request('revoke', {'deviceId': 'pad'})
        closed.assert_not_called()
        self.assertTrue(result['wifiListening'])
        self.assertEqual(self.remote._wifi_devices, {'phone'})

    def test_closing_the_pairing_code_clears_the_request_and_the_port(self):
        self.remote._wifi_want_until = time.monotonic() + 600
        closed = self.listen_fake()
        self.remote._ticket = {'mode': 'wifi', 'expiresAt': int(time.time()) + 120,
                               'url': 'https://192.0.2.10:8767/?pair=t', 'qr': 'data:image/png;base64,x'}
        with patch.object(self.remote, '_admin', return_value=self.authority()) as admin:
            result = self.remote.request('close')
        admin.assert_any_call(payload={'action': 'cancelTicket'})
        closed.assert_called_once_with()
        self.assertIsNone(self.remote._ticket)
        self.assertEqual(self.remote._wifi_want_until, 0.)
        self.assertFalse(result['wifiListening'])
        self.assertFalse(self.remote._wifi_demand())

    def test_an_expired_wifi_code_closes_the_port_without_waiting_for_a_poll(self):
        self.remote._wifi_want_until = time.monotonic() + 600
        closed = self.listen_fake()
        self.remote._ticket = {'mode': 'wifi', 'expiresAt': int(time.time()) - 1,
                               'url': 'https://192.0.2.10:8767/?pair=t', 'qr': 'data:image/png;base64,x'}
        self.remote._forget_expired_ticket()
        closed.assert_called_once_with()
        self.assertIsNone(self.remote._ticket)
        self.assertFalse(self.remote.wifi_listening())
        self.assertFalse(self.remote._wifi_demand())

    def test_status_notices_an_expired_code_and_settles_the_port(self):
        self.remote._wifi_want_until = time.monotonic() + 600
        closed = self.listen_fake()
        self.remote._ticket = {'mode': 'wifi', 'expiresAt': int(time.time()) - 1,
                               'url': 'u', 'qr': 'q'}
        with patch.object(self.remote, '_admin', return_value=self.authority()):
            status = self.remote.request()
        closed.assert_called_once_with()
        self.assertFalse(status['wifiListening'])
        self.assertIsNone(status['pair'])

    def test_a_tailscale_code_releases_the_wifi_port(self):
        self.remote._origin = 'https://device.ts.net:10000'
        self.remote._ready = True
        self.remote._wifi_want_until = time.monotonic() + 600
        closed = self.listen_fake()
        self.remote._ticket = {'mode': 'wifi', 'expiresAt': int(time.time()) + 120, 'url': 'u', 'qr': 'q'}
        answers = [self.authority(), {'ticket': 'pair-ticket', 'expiresIn': 120},
                   self.authority(pending=True)]
        with patch.object(self.remote, '_admin', side_effect=answers):
            result = self.remote.request('pair', {'mode': 'tailscale'})
        closed.assert_called_once_with()
        self.assertEqual(self.remote._wifi_want_until, 0.)
        self.assertEqual(result['pair']['mode'], 'tailscale')
        self.assertFalse(result['wifiListening'])

    def test_a_failed_cancel_still_ends_the_broken_code_window(self):
        # A cancel that fails while a Wi-Fi phone is paired must still drop the
        # temporary window; otherwise revoking that phone later leaves the port
        # listening for ten more minutes.
        self.remote._wifi_devices = {'pad'}
        closed = self.listen_fake()
        self.remote._wifi_want_until = time.monotonic() + 600
        self.remote._ticket = {'mode': 'wifi', 'expiresAt': int(time.time()) + 120,
                               'url': 'u', 'qr': 'q'}
        with patch.object(self.remote, '_admin', side_effect=OSError('upstream down')):
            result = self.remote.request('close')
        self.assertIn('error', result)
        self.assertEqual(self.remote._wifi_want_until, 0.)
        closed.assert_not_called()
        self.assertTrue(self.remote.wifi_listening())
        with patch.object(self.remote, '_admin', return_value=self.authority()):
            revoked = self.remote.request('revoke', {'deviceId': 'pad'})
        closed.assert_called_once_with()
        self.assertFalse(revoked['wifiListening'])
        self.assertEqual(self.remote._wifi_devices, set())

    def test_a_ticket_without_a_usable_lifetime_releases_the_lan_port(self):
        for answer in ({'ticket': 'pair-ticket'}, {'ticket': 'pair-ticket', 'expiresIn': 'soon'}):
            with self.subTest(answer=answer):
                remote = Remote(self.paths)
                remote.enabled = True
                remote._origin = 'https://device.ts.net:10000'
                remote._ready = True
                remote._wifi_link = self.link
                closed = Mock()
                remote._wifi = SimpleNamespace(close=closed, server_address=('192.0.2.10', 8767),
                                               subnet=self.link.network)
                with patch.object(remote, '_admin', side_effect=[self.authority(), answer]), \
                        patch.object(remote, '_open_wifi', return_value=True):
                    result = remote.request('pair', {'mode': 'wifi'})
                self.assertIn('error', result)
                closed.assert_called_with()
                self.assertEqual(remote._wifi_want_until, 0.)
                self.assertIsNone(remote._ticket)
                self.assertFalse(remote.wifi_listening())
                remote._close_children()

    def test_a_bridge_restart_keeps_the_persisted_wifi_roster(self):
        self.remote._wifi_devices = {'pad'}
        self.remote._remember_wifi_devices()
        self.remote._close_children()
        self.assertEqual(self.remote._wifi_devices, {'pad'})
        restarted = Remote(self.paths)
        self.assertEqual(restarted._wifi_devices, {'pad'})
        with patch('nx.remote.wifi_interface', return_value=self.link), \
                patch.object(restarted, '_bridge_port', return_value=45123), \
                patch.object(restarted, '_listen_wifi') as listen:
            restarted._next_aux = 0.
            restarted._poll_aux()
        listen.assert_called_once_with(self.link, 45123)

    def test_a_completed_wifi_pairing_ends_the_temporary_request(self):
        # Issue a code, have a phone join it, then revoke that phone at once:
        # the leftover request window must not keep the LAN port for 600s.
        self.remote._wifi_want_until = time.monotonic() + 600
        closed = self.listen_fake()
        self.remote._ticket = {'mode': 'wifi', 'expiresAt': int(time.time()) + 120,
                               'url': 'https://192.0.2.10:8767/?pair=t', 'qr': 'data:image/png;base64,x'}
        with patch.object(self.remote, '_admin',
                          return_value=self.authority('pad', pending=False)):
            paired = self.remote.request()
        self.assertEqual(self.remote._wifi_devices, {'pad'})
        self.assertEqual(self.remote._wifi_want_until, 0.)
        self.assertIsNone(paired['pair'])
        self.assertFalse(closed.called)
        with patch.object(self.remote, '_admin', return_value=self.authority()):
            revoked = self.remote.request('revoke', {'deviceId': 'pad'})
        closed.assert_called_once_with()
        self.assertFalse(revoked['wifiListening'])
        self.assertEqual(self.remote._wifi_devices, set())

    def test_a_failed_upstream_call_still_releases_the_lan_port(self):
        def fresh():
            remote = Remote(self.paths)
            remote.enabled = True
            remote._origin = 'https://device.ts.net:10000'
            remote._ready = True
            remote._wifi_link = self.link
            closed = Mock()
            remote._wifi = SimpleNamespace(close=closed, server_address=('192.0.2.10', 8767),
                                          subnet=self.link.network)
            remote._wifi_want_until = time.monotonic() + 600
            remote._ticket = {'mode': 'wifi', 'expiresAt': int(time.time()) + 120,
                              'url': 'u', 'qr': 'q'}
            return remote, closed

        # 1. The upstream cancel fails.
        remote, closed = fresh()
        with patch.object(remote, '_admin', side_effect=OSError('upstream down')):
            result = remote.request('close')
        self.assertIn('error', result)
        closed.assert_called_with()
        self.assertEqual(remote._wifi_want_until, 0.)
        self.assertFalse(remote.wifi_listening())
        self.assertIsNone(remote._ticket)
        remote._close_children()

        # 2. Issuing the Wi-Fi ticket fails after the port opened.
        remote, closed = fresh()
        remote._ticket = None
        with patch.object(remote, '_admin',
                          side_effect=[self.authority(), OSError('upstream down')]), \
                patch.object(remote, '_open_wifi', return_value=True):
            result = remote.request('pair', {'mode': 'wifi'})
        self.assertIn('error', result)
        closed.assert_called_with()
        self.assertEqual(remote._wifi_want_until, 0.)
        self.assertIsNone(remote._ticket)
        remote._close_children()

        # 3. The port itself cannot open: no request may outlive the failure.
        remote, closed = fresh()
        remote._ticket = None
        with patch.object(remote, '_admin', return_value=self.authority()), \
                patch.object(remote, '_open_wifi', return_value=False):
            result = remote.request('pair', {'mode': 'wifi'})
        self.assertIn('error', result)
        closed.assert_called_with()
        self.assertEqual(remote._wifi_want_until, 0.)
        remote._close_children()
