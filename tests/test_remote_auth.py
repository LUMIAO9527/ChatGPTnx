import unittest
from test_remote_routes import fixture
from nx.remote_auth import Auth


class AuthTests(unittest.TestCase):
    def setUp(self):
        self.a=Auth()
        self.data={'ticket':self.a.issue('wifi','http://test').split('=')[1]}
        self.args=('wifi','http://test','ip','ua')

    def test_two_claimants_only_approved_proof_wins(self):
        first,_=self.a.pair(self.data,*self.args)
        second,_=self.a.pair(self.data,*self.args)
        self.assertTrue(self.a.alert)
        self.a.decide(second['id'],True)
        with self.assertRaises(PermissionError):
            self.a.pair(first,*self.args)
        session,secret=self.a.pair(second,*self.args)
        self.assertFalse(session['write'])
        with self.assertRaises(PermissionError):
            self.a.pair(second,*self.args)
        with self.assertRaises(PermissionError):
            self.a.session('tailscale',secret)
        session['end']=0
        with self.assertRaises(PermissionError):
            self.a.session('wifi',secret)

    def test_deny_expiry_and_rotation(self):
        first,_=self.a.pair(self.data,*self.args)
        self.a.decide(first['id'],False)
        with self.assertRaises(PermissionError):
            self.a.pair(first,*self.args)
        self.a.issue('wifi','http://test')
        with self.assertRaises(PermissionError):
            self.a.pair(self.data,*self.args)
        self.a.ticket['expiresAt']=0
        self.a.expire()
        self.assertIsNone(self.a.ticket)
