"""Run with a Chromium executable. Only the RTC transport is simulated."""
from playwright.sync_api import sync_playwright
import re, sys
from pathlib import Path
u=Path(__file__).resolve().parents[1]/"src/ui"
root=u/'remote-mobile'
with sync_playwright() as pw:
 browser=pw.chromium.launch(executable_path=sys.argv[1],headless=True)
 page=browser.new_page(viewport={'width':400,'height':702})
 def serve(r):
  name=r.request.url.split('?')[0].split('/')[-1]
  if not name:
   html=(root/'index.html').read_text(encoding='utf8')
   return r.fulfill(body=re.sub(r'<script.*?</script>| integrity="[^"]+"','',html),content_type='text/html')
  p=(u if name=='tokens.css' else root)/name
  if p.parent not in [u,root] or not p.is_file():return r.abort()
  s=p.read_text(encoding='utf8')
  if name=='relay.js':s+='\nexport {negotiate};'
  r.fulfill(body=s,content_type='text/javascript' if name.endswith('.js') else 'text/css')
 page.route('**/*',serve)
 page.on('pageerror',lambda e:print(str(e)[:120]))
 page.goto('https://localhost/h/'+'a'*22+'/'+'b'*22+'/')
 page.evaluate("""async()=>{
 const {windows}=await import('./window.js?v=__NXV__');
 const {channel,negotiate,directLabel}=await import('./relay.js?v=__NXV__');
 document.querySelector('#screen').hidden=false;
 window.report=[];window.dirs=[];window.label=directLabel;
 const list={type:'list',supported:true,windows:[{id:'test',title:'test',label:'test',kind:'window'}]};
 const deliver=(ch,m)=>queueMicrotask(()=>ch.onmessage({data:new TextEncoder().encode(JSON.stringify(m)).buffer}));
 window.RTCPeerConnection=class{
   createDataChannel(){
    const ch=this.ch={readyState:'open',bufferedAmount:0,send(s){
     const m=JSON.parse(s);
     if(m.op==='beat')return;
     report.push(m.op==='control'?m.body.type:m.op);
     if(m.op==='take')deliver(ch,{op:ch===dirs[0]?'ready':'switched'});
     if(m.op==='standby')deliver(ch,{op:'standby',id:m.id,sdp:'ok'});
     if(m.body?.type==='windows')deliver(ch,list);
     if(m.body?.type==='leave')deliver(ch,{type:'released',left:true});
    }};
    dirs.push(ch);return ch;
   }
   createOffer(){return {sdp:'ok'}}
   async setLocalDescription(){}
   async setRemoteDescription(){queueMicrotask(()=>this.ch.onopen())}
   close(){}
 };
 const command=m=>api.command(JSON.stringify(m));
 const win=windows((path,hello)=>{const f=channel(path);f.onopen=()=>f.send(JSON.stringify({...hello,csrf:'fixture'}));return f},command,()=>{},()=>{command({type:'windows'});return true},()=>report.push('forced reconnect'));
 win.bind({hostName:'test',csrf:'fixture',write:true,capabilities:{}});
 const api=negotiate({readyState:1,send:s=>api.answer({lane:JSON.parse(s).lane,sdp:'ok'}),onmessage:e=>win.message(JSON.parse(e.data))},'fixture',()=>{},()=>report.push('fail'));
 }""")
 page.wait_for_function('dirs.length===2 && document.querySelector("[data-target=test]")',timeout=3500)
 page.evaluate("document.querySelector('[data-target=test]').click()")
 page.wait_for_timeout(200)
 page.evaluate('dirs[0].onclose()')
 page.wait_for_timeout(4200)
 print(page.evaluate('[report,label()]'))
 assert page.evaluate("report.filter(x=>x==='open').length===2&&!report.includes('forced reconnect')&&label()==='私网直连'")
 browser.close()