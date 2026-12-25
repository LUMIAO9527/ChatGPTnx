import './notifications.js?v=__NXV__';
import {surface,scanPairing,motion} from './surface.js?v=__NXV__';
import {render} from './control.js?v=__NXV__';
import {windows} from './window.js?v=__NXV__';
import {relay,request,channel,directLabel,directRequest,savedRoute,recoverSavedRoute,useScanGrant,authorizationError} from './relay.js?v=__NXV__';
const boot=window.NXBoot;
let scan=readScan(),pairing=false;
function readScan(){
  const hash=location.hash,params=new URLSearchParams(hash.slice(1));
  return {hash,ticket:params.get('pair'),key:params.get('k')};
}
function updateScan(){
  if(location.hash===scan.hash)return false;
  scan=readScan();
  return true;
}
function currentScan(attempt){
  return scan===attempt&&location.hash===attempt.hash;
}
function showWorkspace(){
  boot.mounted();
}
function connectionState(error){
  const state=error.terminal?'ended':error.unpaired?'missing':error.status===503?'waiting':
    error.status===409?'assets':'network';
  boot.show(state,error.status||'session');
}
function clearScan(attempt){
  if(!currentScan(attempt))return;
  if(attempt.proof)updatePairingProof(attempt.proof).catch(()=>{});
  if(attempt.hash)history.replaceState(history.state,'',location.pathname+location.search);
  scan=readScan();
}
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
  }
  toast.textContent=persistent||!online||(!card.hidden&&$('#stateText').textContent===text)?'':text;
  if(toast.textContent)noticeTimer=setTimeout(()=>toast.textContent='',3500);
}
const theme=matchMedia('(prefers-color-scheme: dark)');
let appearance;
try{appearance=localStorage.getItem('nx-mobile-appearance')}catch{}
function syncTheme(){
  const root=document.documentElement,next=appearance||(theme.matches?'dark':'light');
  if(root.dataset.appearance&&root.dataset.appearance!==next){
    const wash=$('#themeWash');
    wash.style.background=getComputedStyle(root).getPropertyValue('--bg-canvas');
    motion(wash,[{opacity:.22},{opacity:0}],'--dur-ui');
  }
  root.dataset.appearance=next;
  const picker=$('#theme');
  picker.value=appearance==='light'||appearance==='dark'?appearance:'system';
  $('#themeLabel').textContent=picker.selectedOptions[0].textContent;
}
theme.onchange=syncTheme;
syncTheme();
$('#theme').onchange=event=>{
  const choice=event.target.value;
  appearance=choice==='system'?'':choice;
  try{localStorage.setItem('nx-mobile-appearance',appearance)}catch{}
  syncTheme();
};
let session,ws,online=false,writing=false,switching=false,retry,ping,last,billingTimer;
async function api(path,data,signal){
  const epoch=generation;
  try{return await fetchApi(path,data,signal)}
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
async function fetchApi(path,data,signal){
  if(relay){
    const epoch=generation, bound=session;
    if(bound&&online&&['status','resume/toggle'].includes(path)){
      const local=directRequest(path,data,bound.csrf);
      if(local)return local;
    }
    return request(path,data,{csrf:bound?.csrf,signal,validate:()=>{
      if(epoch!==generation||session!==bound||!online||!bound?.write)throw Error('已断开连接');
    }});
  }
  const r=await fetch('/v2/'+path,{redirect:'error',cache:'no-store',method:data?'POST':'GET',signal,
    headers:data?{'Content-Type':'application/json','X-NX-CSRF':session?.csrf||''}:{},body:data?JSON.stringify(data):undefined});
  if(r.status===503)throw Object.assign(Error('电脑离线'),{status:503});
  if(r.status===403)throw authorizationError(await r.json().catch(()=>null),path);
  if(r.headers.get('X-NX')!=='2')throw Error('network');
  if(!r.ok)throw Object.assign(Error('请求未完成'),{status:r.status});
  return r.json();
}
function status(s){
  win.suspend(switching||s.switching.active);
  last=s;
  $('#computerName').textContent=session.hostName||'电脑';
  showRoute();
  render(s,online&&session.write&&!writing,post,refreshStatus);
  clearTimeout(billingTimer);
  if(online&&s.provider_accounts?.some(row=>row.refreshing))
    billingTimer=setTimeout(refreshStatus,1500);
}
function route(){return directLabel()||{relay:'云中继',tailscale:'私网',wifi:'局域网'}[session?.route]}
function showRoute(){
  const label=online?(route()||'已连接'):'离线';
  const badge=$('#routeBadge');
  $('#link span:last-child').textContent=label;
  badge.textContent=label.replace(/直连$/,'');
  badge.hidden=false;
  $('#home').classList.toggle('live',online);
  $('#home').setAttribute('aria-label',['电脑与账号接力',$('#computerName').textContent,label].join(' '));
}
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
const win=windows(socket,command,note,requestWindows,()=>disconnect(ws,true),
  (body,signal,owner)=>{
    if(!online||!session?.write||session.csrf!==owner)throw Error('电脑连接已中断');
    return api('files/upload',body,signal);
  });
surface();
scanPairing();
$('#accountSheet').addEventListener('sheetopen',refreshStatus);
$('#overlaySheet').addEventListener('sheetopen',refreshStatus);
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
  win.stopFiles();
  ++generation;
  listRequests?.reset();
  if(preserve&&win.transport)win.transport(false);
  else win.leave(true);
  ws=null;online=false;
  clearInterval(ping);clearTimeout(retry);
  s?.close();
  $('#permission').hidden=true;
  showRoute();$('#link').classList.remove('live');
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
    showRoute();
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
  if(document.hidden||ws||pairing||!sessionWanted)return;
  clearTimeout(retry);
  const epoch=++generation,attempt=scan;
  const current=()=>epoch===generation&&!document.hidden&&currentScan(attempt);
  try{
    const previous=attempt.ticket&&await recoverSavedRoute();
    if(!current())return;
    if(previous){
      clearScan(attempt);
      location.replace(previous);
      return;
    }
    let timeout;
    const next=await Promise.race([
      api('session'),
      new Promise((_,reject)=>{timeout=setTimeout(()=>reject(Error('连接电脑超时，正在重试…')),15000)})
    ]).finally(()=>clearTimeout(timeout));
    if(!current())return;
    clearScan(attempt);
    showWorkspace();
    session=next;connect();
  }catch(e){
    if(!current())return;
    if((e.unpaired||e.terminal) && attempt.ticket){
      sessionWanted=false;
      if(relay)useScanGrant(attempt.key);
      await startPairing(attempt);
    }else{
      connectionState(e);
      if(!e.terminal&&!e.unpaired)retryControl();
      else {
        if(e.terminal)clearScan(attempt);
        win.leave(true);
        session=null;sessionWanted=false;$('#link span:last-child').textContent='离线';
      }
    }
  }
}
function retryConnection(){
  clearTimeout(retry);
  const changed=updateScan();
  if(changed&&scan.ticket&&ws)disconnect(ws,false);
  if(changed||!pairing)sessionWanted=true;
  recover();
}
$('#retry').onclick=retryConnection;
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
// A read/write transaction serializes the first scan across tabs. A browser
// with disabled storage can still finish a single open pairing.
function createPairingProof(){
  return Array.from(crypto.getRandomValues(new Uint8Array(32)),byte=>byte.toString(16).padStart(2,'0')).join('');
}
function updatePairingProof(consumed){
  return new Promise((resolve,reject)=>{
    const open=indexedDB.open('nx-pairing',1);
    open.onupgradeneeded=()=>open.result.createObjectStore('pending');
    open.onerror=open.onblocked=reject;
    open.onsuccess=()=>{
      const db=open.result, transaction=db.transaction('pending','readwrite');
      const rows=transaction.objectStore('pending'), route=location.pathname;
      const lookup=rows.get(route);
      let proof;
      lookup.onsuccess=()=>{
        const row=lookup.result;
        if(consumed){
          if(row?.proof===consumed)rows.delete(route);
        }else{
          proof=row?.until>Date.now()?row.proof:createPairingProof();
          rows.put({proof,until:Date.now()+180000},route);
        }
      };
      transaction.oncomplete=()=>{db.close();resolve(proof)};
      transaction.onabort=()=>{db.close();reject()};
    };
  });
}
async function startPairing(attempt){
  if(pairing)return;
  pairing=true;
  try{
    if(!attempt.proof)attempt.proof=await updatePairingProof().catch(createPairingProof);
    if(!currentScan(attempt))return;
    const proof=await api('pair',{ticket:attempt.ticket,proof:attempt.proof});
    if(!currentScan(attempt))return;
    if(!proof.ok){
      showWorkspace();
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
        while(currentScan(attempt)){
          await new Promise(r=>setTimeout(r,900));
          if(!currentScan(attempt))return;
          if((await api('pair',proof)).ok)break;
        }
        if(!currentScan(attempt))return;
        note('配对成功，正在连接电脑…',true);
        label.textContent='连接中';
      } finally {
        delete card.dataset.pairing;
        code.remove();hint.remove();
      }
    }
    sessionWanted=true;
  }catch(e){
    if(!currentScan(attempt))return;
    connectionState(e);
    if(e.terminal)clearScan(attempt);
    else retry=setTimeout(retryConnection,1500);
  }finally{
    pairing=false;
    if(updateScan())sessionWanted=true;
    if(sessionWanted)recover();
  }
}
// A failed CSS response can still expose an empty sheet. Only start a
// session after the browser has applied this layout and the shared palette.
const styles=getComputedStyle(document.documentElement);
const revision='__NXV__';
function pinned(name){
  const url='./'+name+'?v='+revision;
  const asset=Array.from(document.querySelectorAll('[integrity]')).find(tag=>
    [url,'/assets/'+revision+url.slice(1)].includes(tag.getAttribute('src')||tag.getAttribute('href')));
  return /^sha256-[A-Za-z0-9+/]{43}=$/.test(asset?.integrity);
}
// Unexpanded markers compare equal and malformed integrity metadata can
// be ignored by the browser. Never start pairing on a raw template.
if(boot.ready && /^[0-9a-f]{12}$/.test(revision) && ['app.js','mobile.css','tokens.css'].every(pinned) &&
   styles.getPropertyValue('--nx-mobile-version').trim()===revision &&
   ['--bg','--ink'].every(key=>styles.getPropertyValue(key).trim())){
  boot.loaded();
  updateScan();
  const previous=!scan.ticket&&savedRoute();
  if(previous)location.replace(previous);
  else {
    addEventListener('hashchange',()=>{
      if(location.hash!==scan.hash)retryConnection();
    });
    boot.retry(retryConnection);
    retryConnection();
  }
}else if(boot.ready){
  boot.loaded();
  boot.show('assets','integrity');
}
