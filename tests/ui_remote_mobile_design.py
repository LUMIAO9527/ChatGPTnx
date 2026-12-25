"""Headless loopback checks for the phone remote workspace layout and themes."""
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from build_mobile_harness import fixture
from browser_session import browser_session


def rect(page, selector):
    box = page.locator(selector).bounding_box()
    assert box, selector
    return box


def layout(page):
    return page.evaluate("""()=>['#screen','#stage','#plane canvas','#trackpad','#bar']
      .map(s=>{const r=document.querySelector(s).getBoundingClientRect();
        return [r.x,r.y,r.width,r.height]})""")


def visible_controls(page):
    return page.evaluate("""()=>[...document.querySelectorAll('#screen button,#trackpad')]
      .filter(e=>e.offsetWidth).map(e=>{const r=e.getBoundingClientRect();
        return [e.id||e.tagName,r.width,r.height]})""")


def run_theme(browser, theme, out):
    with fixture(True) as remote:
        page = browser.new_page(viewport=dict(width=390, height=844), color_scheme=theme,
                                has_touch=True, device_scale_factor=2, is_mobile=True)
        page.set_default_timeout(6000)
        errors = []
        page.on('pageerror', lambda error: errors.append(str(error)))
        try:
            page.add_init_script('''{
              window.WebSocket=class extends WebSocket {
                constructor(...args){
                  super(...args);
                  if(args[0].endsWith('/control'))window.testCtl=this;
                }
              };
            }''')
            page.goto(remote.url)
            page.wait_for_selector('#choices button')
            assert page.evaluate('document.documentElement.dataset.appearance') == theme
            assert not page.locator('#panel').is_visible()
            assert page.locator('#screen').is_visible()
            assert page.evaluate("document.querySelector('#work').offsetHeight") == 0
            assert page.locator('#choices .target-item').count() == 5
            def snap(name):
                page.wait_for_timeout(310)
                assert not errors, errors
                page.screenshot(path=out/f'{name}.png')

            light=theme=='light'
            assert rect(page,'.nx-mark')['width']==38
            assert not page.locator('#resumeCard canvas,.mock').count()
            assert not page.is_visible('#refresh')
            assert page.locator('.qs-val').all_text_contents()==['62%','52%']
            assert page.inner_text('#permission')=='可控制'
            # Include a fourth application in this fixture to cover both grid rows.
            page.evaluate("""()=>testCtl.onmessage({data:JSON.stringify({type:'list',supported:true,windows:[
              {id:'main',kind:'display',label:'屏幕 1'},{id:'second',kind:'display',label:'屏幕 2'},
              {id:'orca',kind:'window',label:'编辑器'},{id:'fixture',kind:'window',label:'Terminal · 2'},
              {id:'chrome',kind:'window',label:'浏览器'},{id:'notes',kind:'window',label:'笔记'}
            ]})})""")
            rows=page.locator('#switchList .win-row')
            assert rows.count()==4
            assert rows.nth(0).bounding_box()['y']<rows.nth(1).bounding_box()['y']
            assert page.locator('.cta-fullscreen').get_attribute('data-target')=='main'
            snap('01-hub-light'  if light else '02-hub-dark')
            page.click('.qs-switch')
            assert page.locator('#panel > *').count()==4
            assert page.locator('#panel .usage-summary strong').count()==3
            back = page.locator('#view')
            assert back.get_attribute('aria-label') == back.get_attribute('title') == '返回'
            assert back.inner_text() == '' and back.locator('svg path').count() == 1
            assert rect(page,'#view')['width'] == rect(page,'#view')['height'] == 36
            snap('03-console-light' if light else '04-console-dark')
            page.locator('#panel .btn-sw').first.click()
            assert '确认切换至「日常」' in page.inner_text('#panel .confirm-bar:not([hidden])')
            page.click('#view')
            page.click('[data-target=fixture]')
            page.wait_for_selector('#keyboard:enabled')
            page.wait_for_timeout(320)
            track=rect(page,'#trackpad')
            assert track['height']==218 and rect(page,'#bar')['height']==42
            assert .55<rect(page,'#stage')['height']/844<.62
            assert page.evaluate("keys.scrollWidth<=keys.clientWidth+2")
            back = page.locator('#end')
            assert back.get_attribute('aria-label') == back.get_attribute('title') == '返回'
            assert back.inner_text() == '' and back.locator('svg path').count() == 1
            assert rect(page,'#end')['width'] == rect(page,'#end')['height'] == 36
            snap('06-deck-light' if light else '05-deck-dark')
            bar=rect(page,'#bar')
            page.click('#pick')
            assert rect(page,'#bar')==bar and not page.is_visible('#keys')
            if light:
                snap('07-deck-switcher-light')
            page.click('.fs-card[data-target=fixture]')
            page.tap('#grip')
            page.wait_for_timeout(350)
            assert rect(page,'#stage')['height']>700 and not page.is_visible('#trackpad')
            if not light:
                snap('08-deck-collapsed-dark')
            page.tap('#grip')
            page.wait_for_timeout(350)
            assert rect(page,'#trackpad')==track
            for delta in (40,-40):
                handle=rect(page,'#grip')
                page.mouse.move(190,handle['y']+6)
                page.mouse.down()
                page.mouse.move(190,handle['y']+6+delta)
                page.mouse.up()
                page.wait_for_timeout(350)
                assert page.is_visible('#trackpad')==(delta<0)
            page.click('#shortcuts')
            if not light:
                snap('09-shortcut-editor-dark')
            page.locator('#shortcutKind [data-kind="text"]').click()
            page.fill('#phrase','<img src=x>')
            page.click('#saveShortcut')
            page.locator('.shortcut-row').last.locator('button').first.click()
            assert page.locator('#keys button').nth(4).text_content()=='<img src=x>'
            assert not page.locator('#keys img').count()
            page.reload()
            page.wait_for_selector('#choices button')
            page.click('#choices [data-target=fixture]')
            page.wait_for_selector('#keyboard:enabled')
            assert page.locator('#keys button').nth(4).text_content()=='<img src=x>'
            page.click('#shortcuts')
            page.locator('.shortcut-row').nth(4).locator('button').last.click()
            page.locator('#shortcutKind [data-kind="keys"]').click()
            page.click('#combo')
            page.locator('#comboKeys').get_by_role('option', name='Home', exact=True).click()
            page.click('#saveShortcut')
            assert page.locator('#keys button').last.text_content()=='Home'
            page.click('#restore')
            assert page.locator('#keys button').count()==5
            page.click('#dismiss')
            page.evaluate("localStorage.setItem('chatgptnx.remote.shortcuts.v1','{')")
            page.reload()
            page.wait_for_selector('#choices button')
            page.click('#choices [data-target=fixture]')
            page.wait_for_selector('#keyboard:enabled')
            assert page.locator('#keys button').all_text_contents()==['Esc','Ctrl+C','Ctrl+V','Tab','继续']
            cdp=page.context.new_cdp_session(page)
            def touch(kind,*points):
                cdp.send('Input.dispatchTouchEvent',dict(type='touch'+kind,
                    touchPoints=[dict(x=x,y=y,id=i+1) for i,(x,y) in enumerate(points)]))
                page.wait_for_timeout(110)
            x,y=track['x']+track['width']/2,track['y']+track['height']/2
            for mode in ['Scroll','Drag']:
                box=rect(page,'#anchor'+mode)
                anchor=(box['x']+40,box['y']+20)
                touch('Start',anchor)
                touch('Start',anchor,(x,y))
                if mode=='Scroll':
                    import math
                    for i in range(7):
                        touch('Move',anchor,(x+55*math.cos(i*.8),y+55*math.sin(i*.8)))
                    assert [m['value'] for m in remote.messages if m['type']=='wheel']==[-1]*6
                    touch('Move',anchor,(x+55*math.cos(4),y+55*math.sin(4)))
                    assert [m['value'] for m in remote.messages if m['type']=='wheel'][-1]==1
                else:
                    touch('Move',anchor,(x+25,y+18))
                    assert page.is_visible('#trackpad.drag-on')
                touch('End')
            wheel=rect(page,'#anchorScroll')
            edge=(wheel['x']+22,y)
            touch('Start',edge)
            touch('Start',edge,(x,y))
            touch('Move',edge,(x,y+36))
            touch('Move',edge,(x,y-12))
            touch('End')
            assert [m['value'] for m in remote.messages if m['type']=='wheel'][-2:]==[-1,1]
            drag=[m for m in remote.messages if m.get('gestureId')]
            assert [m['type'] for m in drag]==['mouse_down','move','mouse_up'],drag
            assert len({m['gestureId'] for m in drag})==1
            # Delay the DOWN receipt. Lifting the moving finger must not end
            # the anchor, and blur must release exactly this gesture.
            page.evaluate('''()=>{
              const deliver=testCtl.onmessage;
              testCtl.onmessage=e=>{
                if(JSON.parse(e.data).gestureId){
                  testCtl.onmessage=deliver;
                  window.acceptDown=()=>deliver(e);
                }else deliver(e);
              };
              window.finger=(selector,type,id,x=160,y=570)=>{
                const b=document.querySelector(selector);
                b.dispatchEvent(new PointerEvent('pointer'+type,{pointerId:id,clientX:x,clientY:y}));
              };
              const capture=Element.prototype.setPointerCapture;
              Element.prototype.setPointerCapture=()=>{};
              finger('#anchorDrag','down',12);
              finger('#trackpad','down',13);
              finger('#trackpad','move',13,192);
              finger('#trackpad','up',13);
              Element.prototype.setPointerCapture=capture;
            }''')
            page.wait_for_timeout(120)
            assert [m['type'] for m in remote.messages if m.get('gestureId')][3:]==['mouse_down']
            page.evaluate('acceptDown()')
            page.wait_for_timeout(100)
            page.evaluate('''()=>{
              const pad=document.querySelector('#trackpad');
              pad.setPointerCapture=()=>{};
              finger('#trackpad','down',14);
              finger('#trackpad','move',14,180);
              delete pad.setPointerCapture;
            }''')
            page.wait_for_timeout(100)
            page.evaluate("dispatchEvent(new Event('blur'))")
            page.wait_for_timeout(100)
            clutch=[m for m in remote.messages if m.get('gestureId')][3:]
            assert [m['type'] for m in clutch]==['mouse_down','move','move','mouse_up'],clutch
            assert len({m['gestureId'] for m in clutch})==1
            assert 'seq' not in clutch[-1]
            page.evaluate('''()=>{
              const capture=Element.prototype.setPointerCapture;
              Element.prototype.setPointerCapture=()=>{};
              finger('#anchorDrag','down',21);
              finger('#trackpad','down',22);
              finger('#trackpad','move',22,188);
              finger('#trackpad','down',23);
              Element.prototype.setPointerCapture=capture;
            }''')
            page.wait_for_timeout(150)
            abort=[m for m in remote.messages if m.get('gestureId')][-2:]
            assert [m['type'] for m in abort]==['mouse_down','mouse_up'],abort
            assert abort[0]['gestureId']==abort[1]['gestureId']
            page.click('#keyboard')
            page.click('#fallbackKeys')
            page.wait_for_timeout(330)
            for ch in 'qing':
                page.locator('#keyRows').get_by_text(ch,exact=True).click()
            page.locator('#suggestions').get_by_text('请',exact=True).first.click()
            if light:
                snap('10-keyboard-bar-light')
            # A deterministic recognizer exercises the API without capturing audio.
            page.evaluate("""()=>{
              window.SpeechRecognition=class {
                start(){window.mic=this}
                result(...parts){this.onresult({results:parts.map(transcript=>Object.assign([{transcript}],{isFinal:transcript!=='执'}))})}
                stop(){this.stopped=true;this.onend()}
                abort(){this.aborted=true}
              };

            }""")
            page.click('#voice')
            assert page.evaluate("isSecureContext && mic.lang==='zh-CN' && !mic.interimResults && mic.continuous")
            def transcripts():
                return [m['value'] for m in remote.messages if m['type']=='text']
            page.evaluate("mic.result('继续','执')")
            page.wait_for_timeout(180)
            assert transcripts()[-2:]==['请','继续']
            page.evaluate("mic.result('继续','执行回归测试')")
            page.wait_for_timeout(180)
            assert transcripts()[-3:]==['请','继续','执行回归测试']
            assert page.is_visible('#voice[aria-pressed=true]') and page.text_content('#voice span')=='聆听中'
            assert page.is_visible('#trackpad') and not page.locator('#draftInput').count()
            page.click('#voice')
            assert page.evaluate('mic.stopped') and page.text_content('#voice span')=='语音'
            page.evaluate("mic.result('过期结果')")
            page.click('#voice')
            page.evaluate("mic.onerror({error:'not-allowed'})")
            page.wait_for_selector('#notice:has-text("请允许麦克风")')
            assert page.text_content('#voice span')=='语音' and transcripts()[-3:]==['请','继续','执行回归测试']
            page.wait_for_selector('#notice',state='hidden')
            page.click('#voice')
            page.evaluate("dispatchEvent(new Event('blur'))")
            assert page.evaluate('mic.aborted')
            page.evaluate("Object.defineProperty(window,'isSecureContext',{configurable:true,value:false})")
            page.click('#voice')
            assert not page.is_visible('input:focus,textarea:focus')
            page.click('#keyboard')
            if not light:
                page.set_viewport_size(dict(width=844,height=390))
                snap('11-landscape-dark')
                assert rect(page,'#end')['width'] == rect(page,'#end')['height'] == 36
                assert rect(page,'#trackpad')['x']>rect(page,'#stage')['width']
            page.click('#control')
            assert page.is_visible('#resumeCard canvas')
            page.wait_for_selector('#viewHubHome')
            page.click('#home')
            page.wait_for_selector('#panel')
            page.evaluate('''()=>{window.savedFetch=fetch;window.fetch=async()=>{throw Error("Failed to fetch")};testCtl.close()}''')
            page.wait_for_selector('#stateCard:has-text("网络异常")')
            assert not page.inner_text('#notice')
            assert page.inner_text('body').count('网络异常')==1
            assert page.is_visible('#stateCard #retry') and not page.is_visible('#refresh')
            page.click('#view')
            if theme=='light':
                snap('12-offline-light')
            page.click('#home')
            assert not page.is_visible('#panel')
            assert page.is_visible('#stateCard #retry')
            assert page.locator('#stateCard').count()==1
            assert not page.inner_text('#notice')
            assert page.inner_text('body').count(page.inner_text('#stateText'))==1
            page.evaluate('window.fetch=window.savedFetch')
            page.click('#retry')
            page.wait_for_selector('#link.live')
            page.click('#view')
            page.wait_for_selector('#choices button')
            assert not errors, errors
        except Exception:
            print(errors, page.locator('body').inner_text()[:300])
            raise
        finally:
            page.close()


