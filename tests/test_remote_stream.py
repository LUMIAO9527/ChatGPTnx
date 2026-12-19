import os
import unittest
import json
from unittest.mock import Mock, patch
from PIL import Image
from test_remote_routes import fixture
from nx.remote_control import Authority
from nx.remote_stream import Streams, packet

TERMINAL = r'C:\Program Files\WindowsApps\Microsoft.WindowsTerminal\WindowsTerminal.exe'
VAULT = r'C:\Users\someone\Downloads\vault.exe'


class StreamTests(unittest.TestCase):
    def textured_image(self,height):
        import random
        image = Image.new('RGB',(1920,1080))
        noise = random.Random(19).randbytes(1920*height)
        image.paste(Image.frombytes('L',(1920,height),noise))
        return image

    def test_oversized_jpeg_preserves_bounded_q60_retry(self):
        import io
        image = self.textured_image(800)
        high, fitted = packet(image,{},1280,with_status=True)
        self.assertFalse(fitted)
        self.assertLessEqual(len(high)+16,256*1024)
        end = 4+int.from_bytes(high[:4],'big')
        self.assertEqual(json.loads(high[4:end])['encoded'],[960,540])
        expected = image.copy()
        expected.thumbnail((1280,1280))
        expected.thumbnail((960,960))
        out = io.BytesIO()
        expected.save(out,'JPEG',quality=60)
        self.assertEqual(high[end:],out.getvalue())
        self.assertEqual(image.size,(1920,1080))

    def static_stream(self, delays, image=None):
        from contextlib import nullcontext
        from nx.remote_windows import Grant
        r = Mock(lock=nullcontext(),changes=False)
        g = r.grant = Grant.__new__(Grant)
        ws = Mock()
        g.session = ws.session = {'channels':{'/v2/control':object()}}
        g.item,g.wid,g.frames = (1,),'w',{}
        g.check_identity = Mock()
        g.authority = Authority()
        g.bounds = g.stream = None
        image = image or Image.new('RGB',(1920,1080))
        rect = (0,0,*image.size)
        clock = Mock()
        now = 100.
        clock.monotonic.side_effect = lambda:now
        def advance(seconds):
            nonlocal now
            now += seconds
            self.assertLess(now,140)
        clock.sleep.side_effect = advance
        sent = []
        def send(data):
            header = json.loads(data[4:4+int.from_bytes(data[:4],'big')])
            sent.append((now,header['encoded'][0]))
            self.assertLessEqual(len(data)+16,256*1024)
        def ack(timeout):
            advance(delays[len(sent)-1])
            if len(sent)==len(delays):
                g.stream = None
            return json.dumps({'ack':len(sent)})
        ws.send.side_effect,ws.recv.side_effect = send,ack
        frames = iter([(image,1)])
        with (patch('nx.remote_stream.observe'),patch('nx.remote_stream.threading.Thread'),
              patch('nx.remote_stream.time',clock),
              patch('nx.remote_stream.capture',return_value=nullcontext(lambda:next(frames,None))),
              patch('nx.remote_stream.geometry',return_value=(rect,rect,96)),
              patch('nx.remote_windows.geometry',return_value=(rect,rect,96))):
            Streams.frames(r,ws,{'windowId':'w'})
        return sent

    def test_static_jpeg_requires_sustained_fast_ack(self):
        sent = self.static_stream([.04]*47)
        self.assertEqual([w for _,w in sent],[960]*46+[1280])
        for (a,_),(b,_) in zip(sent,sent[1:]):
            self.assertAlmostEqual(b-a,.75,delta=.016)

    def test_late_bandwidth_drop_after_upshift(self):
        sent = self.static_stream([.04]*46+[.493,.657,.04])
        self.assertEqual([w for _,w in sent[-4:]],[960,1280,960,720])

    def test_static_jpeg_limits_slow_ack(self):
        sent = self.static_stream([.04,.55]+[.04]*8)
        self.assertEqual([w for _,w in sent],[960,960,720]+[960]*7)
        self.assertEqual([w for _,w in self.static_stream([.12,.2,.6,.6])],[960,960,960,720])

    def test_static_jpeg_byte_budget(self):
        dense = self.static_stream([.02]*4,self.textured_image(800))
        self.assertEqual([w for _,w in dense],[960]*4)
        medium = self.static_stream([.02]*5,self.textured_image(550))
        self.assertEqual([w for _,w in medium],[960]*5)

    def test_static_cache_recovers_resolution(self):
        image = Image.new('RGB',(1920,1080))
        for edge in (720,960,1280):
            data = packet(image,{},edge)
            length = int.from_bytes(data[:4],'big')
            self.assertEqual(json.loads(data[4:4+length])['encoded'][0],edge)
            self.assertEqual(image.size,(1920,1080))

    def test_empty_window_list_always_explains_itself(self):
        import time
        with fixture() as r:
            s = dict(device='p',write=True,seen=time.time(),end=time.time()+100,channels={})
            r.supported = True
            with patch('nx.remote_stream.unlocked'), patch('nx.remote_stream.catalogue',return_value={}):
                self.assertEqual(r.window_choices(s),{})
                self.assertEqual(s['windowsNote'],'empty')
            with patch('nx.remote_stream.unlocked',side_effect=PermissionError):
                self.assertEqual(r.window_choices(s),{})
                self.assertEqual(s['windowsNote'],'locked')
            with patch('nx.remote_stream.unlocked'), patch('nx.remote_stream.catalogue',side_effect=OSError):
                self.assertEqual(r.window_choices(s),{})
                self.assertEqual(s['windowsNote'],'error')
            r.supported = False
            r.window_choices(s)
            self.assertEqual(s['windowsNote'],'console_only')
            r.supported = True
            s['write'] = False
            r.window_choices(s)
            self.assertEqual(s['windowsNote'],'readonly')
            s['write'] = True
            s['windowsStopped'] = True
            r.window_choices(s)
            self.assertEqual(s['windowsNote'],'stopped')
            s.pop('windowsStopped')
            r.changes = 2
            with patch('nx.remote_stream.unlocked',side_effect=PermissionError):
                r.window_choices(s)
            self.assertEqual(s['windowsNote'],'busy')
            r.changes = 0

    def test_refresh_command_recomputes_and_forces_a_new_list(self):
        import time
        with fixture() as r:
            r.supported = True
            s = dict(device='p',write=True,seen=time.time(),end=time.time()+100,channels={})
            item = (11,1,4242,0,'Terminal',TERMINAL)
            with patch('nx.remote_stream.unlocked'), patch(
                    'nx.remote_stream.catalogue',return_value={'w':item}) as found:
                self.assertEqual(r.command(s,dict(type='windows'))['type'],'pong')
                self.assertTrue(s.pop('refresh'))
                self.assertEqual(found.call_count,1)
                self.assertEqual(s['windowsNote'],'')
                r.command(s,dict(type='hideWindows'))
                self.assertNotIn('choices',s)
                self.assertNotIn('windowsNote',s)

    def test_encrypted_list_drops_icons_before_exceeding_relay_limit(self):
        import json
        from nx.remote_stream import encode_control
        rows = [dict(id=str(i),label='窗口',iconPng='A'*1200) for i in range(24)]
        state = dict(type='list',windows=rows,status={'name':'额'*2000})
        raw = encode_control(state)
        self.assertLessEqual(len(raw.encode())+16,32768)
        result = json.loads(raw)
        self.assertEqual(result['status'],state['status'])
        self.assertEqual(len(result['windows']),len(rows))
        self.assertIn('iconPng',result['windows'][0])
        self.assertNotIn('iconPng',result['windows'][-1])
        self.assertIn('iconPng',rows[-1])

    def test_iconless_overflow_preserves_active_window_and_complete_rows(self):
        import json
        from nx.remote_stream import encode_control
        rows = [dict(id=str(i),label='窗口'*25) for i in range(200)]
        state = dict(type='list',windows=rows,status=dict(accounts=[]))
        raw = encode_control(state,'199')
        self.assertLessEqual(len(raw.encode())+16,32768)
        result = json.loads(raw)
        self.assertTrue(result['truncated'])
        self.assertIn(rows[-1],result['windows'])
        self.assertTrue(all(row in rows for row in result['windows']))
        self.assertEqual(rows[0]['id'],'0')
        state['status']['accounts'] = ['x'*40000]
        result = json.loads(encode_control(state,'199'))
        self.assertEqual(result['status']['accounts'],[])
        self.assertIn(rows[-1],result['windows'])
        state['status']['current'] = 'x'*40000
        result = json.loads(encode_control(state,'199'))
        self.assertTrue(result['stopped'])
        self.assertEqual(result['windows'],[])

    def test_icons_follow_catalogue_permission_and_expire_with_targets(self):
        item = (11,1,4242,0,'Terminal',TERMINAL)
        with fixture() as r, patch('nx.remote_stream.unlocked'), patch(
                'nx.remote_stream.catalogue',return_value={'w':item}) as found, patch(
                'nx.remote_stream.window_icon',return_value='png') as icon:
            r.supported = True
            s = dict(write=False)
            r.window_choices(s)
            icon.assert_not_called()
            s['write'] = True
            r.window_choices(s)
            self.assertEqual(s['icons'],{'w':'png'})
            r.window_choices(s)
            icon.assert_called_once_with(item)
            found.return_value = {}
            r.window_choices(s)
            self.assertEqual(s['icons'],{})

    def test_phone_labels_are_application_names_never_paths(self):
        from nx.remote_stream import window_rows
        choices = {'a':(1,2,3,4,'Chrome',r'C:\Program Files\Google\Chrome\Application\chrome.exe'),
                   'b':(5,6,7,8,'Vault',r'C:\Users\someone\Downloads\vault.exe')}
        rows = window_rows(choices)
        self.assertEqual([row['label'] for row in rows],['Chrome · 1','Vault · 2'])
        for row in rows:
            self.assertNotIn(os.sep,row['label'])
            self.assertNotIn('\\',row['label'])
            self.assertNotIn('/',row['label'])
            self.assertNotIn('program files',row['label'].lower())

    def test_user_installations_are_selectable_after_pairing(self):
        with fixture() as r:
            r.supported = True
            s = dict(write=True)
            items = {'v':(11,1,4242,0,'Custom',r'D:\Portable\Custom.exe'),
                     'o':(12,2,4243,0,'Orca',r'C:\Users\me\AppData\Local\Programs\Orca\orca.exe')}
            with patch('nx.remote_stream.unlocked'), patch('nx.remote_stream.catalogue',return_value=items):
                self.assertEqual(r.window_choices(s),items)
                self.assertNotIn('windowApps',r.request())

    def test_mainstream_apps_are_listed_without_a_prompt(self):
        import time
        with fixture() as r:
            r.supported = True
            s = dict(device='p',write=True,seen=time.time(),end=time.time()+100,channels={})
            item = (11,1,4242,0,'Terminal',TERMINAL)
            with patch('nx.remote_stream.unlocked'), patch(
                    'nx.remote_stream.catalogue',return_value={'t':item}):
                self.assertEqual(r.window_choices(s),{'t':item})

    @patch('nx.remote_stream.observe',lambda *args:None)
    def test_resize_continues_same_stream(self):
        from contextlib import nullcontext
        from nx.remote_windows import Grant
        r = Mock(lock=nullcontext(), changes=False)
        g = r.grant = Grant.__new__(Grant)
        ws = Mock()
        g.session = ws.session = {'channels':{'/v2/control':object()}}
        g.item, g.wid, g.frames = (1,), 'w', {}
        g.check_identity = Mock()
        g.authority = Authority()
        g.bounds = g.stream = None
        r.live = Mock()
        sizes = [(300,200),(400,300)]
        def geometry(hwnd,size):
            if size!=sizes[ws.send.call_count]:
                raise PermissionError
            return ((0,0,*size),(0,0,*size),96)
        def ack(timeout):
            n = ws.send.call_count
            if n==1:
                g.authority.issue(0,g.authority.protection,False)
            else:
                g.stream = None
            return json.dumps({'ack':n})
        ws.recv.side_effect = ack
        latest = Mock(side_effect=[(Image.new('RGB',size),1) for size in sizes])
        with patch('nx.remote_stream.capture',return_value=nullcontext(latest)), \
             patch('nx.remote_stream.geometry',geometry), patch('nx.remote_windows.geometry',geometry):
            Streams.frames(r,ws,{'windowId':'w'})
        packets = [call.args[0] for call in ws.send.call_args_list]
        headers = [json.loads(p[4:4+int.from_bytes(p[:4],'big')]) for p in packets]
        self.assertNotEqual(headers[0]['epoch'],headers[1]['epoch'])
        self.assertEqual(list(g.frames),[2])
        self.assertIsNone(g.lease)
        self.assertIs(r.grant,g)

    @patch('nx.remote_stream.observe',lambda *args:None)
    @patch('nx.remote_stream.threading.Thread')
    def test_jpeg_drops_read_crossing_target_or_epoch(self, thread):
        from contextlib import nullcontext
        from nx.remote_windows import Grant, Display
        rect = (0,0,300,200)
        for case in ('epoch','same-size-target','target-and-epoch','display'):
            with self.subTest(case=case):
                r = Mock(lock=nullcontext(), changes=False)
                g = r.grant = Grant.__new__(Grant)
                ws = Mock()
                g.session = ws.session = {'channels':{'/v2/control':object()}}
                g.item = (Display(1,rect,True),) if case=='display' else (1,)
                g.wid,g.frames,g.authority = 'w',{},Authority()
                g.bounds = g.stream = None
                g.check_identity = Mock()
                g.current_focus = Mock(return_value=True)
                sources, reads = [],[]
                def capture(resources,target,*,monitor,overlay):
                    sources.append((target,monitor))
                    def read():
                        reads.append((target,g.epoch))
                        if len(reads)==1:
                            if case in ('same-size-target','target-and-epoch'):
                                g.item = (2,)
                            if case!='same-size-target':
                                g.reset_geometry()
                        return Image.new('RGB',rect[2:]),len(reads)
                    return nullcontext(read)
                def ack(timeout):
                    g.stream = None
                    return json.dumps({'ack':1})
                ws.recv.side_effect = ack
                with (patch('nx.remote_stream.capture',capture),
                      patch('nx.remote_stream.geometry',return_value=(rect,rect,96)),
                      patch('nx.remote_windows.geometry',return_value=(rect,rect,96))):
                    Streams.frames(r,ws,{'windowId':'w'})
                ws.send.assert_called_once()
                packet = ws.send.call_args.args[0]
                header = json.loads(packet[4:4+int.from_bytes(packet[:4],'big')])
                expected = 2 if case in ('same-size-target','target-and-epoch') else 1
                self.assertEqual(sources,[(1,case=='display'),(expected,case=='display')])
                self.assertEqual(header['timestamp'],2)
                self.assertEqual(reads[-1],(expected,header['epoch']))
                self.assertEqual(list(g.frames),[1])

    def test_phone_selection_is_bound_to_session_and_stop(self):
        from contextlib import nullcontext
        import time
        item = (11,1,4242,0,'Terminal',TERMINAL)
        with fixture() as r, patch('nx.remote_stream.unlocked'), patch(
                'nx.remote_stream.catalogue',return_value={'w':item}), patch(
                'nx.remote_stream.Grant') as grant, patch(
                'nx.remote_stream.capture',return_value=nullcontext(lambda:None)):
            ws = Mock()
            r.supported = True
            s = ws.session = dict(device='p',write=True,seen=time.time(),end=time.time()+100,
                                  mode='wifi',channels={'/v2/control':object(),'/v2/frames':ws})
            r.devices['p'] = dict(id='p',name='手机')
            r.auth.sessions[b'x'] = s
            r.command(s,dict(type='windows'))
            with self.assertRaises(KeyError):
                Streams.frames(r,ws,dict(windowId='unknown'))
            grant.return_value.refresh.side_effect = PermissionError
            with self.assertRaises(PermissionError):
                Streams.frames(r,ws,dict(windowId='w'))
            grant.assert_called_once_with('p','w',item,True,float('inf'))
            r.request('stop')
            self.assertIsNone(r.grant)
            with self.assertRaises(PermissionError):
                Streams.frames(r,ws,dict(windowId='w'))

    def test_frame_contract(self):
        frame=packet(Image.new('RGB',(1920,1080)),dict(epoch='a',frameId=4),960)
        end=4+int.from_bytes(frame[:4],'big')
        self.assertEqual(json.loads(frame[4:end])['encoded'],[960,540])
        self.assertEqual(frame[end:end+2],b'\xff\xd8')

    def test_release_preserves_grant_other_device_busy(self):
        with fixture() as r:
            g=r.grant=Mock(follow=None)
            g.session={}
            self.assertEqual(r.command({},dict(type='acquire'))['type'],'busy')
            r.command(g.session,dict(type='release'))
            g.authority.release.assert_called_once()
            self.assertIs(g,r.grant)
            r.command(g.session,dict(type='leave'))
            self.assertIsNone(g.stream)

    def test_real_control_connection_auth_and_disconnect(self):
        from nx.remote import Remote
        from websockets.sync.client import connect
        with fixture() as r:
            r.control = Remote.control.__get__(r)
            proof,_ = r.pair({'ticket':r.url.split('=')[1]},'wifi',r.origin,'local','test')
            r.request('allow',dict(id=proof['id']))
            _,token = r.pair(proof,'wifi',r.origin,'local','test')
            session = r.auth.session('wifi',token)
            with connect(r.origin.replace('http','ws')+'/v2/control',origin=r.origin,
                         additional_headers={'Cookie':'nx_lan='+token},proxy=None,open_timeout=3) as ws:
                ws.send(json.dumps({'csrf':session['csrf']}))
                self.assertEqual(json.loads(ws.recv(timeout=2))['windows'],[])
                ws.send(json.dumps({'type':'ping'}))
                self.assertEqual(json.loads(ws.recv(timeout=2))['type'],'pong')
                r.request('revoke',{'deviceId':session['device']})
                from websockets.exceptions import ConnectionClosed
                # The server closes the socket on revocation; whether the next
                # send or the following recv sees it is a race, both are valid.
                closed = False
                try:
                    ws.send(json.dumps({'type':'ping'}))
                    ws.recv(timeout=2)
                except ConnectionClosed:
                    closed = True
                self.assertTrue(closed)

    def test_physical_input_timeout_and_dead_session(self):
        import time
        for reason in ('physical','expired','revoked'):
            with fixture() as r:
                g=r.grant=Mock()
                g.deadline=time.monotonic()+(0 if reason=='expired' else 100)
                g.session=dict(mode='wifi',end=time.time()+100,seen=time.time())
                g.item=(1,)
                g.used=time.monotonic()
                if reason!='revoked':
                    r.auth.sessions['key']=g.session
                with patch('nx.remote_input.check',side_effect=PermissionError):
                    r.monitor()
                    self.assertIsNone(r.grant)
                    g.close.assert_called_once()
