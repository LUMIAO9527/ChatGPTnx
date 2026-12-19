"""Production control loop on localhost. Only synthetic capture, inventory and device store."""
import ipaddress, json, os, sys, tempfile, time
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import patch
from PIL import Image
from ui_remote_mobile_checks import browser_session
from build_mobile_harness import Demo
from nx.remote import Remote
from nx.remote_routes import Listener, Route
from nx import remote_stream as stream

out=Path(os.environ['NX_SCREENSHOTS'])
out.mkdir(exist_ok=True,parents=True)
cases='overflow busy revoked device forbidden readonly stopped new_session restart stop_overflow new_readonly'.split()


def host(paths):
    r=Remote(paths)
    r.enabled=r.supported=True
    r.now=int(time.time())
    r.huge=False
    r.rev=1
    def status():
        value=Demo.status(r)
        value['revision']=r.rev
        if r.huge:
            value['padding']='a'*40000
        return value
    r.bridge=NS(status=status)
    r.save=r.save_meta=r.save_paired=lambda:None
    r.snapshot=lambda *_:{}
    def frames(ws,hello):
        assert hello['windowId']=='fixture'
        im=Image.new('RGB',(800,520),'#1d4e77')
        for n in range(1,300):
            ws.send(stream.packet(im,dict(epoch='loop',frameId=n,size=im.size,confirm=True,protection=0),960))
            assert json.loads(ws.recv(timeout=5))['ack']==n
            time.sleep(.09)
    r.frames=frames
    return r


def pair(page,r,origin,write=True):
    url=r.auth.issue('wifi',origin)
    page.goto(url)
    for _ in range(100):
        with r.lock:
            if r.auth.pending:
                r.auth.decide(next(iter(r.auth.pending)),True,write)
                break
        page.wait_for_timeout(30)
    page.wait_for_selector('#link.live')


HOOK="""()=>{
 const WS=WebSocket,draw=CanvasRenderingContext2D.prototype.drawImage;
 window.historyTypes=[];
 window.WebSocket=class extends WS{
   constructor(...args){
     super(...args);
     if(args[0].endsWith('/control')){
       window.ctl=this;
       this.addEventListener('message',e=>{
         const m=JSON.parse(e.data);
         historyTypes.push(m.type+':'+(m.note||'')+(m.stopped?'!':''));
         if(m.windows?.length)window.good=e.data;
       });
     }
   }
 };
 CanvasRenderingContext2D.prototype.drawImage=function(source,...args){
   const result=draw.call(this,source,...args);
   if(source===document.querySelector('#plane canvas'))window.cacheImage=this.canvas;
   return result;
 };
 window.pixels=c=>c.getContext('2d').getImageData(0,0,c.width,c.height).data.filter(Boolean).length;
}"""


