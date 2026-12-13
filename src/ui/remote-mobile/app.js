import {render} from './control.js';
import {windows} from './window.js';
const ticket=new URLSearchParams(location.hash.slice(1)).get('pair');
history.replaceState(null,'','/');
const $=s=>document.querySelector(s), note=t=>$('#notice').textContent=t;
const theme=matchMedia('(prefers-color-scheme: dark)');
(theme.onchange=()=>document.documentElement.dataset.appearance=theme.matches?'dark':'light')();
const resize=()=>{
  document.body.style.height=(visualViewport?.height||innerHeight)+'px';
  document.body.style.top=(visualViewport?.offsetTop||0)+'px';
};
visualViewport?.addEventListener('resize',resize);
visualViewport?.addEventListener('scroll',resize);resize();
let session,ws,online=false,writing=false,retry,ping,last;
async function api(path,data){
  const r=await fetch('/v2/'+path,{redirect:'error',cache:'no-store',method:data?'POST':'GET',
    headers:data?{'Content-Type':'application/json','X-NX-CSRF':session?.csrf||''}:{},body:data?JSON.stringify(data):undefined});
  if(r.headers.get('X-NX')!=='2')throw Error('疑似网络登录门户，请检查 Wi-Fi');
  if(!r.ok)throw Error(r.status===409?'状态已变化，请刷新':'连接已失效或被拒绝，请重新扫码');
  return r.json();
}
function status(s){
  last=s;
  render(s,online&&session.write&&!writing,post);
}
async function post(path,data){
  if(writing||!online)return;
  writing=true;status(last);
  if(data.id)data.requestId=crypto.getRandomValues(new Uint32Array(4)).join('-');
  try{
    const r=await api(path,data);
    note(r.error||(!r.ok?'操作未完成':data.id?r.alreadyCurrent?'已是当前账号':'已受理切换':'接续设置已更新'));
  }catch(e){note(e.message)}
  writing=false;
  try{status(await api('status'))}catch{status(last)}
}
function socket(path,hello={}){
  const s=new WebSocket((location.protocol==='https:'?'wss':'ws')+'://'+location.host+'/v2/'+path);
  s.onopen=()=>s.send(JSON.stringify({...hello,csrf:session.csrf}));
  return s;
}
function command(data){if(ws?.readyState===1)ws.send(JSON.stringify(data))}
const win=windows(socket,command,note);
function tab(show){
  $('#panel').hidden=show;$('#screen').hidden=!show;
  $('#home').setAttribute('aria-pressed',!show);$('#view').setAttribute('aria-pressed',show);
  if(show)win.open();else win.leave();
}
$('#home').onclick=()=>tab(false);$('#view').onclick=()=>tab(true);
function connect(){
  if(document.hidden||ws)return;
  const s=ws=socket('control');
  s.onmessage=e=>{
    if(s!==ws)return;
    const m=JSON.parse(e.data);
    if(m.status){
      online=true;$('#link').textContent=session.write?'在线':'只读';$('#link').className='live';
      status(m.status);
    }
    win.message(m);
  };
  ping=setInterval(()=>command({type:'ping'}),2000);
  s.onclose=()=>{
    if(s!==ws)return;
    clearInterval(ping);win.leave();online=false;ws=null;
    $('#link').textContent='离线';$('#link').className='';
    if(last)status(last);
    if(!document.hidden)retry=setTimeout(recover,5000);
  };
}
async function recover(){
  if(document.hidden||ws)return;
  try{session=await api('session');status(await api('status'));connect()}
  catch(e){note(e.message);retry=setTimeout(recover,5000)}
}
function hide(){clearTimeout(retry);win.leave();ws?.close()}
addEventListener('pagehide',hide);
document.addEventListener('visibilitychange',()=>{if(document.hidden)hide();else if(session)connect()});
async function start(){
  if(ticket){
    const proof=await api('pair',{ticket});
    note('确认码 '+proof.id+' · 请在电脑上核对并允许连接');
    while(true){
      await new Promise(r=>setTimeout(r,900));
      if((await api('pair',proof)).ok)break;
    }
  }
  try{session=await api('session')}
  catch(e){throw Error(ticket?'Cookie 被拒，请改用 Tailscale 私网或其他浏览器':e.message)}
  note('');connect();
}
start().catch(e=>{note(e.message);$('#link').textContent='未连接'});
