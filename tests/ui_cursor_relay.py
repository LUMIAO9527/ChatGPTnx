"""Ephemeral TLS + real Slot, browser and input path; fake Windows and pixels."""
from contextlib import nullcontext
import json
import threading
import time
from unittest.mock import patch
from PIL import Image
import test_remote_picker as fixture
import test_remote_relay_e2e as tls
from ui_remote_cancel import gate


def run():
    case=tls.Loopback()
    sim=fixture.SingleWindow()
    sim.setUp()
    try:
        # TLS tests use the same synthetic unlocked session as SingleWindow.
        case.enterContext(patch('nx.remote.unlocked'))
        case.enterContext(patch('nx.remote_relay.unlocked'))
        stream,win,inp=fixture.stream,fixture.win,fixture.inp
        win.u.SetThreadDpiAwarenessContext=lambda _: -4
        frame=Image.new('RGB',fixture.SIZE,'navy')
        sim.replace(stream,unlocked=lambda:None,threading=threading,time=time,
                    capture=lambda *a,**k:nullcontext(lambda:(frame.copy(),time.monotonic_ns())),
                    supports_overlay=lambda _:True,catalogue=lambda _: {'app':win.identity(fixture.ROOT)})
        sim.replace(stream.rtc,upgrade=lambda *_:None)
        case.enterContext(patch.object(stream.remote_wss_video,'encoder',side_effect=OSError))
        r,p,session,control,_,_=case.paired()
        r.supported=True
        held=[]
        send=control.send
        def hold(raw):
            m=json.loads(raw)
            if m['type']=='ack' and m.get('seq'):
                held.append(m)
                return
            send(raw)
        control.send=hold
        pos=[80,80]
        move=inp.move_to
        expected=[]
        def prepare(xy):
            expected[:]=xy
            return move(xy)
        def dispatch(events):
            pos[:]=expected
        sim.replace(inp,move_to=prepare,dispatch=dispatch)
        sim.replace(inp.win32gui,GetCursorPos=lambda:tuple(pos))
        p.set_viewport_size(dict(width=390,height=844))
        p.click('#view')
        p.wait_for_selector('#choices [data-target=app]',state='attached')
        p.click('#choices [data-target=app]')
        p.wait_for_selector('#keyboard:enabled',state='attached')
        p.wait_for_timeout(280)
        touch=gate(p)
        def read():
            return p.evaluate('pos()')
        def near(pair):
            return max(abs(a-b) for a,b in zip(read(),pair))<.00001
        assert near((80.5/800,80.5/600)),read()
        box=p.locator('#trackpad').bounding_box()
        x,y=box['x']+100,box['y']+70
        def drag(end=True,flush=True):
            touch('Start',x,y)
            touch('Move',x+24,y+6)
            p.wait_for_timeout(60)
            if end:
                touch('End')
            if flush:
                assert p.evaluate('drain()')==1
                tls.wait(lambda:held)
                m=held.pop(0)
                assert m.get('cursor') and m['cursor']['seq']==m['seq']
                return m
        def deliver(m,**fields):
            with patch.object(control,'send',send):
                session['notify'](dict(m,cursor=dict(m['cursor'],**fields)))
            p.wait_for_timeout(90)
        old=drag()
        newer=drag()
        before=read()
        deliver(old)
        assert near(before)
        for key in ('epoch','leaseId','generation','protection','targetId','targetRev','followId','windowId','seq'):
            deliver(newer,**{key:None,'x':.9})
            assert near(before),key
        deliver(newer,x=1.2)
        assert near(before)
        deliver(newer)
        exact=[newer['cursor'][k] for k in ('x','y')]
        assert near(exact) and not all(abs(a-b)<.00001 for a,b in zip(exact,before))
        deliver(newer,x=.9)
        assert near(exact)
        active=drag(end=False)
        before=read()
        deliver(active,x=.9)
        touch('End')
        deliver(active,x=.9)
        assert near(before)
        pending=drag()
        drag(flush=False)
        before=read()
        deliver(pending,x=.9)
        assert near(before)
        assert p.evaluate('drain()')==1
        tls.wait(lambda:held)
        latest=held.pop(0)
        deliver(latest)
        assert near([latest['cursor'][k] for k in ('x','y')])
        p.click('#control:visible,#end:visible')
        p.wait_for_selector('#keyboard:disabled',state='attached')
        deliver(latest,x=.9)
        assert not p.is_visible('#pointer')
        print('Encrypted relay: initial, confirmed pixel, stale/in-flight, malformed, duplicate, active, pending, stopped passed')
    finally:
        case.doCleanups()
        sim.doCleanups()


if __name__=='__main__':
    run()
