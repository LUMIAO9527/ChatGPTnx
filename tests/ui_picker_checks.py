"""Headless loopback. Real grants, frames, WebSockets and UI. No native desktop calls."""
from contextlib import nullcontext
from pathlib import Path
import sys
import time
import threading
from types import MethodType
import shutil
from PIL import Image

ROOT_DIR = Path(__file__).resolve().parents[1]
sys.path.insert(0,str(ROOT_DIR/'tools'))
from test_remote_picker import SingleWindow, ROOT, PICK, SIZE, stream, win, picker

probe = picker.Follow.probe
from build_mobile_harness import fixture
from browser_session import browser_session
from ui_remote_cancel import gate


def run(browser,sim,interrupt=False):
    def capture(resources, hwnd, *, monitor, overlay):
        assert not monitor and hwnd in (ROOT,PICK)
        image = Image.new('RGB',SIZE,'red' if hwnd==ROOT else 'blue')
        return nullcontext(lambda:(image,time.monotonic_ns()))

    win.u.SetThreadDpiAwarenessContext = lambda _: -4
    def observe(a,screen):
        assert not screen
        a.follow.probe=MethodType(probe,a.follow)
        threading.Thread(target=a.follow.inspect,args=(lambda:False,),daemon=True).start()
    sim.replace(stream,unlocked=lambda:None,threading=threading,time=time,capture=capture,observe=observe,
                supports_overlay=lambda _:True,catalogue=lambda _: {'app':win.identity(ROOT)})
    sim.replace(stream.rtc,upgrade=lambda *_: None)
    trace = []
    with fixture(True) as remote:
        from nx.remote_assets import FILES
        remote.paths.resources=remote.paths.data
        dest=remote.paths.resources/'remote-mobile'
        dest.mkdir()
        for name in FILES:
            folder=ROOT_DIR/'src/ui' if name=='tokens.css' else ROOT_DIR/'src/ui/remote-mobile'
            shutil.copyfile(folder/name,dest/name)
        remote.supported=True
        remote.control=MethodType(stream.Streams.control,remote)
        remote.frames=MethodType(stream.Streams.frames,remote)
        def command(s,m,peer=None):
            if m['type']=='windows':
                s['autoEnter']=True
            result = stream.Streams.command(remote,s,m,peer)
            if m['type'] in ('tap','move','acquire','text','key','resume'):
                trace.append((m,result))
            return result
        remote.command=command
        page = browser.new_page(viewport=dict(width=390,height=844),has_touch=True)
        page.set_default_timeout(6000)
        def wait(expr):
            for _ in range(120):
                if page.evaluate(expr):
                    return
                page.wait_for_timeout(30)
            raise AssertionError(expr)
        errors=[]
        page.on('pageerror',lambda e: errors.append(str(e)))
        try:
            page.add_init_script("""{
              const Native=WebSocket;
              window.WebSocket=class extends Native {
                constructor(...args){
                  super(...args);
                  if(args[0].endsWith('/control'))window.ctl=this;
                }
              };
              window.paint=()=>{
                const c=document.querySelector('canvas');
                if(c.hidden)return 'blank';
                const p=c.getContext('2d').getImageData(20,20,1,1).data;
                return p[0]>200?'root':p[2]>200?'picker':'blank';
              };
              window.hold=false;
              const raf=requestAnimationFrame;
              window.deferred=[];
              window.requestAnimationFrame=f=>hold?deferred.push(f):raf(f);
              window.unhold=()=>{hold=false;deferred.splice(0).forEach(f=>raf(f))};
            }""")
            page.goto(remote.url)
            page.wait_for_selector('#screen')
            wait("document.querySelector('#choices [data-target=app]')!==null")
            page.click('#choices [data-target=app]')
            page.wait_for_selector('#keyboard:enabled')
            assert page.evaluate("paint()")=='root'
            grant=remote.grant
            assert grant.follow and grant.lease
            first=grant.lease
            assert trace[-1][0]['shown']
            page.evaluate("""()=>{
              document.querySelector('#mode').click();
              const pad=document.querySelector('#pad');
              pad.setPointerCapture=()=>{};
              const {x,y,width,height}=pad.getBoundingClientRect();
              function p(t,id,dx){pad.dispatchEvent(new PointerEvent(t,{pointerId:id,
                clientX:x+width/2+dx,clientY:y+height/2}))}
              p('pointerdown',1,-40);p('pointerdown',2,40);p('pointermove',2,105);
              p('pointerup',1,-40);p('pointerup',2,105);
            }""")
            view="()=>[document.querySelector('#plane').style.transform,document.querySelector('.pad-bar .active').textContent]"
            original=page.evaluate(view)
            assert 'scale(1)' not in original[0]
            page.tap('#pad')
            page.wait_for_timeout(180)
            assert sim.injected==[ROOT],sim.injected
            if interrupt:
                # Interrupt a predicted drag while entering a new picker. The
                # original view must remember only its last dispatched position.
                touch=gate(page)
                r=page.locator('#trackpad').bounding_box()
                x,y=r['x']+r['width']/2,r['y']+r['height']/2
                start=page.evaluate('pos()')
                touch('Start',x,y)
                touch('Move',x+32,y)
                wait('pos()[0]>'+str(start[0]))
                original=page.evaluate(view)
            page.evaluate("hold=true")
            with remote.lock:
                sim.disabled=True
                remote.monitor()
            wait("paint()==='blank'")
            assert not grant.lease and not grant.frames
            with remote.lock:
                sim.open_picker()
                remote.monitor()
            wait("paint()==='picker'")
            assert not grant.lease and page.locator('#keyboard').is_disabled()
            if interrupt:
                touch('End')
                assert page.evaluate('drain()')==0
            page.evaluate("unhold()")
            page.wait_for_selector('#keyboard:enabled')
            assert grant.lease and grant.lease!=first and grant.item[0]==PICK
            page.evaluate("document.querySelector('#mode').click()")
            old=trace[1][1]
            assert old['type']=='ack'
            page.evaluate("""()=>{
              window.deliver=ctl.onmessage;
              ctl.onmessage=e=>{
                if(JSON.parse(e.data).type==='ack'&&!window.held){window.held=e;return}
                deliver(e);
              };
              document.querySelector('#more').click();
            }""")
            wait("!!window.held")
            assert page.evaluate("JSON.parse(held.data).seq") == old['seq']
            page.evaluate("m=>deliver({data:JSON.stringify(m)})",old)
            page.wait_for_timeout(120)
            assert [m['type'] for m,r in trace][-1]=='text'
            page.evaluate("deliver(held)")
            page.wait_for_timeout(160)
            assert [m['type'] for m,r in trace][-1]=='key'
            page.tap('#pad')
            page.wait_for_timeout(120)
            assert sim.injected==[ROOT,PICK,PICK,PICK]
            with remote.lock:
                sim.visible=sim.disabled=False
                sim.fg=ROOT
                remote.monitor()
            wait("paint()==='root'&&!document.querySelector('#keyboard').disabled")
            assert page.evaluate(view)==original,(page.evaluate(view),original)
            assert remote.grant is grant and len({m['targetId'] for m,r in trace if m['type']=='acquire'})==3
            assert len({r['leaseId'] for m,r in trace if m['type']=='acquire'})==3
            if interrupt:
                page.tap('#trackpad')
                wait_for_tap=time.monotonic()+2
                while trace[-1][0]['type']!='tap' and time.monotonic()<wait_for_tap:
                    page.wait_for_timeout(20)
                tap,ack=trace[-1]
                assert not any(m['type']=='move' for m,_ in trace)
                assert tap['type']=='tap' and ack['type']=='ack' and tap['leaseId']==grant.lease
                assert [tap['x'],tap['y']]==start==page.evaluate('pos()'),(start,page.evaluate('pos()'))
            assert not errors,errors
            print('Headless loopback passed: mask, draw before acquire, 3 targets/leases, root zoom/pan/mode',
                  'with pending drag' if interrupt else 'with direct taps')
        except Exception:
            print('Errors',errors,'trace',[(m['type'],r['type']) for m,r in trace],
                  'grant',bool(remote.grant),'inputs',sim.injected)
            raise
        finally:
            page.close()
            with remote.lock:
                remote.stop_window()


if __name__=='__main__':
    with browser_session(Path(sys.argv[1])) as browser:
        for interrupt in (False,True):
            sim=SingleWindow()
            sim.setUp()
            try:
                run(browser,sim,interrupt)
            finally:
                sim.doCleanups()
