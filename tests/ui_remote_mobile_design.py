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
    return page.evaluate("""()=>[...document.querySelectorAll('#screen button,select,#trackpad')]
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
            assert page.locator('select').count() == 0
            assert page.locator('.hub-head').bounding_box()['height'] == 60
            assert 'Wi-Fi' in page.inner_text('#link')
            assert page.locator('.target-item .target-sub').all_inner_texts()==['主屏桌面','扩展屏幕']
            assert not page.is_visible('#resumeCard')
            assert '远程工作区' not in page.inner_text('body')
            assert page.is_visible('.hub-brand #link')
            assert rect(page,'.nx-mark')['width']==38 and page.locator('.target-ico svg').evaluate_all('els=>els.every(e=>e.getBoundingClientRect().width===21)')

            def snap(name):
                page.wait_for_timeout(240)
                assert page.evaluate('document.documentElement.scrollWidth<=innerWidth')
                assert not errors, errors
                folder=out/'extra' if name in ('04a-scroll','04b-drag','05-filmstrip') else out
                page.screenshot(path=folder/f'{name}-{theme}.png')

            def activate(target):
                page.click('#choices [data-target='+target+']')
                page.wait_for_selector('#keyboard:enabled')
                page.wait_for_timeout(250)

            activate('orca')
            page.click('#control')
            activate('fixture')
            page.click('#control')
            assert page.is_visible('#resumeCard canvas')
            assert not page.locator('.floating-nav,#native,#nativeInput,#bar #full').count()
            assert rect(page,'#home')['x']>300 and rect(page,'#home')['height']>=44
            assert page.eval_on_selector('.nx-mark rect','e=>getComputedStyle(e).fill')=='rgb(23, 23, 23)'
            assert page.eval_on_selector('#refresh svg','e=>getComputedStyle(e).strokeWidth')=='1.85px'
            snap('01-hub')
            page.click('#home')
            page.wait_for_selector('#panel article')
            assert page.locator('#panel .stats strong').all_text_contents()==['2','1','1','1']
            page.locator('#panel .btn-sw').first.click()
            assert page.locator('.confirm-bar:visible').count()==1
            assert page.inner_text('.confirm-bar:visible .confirm-msg')=='确认切换至「日常」？'
            page.eval_on_selector('#panel','e=>e.scrollTop=e.scrollHeight')
            last=rect(page,'#panel .kv-grid')
            assert last['y']+last['height']<=844
            assert page.inner_text('#view')=='← 返回'
            assert page.inner_text('#consoleTitle')=='控台' and page.is_visible('#panel .usage-summary')
            assert '12,345' in page.inner_text('#panel .usage-summary')
            assert not page.locator('#ovBodyAcct .usage-summary').count()
            page.eval_on_selector('#panel','e=>e.scrollTop=0')
            snap('02-console')
            page.click('#panel .btn-cfm-cancel:visible')
            page.click('#view')
            page.click('#resumeCard button')
            page.wait_for_selector('#keyboard:enabled')
            page.wait_for_timeout(350)
            stage,track,bar=(rect(page,q) for q in ('#stage','#trackpad','#bar'))
            assert stage['y']==48 and abs(stage['height']-392.04)<1
            assert stage['y']+stage['height']<=track['y']<track['y']+track['height']<=bar['y']
            assert bar['height']==48 and bar['y']==784
            assert abs(rect(page,'#plane canvas')['width']-stage['width'])<1
            assert all(rect(page,q)['width']>=72 and rect(page,q)['height']>=44 for q in ('#anchorDrag','#anchorScroll'))
            assert all(page.is_visible('#'+i) for i in ('pick','mode','keyboard','shortcuts'))
            assert not page.is_visible('#end')
            assert page.locator('#control').inner_text()=='停止'
            assert page.evaluate('getComputedStyle(document.body).backgroundColor')=={
                'light':'rgb(241, 243, 245)','dark':'rgb(10, 11, 14)'}[theme]
            assert 'transform' in page.eval_on_selector('#keyboard','e=>getComputedStyle(e).transitionProperty')
            assert page.locator('#bar button:visible').all_inner_texts()==['切窗','语音','键盘']
            assert rect(page,'.c-target svg')['width']==20
            assert page.locator('#bar svg').evaluate_all('els=>els.length===3 && els.every(e=>e.getBoundingClientRect().width===22)')
            snap('03-portrait')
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
                    assert page.is_visible('#dragViz')
                    assert page.eval_on_selector('#pillDrag','e=>getComputedStyle(e).color')=={
                        'light':'rgb(180, 105, 20)','dark':'rgb(240, 194, 123)'}[theme]
                snap('04a-scroll' if mode=='Scroll' else '04b-drag')
                touch('End')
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
            before=layout(page)
            leaves=sum(m['type']=='leave' for m in remote.messages)
            page.evaluate("window.originalPlane=document.querySelector('#plane canvas')")
            page.click('#pick')
            assert page.locator('.fs-card canvas').count()==2
            assert page.locator('.fs-preview.placeholder').count()==3
            snap('05-filmstrip')
            assert layout(page)==before
            # A deterministic recognizer exercises the API without capturing audio.
            page.evaluate("""()=>{
              window.SpeechRecognition=class {
                start(){window.mic=this}
                result(...parts){this.onresult({results:parts.map(transcript=>[{transcript}])})}
                stop(){this.stopped=true;this.onend()}
                abort(){this.aborted=true}
              };
              draftInput.value='请';
            }""")
            page.click('#voice')
            assert page.evaluate("isSecureContext && mic.lang==='zh-CN' && mic.interimResults && mic.continuous")
            page.evaluate("mic.result('继续','执')")
            assert page.input_value('#draftInput')=='请继续执'
            page.evaluate("mic.result('继续','执行回归测试')")
            assert page.input_value('#draftInput')=='请继续执行回归测试'
            assert page.is_visible('#voice[aria-pressed=true]') and page.inner_text('#voice')=='聆听中'
            assert not page.is_visible('#trackpad') and not page.is_visible('#draftInput:focus')
            snap('04-voice-listening')
            page.click('#voice')
            assert page.evaluate('mic.stopped') and page.inner_text('#voice')=='语音'
            page.evaluate("mic.result('过期结果')")
            assert page.input_value('#draftInput')=='请继续执行回归测试'
            page.click('#voice')
            page.evaluate("mic.onerror({error:'not-allowed'})")
            page.wait_for_selector('#notice:has-text("请允许使用麦克风")')
            assert page.inner_text('#voice')=='语音' and page.input_value('#draftInput')=='请继续执行回归测试'
            page.wait_for_selector('#notice',state='hidden')
            page.click('#voice')
            page.click('#pick')
            assert page.evaluate('mic.aborted') and page.inner_text('#voice')=='语音'
            page.evaluate('''()=>{
              window.webkitSpeechRecognition=SpeechRecognition;
              window.SpeechRecognition=undefined;
              Object.defineProperty(window,'isSecureContext',{configurable:true,value:false});
            }''')
            page.click('#voice')
            assert page.is_visible('#draftInput:focus') and page.inner_text('#voice')=='语音'
            assert not page.inner_text('#notice')
            page.evaluate("Object.defineProperty(window,'isSecureContext',{configurable:true,value:true})")
            page.click('#voice')
            assert page.inner_text('#voice')=='聆听中'
            page.click('#voice')
            page.evaluate('window.webkitSpeechRecognition=undefined')
            page.click('#voice')
            assert page.is_visible('#draftInput:focus') and not page.inner_text('#notice')
            assert page.get_attribute('#draftInput','placeholder')=='点键盘麦克风语音输入…'
            assert page.input_value('#draftInput')=='请继续执行回归测试'
            assert not any(m['type'] in ('text','key') for m in remote.messages)
            page.fill('#draftInput','')
            page.click('#keyboard')
            page.click('#keyboard')
            assert page.is_visible('#draftInput:focus') and not page.is_visible('#shortcutSheet')
            assert rect(page,'#kbdSheet')['height']==56
            expanded=rect(page,'#stage')
            assert abs(expanded['y']+expanded['height']+10-rect(page,'#kbdSheet')['y'])<1
            snap('04-keyboard-bar')
            keyboard_layout=layout(page)
            assert page.locator('textarea#draftInput[enterkeyhint=send]').count()==1
            page.evaluate('''()=>{
              const d=document.querySelector('#draftInput');
              d.focus();
              d.dispatchEvent(new CompositionEvent('compositionstart'));
              for(const value of ['qing','请','请继续，','请继续执行回归测试，完成后汇报结果']){
                d.value=value;
                d.dispatchEvent(new InputEvent('input',{isComposing:true}));
                d.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',isComposing:true}));
              }
              d.dispatchEvent(new CompositionEvent('compositionend',{data:d.value}));
            }''')
            assert page.input_value('#draftInput')=='请继续执行回归测试，完成后汇报结果'
            assert not any(m['type'] in ('text','key') for m in remote.messages)
            page.evaluate('document.activeElement.blur()')
            assert not page.is_visible('.pad-bar')
            value='文'*199+'🌕'+'字'*201
            page.fill('#draftInput',value)
            page.click('.btn-draft-send')
            page.wait_for_selector('#draftInput:placeholder-shown')
            packets=[m['value'] for m in remote.messages if m['type'] in ('text','key')]
            assert packets==[value[:200],value[200:400],value[400:],'Enter'],packets
            page.fill('#draftInput','保留')
            page.click('.btn-draft-fill')
            page.wait_for_selector('#draftInput:placeholder-shown')
            assert [m['value'] for m in remote.messages if m['type'] in ('text','key')][-1]=='保留'
            assert layout(page)==keyboard_layout
            page.fill('#draftInput','拒收保留')
            page.evaluate('''()=>{
              const deliver=testCtl.onmessage;
              testCtl.onmessage=e=>{
                const m=JSON.parse(e.data);
                if(m.type==='ack'&&m.seq){
                  testCtl.onmessage=deliver;
                  deliver({data:JSON.stringify({...m,type:'rejected',error:'invalid_text'})});
                }else deliver(e);
              };
            }''')
            page.click('.btn-draft-send')
            page.wait_for_selector('#notice:has-text("草稿已保留")')
            assert page.input_value('#draftInput')=='拒收保留'
            assert [m['value'] for m in remote.messages if m['type'] in ('text','key')][-1]=='拒收保留'
            page.click('#keyboard')
            assert page.locator('.pad-bar .seg-btn').all_inner_texts()==['触控板','直触','快捷键']
            original=rect(page,'.pad-card')
            page.click('#shortcuts')
            assert rect(page,'.pad-card')==original and not page.is_visible('#trackpad')
            assert page.is_visible('.pad-card #shortcutSheet') and page.is_visible('#shortcuts.active')
            assert not page.is_visible('#kbdSheet') and not page.locator('textarea:focus').count()
            assert page.locator('#shortcutSheet [data-key]').count()==15
            page.wait_for_selector('#notice',state='hidden')
            snap('05-shortcuts')
            page.click('#mode')
            assert page.is_visible('#trackpad') and not page.is_visible('#shortcutSheet')
            page.click('[aria-controls=overlaySheet]:visible')
            assert page.inner_text('#full')=='全屏'
            snap('06-overlay')
            page.click('.anchor-swap')
            assert page.evaluate("localStorage.getItem('nx-swap')")=='1'
            assert rect(page,'#anchorDrag')['x']>rect(page,'#anchorScroll')['x']
            page.click('.anchor-swap')
            assert layout(page)==before
            assert 'JPEG' in page.inner_text('#ovBodyDiag')
            page.click('#ovTabAcct')
            assert page.is_visible('#ovBodyAcct article')
            page.click('#ovTabDiag')
            page.click('.btn-diag-act.primary')
            assert page.is_disabled('#keyboard') and page.is_visible('#privacyCurtain')
            assert not page.locator('.fs-card canvas').count()
            page.click('#privacyCurtain')
            assert page.is_enabled('#keyboard') and layout(page)==before
            assert page.evaluate("originalPlane===document.querySelector('#plane canvas')")
            assert sum(m['type']=='leave' for m in remote.messages)==leaves
            page.click('[aria-controls=overlaySheet]:visible')
            page.click('#full')
            page.wait_for_selector('#screen:is(:fullscreen,.immersive)')
            page.click('#mDirect')
            assert not page.is_visible('#trackpad')
            page.click('#mode')
            page.click('#pick')
            page.wait_for_selector('#filmstripTray')
            page.click('#pick')
            assert not page.is_visible('#filmstripTray')
            page.click('[aria-controls=overlaySheet]:visible')
            page.click('#full')
            page.wait_for_timeout(250)
            assert not page.evaluate("document.querySelector('#screen').matches(':fullscreen,.immersive')")
            page.set_viewport_size(dict(width=844,height=390))
            page.wait_for_selector('#end')
            assert page.locator('#bar button:visible').all_inner_texts()==['切窗','语音','键盘']
            hud=rect(page,'.ls-hud')
            assert hud['height']==26 and page.is_visible('.ls-hud #end')
            stage,card,bar=(rect(page,q) for q in ('#stage','.pad-card','#bar'))
            assert .70<=stage['width']/(stage['width']+card['width'])<=.72
            assert stage['width']>550 and card['x']+card['width']==834
            assert bar['height']==44 and bar['x']>=card['x'] and bar['y']>=card['y']
            assert bar['x']+bar['width']<=834 and bar['y']+bar['height']<=380
            snap('07-landscape')
            page.click('#shortcuts')
            assert rect(page,'#stage')==stage and rect(page,'#bar')==bar
            snap('07a-landscape-shortcuts')
            page.click('#mode')
            page.click('[aria-controls=overlaySheet]:visible')
            assert page.eval_on_selector('#ovBodyDiag','''e=>{
              e.scrollTop=e.scrollHeight;
              return e.scrollTop>0 && document.querySelector('#accountPeek button').getBoundingClientRect().bottom<=e.getBoundingClientRect().bottom;
            }''')
            page.click('#accountPeek button')
            assert page.eval_on_selector('#ovBodyAcct','''e=>{
              e.scrollTop=e.scrollHeight;
              return e.scrollTop>0 && e.lastElementChild.getBoundingClientRect().bottom<=e.getBoundingClientRect().bottom;
            }''')
            page.click('.sh-close')
            assert not page.is_visible('.c-top')
            assert rect(page,'.pad-card')==card and rect(page,'#bar')==bar
            assert rect(page,'#stage')['height']==370 and page.is_visible('#end')
            assert rect(page,'#pillDrag')['height']==28
            assert all(rect(page,q)['width']>=72 and rect(page,q)['height']>=44 for q in ('#anchorDrag','#anchorScroll'))
            page.click('#end')
            page.set_viewport_size(dict(width=390,height=844))
            page.wait_for_selector('#viewHubHome')
            page.click('#home')
            page.wait_for_selector('#panel')
            page.evaluate('''()=>{window.savedFetch=fetch;window.fetch=async()=>{throw Error("Failed to fetch")};testCtl.close()}''')
            page.wait_for_selector('#stateCard:has-text("网络连接失败，请稍后重试")')
            assert not page.inner_text('#notice')
            assert page.inner_text('body').count('网络连接失败，请稍后重试')==1
            assert page.is_visible('#stateCard #retry') and not page.is_visible('#refresh')
            page.click('#view')
            if theme=='light':
                snap('08-offline')
            page.click('#home')
            page.wait_for_selector('#panel')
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


if __name__ == '__main__':
    out = Path(os.environ.get('NX_SCREENSHOTS', ROOT / '_wip/mobile-design'))
    out.mkdir(parents=True, exist_ok=True)
    with browser_session(Path(sys.argv[1])) as browser:
        for palette in ('light', 'dark'):
            run_theme(browser, palette, out)
            print(palette, 'design checks passed')