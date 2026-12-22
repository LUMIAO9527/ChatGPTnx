"""Loopback Chrome with emulated touch and built-in keyboard. No desktop injection."""
import os
from pathlib import Path
from ui_remote_mobile_checks import browser_session, fixture


def run(browser, out):
    with fixture(True) as remote:
        page = browser.new_page(viewport=dict(width=390,height=844),is_mobile=True,has_touch=True)
        page.set_default_timeout(5000)
        page.add_init_script("""window.WebSocket=class extends WebSocket {
          constructor(...args){
            super(...args);
            if(args[0].endsWith('/control'))window.socket=this;
          }
        }""")
        cdp = page.context.new_cdp_session(page)
        def touch(kind,*points):
            cdp.send('Input.dispatchTouchEvent',dict(type='touch'+kind,
                     touchPoints=[dict(x=x,y=y,id=i+1) for i,(x,y) in enumerate(points)]))
            page.wait_for_timeout(100)
        def inputs():
            return [(m['type'],m.get('value')) for m in remote.messages
                    if m['type'] in ('text','key','wheel','tap','mouse_down','move')]
        def snap(name):
            page.screenshot(path=out/(name+'.png'))
        page.on('pageerror',lambda e: print(e))
        page.add_init_script("""window.focusedEditors=0;
          addEventListener('focusin',e=>{if(e.target.matches('input,textarea,[contenteditable]'))focusedEditors++})""")
        page.add_init_script("sessionStorage.setItem('nx-keyboard','fallback')")
        page.goto(remote.url)
        page.wait_for_selector('#choices [data-target=fixture]')
        snap('home')
        page.click('#choices [data-target=fixture]')
        page.wait_for_selector('#keyboard:enabled')
        page.wait_for_timeout(400)
        assert not page.locator('#wheelStrip,#pad button').count()
        strip=page.locator('#trackpad #anchorScroll')
        box=strip.bounding_box()
        x,y=box['x']+19,box['y']+box['height']/2
        snap('idle')
        touch('Start',(x,y))
        page.wait_for_timeout(510)
        snap('pressed')
        touch('Move',(x,y-48))
        touch('Move',(x,y+2))
        touch('Cancel')
        page.wait_for_timeout(380)
        snap('released')
        assert inputs()==[('wheel',-2),('wheel',2)],inputs()
        assert not page.is_visible('#trackpad.scroll-on')
        page.emulate_media(reduced_motion='reduce')
        assert strip.evaluate("s=>getComputedStyle(s,'::after').transitionDuration")== '0s'
        touch('Start',(x,y))
        touch('End')
        assert len(inputs())==2,inputs()
        # The old on-screen wheel location is once again a normal pointer surface.
        b=page.locator('#pad').bounding_box()
        page.touchscreen.tap(b['x']+b['width']-31,b['y']+b['height']/2)
        page.wait_for_timeout(150)
        assert inputs()[2:]==[('tap','left')],inputs()
        touch('Start',(x,y))
        touch('Move',(x,y+30))
        touch('End')
        page.wait_for_timeout(350)
        assert inputs()[3:]==[('wheel',1)],inputs()
        assert not page.is_visible('#trackpad.scroll-on')
        page.tap('#keyboard')
        page.wait_for_timeout(350)
        def key(label):
            page.locator('#keyRows').get_by_text(label,exact=True).tap()
        def choose(label):
            page.locator('#suggestions').get_by_text(label,exact=True).tap()
        assert not page.locator('#draftInput,.btn-draft-fill,.btn-draft-send,textarea').count()
        assert page.locator('#voice').bounding_box()['y']<page.locator('#keyRows').bounding_box()['y']
        def spell(word):
            for ch in word:
                key(ch)
        def hold(label='⌫'):
            rect=page.locator('#keyRows').get_by_text(label,exact=True).bounding_box()
            point=(rect['x']+rect['width']/2,rect['y']+rect['height']/2)
            touch('Start',point)
            page.wait_for_timeout(630)
            return point
        def deletes():
            return inputs().count(('key','Backspace'))
        snap('expanded')
        spell('nihaoshijie')
        snap('pinyin')
        assert inputs()[4:]==[]
        choose('你好')
        assert page.text_content('#suggestions strong')=='shijie'
        choose('世界')
        for word,label in [('chongqing','重庆'),('yinhang','银行'),('yinyue','音乐'),('jixu','继续')]:
            spell(word)
            choose(label)
        spell('shi')
        choose('›')
        choose('‹')
        key('⌫')
        assert page.text_content('#suggestions strong')=='sh'
        hold()
        touch('End')
        assert not page.locator('#suggestions strong').count()
        expected=[('text',word) for word in ('你好','世界','重庆','银行','音乐','继续')]
        assert inputs()[4:]==expected,inputs()
        key('英')
        key('⇧')
        key('A')
        key('123')
        key('1')
        key('#+=')
        key('👩‍💻')
        key('空格')
        key('⌫')
        page.wait_for_timeout(180)
        expected.extend([('text','A'),('text','1'),('text','👩‍💻'),('text',' '),('key','Backspace')])
        assert inputs()[4:]==expected,inputs()
        hold('回车')
        touch('End')
        assert inputs()[4:]==expected
        key('回车')
        page.wait_for_timeout(130)
        assert inputs()[4:]==expected+[('key','Enter')],inputs()
        key('英')
        # Hold the first receipt, then release it. Rapid input must retain order.
        def delay():
            page.evaluate("""()=>{
              const old=socket.onmessage;
              socket.onmessage=e=>{
                if(JSON.parse(e.data).type==='ack')window.late=()=>old.call(socket,e);
                else old.call(socket,e);
              };
              window.restore=()=>{socket.onmessage=old};
            }""")
        delay()
        n=len(inputs())
        page.evaluate("""()=>{
          for(const k of ['a','b','⌫','⌫','⌫','c']){
            [...keyRows.querySelectorAll('button')].find(b=>b.textContent===k).click();
          }
        }""")
        page.wait_for_timeout(180)
        assert inputs()[n:]==[('text','a')]
        page.evaluate('restore();late()')
        page.wait_for_timeout(300)
        assert inputs()[n:]==[('text','a'),('text','b')]+[('key','Backspace')]*3+[('text','c')],inputs()
        n=len(inputs())
        page.evaluate("""Object.defineProperty(navigator,'clipboard',{configurable:true,
                         value:{readText:async()=> 'a👩‍💻b'}})""")
        choose('粘贴')
        for sep in ('\r','\n','\r\n','\v','\f','\x1c','\x1d','\x1e','\x85','\u2028','\u2029'):
            page.evaluate("s=>{navigator.clipboard.readText=async()=> 'x'.repeat(201)+s+'next'}",sep)
            choose('粘贴')
        assert inputs()[n:]==[('text','a👩‍💻b')]
        b=page.locator('#keyRows').get_by_text('a',exact=True).bounding_box()
        q=(b['x']+5,b['y']+5)
        touch('Start',q,(q[0]+38,q[1]))
        touch('End')
        assert inputs()[n:]==[('text','a👩‍💻b')]
        assert page.evaluate('focusedEditors===0')
        for event in ('blur','offline'):
            delay()
            n=len(inputs())
            spell('abc')
            key('回车')
            page.evaluate("event=>{dispatchEvent(new Event(event));restore();late()}",event)
            page.wait_for_timeout(200)
            assert inputs()[n:]==[('text','a')],inputs()
            page.tap('#resumeInput')
        # Delayed receipt must not release text or Enter after revocation.
        delay()
        n=len(inputs())
        spell('abc')
        key('回车')
        page.evaluate("""()=>{socket.onmessage({data:JSON.stringify({type:'revoked'})});restore();late()}""")
        page.wait_for_timeout(300)
        assert inputs()[n:]==[('text','a')] and page.is_disabled('#keyboard')
        page.wait_for_selector('#choices [data-target=fixture]')
        page.click('#choices [data-target=fixture]')
        page.wait_for_selector('#keyboard:enabled')
        page.tap('#keyboard')
        page.wait_for_timeout(320)
        assert inputs()[n:]==[('text','a')]
        page.tap('#resumeInput')
        key('中')
        spell('ni')
        page.evaluate("dispatchEvent(new Event('blur'))")
        assert not page.locator('#suggestions strong').count()
        for action in ('release','cancel','blur','fold','switch','authority','disconnect'):
            before=deletes()
            hold()
            assert deletes()>before,action
            if action=='release':
                touch('End')
            elif action=='cancel':
                touch('Cancel')
            elif action=='blur':
                page.evaluate("dispatchEvent(new Event('blur'))")
            elif action=='fold':
                page.evaluate("keyboard.click()")
            elif action=='switch':
                page.evaluate("pick.click()")
            elif action=='authority':
                page.evaluate("""socket.onmessage({data:JSON.stringify({type:'authority',state:'LOCAL_BUSY',
                  revision:1,masked:false,generation:7,epoch:'demo',windowId:'second',remainingMs:1999})})""")
            else:
                page.evaluate('window.previous=socket;socket.close()')
            page.wait_for_timeout(130)
            count=deletes()
            page.wait_for_timeout(320)
            if action not in ('release','cancel'):
                touch('End')
            assert count==deletes(),(action,count,deletes())
            if action=='switch':
                page.click('.fs-card[data-target=second]')
                page.wait_for_selector('#keyboard:enabled')
            if action=='authority':
                assert page.is_disabled('#keyboard')
                page.reload()
                page.click('#choices [data-target=fixture]')
                page.wait_for_selector('#keyboard:enabled')
            if action in ('fold','switch','authority'):
                page.tap('#keyboard')
                page.wait_for_timeout(350)
        page.wait_for_timeout(800)
        assert page.evaluate('socket!==previous && socket.readyState===1')
        assert count==deletes()
        assert page.evaluate('focusedEditors===0')
        page.close()



