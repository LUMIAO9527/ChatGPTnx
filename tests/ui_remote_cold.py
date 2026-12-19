"""Cold pairing on loopback. Real persistence, authority, frame and control protocols."""
from contextlib import nullcontext
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import patch
import ipaddress, json, os, sys, tempfile, time
from PIL import Image
from ui_remote_mobile_checks import browser_session
from build_mobile_harness import Demo
from nx.remote import Remote
from nx.remote_routes import Listener, Route
from nx import remote_stream as stream

out=Path(os.environ['NX_SCREENSHOTS'])
out.mkdir(exist_ok=True,parents=True)
target='#choices [data-target=fixture]'
display=stream.Display(1,(0,0,800,520),True)
bounds=(display.rect,display.rect,96)
events=[]


def execute(g,m):
    events.append(m['type'])
    g.seq=m['seq']
    g.used=time.monotonic()
    return True


def machine(paths):
    r=Remote(paths)
    r.bridge=NS(status=lambda:Demo.status(r))
    r.watch=lambda:None
    r.now=int(time.time())
    r.start()
    r.enabled=r.supported=True
    return r


def run(browser,case,paths):
    r=machine(paths)
    sock=Listener('127.0.0.1',0,ipaddress.ip_network('127.0.0.1/32'))
    origin='http://127.0.0.1:'+str(sock.getsockname()[1])
    route=Route(NS(stream=lambda ws:route.owner.stream(ws)),'wifi',sock,origin)
    route.owner=r
    route.enabled=True
    contexts=[]
    def page(cookies=None):
        ctx=browser.new_context(viewport=dict(width=390,height=844),is_mobile=True,has_touch=True)
        contexts.append(ctx)
        if cookies:
            ctx.add_cookies(cookies)
        p=ctx.new_page()
        p.set_default_timeout(5500)
        p.add_init_script("""window.framesOpened=0;window.types=[];
        window.WebSocket=class extends WebSocket{
          constructor(...a){super(...a);
            if(a[0].endsWith('/control')){
              window.ctl=this;
              this.addEventListener('message',e=>{
                const m=JSON.parse(e.data);
                if(m.type==='ack')window.lastInputAck=m;
              });
            }
            if(a[0].endsWith('/frames'))framesOpened++;
          }
          send(raw){if(this===window.ctl)types.push(JSON.parse(raw).type);super.send(raw)}
        };
        window.pixels=c=>c.getContext('2d').getImageData(0,0,c.width,c.height).data.filter(Boolean).length;
        window.RTCPeerConnection=undefined;""")
        return p
    def pair(p,remote):
        p.goto(remote.auth.issue('wifi',origin))
        for _ in range(80):
            if remote.auth.pending:
                remote.request('allow',dict(id=next(iter(remote.auth.pending))))
                break
            p.wait_for_timeout(30)
        p.wait_for_selector(target)
    def snap(label):
        p.screenshot(path=out/(case+'-'+label+'.png'))
    def enter():
        p.tap(target)
        p.wait_for_selector('#keyboard:enabled')
        assert p.evaluate("pixels(document.querySelector('#plane canvas'))>0")
        g=route.owner.grant
        assert g and g.lease
        return g
    def key(g):
        return dict(type='key',value='Backspace',seq=g.seq+1,windowId=g.wid,
                    epoch=g.epoch,leaseId=g.lease,protection=g.authority.protection.version,
                    frameId=max(g.frames))
    def send(msg,accepted):
        n=len(events)
        p.evaluate('m=>{window.lastInputAck=null;ctl.send(JSON.stringify(m))}',msg)
        p.wait_for_timeout(220)
        assert len(events)==n+int(accepted)
        if accepted:
            assert p.evaluate('m=>lastInputAck?.leaseId===m.leaseId&&lastInputAck.seq===m.seq',msg)
    try:
        p=page()
        pair(p,r)
        g=enter()
        p.tap('#end')
        p.wait_for_selector('.preview canvas')
        count=p.evaluate("()=>{window.copy=document.querySelector('.preview canvas');return pixels(copy)}")
        assert count>0
        snap('preview')
        g=enter()
        s=g.session
        s['autoEnter']=True  # persisted legacy preference must never grant access
        r.save()
        data=json.loads((r.root/'paired.dat').read_bytes().decode('utf-8-sig'))
        assert data['protection']=='dpapi-current-user'
        send(key(g),True)
        old=key(g)
        cookies=p.context.cookies()
        assert cookies and s['write']
        if case in ('stop','repair','fallback'):
            failure=patch.object(r,'save_paired',side_effect=OSError) if case=='fallback' else nullcontext()
            with failure:
                assert not r.request('stop')['error']
            assert s['windowsStopped'] and not r.grant
            p.wait_for_selector('#stateCard:has-text("停止共享")')
        elif case=='revoke':
            r.request('revoke',dict(deviceId=s['device']))
            p.wait_for_selector('#stateCard:has-text("重新扫码")')
        else:
            p.tap('#end')
            p.wait_for_selector('.preview canvas')
        if case!='restart':
            assert p.evaluate("copy.width===0&&pixels(document.querySelector('#plane canvas'))===0")
            print('retained preview width and frame pixels zero')
        snap('before-close')
        p.context.close()
        r.close()
        fresh=machine(paths)
        route.owner=fresh
        p=page(cookies)
        p.goto(origin)
        if case=='revoke':
            p.wait_for_selector('#stateCard:has-text("重新扫码")')
            assert not fresh.auth.sessions and s['device'] in fresh.revoked_ids
        else:
            p.wait_for_selector('#link.live')
            p.wait_for_selector('#choices .target-item,#stateCard:has-text("停止共享")')
            restored=next(iter(fresh.auth.sessions.values()))
            assert restored['csrf']==s['csrf'] and restored['device']==s['device']
            assert restored['write'] and not restored.get('results')
            assert fresh.command(restored,old)['type']=='busy'
        p.wait_for_timeout(450)
        snap('cold')
        assert not p.locator('.preview').count()
        assert p.evaluate("!framesOpened&&!types.some(t=>['acquire','resume','key','text'].includes(t))&&pixels(document.querySelector('#plane canvas'))===0")
        assert not fresh.grant
        visible=p.locator(target).count()
        print(case,'DPAPI ok, prior preview',count,'cold targets',visible,'auto frames/input 0, cache blank',flush=True)
        if visible:
            g2=enter()
            assert g2.lease!=old['leaseId'] and g2.epoch!=old['epoch']
            send(old,False)
            send(key(g2),True)
            print(case,'manual reentry accepted, old input rejected, fresh input accepted',flush=True)
            snap('manual')
        if case in ('stop','repair','fallback'):
            assert not visible,'stop must require pairing before window access'
            assert restored.get('windowsStopped') and not restored.get('choices') and not restored['autoEnter']
            with patch.object(stream,'Grant') as forbidden:
                denied=NS(session=restored)
                restored['channels']['/v2/frames']=denied
                try:
                    fresh.frames(denied,dict(windowId='fixture'))
                except PermissionError:
                    pass
                else:
                    raise AssertionError('old window still accessible')
                finally:
                    restored['channels'].pop('/v2/frames',None)
                forbidden.assert_not_called()
            p.tap('#home')
            p.wait_for_selector('#panel article')
            assert p.locator('#panel .btn-sw:enabled').count()>0
            snap('account')
            p.tap('#view')
        if case=='restart':
            assert visible==1
        if case in ('repair','revoke'):
            p.context.close()
            p=page(cookies)
            pair(p,fresh)
            assert not p.evaluate('framesOpened')
            g3=enter()
            assert g3.device!=s['device'] and g3.session['csrf']!=s['csrf']
            send(old,False)
            send(key(g3),True)
            snap('repaired')
            print(case,'new approval, new identity, stale input rejected, fresh input accepted',flush=True)
        print(case,'PASS',flush=True)
    finally:
        for ctx in contexts:
            if ctx in browser.contexts:
                ctx.close()
        route.owner.close()
        route.close()


