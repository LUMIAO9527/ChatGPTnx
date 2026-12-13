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

    def test_own_ticks_and_local_takeover(self):
        now = time.monotonic()
        g = SimpleNamespace(item=(1,2),bounds=((10,20,100,80),),lease='l',wid='w',epoch=1,
                            frames={2:now},used=now,seq=0,baseline=50,pending_ticks=[],check=Mock())
        msg = dict(windowId='w',leaseId='l',frameId=2,epoch=1,value='left')
        def gui_info(tid, ptr):
            ptr._obj.active = ptr._obj.focus = 1
            return True
        with (patch('nx.remote_input.u') as user,
              patch('nx.remote_input.win32gui.GetForegroundWindow',return_value=1),
              patch('nx.remote_input.win32gui.GetCursorPos',side_effect=[
                  (50,50),(51,51),(51,51),(109,99),(109,99),(10,20),
                  (10,20),(10,20),(10,20),(10,20)]),
              patch('nx.remote_input.win32api.GetTickCount',side_effect=[60,70,80,90]),
              patch('nx.remote_input.win32api.GetLastInputInfo',
                    side_effect=[50,50,60,70,70,70,80,90,91])):
            user.GetThreadDpiAwarenessContext.return_value = -4
            user.WindowFromPoint.return_value = 1
            user.GetGUIThreadInfo.side_effect = gui_info
            user.GetAncestor.return_value = 1
            user.GetAsyncKeyState.return_value = 0
            user.GetSystemMetrics.side_effect = lambda i:(0,0,800,600)[i-76]
            user.SendInput.side_effect = lambda n,batch,size:n
            for seq,delta in enumerate((1,9000,-9000),1):
                execute(g,dict(msg,type='move',seq=seq,dx=delta,dy=delta))
            execute(g,dict(msg,type='tap',seq=4))
            self.assertEqual(g.seq,4)
            self.assertEqual(g.lease,'l')
            with self.assertRaises(PermissionError):
                execute(g,dict(msg,type='move',seq=5,dx=1,dy=1))
            self.assertEqual(user.SendInput.call_count,4)
            self.assertEqual([call.args[1][0].data.mouse.time for call in user.SendInput.call_args_list],
                             [60,70,80,90])
