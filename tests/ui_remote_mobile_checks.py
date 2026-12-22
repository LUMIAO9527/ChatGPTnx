"""Real Chromium, loopback only. No account access or Windows input."""
import io
import os
from PIL import Image
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0,str(ROOT/'tools'))
from build_mobile_harness import fixture
from browser_session import browser_session


def canvas_boundaries(page):
    # Hold one decoded JPEG until the next target has painted.
    page.evaluate("""()=>{
      const decode=window.createImageBitmap;
      let ready;
      window.decoded=new Promise(resolve=>ready=resolve);
      window.createImageBitmap=async (...args)=>{
        window.createImageBitmap=decode;
        const image=window.oldImage=await decode(...args);
        await new Promise(resolve=>{window.finishDecode=resolve;ready()});
        return image;
      };
      window.blank=()=>{
        const c=document.querySelector('#plane canvas');
        return c.hidden && !c.getContext('2d').getImageData(0,0,c.width,c.height).data.some(Boolean);
      };
    }""")
    page.evaluate("Promise.race([decoded,new Promise((_,fail)=>setTimeout(fail,3000))])")
    # Check synchronously, before any reply from the new target can arrive.
    assert page.evaluate("""()=>{
      document.querySelector('#pick').click();
      document.querySelector('.fs-card[data-target=second]').click();
      return blank();
    }"""), 'switch left pixels in the hidden canvas'
    page.wait_for_selector('#keyboard:enabled')
    assert page.evaluate("""async()=>{
      const ctx=document.querySelector('#plane canvas').getContext('2d'),draw=ctx.drawImage;
      let stale=false;
      ctx.drawImage=function(image,...args){
        if(image===oldImage)stale=true;
        return draw.call(this,image,...args);
      };
      finishDecode();
      await new Promise(requestAnimationFrame);
      ctx.drawImage=draw;
      return !stale && oldImage.width===0;
    }"""), 'late JPEG must be closed without painting'
    assert page.is_visible('#plane canvas')
    page.click('#control:visible')
    assert page.evaluate('blank()'), 'stop left pixels in the hidden canvas'
    page.click('#choices [data-target=fixture]')
    page.wait_for_selector('#keyboard:enabled')
    page.evaluate("""testControl.onmessage({data:JSON.stringify({type:'revoked'})})""")
    assert page.evaluate('blank()'), 'revocation left pixels in the hidden canvas'


def pairing_card(browser,theme):
    with fixture(False) as remote:
        page=browser.new_page(viewport=dict(width=320,height=640),color_scheme=theme)
        try:
            page.route('**/v2/pair',lambda route: route.fulfill(
                status=202,headers={'X-NX':'2'},json={'id':'NX1234ABCDE','proof':'fixture'}))
            page.goto(remote.url)
            code=page.locator('.pair-code')
            code.wait_for(timeout=4000)
            assert code.inner_text()=='NX1234 ABCDE'
            assert page.is_hidden('#home')
            assert code.evaluate('(el)=>el.scrollWidth<=el.clientWidth && el.parentElement.scrollWidth<=el.parentElement.clientWidth')
            assert not page.evaluate('location.hash')
        finally:
            page.close()


def native_titles(browser):
    with fixture(True) as remote:
        remote.native_titles=True
        page=browser.new_page(viewport=dict(width=390,height=844),has_touch=True)
        errors=[]
        page.on('pageerror',lambda e:errors.append(str(e)))
        try:
            page.add_init_script("""{
              const Native=WebSocket;window.frameOpens=0;
              window.WebSocket=class extends Native {
                constructor(...a){super(...a);if(a[0].endsWith('/frames')){window.frameOpens++;window.frameSocket=this}}
              }
            }""")
            page.goto(remote.url)
            page.wait_for_selector('#permission:visible' ,timeout=7000)
            assert not errors,errors
            assert page.is_hidden('#stateCard')
            assert page.locator('#resumeCard .cta-continue').get_attribute('data-target')=='1a-2b-3c'
            assert '文档 · 测试' in page.inner_text('#resumeCard')
            assert '终端' in page.inner_text('#switchList')
            page.click('#resumeCard .cta-continue')
            page.wait_for_selector('#plane canvas',timeout=5000)
            assert '文档 · 测试' in page.inner_text('#cTargetName')
            page.evaluate('frameSocket.close()')
            for _ in range(50):
                if page.evaluate('frameOpens')==2:break
                page.wait_for_timeout(100)
            assert page.evaluate('frameOpens')==2,(errors,page.inner_text('#notice'))
            page.wait_for_selector('#keyboard:enabled',timeout=5000)
            assert '文档 · 测试' in page.inner_text('#cTargetName')
            assert not errors,errors
        finally:
            page.close()


