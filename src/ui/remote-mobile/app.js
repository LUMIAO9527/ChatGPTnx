import {surface} from './surface.js?v=__NXV__';
import {render} from './control.js?v=__NXV__';
import {windows} from './window.js?v=__NXV__';
import {relay,request,channel} from './relay.js?v=__NXV__';
let ticket=new URLSearchParams(location.hash.slice(1)).get('pair');
history.replaceState(null,'',location.pathname);
const $=s=>document.querySelector(s);
let noticeTimer;
function note(message,persistent=false){
  const toast=$('#notice');
  let text=String(message?.message??message??'').trim();
  if(/fail(?:ed)? (?:to )?fetch|load failed|network ?error|network request failed/i.test(text))
    text='网络连接失败，请稍后重试';
  else if(text&&!/[\u3400-\u9fff]/.test(text))text='操作未完成，请稍后重试';
  clearTimeout(noticeTimer);
  const card=$('#stateCard');
  if(persistent||!online){
    card.hidden=false;
    $('#stateText').textContent=text||'正在连接电脑…';
    $('#retry').hidden=text!=='网络连接失败，请稍后重试';
    $('#refresh').hidden=true;
  }
  toast.textContent=persistent||!online||(!card.hidden&&$('#stateText').textContent===text)?'':text;
  if(toast.textContent)noticeTimer=setTimeout(()=>toast.textContent='',3500);
}
const theme=matchMedia('(prefers-color-scheme: dark)');
(theme.onchange=()=>document.documentElement.dataset.appearance=theme.matches?'dark':'light')();
let session,ws,online=false,writing=false,switching=false,retry,ping,last;
async function api(path,data){
  if(relay){
    const epoch=generation;
    const challenge=data&&path!=='pair'?(await request('session')).challenge:null;
    if(challenge&&(epoch!==generation||!online))throw Error('已断开连接');
    return request(path,data,session?.csrf,challenge);
  }
  const r=await fetch('/v2/'+path,{redirect:'error',cache:'no-store',method:data?'POST':'GET',
    headers:data?{'Content-Type':'application/json','X-NX-CSRF':session?.csrf||''}:{},body:data?JSON.stringify(data):undefined});
  if(r.status===403)throw Object.assign(Error('连接已失效，请重新扫码'),{terminal:true});
  if(r.headers.get('X-NX')!=='2')throw Error('疑似网络登录门户，请检查 Wi-Fi');
  if(!r.ok)throw Error(r.status===409?'状态已变化，请刷新':'连接已失效或被拒绝，请重新扫码');
  return r.json();
}
function status(s){
  win.suspend(switching||s.switching.active);
  last=s;
  render(s,online&&session.write&&!writing,post,refreshStatus);
}
function route(){return {relay:'云中继',tailscale:'Tailscale',wifi:'Wi-Fi'}[session?.route]}
async function refreshStatus(){
  if(!online)return;
  const epoch=generation;
  try{const next=await api('status');if(epoch===generation)status(next)}
  catch(e){if(epoch===generation)note(e)}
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
    note(r.error||(!r.ok?'操作未完成':data.id?r.alreadyCurrent?'已是当前账号':'已受理切换':'接续设置已更新'));
  }catch(e){note(relay?'操作结果待核实，请在电脑上确认':e.message)}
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
function command(data){if(ws?.readyState===1)ws.send(JSON.stringify(data))}
const win=windows(socket,command,note);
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
let generation=0,received=0;
function disconnect(s,again){
  if(s!==ws)return;
  ++generation;
  win.leave(true);ws=null;online=false;
  clearInterval(ping);clearTimeout(retry);
  s?.close();
  $('#permission').hidden=true;
  $('#link span:last-child').textContent='离线';$('#link').classList.remove('live');
  if(last&&session)status(last);
  if(again&&!document.hidden){note('连接已断开，正在重连…');retry=setTimeout(recover,400)}
}
function connect(){
  if(document.hidden||ws)return;
  const s=ws=socket('control');
  received=Date.now();
  s.onmessage=e=>{
    if(s!==ws)return;
    received=Date.now();
    const m=JSON.parse(e.data);
    if(m.status){
      for(const key of ['hostName','route','capabilities'])if(m[key]!=null)session[key]=m[key];
      win.bind(session);
      $('#hubTitle').textContent=session.hostName||'ChatGPTnx';
      if(!online&&last)note('连接已恢复');
      if(!online&&!$('#screen').hidden)win.open();
      online=true;
      $('#link span:last-child').textContent=route()||'已连接';
      $('#permission').hidden=false;
      $('#permission').textContent=session.write?'可控制':'仅查看';
      $('#link').classList.add('live');
      status(m.status);
    }
    if(m.type==='revoked'||m.stopped){
      $('#permission').textContent='已停止';
      // A revoke can race the leave acknowledgement after the hub reopens.
      $('#screen').dispatchEvent(new Event('clearpreview'));
    }
    else if(m.type==='list'&&m.supported===false)$('#permission').textContent='仅控台';
    win.message(m);
  };
  let sent=0;
  ping=setInterval(()=>{
    if(s!==ws)return;
    if(Date.now()-received>=5000)return disconnect(s,true);
    if(Date.now()-sent>=2000){sent=Date.now();command({type:'ping'})}
  },250);
  s.onerror=s.onclose=()=>disconnect(s,true);
}
async function recover(){
  if(document.hidden||ws)return;
  const epoch=++generation;
  try{
    const next=await api('session');
    if(epoch!==generation||document.hidden)return;
    session=next;connect();
  }catch(e){
    if(epoch!==generation)return;
    note(e,!!e.terminal);
    if(!e.terminal)retry=setTimeout(recover,1500);
    else session=null;
  }
}
$('#retry').onclick=()=>{
  clearTimeout(retry);
  if(session)recover();
  else start().catch(e=>note(e,true));
};
function hide(){disconnect(ws,false)}
addEventListener('pagehide',hide);
addEventListener('pageshow',e=>{if(e.persisted&&session)recover()});
document.addEventListener('visibilitychange',()=>{if(document.hidden)hide();else if(session)recover()});
async function start(){
  if(ticket){
    const proof=await api('pair',{ticket});
    note('确认码 '+proof.id+' · 请在电脑上核对并允许连接',true);
    while(true){
      await new Promise(r=>setTimeout(r,900));
      if((await api('pair',proof)).ok)break;
    }
  }
  try{session=await api('session')}
  catch(e){if(relay||e instanceof TypeError)throw e;throw Error(ticket?'Cookie 被拒，请改用 Tailscale 私网或其他浏览器':e.message)}
  ticket=null;note('');connect();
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
  start().catch(e=>{note(e,true);$('#link span:last-child').textContent='离线'});
}
