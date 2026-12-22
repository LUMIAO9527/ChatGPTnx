"""Headless localhost keyboard tests. No desktop input. Synthetic shortcut data."""
import json
import os
import time
import sys
from pathlib import Path
from ui_remote_mobile_checks import fixture,browser_session
from nx.remote_stream import packet
from PIL import Image
import test_remote_picker as picker_test


class FollowHost(picker_test.SingleWindow):
    def prime(self):
        picker_test.win.u.SetThreadDpiAwarenessContext=lambda _: -4
        self.g.wid='fixture'
        self.g.size,self.g.bounds=picker_test.SIZE,picker_test.win.geometry(picker_test.ROOT,picker_test.SIZE)

    def attach(self,remote):
        old=remote.control
        self.replies=[]
        def control(ws):
            emit=ws.send
            def reply(raw):
                if remote.messages:
                    m=remote.messages[-1]
                    if m['type'] in ('acquire','key','text','tap'):
                        with self.r.lock:
                            result=self.r.command(self.s,m)
                        self.replies.append(result)
                        print('command',m['type'],m.get('value'),result['type'],result.get('seq'),result.get('error'),flush=True)
                        raw=json.dumps(result)
                return emit(raw)
            ws.send=reply
            old(ws)
        def frames(ws,hello):
            g=self.g
            g.follow.channel=hello['followId']
            image=Image.new('RGB',picker_test.SIZE,'#27344a')
            i=0
            while True:
                i+=1
                with self.r.lock:
                    g.frames[i]=time.monotonic()
                    meta=dict(epoch=g.epoch,frameId=i,size=image.size,overlay=True,
                              protection=self.a.protection.version,**picker_test.picker.frame_fields(g,i))
                ws.send(packet(image,meta,960))
                assert json.loads(ws.recv(timeout=3))=={'ack':i}
                time.sleep(.09)
        remote.control=control
        remote.frames=frames