def resume_after_approval(browser):
    with fixture(True) as remote:
        page=browser.new_page(viewport=dict(width=390,height=844))
        try:
            page.add_init_script("""{
              // Also lose the first control list while pong replies keep arriving.
              const Native=WebSocket;
              window.WebSocket=class extends Native {
                constructor(...args){
                  super(...args);
                  if(args[0].endsWith('/control'))this.addEventListener('message',e=>{
                    if(!window.dropped&&JSON.parse(e.data).type==='list'){
                      window.dropped=true;
                      e.stopImmediatePropagation();
                    }
                  });
                }
              };
              const native=window.fetch;
              window.sessions=0;
              window.fetch=async(...args)=>{
                if(String(args[0]).endsWith('/v2/session')&&++window.sessions===1){
                  Object.defineProperty(document,'hidden',{configurable:true,value:true});
                  document.dispatchEvent(new Event('visibilitychange'));
                }
                return native(...args);
              };
            }""")
            page.goto(remote.url)
            for _ in range(60):
                if page.evaluate('window.sessions')==1:break
                page.wait_for_timeout(100)
            assert page.evaluate('window.sessions')==1
            page.wait_for_timeout(250)
            page.evaluate("""()=>{
              delete document.hidden;
              document.dispatchEvent(new Event('visibilitychange'));
            }""")
            page.wait_for_selector('#choices .target-item',timeout=6000)
            assert page.evaluate('window.sessions===2&&window.dropped')
            assert any(m['type']=='windows' for m in remote.messages)
            assert page.is_hidden('#stateCard')
        finally:
            page.close()


