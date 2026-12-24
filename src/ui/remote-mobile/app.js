import './notifications.js?v=__NXV__';
import {surface} from './surface.js?v=__NXV__';
import {render} from './control.js?v=__NXV__';
import {windows} from './window.js?v=__NXV__';
import {relay,request,channel,directLabel,directRequest} from './relay.js?v=__NXV__';
const scan = new URLSearchParams(location.hash.slice(1));
let ticket=scan.get('pair');
if(relay && !ticket && !scan.has('k')){
  try{
    const slot=localStorage.getItem('nx-last-slot');
    const hasKey=path=>/^[\w-]{43}$/.test(localStorage.getItem('nx-key:'+location.origin+path));
    if(!hasKey(location.pathname) && /^\/h\/[\w-]{22}\/[\w-]{22}\/$/.test(slot) && hasKey(slot))
      location.replace(slot);
  }catch{/* storage may be unavailable */}
}
history.replaceState(null,'',location.pathname);
const $=s=>document.querySelector(s);
const {failure}=globalThis.NXNotifications;
let noticeTimer;
function note(message,persistent=false){
  const toast=$('#notice');
  const text=message;
  clearTimeout(noticeTimer);
  const card=$('#stateCard');
  if(persistent||!online){
    card.hidden=false;
    $('#stateText').textContent=text||'正在连接电脑…';
    $('#retry').hidden=!['网络异常','请求超时'].includes(text);
    $('#refresh').hidden=true;
  }
  toast.textContent=persistent||!online||(!card.hidden&&$('#stateText').textContent===text)?'':text;
  if(toast.textContent)noticeTimer=setTimeout(()=>toast.textContent='',3500);
}
const theme=matchMedia('(prefers-color-scheme: dark)');
(theme.onchange=()=>document.documentElement.dataset.appearance=theme.matches?'dark':'light')();
let session,ws,online=false,writing=false,switching=false,retry,ping,last,billingTimer;
async function api(path,data){
  const epoch=generation;
  try{return await fetchApi(path,data)}
  catch(e){
    // A 403 can arrive before the control channel closes. Never let an
    // old request tear down a newer authenticated connection.
    if(e.terminal&&epoch===generation&&online){
      disconnect(ws,false);
      session=null;sessionWanted=false;
      note(failure(e),true);
    }
    throw e;
  }
}
async function fetchApi(path,data){
  if(relay){
    const epoch=generation;
    if(session&&online&&['status','resume/toggle'].includes(path)){
      const local=directRequest(path,data,session.csrf);
      if(local)return local;
    }
    const challenge=data&&path!=='pair'?(await request('session')).challenge:null;
    if(challenge&&(epoch!==generation||!online))throw Error('已断开连接');
    return request(path,data,session?.csrf,challenge);
  }
  const r=await fetch('/v2/'+path,{redirect:'error',cache:'no-store',method:data?'POST':'GET',
    headers:data?{'Content-Type':'application/json','X-NX-CSRF':session?.csrf||''}:{},body:data?JSON.stringify(data):undefined});
  if(r.status===503)throw Error('电脑离线');
  if(r.status===403)throw Object.assign(Error('连接已失效，请重新扫码'),{terminal:true});
  if(r.headers.get('X-NX')!=='2')throw Error('network');
  if(!r.ok)throw Error(r.status===409?'conflict':'请求未完成');
  return r.json();
}
function status(s){
  win.suspend(switching||s.switching.active);
  last=s;
  render(s,online&&session.write&&!writing,post,refreshStatus);
  clearTimeout(billingTimer);
  if(online&&s.provider_accounts?.some(row=>row.refreshing))
    billingTimer=setTimeout(refreshStatus,1500);
}
function route(){return directLabel()||{relay:'云中继',tailscale:'私网',wifi:'局域网'}[session?.route]}
async function refreshStatus(){
  if(!online)return;
  const epoch=generation;
  try{const next=await api('status');if(epoch===generation)status(next)}
  catch(e){if(epoch===generation)note(failure(e))}
}
async function post(path,data){
  if(writing||!online||!session.write)return;
  switching=!!data.id;
  const epoch=generation;
  writing=true;status(last);
  if(data.id)data.requestId=crypto.getRandomValues(new Uint32Array(4)).join('-');
  try{
    const r=await api(path,data);
    if(epoch!==generation)throw Error('操作结果待核实');
    if(path==='providers/refresh'){
      if(!r.ok)note(failure(r,'刷新失败'));
    }else note(r.error||!r.ok?failure(r):data.id?r.alreadyCurrent?'已是当前账号':'已受理切换':'接续设置已更新');
  }catch(e){if(epoch===generation)note(failure(e,relay?'请确认操作结果':'操作失败'))}
  switching=writing=false;
  if(epoch!==generation){if(last&&session)status(last);return}
  try{const next=await api('status');if(epoch===generation)status(next)}
  catch{if(epoch===generation)status(last)}
}
function socket(path,hello={}){
  const s=relay?channel(path):new WebSocket((location.protocol==='https:'?'wss':'ws')+'://'+location.host+'/v2/'+path);
  s.onopen=()=>s.send(JSON.stringify({...hello,csrf:session.csrf}));
  return s;
}
function command(data){return ws?.readyState===1&&ws.send(JSON.stringify(data))!==false}
function requestWindows(){
  if(ws?.readyState!==1||!listRequests?.begin())return false;
  command({type:'windows'});
  return true;
}
const win=windows(socket,command,note,requestWindows,()=>disconnect(ws,true));
surface();
function tab(show){
  $('#viewHubHome').classList.toggle('hidden',!show);
  $('#panel').classList.toggle('hidden',show);
  $('#view').hidden=show;
  $('#home').hidden=!show;
  $('.hub-brand').hidden=!show;
  $('#consoleTitle').hidden=show;
  if(show)$('.device-title-row').after($('#link'));
  else $('#consoleTitle').after($('#link'));
  if(online){if(show)win.open();else refreshStatus()}
}
$('#home').onclick=()=>tab(false);$('#view').onclick=()=>tab(true);
let generation=0,received=0,checking=false,stoppedSession,sessionWanted=false,retryCount=0;
function retryControl(){
  const delay=Math.min(8000,500*2**Math.min(retryCount++,4));
  retry=setTimeout(recover,Math.max(500,Math.min(8000,delay*(.8+Math.random()*.4))));
}
// One deadline or one backoff per connection. Repeated unsolicited errors
// do not postpone the next request or multiply timers.
let listRequests;
function listRecovery(current){
  let timer,pending=false,recovering=false,delay=3000;
  function cancel(){
    clearTimeout(timer);
    timer=undefined;
    pending=false;
  }
  function schedule(ms,fn){
    const id=timer=setTimeout(()=>{
      if(timer!==id||!current())return;
      timer=undefined;
      fn();
    },ms);
  }
  function backoff(){
    if(timer!==undefined)return;
    schedule(delay,()=>{
      delay=Math.min(delay*2,60000);
      requestWindows();
    });
  }
  return {
    begin(){
      if(!current()||pending)return false;
      cancel();
      pending=true;
      schedule(6000,()=>{
        pending=false;
        if($('#refresh').hasAttribute('aria-busy'))win.listTimeout();
        if(recovering)backoff();
      });
      return true;
    },
    failed(){
      recovering=true;
      if(pending)cancel();
      backoff();
    },
    reset(){cancel();recovering=false;delay=3000}
  };
}
function disconnect(s,again,preserve=again){
  if(s!==ws)return;
  ++generation;
  listRequests?.reset();
  if(preserve&&win.transport)win.transport(false);
  else win.leave(true);
  ws=null;online=false;
  clearInterval(ping);clearTimeout(retry);
  s?.close();
  $('#permission').hidden=true;
  $('#link span:last-child').textContent='离线';$('#link').classList.remove('live');
  if(last&&session)status(last);
  if(again&&!document.hidden){note('连接已断开，正在重连…');retryControl()}
}
function connect(){
  if(document.hidden||ws)return;
  const s=ws=socket('control');
  const identity=session,epoch=generation;
  const current=()=>s===ws&&session===identity&&generation===epoch&&!document.hidden;
  listRequests=listRecovery(()=>current()&&stoppedSession!==identity.csrf);
  let overflow=false,lastErrorAt=0;
  received=Date.now();
  s.onroutechange=()=>{
    if(!current())return;
    received=Date.now();
    win.transport(false);win.transport(true);
    $('#link span:last-child').textContent=route()||'已连接';
  };
  s.onmessage=e=>{
    if(!current())return;
    received=Date.now();
    const m=JSON.parse(e.data);
    // A failed catalog refresh does not change the active target.
    if(m.type==='list'&&m.note==='error'&&!m.status&&stoppedSession!==session.csrf){
      // Clear once per failure episode. A manual refresh still gets its
      // result immediately even if duplicate errors are being coalesced.
      listRequests.failed();
      const now=Date.now();
      if(overflow&&now-lastErrorAt<5000&&!$('#refresh').hasAttribute('aria-busy'))return;
      lastErrorAt=now;
      if(!overflow&&!win.mediaSessions)win.leave(true);
      $('#permission').hidden=true;
      overflow=true;
      const readOnly=session.write===false;
      if(online||$('#refresh').hasAttribute('aria-busy')){
        if(online)note('');
        win.message({type:'list',windows:[],note:readOnly?'readonly':'error'});
      }else note(readOnly?'这台手机没有控制权限，请在电脑上重新允许':'读取窗口失败，等待电脑重新发送…',true);
      return;
    }
    if(m.stopped||m.note==='stopped'){
      listRequests.reset();
      stoppedSession=session.csrf;
      checking=false;
      win.leave(true);
      note('');
    }else if((m.type==='revoked'||m.type==='busy')&&stoppedSession!==session.csrf){
      // Retire this socket before rechecking /session so queued lists cannot rearm it.
      checking=true;
      disconnect(s,false);
      note('操作中断，正在重新确认控制权限…',true);
      recover();
      return;
    }
    const stopped=stoppedSession===session.csrf;
    // Only /session can grant write access. A negative list can narrow it
    // immediately, including the account controls rendered below.
    if(m.type==='list'&&m.note==='readonly'){
      session.write=false;
      win.leave(true);
      if(!m.status&&last)status(last);
    }
    if(m.status){
      for(const key of ['hostName','route','capabilities'])if(m[key]!=null)session[key]=m[key];
      win.bind(session);
      $('#hubTitle').textContent=session.hostName||'ChatGPTnx';
      if(!online&&last&&!checking&&!stopped)note('连接已恢复');
      if(!online&&!stopped&&!$('#screen').hidden&&m.note==='unknown')win.refresh();
      online=true;
      retryCount=0;
      $('#link span:last-child').textContent=route()||'已连接';
      $('#link').classList.add('live');
      status(m.status);
    }
    if(stopped){
      $('#permission').hidden=true;
      if(m.type==='list'||m.stopped||m.note==='stopped')
        win.message({type:'list',windows:[],note:'stopped',stopped:true});
      return;
    }
    if(m.type==='list'){
      const ready=online&&m.note!=='unknown'&&Array.isArray(m.windows);
      if(!ready||(overflow&&!m.status))return;
      if(m.note==='error')listRequests.failed();
      else listRequests.reset();
      overflow=false;
      const allowed=session.write===true&&m.supported===true;
      if(!allowed)m.windows=[];
      else {
        // Earlier Rust desktops sent title only. Preserve the opaque target id.
        const rows=m.windows;
        m.windows=rows.filter(w=>w&&typeof w.id==='string'&&w.id.trim()&&w.control!==false)
          .map(w=>{
            const label=[w.label,w.title].find(s=>typeof s==='string'&&s.trim());
            return {...w,label:label?.trim()||'未命名窗口'};
          });
        if(rows.length&&!m.windows.length)m.note='error';
      }
      if(session.write===false)m.note='readonly';
      else if(session.write!==true)m.note='error';
      else if(m.supported===false)m.note='console_only';
      checking=false;
      $('#permission').hidden=true;
      win.message(m);
      if(allowed)win.transport?.(true);
      $('#permission').hidden=!allowed||!m.windows.length;
      $('#permission').textContent=allowed&&m.windows.length?'可控制':'';
      return;
    }
    win.message(m);
  };
  // Heartbeats alone do not prove that the initial desktop list arrived.
  const opened=Date.now();
  let sent=0,requested=false;
  ping=setInterval(()=>{
    if(s!==ws||document.hidden)return;
    const elapsed=Date.now()-opened;
    if(online&&Date.now()-received>=3500&&s.recoverDirect?.()){received=Date.now();return}
    if(Date.now()-received>=11000||(!online&&elapsed>=11000))return disconnect(s,true);
    if(!online&&!requested&&elapsed>=3000&&s.readyState===1){
      requested=true;
      note('正在重新读取电脑窗口…',true);
      requestWindows();
    }
    if(Date.now()-sent>=2000){sent=Date.now();command({type:'ping'})}
  },250);
  s.onerror=s.onclose=()=>disconnect(s,true);
}
async function recover(){
  if(document.hidden||ws||!sessionWanted)return;
  clearTimeout(retry);
  const epoch=++generation;
  try{
    let timeout;
    const next=await Promise.race([
      api('session'),
      new Promise((_,reject)=>{timeout=setTimeout(()=>reject(Error('连接电脑超时，正在重试…')),15000)})
    ]).finally(()=>clearTimeout(timeout));
    if(epoch!==generation||document.hidden)return;
    session=next;connect();
  }catch(e){
    if(epoch!==generation)return;
    note(failure(e),!!e.terminal);
    if(!e.terminal)retryControl();
    else {win.leave(true);session=null;sessionWanted=false;$('#link span:last-child').textContent='离线'}
  }
}
$('#retry').onclick=()=>{
  clearTimeout(retry);
  if(sessionWanted)recover();
  else start().catch(e=>note(failure(e),true));
};
function hide(event){
  if(event?.type!=='pagehide'&&ws&&directLabel()){
    win.leave(true);
    listRequests?.reset();
    return;
  }
  if(ws)disconnect(ws,false);
  else {++generation;clearTimeout(retry)}
}
function resume(){
  if(document.hidden||!sessionWanted)return;
  if(!ws)recover();
  else if(directLabel()){
    received=Date.now();
    requestWindows();
  }
}
addEventListener('pagehide',hide);
addEventListener('pageshow',e=>{if(e.persisted)resume()});
document.addEventListener('visibilitychange',()=>{if(document.hidden)hide();else resume()});
async function start(){
  if(ticket){
    const proof=await api('pair',{ticket});
    const card=$('#stateCard'),text=$('#stateText'),label=$('#link span:last-child');
    note('核对确认码',true);
    card.dataset.pairing='';
    label.textContent='等待确认';
    const code=document.createElement('strong'),hint=document.createElement('span');
    code.className='pair-code';
    const id=String(proof.id),split=Math.ceil(id.length/2);
    code.textContent=id.slice(0,split)+' '+id.slice(split);
    hint.className='pair-hint';
    hint.textContent='打开电脑端「远程连接」，确认两端号码一致后，点击「允许」。';
    text.append(code,hint);
    try {
      while(true){
        await new Promise(r=>setTimeout(r,900));
        if((await api('pair',proof)).ok)break;
      }
      note('配对成功，正在连接电脑…',true);
      label.textContent='连接中';
    } finally {
      delete card.dataset.pairing;
      code.remove();hint.remove();
    }
  }
  // Approval consumes the ticket. Resume even if hidden before the first session reply.
  ticket=null;
  sessionWanted=true;
  return recover();
}
// A failed CSS response can still expose an empty sheet. Only start a
// session after the browser has applied this layout and the shared palette.
const styles=getComputedStyle(document.documentElement);
const revision='__NXV__';
function pinned(name){
  const url='./'+name+'?v='+revision;
  const asset=document.querySelector(name.endsWith('.js')?'script[src="'+url+'"]':'link[rel="stylesheet"][href="'+url+'"]');
  return /^sha256-[A-Za-z0-9+/]{43}=$/.test(asset?.integrity);
}
// Unexpanded markers compare equal and malformed integrity metadata can
// be ignored by the browser. Never start pairing on a raw template.
if(/^[0-9a-f]{12}$/.test(revision) && ['app.js','mobile.css','tokens.css'].every(pinned) &&
   styles.getPropertyValue('--nx-mobile-version').trim()===revision &&
   ['--bg','--ink'].every(key=>styles.getPropertyValue(key).trim())){
  $('#startup').remove();
  $('#screen').hidden=false;
  start().catch(e=>{note(failure(e),true);$('#link span:last-child').textContent='离线'});
}