def sizes(browser,out):
    for theme in ('light','dark'):
        with fixture(True) as remote:
            page=browser.new_page(viewport=dict(width=320,height=568),color_scheme=theme,is_mobile=True,has_touch=True)
            page.set_default_timeout(5000)
            page.add_init_script("sessionStorage.setItem('nx-keyboard','fallback')")
            page.goto(remote.url)
            page.click('#choices [data-target=fixture]')
            page.wait_for_selector('#keyboard:enabled')
            page.wait_for_timeout(320)
            for w,h in ((320,568),(568,320),(480,320)):
                page.set_viewport_size(dict(width=w,height=h))
                page.wait_for_timeout(320)
                name=f'{theme}-{w}x{h}'
                def snap(state):
                    page.screenshot(path=out/f'{name}-{state}.png')
                def box():
                    return page.locator('#trackpad').bounding_box()
                def check_pad(state):
                    b=box()
                    print(name,state,b,flush=True)
                    assert b['width']-96>=88 and b['height']>=80
                    x,y=b['x']+b['width']/2,b['y']+b['height']/2
                    n=len(remote.messages)
                    page.touchscreen.tap(x,y)
                    page.mouse.move(x,y)
                    page.mouse.down()
                    page.mouse.move(x+19,y)
                    page.mouse.up()
                    page.wait_for_timeout(100)
                    assert {'tap','move'}<={m['type'] for m in remote.messages[n:]},remote.messages[n:]
                snap('closed')
                before=box()
                page.evaluate("""()=>{
                  keyboard.click();
                  void kbdSheet.offsetHeight;
                  for(const el of [kbdSheet,work])for(const a of el.getAnimations()){
                    a.pause();a.currentTime=110;
                  }
                }""")
                snap('half')
                check_pad('half')
                page.evaluate("for(const el of [kbdSheet,work])for(const a of el.getAnimations())a.play()")
                page.wait_for_timeout(350)
                snap('open')
                check_pad('open')
                assert box()['height']<before['height']
                assert page.evaluate("kbdSheet.scrollHeight<=kbdSheet.clientHeight+1&&!document.querySelector('textarea:focus,input:focus')")
                page.evaluate('keyboard.click()')
                page.wait_for_timeout(90)
                page.evaluate('keyboard.click()')
                page.wait_for_timeout(330)
                assert page.is_visible('#kbdSheet')
                page.tap('#keyboard')
                page.wait_for_timeout(350)
                assert box()==before,(before,box())
            page.emulate_media(reduced_motion='reduce')
            assert page.evaluate('keyboard.click();kbdSheet.offsetHeight>0&&!kbdSheet.getAnimations().length')
            page.close()


if __name__=='__main__':
    out=Path(os.environ['NX_SCREENSHOTS'])
    out.mkdir(exist_ok=True,parents=True)
    with browser_session(Path(os.environ['NX_BROWSER'])) as browser:
        sizes(browser,out)
        run(browser,out)
    print('IME and wheel passed')
