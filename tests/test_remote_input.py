import unittest
from unittest.mock import Mock,patch
from types import SimpleNamespace
import time
import test_remote_routes
from nx.remote_input import absolute,dispatch,execute,keys


class InputTests(unittest.TestCase):
    def test_virtual_bounds(self):
        for x,y in ((-1,0),(2880,0),(0,-1441),(0,1920)):
            with self.assertRaises(PermissionError):
                absolute(x,y,(0,-1440,2880,3360))
        self.assertEqual(absolute(-10,-10,(-10,-10,100,100)),(327,327))

    def test_partial_release_only_held_prefix(self):
        events=keys(dict(type='key',value='Ctrl+C'))
        for n,expected in [(0,[]),(1,[17]),(2,[67,17]),(3,[17])]:
            calls=[]
            with self.assertRaises(PermissionError):
                dispatch(events,lambda batch:calls.append(batch) or n)
            self.assertEqual([e.data.key.vk for e in calls[1]] if n else [],expected)
        self.assertEqual(len(keys(dict(type='text',value='🙂'))),4)

    def test_unverified_never_injects(self):
        now=time.monotonic()
        g=SimpleNamespace(item=(1,),bounds=((0,0,20,20),),lease='l',wid='w',epoch=1,frames={2:now},used=now,seq=0)
        msg=dict(type='tap',value='left',windowId='w',leaseId='l',seq=1,frameId=2,epoch=1)
        with patch('nx.remote_input.dispatch') as inject,patch('nx.remote_input.win32gui.GetCursorPos',return_value=(20,20)):
            with patch('nx.remote_input.check',side_effect=PermissionError),self.assertRaises(PermissionError):
                execute(g,msg)
            with patch('nx.remote_input.check'),self.assertRaises(PermissionError):
                execute(g,msg)
            g.lease=None
            with self.assertRaises(PermissionError):
                execute(g,msg)
            inject.assert_not_called()