def run(browser,name,follow=False):
    host=FollowHost()
    if follow:host.setUp()
    try:
        with fixture(True) as remote:
            if follow:host.attach(remote)
            if name in ('lease','reconnect'):
                control=remote.control
                def renewed(ws):
                    emit=ws.send
                    def reply(raw):
                        m=json.loads(raw)
                        if m['type']=='acquired':m['leaseId']=str(len(remote.messages))
                        return emit(json.dumps(m))
                    ws.send=reply
                    control(ws)
                remote.control=renewed
            p=browser.new_page(viewport=dict(width=844,height=390) if name in ("Ctrl+S","短语","rapid","foldedLandscape") else dict(width=390,height=844),is_mobile=True,has_touch=True)
            p.set_default_timeout(4500)
            p.on('pageerror',lambda e:print('page error',e))
            p.add_init_script("""{
              localStorage.setItem('chatgptnx.remote.shortcuts.v1',JSON.stringify({version:1,items:[
                {id:'1',kind:'keys',label:'Enter',keys:['Enter']},
                {id:'2',kind:'text',label:'继续',text:'继续'},
                {id:'3',kind:'keys',label:'Ctrl+S',keys:['Control','s']},
                {id:'4',kind:'text',label:'短语',text:'短语'}
              ]}));
              window.WebSocket=class extends WebSocket {
                constructor(...a){super(...a);if(a[0].endsWith('/control'))window.ctl=this}
              };
            }""")
            p.add_init_script("sessionStorage.setItem('nx-keyboard','fallback')")
            p.goto(remote.url)
            p.click('#choices [data-target=fixture]')
            p.wait_for_selector('#keyboard:enabled')
            p.tap('#keyboard')
            p.wait_for_timeout(350)
            def tap(k,bar=False):
                p.locator('#keys' if bar else '#keyRows').get_by_text(k,exact=True).tap()
            def messages():
                return [m['value'] for m in remote.messages if m['type'] in ('text','key')]
            def snap():
                p.screenshot(path=Path(os.environ['NX_SCREENSHOTS'])/(name+'.png'))
            def lag():
                p.evaluate("""()=>{
                  const socket=ctl,original=socket.onmessage;
                  window.waiting=[];
                  socket.onmessage=e=>{
                    if(JSON.parse(e.data).type==='ack')waiting.push(e);
                    else original.call(socket,e);
                  };
                  window.release=()=>{socket.onmessage=original;for(const e of waiting)original.call(socket,e)};
                  window.inject=m=>original.call(socket,{data:JSON.stringify(m)});
                  window.alerts=[];
                  new MutationObserver(()=>{if(notice.textContent)alerts.push(notice.textContent)})
                    .observe(notice,{childList:true});
                }""")
            if name in ('lateNotice','oldNotice'):
                if name=='lateNotice':lag()
                tap('继续',True)
                p.wait_for_timeout(180)
                assert messages()==['继续']
                if name=='lateNotice':
                    p.evaluate("dispatchEvent(new Event('blur'));notice.textContent='当前窗口已中断';release()")
                    p.wait_for_timeout(150)
                    assert p.text_content('#notice')=='当前窗口已中断'
                    p.tap('#resumeInput')
                    assert p.text_content('#notice')=='当前窗口已中断'
                else:
                    assert '未提交' in p.text_content('#notice')
                    p.tap('#pick')
                    p.tap('.fs-card[data-target=second]')
                    p.wait_for_selector('#keyboard:enabled')
                    assert '未提交' not in p.text_content('#notice')
                assert messages()==['继续']
            elif name=='held':
                box=p.locator('#keys').get_by_text('Enter',exact=True).bounding_box()
                p.mouse.move(box['x']+10,box['y']+10)
                p.mouse.down()
                p.evaluate("dispatchEvent(new Event('blur'))")
                p.mouse.up()
                p.wait_for_timeout(180)
                print('held after blur',messages(),flush=True)
                assert not messages()
            elif name=='voice':
                p.evaluate("""()=>{window.SpeechRecognition=class {
                  start(){window.current=this}
                  abort(){this.aborted=true}
                  stop(){}
                  result(transcript){this.onresult({results:[Object.assign([{transcript}],{isFinal:true})]})}
                }}""")
                p.tap('#voice')
                p.evaluate('window.prev=current')
                p.tap('#voice')
                p.tap('#voice')
                p.evaluate("prev.result('旧');prev.onend()")
                p.wait_for_timeout(1650)
                p.evaluate("current.result('新')")
                p.wait_for_timeout(200)
                print(name,messages())
                assert messages()==['新']
            elif name=='pinyin':
                tap('n');tap('i')
                p.tap('#keyboard');p.wait_for_timeout(300)
                p.tap('#keyboard');p.wait_for_timeout(300)
                print(name,p.text_content('#suggestions'))
                assert p.text_content('#suggestions').startswith('ni')
                snap()
                tap('Enter',True)
                assert messages()==[]
                p.evaluate("dispatchEvent(new Event('blur'))")
                assert not p.locator('#suggestions strong').count()
            else:
                tap('英')
                lag()
                tap('a');tap('b')
                if follow:
                    # Same sequence but wrong target, lease or revision must not unblock the queue.
                    p.evaluate("""()=>{
                      const ack=JSON.parse(waiting[0].data);
                      inject({...ack,targetId:'other',targetRev:ack.targetRev+1});
                      inject({...ack,leaseId:'expired'});
                      inject({...ack,generation:ack.generation+1});
                    }""")
                if name=='rapid':
                    p.evaluate("()=>{keyboard.click();keyboard.click();keyboard.click()}")
                    p.wait_for_timeout(280)
                    tap('Enter',True)
                elif name=='fold':
                    p.tap('#keyboard')
                    p.wait_for_timeout(300)
                elif name=='foldedLandscape':
                    tap('继续',True)
                elif name=='overflow':
                    p.evaluate("""()=>{for(let i=0;i<40;i++)keyRows.querySelector('button').click()}""")
                    tap('Enter',True)
                elif name=='focus':
                    p.tap('#trackpad')
                else:
                    tap(name if name in ('继续','Ctrl+S','短语') else 'Enter',True)
                p.wait_for_timeout(160)
                pre=messages()
                if name=='duplicate':
                    p.evaluate("inject(JSON.parse(waiting[0].data));inject(JSON.parse(waiting[0].data))")
                    p.wait_for_timeout(180)
                    assert messages()==['a','b']
                if name=='reject':
                    p.evaluate("inject({...JSON.parse(waiting[0].data),type:'rejected',error:'denied'})")
                if name=='timeout':p.wait_for_timeout(3200)
                if name in ('lease','reconnect'):
                    p.evaluate("dispatchEvent(new Event('blur'));window.oldConfirm=document.querySelector('#resumeInput');window.oldAck=waiting[0].data")
                    assert p.locator('#resumeInput').count()==1
                    if name=='reconnect':
                        p.evaluate("window.oldCtl=ctl;ctl.close()")
                        for _ in range(65):
                            if p.evaluate("ctl!==oldCtl&&ctl.readyState===1"):break
                            p.wait_for_timeout(100)
                        else:raise AssertionError('no new socket')
                        p.wait_for_selector('#choices [data-target=fixture]',timeout=6500)
                        p.evaluate("oldConfirm.click();release()")
                        assert p.is_disabled('#keyboard')
                        p.click('#choices [data-target=fixture]')
                    else:
                        p.tap('#pick')
                        p.tap('.fs-card[data-target=second]')
                        p.evaluate("release()")
                    p.wait_for_selector('#keyboard:enabled')
                    p.evaluate("oldConfirm.click()")
                    assert p.locator('#resumeInput').count()==1
                    before=len(remote.messages)
                    p.tap('#resumeInput')
                    p.wait_for_timeout(120)
                    assert not [m for m in remote.messages[before:] if m['type'] in ('key','tap','text','acquire')]
                    if p.get_attribute('#keyboard','aria-expanded')=='false':p.tap('#keyboard')
                    p.wait_for_timeout(330)
                    lag()
                    tap('c');tap('d')
                    p.evaluate('inject(JSON.parse(oldAck))')
                    p.wait_for_timeout(160)
                    print(name,'after stale receipt',messages())
                    assert messages()==['a','c']
                    p.evaluate('release()')
                    p.wait_for_timeout(240)
                    assert messages()==['a','c','d']
                    print('PASS',name)
                    p.close()
                    return
                if name=='switch':
                    p.tap('#pick')
                    p.tap('.fs-card[data-target=second]')
                    p.wait_for_selector('#keyboard:enabled')
                if name=='stale':p.wait_for_timeout(1700)
                if name=='blur':p.evaluate("dispatchEvent(new Event('blur'))")
                if name=='revoke':p.evaluate("inject({type:'revoked'})")
                if name in ('reject','overflow','timeout','blur','focus'):tap('Enter',True)
                if name=='timeout':
                    p.tap('#keyboard')
                    p.wait_for_timeout(300)
                    assert p.locator('#resumeInput').count()==1
                    p.screenshot(path=Path(os.environ['NX_SCREENSHOTS'])/'folded-warning.png')
                    p.tap('#keyboard')
                    p.wait_for_timeout(300)
                p.evaluate('release()')
                p.wait_for_timeout(350)
                alerts=p.evaluate('alerts')
                print(name,'before',pre,'after',messages(),'notice',alerts,flush=True)
                if name=='继续':
                    assert p.is_visible('#notice')
                    overlap=p.evaluate("""()=>{
                      const a=document.querySelector('#notice').getBoundingClientRect();
                      return ['#keyRows','#trackpad','#bar'].filter(s=>{
                        const b=document.querySelector(s).getBoundingClientRect();
                        return Math.min(a.right,b.right)>Math.max(a.left,b.left)&&
                               Math.min(a.bottom,b.bottom)>Math.max(a.top,b.top);
                      });
                    }""")
                    assert not overlap, overlap
                if name=='foldedLandscape':
                    p.tap('#keyboard')
                    p.wait_for_timeout(300)
                    p.tap('#grip')
                    p.wait_for_timeout(350)
                    assert p.evaluate("()=>document.querySelector('#screen').classList.contains('collapsed')&&document.querySelector('#kbdSheet').inert")
                    assert p.is_visible('#notice')
                    overlap=p.evaluate("""()=>{
                      const a=document.querySelector('#notice').getBoundingClientRect();
                      return ['.c-top','#bar','#grip'].filter(s=>{
                        const b=document.querySelector(s).getBoundingClientRect();
                        return Math.min(a.right,b.right)>Math.max(a.left,b.left)&&
                               Math.min(a.bottom,b.bottom)>Math.max(a.top,b.top);
                      });
                    }""")
                    assert not overlap, overlap
                    placement=p.evaluate("""()=>{
                      const rect=s=>document.querySelector(s).getBoundingClientRect();
                      const a=rect('#notice'),stage=rect('#stage');
                      const toolbarBottom=Math.max(...['.c-top','#bar','#grip'].map(s=>rect(s).bottom));
                      return {clear:a.top>=toolbarBottom-0.5,
                              inStage:a.left>=stage.left-0.5&&a.right<=stage.right+0.5&&a.top>=stage.top-0.5&&a.bottom<=stage.bottom+0.5};
                    }""")
                    assert placement['clear'] and placement['inStage'], placement
                if name in ('Enter','继续','fold','timeout','overflow','rapid'):snap()
                assert pre==['a']
                if name in ('reject','overflow','timeout','blur','revoke','focus','switch','stale'):
                    assert messages()==['a']
                    if name not in ('switch','revoke'):
                        assert not any('核对' in m for m in alerts)
                        assert '核对' in p.inner_text('#resumeInput')
                    else:
                        assert not p.locator('#notice').text_content().startswith('输入中断')
                    if name in ('reject','timeout','overflow','stale'):
                        tap('回车')
                        assert messages()==['a']
                        before=len(remote.messages)
                        p.locator('#resumeInput').tap(timeout=900)
                        p.wait_for_timeout(200)
                        assert not [m['type'] for m in remote.messages[before:] if m['type']!='ping']
                        assert not p.locator('#resumeInput').count()
                        tap('c');tap('Enter',True)
                        p.wait_for_timeout(250)
                        assert messages()==['a','c','Enter'],messages()
                else:
                    tail='继续' if name=='foldedLandscape' else ('Enter' if name in ('rapid','duplicate') else name)
                    assert messages()==['a','b']+([] if name=='fold' else [tail])
                    assert ('未提交' in p.text_content('#notice'))==(name in ('继续','foldedLandscape'))
                if follow:
                    for ack in host.replies[1:]:
                        assert all(k in ack for k in ('seq','windowId','epoch','leaseId','generation','followId','targetId','targetRev'))
            print("PASS",name,flush=True)
            p.close()
    finally:
        if follow:host.doCleanups()


if __name__=='__main__':
    with browser_session(Path(os.environ['NX_BROWSER'])) as browser:
        failed=[]
        for name in sys.argv[1:] or ['Enter','继续','Ctrl+S','短语','fold','foldedLandscape','pinyin','voice','reject','timeout','overflow','blur','focus','revoke','switch','stale','rapid','held','duplicate','lease','reconnect','lateNotice','oldNotice']:
            try:
                run(browser,name,name in ('Enter','继续','Ctrl+S','短语','fold','foldedLandscape','reject','timeout','rapid','duplicate'))
            except Exception:
                import traceback
                traceback.print_exc()
                failed.append(name)
        assert not failed,failed