def mobile(browser,theme,out):
    with fixture(True) as remote:
        page=browser.new_page(viewport=dict(width=390,height=844),color_scheme=theme,has_touch=True)
        errors=[]
        page.on('pageerror',lambda e:errors.append(str(e)))
        page.set_default_timeout(6000)
        try:
            page.add_init_script('''{
              const Native=WebSocket;
              window.WebSocket=class extends Native {
                constructor(...args){
                  super(...args);
                  if(args[0].endsWith('/control'))window.testControl=this;
                }
              };
            }''')
            page.goto(remote.url)
            page.wait_for_selector('#choices .target-item')
            assert not page.is_visible('#panel')
            page.click('#home')
            page.wait_for_selector('#panel article')
            assert not page.evaluate('location.hash')
            page.evaluate('''()=>{
              window.stale=testControl;stale.onclose=null;
              dispatchEvent(new Event('pagehide'));
              document.dispatchEvent(new Event('visibilitychange'));
            }''')
            page.wait_for_selector('#link.live')
            assert page.evaluate('testControl!==stale')
            page.evaluate('''()=>{
              window.stale=testControl;stale.onclose=null;stale.onmessage=null;
            }''')
            for _ in range(60):
                page.wait_for_timeout(95)
                if page.evaluate("testControl!==stale && !!document.querySelector('#link.live')"):
                    break
            else:
                raise AssertionError('missing control watchdog reconnect')
            assert page.locator('#panel .usage-summary strong').all_text_contents()==['12,345','84,321','$1.23']
            page.screenshot(path=out/f'mobile-console-{theme}.png')
            remote.empty=True
            page.click('#view')
            page.wait_for_selector('#stateCard:has-text("电脑当前没有可控制的窗口")')
            assert '正在读取' not in page.inner_text('#stateCard')
            remote.empty=False
            if theme=='light':
                remote.silent=True
                page.click('#refresh')
                page.wait_for_selector('#stateCard:has-text("读取超时")',timeout=7500)
                remote.silent=False
                assert not page.inner_text("#notice")
            page.click('#refresh')
            page.wait_for_selector('#choices .target-item')
            page.wait_for_timeout(150)
            assert any(m['type']=='windows' for m in remote.messages), 'refresh must re-read the desktop list'
            page.click('#choices [data-target=fixture]')
            page.wait_for_selector('#plane canvas')
            assert page.locator('#choices .target-item').count()==5
            page.click('#pick')
            page.wait_for_selector('#filmstripTray')
            assert page.locator('.fs-card').count()==5
            page.screenshot(path=out/f'mobile-window-picker-{theme}.png')
            page.click('#pick')
            assert '开始控制' not in page.inner_text('#screen')
            width=page.locator('#stage').bounding_box()['width']
            for target in ('main','second','orca','fixture'):
                page.click('#pick')
                page.click(f'.fs-card[data-target={target}]')
                page.wait_for_selector('#keyboard:enabled')
                assert page.locator('#control').inner_text()=='停止'
                assert page.locator('#stage').bounding_box()['width']==width
                assert abs(page.locator('#plane canvas').bounding_box()['width']-width)<=2
                assert [m['windowId'] for m in remote.messages if m['type']=='acquire'][-1]==target
            pointer=page.locator('#pointer')
            pointer.wait_for(state='visible')
            assert pointer.get_attribute('hidden') is None
            assert pointer.bounding_box()['width']==21
            def white_pixels():
                # Blank, dark part of the synthetic terminal, including the
                # position of its legacy baked-in arrow.
                box = pointer.bounding_box() or tip
                clip = dict(x=box['x'],y=box['y'],width=45,height=32)
                pixels = Image.open(io.BytesIO(page.screenshot(clip=clip))).convert('RGB')
                return sum(n for n,rgb in pixels.getcolors(45*32) if min(rgb)>230)
            tip = pointer.bounding_box()
            assert white_pixels()>40
            page.screenshot(path=out/f'mobile-window-{theme}.png')
            page.tap('[aria-controls=overlaySheet]:visible')
            page.tap('#mDirect')
            page.wait_for_timeout(300)
            page.wait_for_timeout(100)
            page.tap('#pad')
            pointer.wait_for(state='hidden')
            assert white_pixels()==0
            page.tap('[aria-controls=overlaySheet]:visible')
            page.tap('#mode')
            page.wait_for_timeout(300)
            page.wait_for_timeout(100)
            page.tap('#trackpad')
            pointer.wait_for(state='visible')
            page.wait_for_timeout(150)
            assert [m['value'] for m in remote.messages if m['type']=='tap']==['left','left']
            # Stop and reselect in one turn, before the old frame channel closes.
            page.tap('[aria-controls=overlaySheet]:visible')
            page.tap('#mDirect')
            page.wait_for_timeout(300)
            page.wait_for_timeout(100)
            page.tap('#pad')
            pointer.wait_for(state='hidden')
            page.evaluate('''()=>{
              document.querySelector('#control').click();
              document.querySelector('#choices [data-target=fixture]').click();
            }''')
            page.wait_for_selector('#keyboard:enabled')
            pointer.wait_for(state='visible')
            assert page.locator('#mode').text_content()=='触控板'
            assert page.locator('#pointer').count()==1
            assert page.locator('#keys button').count()==5
            for w,h in [(320,568),(412,915),(366,810),(366,643),(366,480),(810,390),(844,390)]:
                page.set_viewport_size(dict(width=w,height=h))
                page.wait_for_timeout(100)
                assert page.evaluate('document.documentElement.scrollWidth<=innerWidth')
                assert page.evaluate('''()=>[...document.querySelectorAll('.micro-anchor-hit,#trackpad')]
                    .filter(e=>e.offsetWidth).every(e=>e.offsetWidth>=44&&e.offsetHeight>=44)''')
                stage=page.locator('#stage').bounding_box()
                track=page.locator('#trackpad').bounding_box()
                assert track['y']+track['height']<=h
                if w<h:
                    assert stage['y']+stage['height']<=track['y']
                else:
                    assert stage['x']+stage['width']<=track['x']
            page.click('#keyboard')
            page.click('[aria-controls=overlaySheet]:visible')
            page.click('#full')
            page.wait_for_selector('#screen:is(:fullscreen,.immersive)')
            page.wait_for_timeout(250)
            page.screenshot(path=out/f'mobile-immersive-{theme}.png')
            page.click('[aria-controls=overlaySheet]:visible')
            page.click('#full')
            page.wait_for_selector('#bar')
            page.click('#keyboard')
            page.wait_for_timeout(300)
            assert page.is_visible('#systemText:focus')
            ime=page.context.new_cdp_session(page)
            ime.send('Input.imeSetComposition',dict(text='shubiao',selectionStart=7,selectionEnd=7))
            assert page.is_disabled('#commitText')
            assert not [m for m in remote.messages if m['type'] in ('key','text')]
            ime.send('Input.insertText',dict(text='鼠标指针'))
            page.click('#commitText')
            page.wait_for_timeout(250)
            assert [m['value'] for m in remote.messages if m['type'] in ('key','text')]==['鼠标指针']
            assert page.is_disabled('#commitText')
            page.click('#fallbackKeys')
            page.wait_for_timeout(300)
            assert page.is_visible('#trackpad') and not page.is_visible('textarea:focus,input:focus')
            for _ in range(2):
                for ch in 'ha':
                    page.locator('#keyRows').get_by_text(ch,exact=True).click()
                page.locator('#suggestions').get_by_text('哈',exact=True).click()
            page.wait_for_timeout(200)
            assert [m['value'] for m in remote.messages if m['type'] in ('key','text')]==['鼠标指针','哈','哈']
            assert not page.locator('#draftInput').count()
            def layout():
                return page.evaluate("""()=>['#screen','#stage','#plane canvas'].map(s=>{
                  const {top,height}=document.querySelector(s).getBoundingClientRect();
                  return [top,height];
                })""")
            page.wait_for_timeout(350)
            page.click('#keyboard')
            page.wait_for_timeout(300)
            before=layout()
            page.click('#keys button:text-is("继续")')
            page.wait_for_selector('#notice:has-text("未提交")')
            assert page.eval_on_selector('#notice','e=>getComputedStyle(e).position')=='absolute'
            assert layout()==before
            page.wait_for_selector('#notice',state='hidden')
            assert layout()==before
            page.click('[aria-controls=overlaySheet]:visible')
            page.click('#mode')
            page.wait_for_timeout(300)
            def authority(state,revision,masked=False):
                page.evaluate("""m=>testControl.onmessage({data:JSON.stringify(m)})""",
                              dict(type='authority',state=state,revision=revision,masked=masked,
                                   generation=7,epoch='demo',windowId='fixture',protection=0,autoResume=state=='LOCAL_READY'))
            authority('LOCAL_BUSY',1)
            assert not page.is_visible('#authority')
            assert layout()==before
            assert page.locator('#keyboard').is_disabled()
            assert not pointer.is_visible()
            assert not page.locator('#authority button').is_visible()
            authority('LOCAL_READY',2)
            assert not page.locator('#authority').count()
            page.wait_for_timeout(150)
            assert [m for m in remote.messages if m['type']=='resume']==[
                dict(type='resume',automatic=True,epoch='demo',windowId='fixture',generation=7)]
            assert layout()==before
            authority('PROTECTED_PAUSE',3,True)
            page.wait_for_timeout(200)
            assert not page.locator('#plane canvas').is_visible()
            assert not pointer.is_visible()
            assert page.locator('#control').is_enabled()
            page.click('#control:visible')
            page.click('#home')
            page.wait_for_timeout(100)
            assert any(m['type']=='leave' for m in remote.messages)
            page.click('#view')
            page.click('#choices [data-target=fixture]')
            page.wait_for_selector('#plane canvas')
            page.wait_for_selector('#keyboard:enabled')
            canvas_boundaries(page)
            page.wait_for_selector('#plane canvas',state='hidden')
            assert not pointer.is_visible()
            for error in ('Failed to fetch','TypeError: Failed to fetch','Load failed'):
                page.add_init_script("window.fetch=async()=>{throw Error("+repr(error)+")}")
                page.reload()
                page.wait_for_selector('#stateCard:has-text("网络连接失败，请稍后重试")')
                assert not page.inner_text('#notice')
                assert page.inner_text('body').count('网络连接失败，请稍后重试')==1
            assert not errors,errors
        except Exception:
            print(errors,page.locator('body').inner_text()[:250])
            raise
        finally:
            page.close()


if __name__=='__main__':
    out=Path(os.environ.get('NX_SCREENSHOTS',ROOT/'_wip/screenshots'))
    out.mkdir(parents=True,exist_ok=True)
    with browser_session(Path(sys.argv[1])) as browser:
        native_titles(browser)
        resume_after_approval(browser)
        for theme in ('light','dark'):
            pairing_card(browser,theme)
            mobile(browser,theme,out)
            print(theme,'passed')
