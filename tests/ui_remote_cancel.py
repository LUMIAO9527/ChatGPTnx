"""Trusted touch input in headless Chromium. Only the 25 ms batch clock is gated."""
from pathlib import Path
import sys
from ui_remote_mobile_checks import browser_session, fixture


def gate(page):
    page.evaluate("""()=>{
      const schedule=window.setTimeout, cancel=window.clearTimeout, jobs=new Map();
      let id=0;
      window.setTimeout=(fn,ms,...args)=>{
        if(ms!==25)return schedule(fn,ms,...args);
        jobs.set(--id,fn);return id;
      };
      window.clearTimeout=i=>{if(!jobs.delete(i))cancel(i)};
      window.drain=()=>{const n=jobs.size;for(const f of jobs.values())f();jobs.clear();return n};
      window.pos=()=>{const p=document.querySelector('#pointer').style;
                      return [parseFloat(p.left)/100,parseFloat(p.top)/100]};
      window.events=[];
      for(const type of ['pointerdown','pointercancel','pointerup','lostpointercapture'])
        addEventListener(type,e=>{if(e.isTrusted){events.push(type);window.pid=e.pointerId}},true);
    }""")
    cdp=page.context.new_cdp_session(page)
    def touch(kind,x=None,y=None):
        cdp.send('Input.dispatchTouchEvent',dict(type='touch'+kind,
                 touchPoints=[] if x is None else [dict(x=x,y=y,id=1)]))
    return touch


def run(browser):
    failed=[]
    with fixture(True) as host:
        page=browser.new_page(viewport=dict(width=810,height=390),has_touch=True,is_mobile=True)
        page.set_default_timeout(5000)
        page.add_init_script("""{
          window.wire=[];
          window.WebSocket=class extends WebSocket {
            constructor(...args){super(...args);if(args[0].endsWith('/control'))window.ctl=this}
            send(data){
              if(this===window.ctl){
                const m=JSON.parse(data);
                if(['move','tap'].includes(m.type))wire.push(m);
              }
              super.send(data);
            }
          };
        }""")
        page.goto(host.url)
        page.wait_for_selector('#choices button')
        page.click('#choices [data-target=fixture]')
        page.wait_for_selector('#keyboard:enabled')
        page.wait_for_timeout(250)
        touch=gate(page)
        def pos():
            return page.evaluate('pos()')
        def near(a,b):
            return all(abs(i-j)<.00001 for i,j in zip(a,b))
        for surface in ('#trackpad','#pad'):
            if surface=='#pad':
                page.tap('[aria-controls=overlaySheet]:visible')
                page.tap('#full')
                page.wait_for_timeout(220)
                page.tap('[aria-controls=overlaySheet]:visible')
                page.tap('#mode')
                page.wait_for_selector('#pointer')
            r=page.locator(surface).bounding_box()
            x,y=r['x']+.4*r['width'],r['y']+.5*r['height']
            for action in ('up','cancel','lost','blur','lease','partial','modeCancel','beforeTap'):
                i=page.evaluate('events.length=0;wire.length')
                start=pos()
                touch('Start',x,y)
                sign=-1 if start[0]>.5 else 1
                touch('Move',x+13*sign,y+7*sign)
                if action=='partial':
                    page.wait_for_timeout(55)
                    assert page.evaluate('drain()')==1
                    i+=1
                    start=pos()
                touch('Move',x+24*sign,y+10*sign)
                page.wait_for_timeout(55)
                assert page.evaluate("wire.length")==i
                predicted=pos()
                assert not near(start,predicted),(surface,action,start,predicted)
                if action=='modeCancel':
                    # A mode change may clear the active finger before pointercancel.
                    page.evaluate("()=>{const b=document.querySelector('#mode');b.click();b.click()}")
                if action in ('cancel','partial','modeCancel'):
                    touch('Cancel')
                    assert page.evaluate("events.includes('pointercancel')")
                else:
                    if action=='lost':
                        page.evaluate('s=>document.querySelector(s).releasePointerCapture(pid)',surface)
                        touch('Move',x+46*sign,y+14*sign)
                        page.wait_for_timeout(55)
                        assert page.evaluate("events.includes('lostpointercapture')")
                    elif action=='blur':
                        page.evaluate("dispatchEvent(new Event('blur'))")
                        touch('Move',x+40*sign,y+12*sign)
                    elif action=='lease':
                        page.evaluate("""()=>{
                          for(const m of [{type:'released'},{type:'acquired',leaseId:'next'}])
                            ctl.onmessage({data:JSON.stringify(m)});
                        }""")
                    touch('End')
                if action=='up':
                    assert page.evaluate("events.slice(-2).join()==='pointerup,lostpointercapture'")
                if action!='beforeTap':
                    page.evaluate('drain()')
                restored=pos()
                page.touchscreen.tap(x,y)
                page.evaluate('drain()')
                page.wait_for_timeout(100)
                wire=page.evaluate('wire')
                received=[m for m in host.messages if m['type'] in ('move','tap')]
                assert wire==received
                if action=='partial':
                    assert wire[i-1]['type']=='move' and near([wire[i-1]['x'],wire[i-1]['y']],start)
                batch=wire[i:]
                normal=action in ('up','beforeTap')
                expected=predicted if normal else start
                types=[m['type'] for m in batch]
                ok=(types==(['move','tap'] if normal else ['tap']) and near(restored,expected)
                    and all(near((m['x'],m['y']),expected) for m in batch))
                if not ok:
                    failed.append((surface,action))
                if action=='lease':
                    assert batch[-1]['leaseId']=='next'
                print(surface,action,types,start,predicted,restored,ok)
        page.close()
    assert not failed,failed


if __name__=='__main__':
    with browser_session(Path(sys.argv[1])) as browser:
        run(browser)
