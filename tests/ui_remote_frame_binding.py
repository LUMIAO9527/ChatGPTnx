"""Non-picker acquire and resume over loopback. No OS capture or input."""
import json
import sys
from pathlib import Path
from queue import Queue, Empty

from PIL import Image
from ui_remote_mobile_checks import browser_session, fixture
from nx.remote_stream import packet


def run(browser, enabled, retry=False, skew=False, continuity=False):
    with fixture(True) as host:
        frames = Queue()
        drawn = Queue()
        image = Image.new('RGB',(800,480),'navy')

        def stream(ws,hello):
            assert hello['frameBinding']=='protection-v1'
            while True:
                try:
                    n, protection, echo = frames.get(timeout=5)
                except Empty:
                    return
                meta = dict(epoch='test',frameId=n,size=image.size,protection=protection)
                if echo:
                    meta['frameBinding']='protection-v1'
                ws.send(packet(image,meta,960))
                assert json.loads(ws.recv(timeout=3))=={'ack':n}
                drawn.put(n)

        host.frames=stream
        if retry or continuity or skew:
            # Keep both messages on the same ordered control socket. The
            # authority snapshot carries the revision, but no rejection error.
            normal=host.control
            status=dict(windowId='fixture',epoch='test',generation=7,protection=4,
                        state='VIEWING',revision=1,masked=False)
            def control(ws):
                send=ws.send
                def reply(raw):
                    if json.loads(raw)['type']=='acquired':
                        ws.send=send
                        if continuity or skew:
                            send(json.dumps(dict(status,type='acquired',state='CONTROLLING',
                                                 leaseId='demo',protection=3,revision=4 if skew else 1,inputAck='lease-v1')))
                            return
                        send(json.dumps(dict(status,type='rejected',error='unavailable')))
                        send(json.dumps(dict(status,type='authority')))
                    else:
                        send(raw)
                ws.send=reply
                normal(ws)
            host.control=control
        page=browser.new_page(viewport=dict(width=366,height=643),has_touch=True)
        page.set_default_timeout(5000)
        page.add_init_script("""{
            const Native=WebSocket;
            window.WebSocket=class extends Native {
                constructor(...args){
                    super(...args);
                    if(args[0].endsWith('/control'))window.ctl=this;
                }
            };
        }""")
        def paint(n, protection=3, echo=enabled):
            frames.put((n,protection,echo))
            assert drawn.get(timeout=3)==n
        def actions():
            return [m for m in host.messages if m['type'] in ('acquire','resume')]
        def authority(state,revision,protection=3):
            page.evaluate("m=>ctl.onmessage({data:JSON.stringify(m)})",
                dict(type='authority',state=state,revision=revision,masked=state=='PROTECTED_PAUSE',
                     generation=7,epoch='test',windowId='fixture',protection=protection,
                     autoResume=state=='LOCAL_READY'))
        def no_prompt():
            assert not page.locator('#authority').count()
            assert not page.get_by_text('恢复控制', exact=True).count()
        try:
            page.goto(host.url)
            page.wait_for_selector('#home .dot.ok')
            page.click('#pick')
            page.click('#choices [data-target=fixture]')
            if skew:
                authority('VIEWING',1,2)
                paint(19)
                assert not actions()
                authority('VIEWING',2,3)
                authority('VIEWING',3,3)
                no_prompt()
                page.wait_for_selector('#keyboard:enabled')
                assert actions()==[dict(type='acquire',epoch='test',windowId='fixture',
                                       frameId=19,protection=3,generation=7)]
                print('video ahead of authority passed')
                return
            paint(19)
            first=dict(type='acquire',windowId='fixture',epoch='test')
            if enabled:
                first.update(frameId=19,protection=3)
            if retry:
                page.wait_for_timeout(120)
                no_prompt()
                assert actions()==[first]
                page.evaluate("m=>ctl.onmessage({data:JSON.stringify(m)})",
                              dict(status,type='authority',masked=True,revision=2))
                assert not page.is_visible('#authority button')
                authority('VIEWING',3,4)
                paint(23,4)
                page.wait_for_selector('#keyboard:enabled')
                assert actions()==[first,dict(first,frameId=23,protection=4,generation=7,automatic=True)]
                authority('CONTROLLING',4,4)
                for stale in (dict(epoch='previous'),dict(generation=6),dict(windowId='other')):
                    page.evaluate("m=>ctl.onmessage({data:JSON.stringify(m)})",
                                  dict(status,**stale,type='rejected',revision=9,error='unavailable'))
                    assert not page.is_visible('#authority button') and page.is_enabled('#keyboard')
                print('automatic claim retry and stale rejections passed')
                return
            page.wait_for_selector('#keyboard:enabled')
            assert actions()==[first]
            if continuity:
                def taps():
                    return [m for m in host.messages if m['type']=='tap']
                box=page.locator('#trackpad').bounding_box()
                def tap():
                    page.touchscreen.tap(box['x']+box['width']/2,box['y']+box['height']/2)
                    page.wait_for_timeout(100)
                tap()
                assert len(taps())==1
                page.evaluate("m=>ctl.onmessage({data:JSON.stringify(m)})",
                              dict(status,type='authority',state='CONTROLLING',revision=2,masked=True,checking=True))
                assert page.is_disabled('#keyboard') and page.is_visible('canvas')
                assert not page.is_visible('#authority')
                # Direct touch can start on the local viewer while masked.
                # Its release must not turn into a click on the new image.
                pad=page.locator('#pad').bounding_box()
                cdp=page.context.new_cdp_session(page)
                cdp.send('Input.dispatchTouchEvent',dict(type='touchStart',touchPoints=[
                    dict(x=pad['x']+40,y=pad['y']+45,id=1)]))
                authority('CONTROLLING',3,4)
                assert page.is_disabled('#keyboard')
                paint(24,4)
                page.wait_for_selector('#keyboard:enabled')
                cdp.send('Input.dispatchTouchEvent',dict(type='touchEnd',touchPoints=[]))
                page.wait_for_timeout(100)
                assert len(taps())==1
                tap()
                # The next frame arrives on the other channel before the status.
                paint(27,5)
                assert page.is_disabled('#keyboard')
                tap()
                assert len(taps())==2
                authority('CONTROLLING',4,5)
                tap()
                assert actions()==[first]
                assert [(m['leaseId'],m['seq'],m['frameId'],m['protection']) for m in taps()]==[
                    ('demo',1,19,3),('demo',2,24,4),('demo',3,27,5)]
                page.evaluate("m=>ctl.onmessage({data:JSON.stringify(m)})",
                              dict(status,type='authority',state='CONTROLLING',revision=5,
                                   generation=8,protection=5))
                paint(31,5)
                assert page.is_disabled('#keyboard')
                tap()
                assert actions()==[first] and len(taps())==3
                def local(state,rev):
                    page.evaluate("m=>ctl.onmessage({data:JSON.stringify(m)})",
                                  dict(status,type='authority',state=state,revision=rev,
                                       generation=9,protection=5,autoResume=state=='LOCAL_READY'))
                local('LOCAL_BUSY',6)
                assert not page.is_visible('#authority') and page.is_disabled('#keyboard')
                local('LOCAL_READY',7)
                local('LOCAL_READY',7)
                page.wait_for_timeout(120)
                assert actions()==[first,dict(type='resume',automatic=True,windowId='fixture',
                                              epoch='test',generation=9,protection=5,frameId=31)]
                print('screen lease continuity, sequence and identity change passed')
                return
            authority('LOCAL_BUSY',1)
            paint(23)
            no_prompt()
            if enabled:
                page.wait_for_timeout(2050)
                authority('LOCAL_READY',2)
                assert actions()==[first]
                # A mask must invalidate the last image. Releasing the mask
                # does not authorize the old image, or a downgraded reply.
                authority('PROTECTED_PAUSE',3,4)
                authority('LOCAL_READY',4,5)
                page.wait_for_timeout(120)
                assert actions()==[first]
                paint(31,5,False)
                page.wait_for_timeout(120)
                assert actions()==[first]
                paint(37,5)
            else:
                authority('LOCAL_READY',2)
            expected=dict(type='resume',automatic=True,windowId='fixture',epoch='test',generation=7)
            if enabled:
                expected.update(frameId=37,protection=5)
            page.wait_for_timeout(120)
            no_prompt()
            assert actions()==[first,expected]
            page.evaluate("ctl.onmessage({data:JSON.stringify({type:'revoked'})})")
            page.wait_for_selector('canvas',state='hidden')
            assert not page.locator('#authority button').is_visible()
            assert actions()==[first,expected]
            print('negotiated' if enabled else 'legacy','frame claims passed')
        finally:
            page.close()


if __name__=='__main__':
    with browser_session(Path(sys.argv[1])) as browser:
        for enabled in (False,True):
            run(browser,enabled)
        run(browser,True,retry=True)
        run(browser,True,skew=True)
        run(browser,True,continuity=True)