def home_states(browser, out):
    """Feed catalogue changes over the fixture's control handler, keep frame transport real."""
    with fixture(True) as remote:
        page = browser.new_page(viewport=dict(width=390, height=844), is_mobile=True,
                                has_touch=True, device_scale_factor=2)
        page.set_default_timeout(6000)
        page.add_init_script("""window.WebSocket=class extends WebSocket {
            constructor(...args){super(...args);if(args[0].endsWith('/control'))window.ctl=this}
        }""")
        page.goto(remote.url)
        page.wait_for_selector('#choices [data-target=fixture]')

        def send(**fields):
            page.evaluate("m=>ctl.onmessage({data:JSON.stringify(m)})", fields)

        rows = [dict(id='main',kind='display',label='屏幕 1',primary=True),
                dict(id='fixture',label='Terminal · 1'),dict(id='code',label='VS Code · 2'),
                dict(id='chrome',label='Chrome · 3'),dict(id='files',label='文件资源管理器 · 4')]
        status = remote.status()
        status['current']['name']='工作 01'
        for item, value in zip(status['current']['windows'], [42,78]):
            item['remaining']=value
        send(type='list',supported=True,status=status,windows=rows,hostName='Studio-PC')
        page.click('#choices [data-target=fixture]')
        page.wait_for_selector('#keyboard:enabled')
        page.click('#control')
        page.wait_for_selector('#resumeCard canvas')
        assert page.inner_text('.cta-continue')=='继续远控'
        assert page.locator('.win-row .win-icon svg').count()==3
        assert page.locator('.qs-val').all_text_contents()==['42%','78%']
        for width,height in [(390,844),(320,568),(480,320),(568,320),(844,390),(768,1024),(1024,768)]:
            page.set_viewport_size(dict(width=width,height=height))
            page.wait_for_timeout(160)
            assert page.evaluate("viewHubHome.scrollWidth===viewHubHome.clientWidth")
            if width==1024 and height==768:
                assert page.evaluate('''switchList.getBoundingClientRect().top-primary.getBoundingClientRect().bottom<30''')
                assert page.evaluate('''Math.abs(resumeCard.getBoundingClientRect().bottom-
                    switchList.getBoundingClientRect().bottom)<2''')
            page.evaluate('viewHubHome.scrollTop=0')
            page.screenshot(path=out/f'home-{width}x{height}.png')
            page.evaluate('viewHubHome.scrollTop=viewHubHome.scrollHeight')
            assert page.locator('.qs-switch').evaluate('''e=>{
              const r=e.getBoundingClientRect();
              return r.top>=0&&r.bottom<=innerHeight&&e.contains(document.elementFromPoint(r.x+r.width/2,r.y+r.height/2))
            }'''), (width,height)
            page.screenshot(path=out/f'bottom-{width}x{height}.png')
        page.set_viewport_size(dict(width=390,height=844))
        page.click('.cta-continue')
        page.wait_for_selector('#keyboard:enabled')
        page.click('#control')
        page.wait_for_selector('#resumeCard canvas')
        page.click('.cta-fullscreen')
        page.wait_for_selector('#keyboard:enabled')
        assert '屏幕 1' in page.inner_text('#cTargetName')
        page.click('#control')
        send(type='revoked')
        assert not page.locator('#resumeCard canvas').count()
        page.wait_for_selector('#choices [data-target=fixture]')
        assert page.inner_text('#permission')=='可控制'
        assert not page.locator('#resumeCard .preview').count()
        send(type='list',supported=True,windows=rows[:1],status=status)
        assert page.inner_text('.cta-continue')=='进入整屏'
        page.wait_for_selector('#notice',state='hidden')
        page.screenshot(path=out/'home-screen-only.png')
        send(type='list',supported=True,windows=[],note='empty',status=status)
        assert page.is_visible('#stateCard') and page.is_visible('#primary')
        assert not page.is_visible('#choices') and page.is_visible('#refresh')
        page.wait_for_selector('#notice',state='hidden')
        page.screenshot(path=out/'home-empty.png')
        page.click('.qs-switch')
        page.click('#panel .btn-sw')
        assert page.is_visible('#panel .confirm-bar')
        status['current']['windows'][0]['remaining']=37
        send(type='list',supported=True,windows=[],note='empty',status=status)
        assert page.text_content('.qs-val')=='37%'
        assert page.text_content('#panel .q-pct')=='37%'
        page.click('#panel .confirm-bar:not([hidden]) .btn-cfm-cancel')
        page.close()


if __name__ == '__main__':
    out = Path(os.environ.get('NX_SCREENSHOTS', ROOT / '_wip/mobile-design'))
    out.mkdir(parents=True, exist_ok=True)
    with browser_session(Path(sys.argv[1])) as browser:
        home_states(browser, out)
        for palette in ('light', 'dark'):
            run_theme(browser, palette, out)
            print(palette, 'design checks passed')