if __name__=='__main__':
    with patch.object(stream,'unlocked',lambda:None),patch.object(stream,'catalogue',lambda _:dict(fixture=(display,'屏幕 1',None))), \
         patch.object(stream.Grant,'check_identity',lambda g:None),patch.object(stream.Grant,'current_focus',lambda *_:True), \
         patch.object(stream,'geometry',lambda *_:bounds),patch('nx.remote_windows.geometry',lambda *_:bounds), \
         patch.object(stream,'observe',lambda *_:None),patch.object(stream,'supports_overlay',lambda *_:False), \
         patch.object(stream,'capture',lambda *a,**kw:nullcontext(lambda:(Image.new('RGB',(800,520),'#1d4e77'),10))), \
         patch.object(stream.rtc,'upgrade',lambda *_:None),patch.object(stream.remote_wss_video,'offered',lambda *_:False), \
         patch.object(stream.inputs,'acquire',lambda *_:None),patch.object(stream.inputs,'execute',execute), \
         browser_session(Path(os.environ['NX_BROWSER'])) as browser:
        print('Chrome',browser.version)
        for case in sys.argv[1:] or ['stop','revoke','restart','repair','fallback']:
            with tempfile.TemporaryDirectory() as folder:
                run(browser,case,NS(data=Path(folder),resources=Path(os.environ['NX_BUILD_ROOT'])/'resources'))