def run(browser,case,paths):
    r=host(paths)
    listener=Listener('127.0.0.1',0,ipaddress.ip_network('127.0.0.1/32'))
    origin='http://127.0.0.1:'+str(listener.getsockname()[1])
    endpoint=NS(stream=lambda ws:route.owner.stream(ws))
    route=Route(endpoint,'wifi',listener,origin)
    route.owner=r
    route.enabled=True
    ctx=browser.new_context(viewport=dict(width=390,height=844),is_mobile=True,has_touch=True)
    p=ctx.new_page()
    p.set_default_timeout(4500)
    p.add_init_script('('+HOOK+')()')
    errors=[]
    codes=[]
    p.on('pageerror',lambda e:errors.append(str(e)))
    p.on('response',lambda x:codes.append(x.status) if x.status==403 else None)
    def snap(s):
        p.screenshot(path=out/(case+'-'+s+'.png'))
    def until(expr):
        for _ in range(110):
            if p.evaluate(expr):
                return
            p.wait_for_timeout(40)
        raise AssertionError(expr)
    def send(kind):
        p.evaluate("t=>ctl.send(JSON.stringify({type:t}))",kind)
    target='#choices [data-target=fixture]'
    try:
        pair(p,r,origin)
        p.tap(target)
        until('!!window.cacheImage')
        p.tap('#end')
        p.wait_for_selector('.preview canvas')
        visible=p.evaluate("()=>{window.copy=document.querySelector('.preview canvas');return pixels(copy)}")
        assert visible>0
        snap('return')
        p.tap(target)
        p.wait_for_selector('#plane canvas')
        before=p.evaluate("""()=>{
          window.old=ctl;window.stale=good;window.image=cacheImage;
          window.frame=document.querySelector('#plane canvas');
          const decode=createImageBitmap;
          window.createImageBitmap=async(...args)=>{
            window.createImageBitmap=decode;
            window.held=await decode(...args);
            await new Promise(done=>window.finish=done);
            return held;
          };
          return [pixels(image),pixels(frame)];
        }""")
        assert all(v>0 for v in before)
        until('!!window.finish && held.width>0')
        snap('before')
        s=next(iter(r.auth.sessions.values()))
        ws=s['channels']['/v2/control']
        p.evaluate('''()=>{
            old.addEventListener('message',e=>{
              const m=JSON.parse(e.data);
              if(['busy','revoked'].includes(m.type)||m.stopped||m.note==='readonly'){
                window.immediate=[copy.width,image.width,pixels(frame),document.querySelectorAll('#choices .target-item').length];
              }
            });
        }''')
        if case=='overflow':
            r.huge=True
            r.rev+=1
            p.wait_for_timeout(1050)
            send('windows')
            until("historyTypes.includes('list:error!')")
        elif case=='busy':
            send('acquire')
            until("historyTypes.includes('busy:')")
        elif case in ('revoked','stopped','stop_overflow','new_session'):
            if case=='stop_overflow':
                p.wait_for_timeout(1100)
                r.huge=True
                r.rev+=1
            with r.lock:
                r.grant=NS(session=s,stream=s['channels']['/v2/frames'],peer=None,wid='fixture',
                           lease=None,control=False,deadline=0,authority=NS(terminate=lambda:None),close=lambda:None)
                if case!='revoked':
                    r.request('stop')
            send('acquire' if case=='revoked' else 'windows')
            until("historyTypes.includes('revoked:')" if case=='revoked' else "historyTypes.includes('list:stopped!')")
        elif case in ('device','forbidden'):
            with r.lock:
                assert not r.revoke_device(s['device'])
            if case=='device':
                send('ping')
            else:
                p.evaluate("""()=>{
                  const send=ctl.send.bind(ctl);
                  ctl.send=raw=>{if(JSON.parse(raw).type!=='ping')send(raw)};
                  document.querySelector('#home').click();
                }""")
                for _ in range(40):
                    if 403 in codes:
                        break
                    p.wait_for_timeout(20)
                p.wait_for_timeout(150)
                assert 403 in codes and p.evaluate('image.width===0&&copy.width===0&&pixels(frame)===0')
            until("document.querySelector('#stateText').textContent.includes('重新扫码')")
            assert 403 in codes
        elif case=='readonly':
            with r.lock:
                s['write']=False
            send('windows')
            until("historyTypes.includes('list:readonly')")
        elif case=='new_readonly':
            other=ctx.new_page()
            pair(other,r,origin,write=False)
            other.wait_for_selector('#stateCard:has-text("没有控制权限")')
            other.close()
            assert sorted(v['write'] for v in r.auth.sessions.values())==[False,True]
            ws.close()
            until('ctl!==old')
            p.wait_for_selector('#stateCard:has-text("没有控制权限")')
        elif case=='restart':
            new=host(paths)
            assert new.auth.restore(r.auth.dump()['sessions'],{})==1
            route.owner=new
            ws.close()
            until('ctl!==old')
        p.wait_for_timeout(220)
        snap('after')
        after=p.evaluate("""()=>{finish();return [copy.width,image.width,pixels(frame)]}""")
        until('held.width===0')
        p.wait_for_timeout(150)
        print(case,'visible/cache/frame',visible,*before,'after',after,'late',p.evaluate('held.width'),
              'wire',p.evaluate('historyTypes.slice(-6)'),'403',len(codes),flush=True)
        if case not in ('device','forbidden','restart','new_readonly'):
            print('immediate copy/cache/frame/targets',p.evaluate('window.immediate'),flush=True)
            assert p.evaluate('window.immediate')==[0,0,0,0]
        assert after==[0,0,0],after
        assert p.evaluate('frame.hidden&&pixels(frame)===0') and not p.locator('.preview').count()
        if case=='overflow':
            assert not p.locator(target).count()
            print('overflow state',p.inner_text('#stateCard'),flush=True)
            assert '失败' in p.inner_text('#stateCard')
            p.evaluate("old.onmessage({data:JSON.stringify({type:'list',windows:JSON.parse(stale).windows,supported:true})})")
            assert not p.locator(target).count()
            r.huge=False
            r.rev+=1
            p.wait_for_timeout(1100)
            send('windows')
        if case in ('device','forbidden','stopped','stop_overflow','new_session','readonly','new_readonly'):
            p.evaluate('old.onmessage({data:stale})')
            assert not p.locator(target).count()
            assert not p.is_visible('#permission')
            if case in ('readonly','new_readonly'):
                p.evaluate('ctl.onmessage({data:stale})')
                assert not p.locator(target).count()
                p.tap('#home')
                assert p.locator('#panel .btn-sw').count()>0
                assert not p.locator('#panel .btn-sw:enabled').count()
                p.tap('#view')
            if case=='new_session':
                other=p.context.new_page()
                pair(other,r,origin)
                other.close()
                assert len(r.auth.sessions)==2
                assert len({row['csrf'] for row in r.auth.sessions.values()})==2
                ws.close()
                until('ctl!==old')
            elif case in ('stopped','stop_overflow'):
                new=host(paths)
                assert new.auth.restore(r.auth.dump()['sessions'],{})==1
                route.owner=new
                ws.close()
                until('ctl!==old && document.querySelector("#link.live")!==null')
                p.evaluate('ctl.onmessage({data:stale})')
                assert not p.locator(target).count()
        if case not in ('device','forbidden','stopped','stop_overflow','readonly','new_readonly'):
            if case=='overflow':
                p.wait_for_timeout(300)
                print('after fresh windows',p.locator(target).count(),flush=True)
            p.wait_for_selector(target)
            if case in ('busy','revoked','restart','new_session'):
                assert p.evaluate('ctl!==old')
                p.evaluate("old.onmessage({data:JSON.stringify({type:'list',stopped:true,windows:[]})})")
                assert p.locator(target).count()==1
            assert p.inner_text('#permission')=='可控制'
            assert not p.locator('.preview').count()
        assert not errors,errors
        snap('final')
        print(case,'PASS',flush=True)
    except Exception:
        print('wire',p.evaluate('historyTypes'),'errors',errors,flush=True)
        snap('failure')
        raise
    finally:
        ctx.close()
        route.close()


if __name__=='__main__':
    with patch.object(stream,'unlocked',lambda:None),patch.object(stream,'window_icon',lambda _:None), \
         patch.object(stream,'catalogue',lambda _:dict(fixture=(1,'Terminal',1))), \
         browser_session(Path(os.environ['NX_BROWSER'])) as browser:
        print('Chrome',browser.version)
        for name in sys.argv[1:] or cases:
            with tempfile.TemporaryDirectory() as folder:
                run(browser,name,NS(data=Path(folder),resources=Path(os.environ['NX_BUILD_ROOT'])/'resources'))
