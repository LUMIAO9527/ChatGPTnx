"""Loopback touch routing. The terminal and lease are synthetic."""
import os
from pathlib import Path
from ui_remote_mobile_checks import browser_session,fixture


def run(browser,w,h):
    with fixture(True) as remote:
        p=browser.new_page(viewport=dict(width=w,height=h),is_mobile=True,has_touch=True)
        p.set_default_timeout(5000)
        p.add_init_script("""window.WebSocket=class extends WebSocket {
            constructor(...args){super(...args);if(args[0].endsWith('/control'))window.socket=this}
        }""")
        c=p.context.new_cdp_session(p)
        def touch(kind,*points):
            c.send('Input.dispatchTouchEvent',dict(type='touch'+kind,
                touchPoints=[dict(x=x,y=y,id=i+1) for i,(x,y) in enumerate(points)]))
            p.wait_for_timeout(65)
        def events():
            return [(m['type'],m.get('value')) for m in remote.messages
                    if m['type'] in ('wheel','move','tap','mouse_down','mouse_up')]
        def only(n,kind):
            result=events()[n:]
            assert result and {k for k,v in result}=={kind},(w,h,result,kind)
            return result
        p.add_init_script("sessionStorage.setItem('nx-keyboard','fallback')")
        p.goto(remote.url)
        p.click('#choices [data-target=fixture]')
        p.wait_for_selector('#keyboard:enabled')
        p.tap('#keyboard')
        p.wait_for_timeout(390)
        assert p.locator('#pad').evaluate('e=>!e.childElementCount')
        assert p.locator('#anchorDrag').get_attribute('aria-label').startswith('拖动')
        assert p.locator('#anchorScroll').get_attribute('aria-label').startswith('滚轮')
        assert p.locator('#trackpad').evaluate("""t=>{
          const s=getComputedStyle(t);
          return s.backgroundImage==='none'&&s.borderTopWidth==='0px'&&!t.textContent.trim()&&!t.querySelector('svg');
        }""")
        track=p.locator('#trackpad').bounding_box()
        edge=p.locator('#anchorScroll').bounding_box()
        assert edge['width']==48 and edge['height']==track['height']
        x,y=track['x']+track['width']/2,track['y']+track['height']/2
        r=edge['x']+25
        for delta in (0,2):
            touch('Start',(r,y))
            touch('Move',(r-86,y+delta))
            touch('End')
        assert not events(),events()
        touch('Start',(x,y),(r,y))
        touch('End')
        assert not events(),('mixed contact',events())
        touch('Start',(r,y+24))
        assert p.is_visible('#trackpad.scroll-on')
        touch('Move',(x,y-24))
        touch('End')
        assert events()==[('wheel',-2)],events()
        assert not p.is_visible('#trackpad.scroll-on')
        n=len(events())
        touch('Start',(x,y))
        touch('Move',(r,y-16))
        touch('Move',(r,y+24))
        touch('End')
        only(n,'move')
        n=len(events())
        touch('Start',(x-28,y+20),(x+28,y+20))
        touch('Move',(x-28,y-15),(x+28,y-15))
        touch('Move',(x-28,y-26),(x+28,y-26))
        touch('End')
        assert all(v<0 for k,v in only(n,'wheel'))
        n=len(events())
        touch('Start',(r,y+24))
        touch('Move',(r,y-20))
        touch('Cancel')
        only(n,'wheel')
        assert not p.is_visible('#trackpad.scroll-on')
        n=len(events())
        # Browser dispatches a parallel swipe one contact at a time, including
        # when the fingers are staggered rather than sitting side by side.
        touch('Start',(x-10,y+22),(x+10,y+2))
        touch('Move',(x-10,y-14),(x+10,y-34))
        touch('End')
        only(n,'wheel')
        # A single finger and a pinch can start where the old video strip was.
        b=p.locator('#pad').bounding_box()
        u,v=b['x']+b['width']-32,b['y']+b['height']/2
        n=len(events())
        touch('Start',(u,v-20))
        touch('Move',(u,v+20))
        touch('End')
        only(n,'move')
        n=len(events())
        before=p.locator('#plane').bounding_box()['width']
        touch('Start',(u,v),(u-48,v))
        touch('Move',(u,v),(u-96,v))
        touch('End')
        assert p.locator('#plane').bounding_box()['width']>before*1.5
        assert len(events())==n,events()[n:]
        touch('Start',(r,y+26))
        touch('Move',(r,y))
        only(n,'wheel')
        p.evaluate("socket.onmessage({data:JSON.stringify({type:'revoked'})})")
        p.wait_for_selector('#keyboard:disabled',state='attached')
        n=len(events())
        touch('Move',(r,y-32))
        touch('End')
        assert len(events())==n and not p.locator('#trackpad').evaluate("e=>e.classList.contains('scroll-on')")
        print(w,h,'passed',flush=True)
        p.close()


if __name__=='__main__':
    with browser_session(Path(os.environ['NX_BROWSER'])) as browser:
        for width,height in ((320,568),(480,320),(568,320),(390,844),(844,390)):
            run(browser,width,height)
