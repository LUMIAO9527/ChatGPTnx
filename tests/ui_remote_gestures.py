"""Touch actions against the loopback mobile harness. No system input."""
import json
import os
from pathlib import Path
import sys
from ui_remote_mobile_checks import fixture, browser_session


def run(browser, width, height, native):
    out = Path(os.environ['NX_SCREENSHOTS'])
    out.mkdir(exist_ok=True, parents=True)
    tag = f'{width}-{height}-{"native" if native else "fallback"}'
    checks = {}
    def check(name, passed, **values):
        checks[name] = dict(ok=bool(passed), **values)
        (out/(tag+'.json')).write_text(json.dumps(checks, indent=2))
    with fixture(True) as remote:
        page = browser.new_page(viewport=dict(width=width,height=height),is_mobile=True,has_touch=True,
                                color_scheme='dark' if native else 'light')
        page.set_default_timeout(4000)
        if not native:
            page.add_init_script("Element.prototype.requestFullscreen=undefined")
        page.add_init_script("""{
          window.moves=[];
          window.WebSocket=class extends WebSocket {
            constructor(...args){
              super(...args);
              if(args[0].endsWith('/control'))window.controlSocket=this;
            }
          };
          addEventListener('pointermove',e=>moves.push([e.clientX,e.clientY,e.timeStamp]),true);
          addEventListener('pointerdown',e=>moves.push([e.clientX,e.clientY,e.timeStamp]),true);
        }""")
        page.goto(remote.url)
        page.wait_for_selector('#choices button')
        page.evaluate("history.pushState({prior:true},'','#prior');history.pushState(null,'',location.pathname)")
        cdp = page.context.new_cdp_session(page)
        def touch(kind,*points):
            cdp.send('Input.dispatchTouchEvent',dict(type='touch'+kind,
                     touchPoints=[dict(x=x,y=y,id=i+1) for i,(x,y) in enumerate(points)]))
            page.wait_for_timeout(110)
        def box(q):
            rect = page.locator('#'+q).bounding_box()
            return [rect[k] for k in ('x','y','width','height')]
        def messages(kind):
            return [m for m in remote.messages if m['type']==kind]
        def activate():
            if page.is_visible('#consoleShell'):
                page.click('#pick')
                page.click('.fs-card[data-target=fixture]')
            else:
                page.click('#choices [data-target=fixture]')
            page.wait_for_selector('#keyboard:enabled')
            page.wait_for_timeout(350)
        def full():
            return page.evaluate("document.querySelector('#screen').matches(':fullscreen,.immersive')")
        def snap(label):
            page.screenshot(path=out/f'{tag}-{label}.png')
        def tap_at(x,y):
            left,top,w,h=box('plane')
            page.touchscreen.tap(left+x*w,top+y*h)
            page.wait_for_timeout(110)
            msg=messages('tap')[-1]
            return [msg['x'],msg['y']]
        def near(a,b):
            return all(abs(i-j)<.008 for i,j in zip(a,b))
        activate()
        l,t,w,h=box('trackpad')
        x,y=l+w*.43,t+h*.43
        touch('Start',(x,y))
        touch('Move',(x+36,y+20))
        touch('End')
        (ax,ay,at),(bx,by,bt)=page.evaluate('moves.slice(-2)')
        speed=((bx-ax)**2+(by-ay)**2)**.5/max(4,bt-at)
        gain=.55+1.55*speed/(.65+speed)
        expected=[.5+(bx-ax)*gain/w,.5+(by-ay)*gain/h]
        msg=messages('move')[-1]
        actual=[msg['x'],msg['y']]
        check('move',near(actual,expected),actual=actual,expected=expected,track=[l,t,w,h],stage=box('pad'))
        page.tap('[aria-controls=overlaySheet]:visible')
        page.tap('#full')
        page.wait_for_timeout(240)
        assert full()
        page.tap('[aria-controls=overlaySheet]:visible')
        page.tap('#mDirect')
        page.wait_for_timeout(300)
        page.wait_for_timeout(150)
        actual=tap_at(.24,.31)
        check('first',near(actual,[.24,.31]) and not page.is_visible('#pointer'),actual=actual,
              native=page.evaluate('!!document.fullscreenElement'))
        snap('first')
        if not page.is_visible('#pointer'):
            page.tap('[aria-controls=overlaySheet]:visible')
            page.tap('#mode')
            page.wait_for_timeout(300)
        pos=tap_at(.70,.75)
        check('explicit',near(pos,[msg['x'],msg['y']]) and page.locator('#pointer:visible').count()==1,actual=pos)
        page.tap('[aria-controls=overlaySheet]:visible')
        page.tap('#full')
        page.wait_for_timeout(180)
        check('restore',page.is_visible('#pointer') and not full())
        left,top,pw,ph=box('plane')
        x,y=l+.34*w,t+.55*h
        touch('Start',(x-30,y),(x+30,y))
        touch('Move',(x-50,y),(x+50,y))
        touch('End')
        a,b,c,d=box('plane')
        anchor=[(left+pw*.34-a)/c,(top+ph*.55-b)/d]
        check('anchor',near(anchor,[.34,.55]) and c>pw*1.5,actual=anchor,rect=[a,b,c,d])
        snap('pinch')
        page.tap('[aria-controls=overlaySheet]:visible')
        page.tap('#mDirect')
        page.wait_for_timeout(300)
        page.wait_for_timeout(150)
        actual=tap_at(.45,.45)
        check('directZoom',near(actual,[.45,.45]),actual=actual)
        page.tap('[aria-controls=overlaySheet]:visible')
        page.tap('#mode')
        page.wait_for_timeout(300)
        page.wait_for_timeout(150)
        before=len(messages('tap'))
        touch('Start',(x,y))
        touch('Move',(x,t-15))
        touch('End')
        touch('Start',(x,y),(left+80,top+60))
        touch('Move',(x+20,y),(left+110,top+90))
        touch('End')
        check('capture',len(messages('tap'))==before and near(box('plane'),[a,b,c,d]))
        # The source's 800:520 ratio used to oscillate between two
        # subpixel heights, cancelling the gesture on almost every frame.
        n=len(messages('move'))
        touch('Start',(x,y))
        for i in range(1,9):
            touch('Move',(x+9*i,y))
        touch('End')
        path=messages('move')[n:]
        check('longDrag',len(path)>=6 and path[-1]['x']>path[0]['x'] and
              path[-1]['frameId']>path[0]['frameId'],packets=[[m['frameId'],m['x']] for m in path])
        for change in ('rotate','switch','revoke'):
            n=len(messages('move'))
            taps=len(messages('tap'))
            touch('Start',(x,y))
            if change=='rotate':
                page.set_viewport_size(dict(width=height,height=width))
                page.wait_for_timeout(210)
                page.set_viewport_size(dict(width=width,height=height))
            elif change=='switch':
                page.click('#pick')
                page.click('.fs-card[data-target=second]')
                page.wait_for_selector('#keyboard:enabled')
            else:
                page.evaluate("controlSocket.onmessage({data:JSON.stringify({type:'revoked'})})")
                page.wait_for_selector('#keyboard:disabled',state='attached')
            page.wait_for_timeout(160)
            touch('Move',(x+19,y))
            touch('End')
            check(change,len(messages('move'))==n and len(messages('tap'))==taps)
            if change!='rotate':
                activate()
        page.tap('#keyboard')
        page.wait_for_selector('textarea:focus',state='attached')
        page.evaluate("""()=>{Object.defineProperty(visualViewport,'height',{configurable:true,value:innerHeight*.55});
            visualViewport.dispatchEvent(new Event('resize'))}""")
        page.wait_for_timeout(80)
        assert page.evaluate("Math.abs(kbdSheet.getBoundingClientRect().bottom-visualViewport.height)<=5")
        assert page.evaluate("Math.abs(stage.getBoundingClientRect().bottom+10-kbdSheet.getBoundingClientRect().top)<=1")
        page.keyboard.insert_text('test')
        page.evaluate("""()=>{delete visualViewport.height;visualViewport.dispatchEvent(new Event('resize'))}""")
        page.wait_for_timeout(180)
        # CDP insertText re-focuses a blurred textarea. Dispatch ordinary keys after dismissal.
        assert page.evaluate("document.activeElement.tagName==='BODY'")
        page.keyboard.type('stale')
        page.wait_for_timeout(100)
        check('keyboard',page.is_visible('#kbdSheet') and not page.is_visible('#trackpad') and
              page.evaluate("document.activeElement.tagName==='BODY'") and not messages('text') and page.input_value('#draftInput')=='test',texts=[m['value'] for m in messages('text')],focus=page.evaluate('document.activeElement.tagName'))
        count=len(messages('acquire'))
        page.click('[aria-controls=overlaySheet]:visible')
        page.click('#ovTabAcct')
        assert page.is_visible('#ovBodyAcct') and len(messages('acquire'))==count
        page.click('.sh-close')
        page.click('#control:visible')
        page.click('#home')
        page.wait_for_timeout(150)
        page.click('#view')
        page.wait_for_timeout(250)
        check('console',messages('leave') and len(messages('acquire'))==count and
              'Terminal' in page.locator('#resumeCard').inner_text() and page.is_disabled('#keyboard'))
        snap('console')
        # Keep the label but replace the opaque id, as on a fresh catalogue.
        page.evaluate('''()=>{
            window.replaceId=id=>controlSocket.onmessage({data:JSON.stringify({
                type:'list',supported:true,windows:[{id,label:'Terminal · 2',control:true},
                {id:'second',label:'屏幕 2',control:true}]})});
            replaceId('different');
        }''')
        check('duplicateTitle','上次' not in page.locator('#choices').inner_text() and
              not page.is_visible('#resumeCard canvas') and len(messages('acquire'))==count)
        page.evaluate("replaceId('fixture')")
        activate()
        page.tap('#keyboard')
        page.wait_for_selector('textarea:focus',state='attached')
        page.evaluate("""()=>{
          const field=document.activeElement;
          Object.defineProperty(document,'hidden',{configurable:true,value:true});
          document.dispatchEvent(new Event('visibilitychange'));
          field.value='old';field.dispatchEvent(new InputEvent('input'));
        }""")
        page.wait_for_timeout(120)
        check('hidden',page.is_disabled('#keyboard') and not page.is_visible('canvas') and
              not any(m.get('value')=='old' for m in messages('text')))
        page.evaluate("delete document.hidden;document.dispatchEvent(new Event('visibilitychange'))")
        page.wait_for_selector('#choices button')
        activate()
        # A Back already queued at selection must not combine with a
        # two-entry traversal and go past the remote page to #prior.
        for order,target in [('select-back','second'),('back-select','fixture')]:
            page.tap('[aria-controls=overlaySheet]:visible')
            page.tap('#full')
            page.wait_for_timeout(220)
            page.tap('#pick')
            page.wait_for_selector('#filmstripTray')
            left,top,w,h=box('plane')
            before=len(messages('tap'))
            touch('Start',(left+w/2,top+h/2))
            page.evaluate('''([order,target])=>{
                const s=document.querySelector('.fs-card[data-target='+target+']');
                if(order==='back-select')history.back();
                s.click();
                if(order==='select-back')history.back();
            }''',[order,target])
            touch('End')
            page.wait_for_selector('#keyboard:enabled')
            page.wait_for_timeout(250)
            check(order,not full() and page.evaluate('!history.state?.nxLayer&&!location.hash') and
                  len(messages('tap'))==before and messages('acquire')[-1]['windowId']==target)
        page.click('[aria-controls=overlaySheet]:visible')
        page.click('#mDirect')
        page.wait_for_timeout(300)
        page.wait_for_selector('#work.direct')
        page.tap('#pad')
        page.wait_for_selector('#pointer',state='hidden')
        page.tap('[aria-controls=overlaySheet]:visible')
        page.tap('#full')
        page.wait_for_timeout(220)
        page.tap('[aria-controls=overlaySheet]:visible')
        page.tap('#mode')
        page.wait_for_timeout(300)
        page.wait_for_selector('#pointer')
        page.tap('#pick')
        page.wait_for_selector('#filmstripTray')
        for step in ('picker','fullscreen','outside'):
            page.evaluate('history.back()')
            page.wait_for_timeout(240)
            state=[full(),page.is_visible('#filmstripTray'),page.is_visible('#pointer'),page.evaluate('location.hash')]
            check(step,state==dict(picker=[True,False,True,''],fullscreen=[False,False,False,''],
                                   outside=[False,False,False,'#prior'])[step],state=state)
            if state[-1]=='#prior':
                break
        page.close()
    return [k for k,v in checks.items() if not v['ok']]


if __name__=='__main__':
    with browser_session(Path(sys.argv[1])) as browser:
        failed={w:run(browser,w,h,n) for w,h,n in [(810,390,True),(366,810,False)]}
        assert not any(failed.values()),failed
        print('Touch, zoom, history, keyboard, console and background passed')
