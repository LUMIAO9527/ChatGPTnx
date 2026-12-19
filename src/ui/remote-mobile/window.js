import {directory} from './surface.js?v=__NXV__';
import {keyboard} from './keyboard.js?v=__NXV__';
const $=s=>document.querySelector(s);
import {viewport,tools} from './viewport.js?v=__NXV__';
import {playback} from './rtc.js?v=__NXV__';
import {relay} from './relay.js?v=__NXV__';

const protocol='annexb-v1',frameBinding='protection-v1';
const config={codec:'avc1.42401F',codedWidth:1056,codedHeight:704,
  hardwareAcceleration:'prefer-hardware',optimizeForLatency:true};
async function capability(){
  if(!relay||!isSecureContext||!window.VideoDecoder||!window.EncodedVideoChunk)return;
  try{
    if(!(await VideoDecoder.isConfigSupported(config)).supported)config.hardwareAcceleration='no-preference';
    if((await VideoDecoder.isConfigSupported(config)).supported)return {video:protocol,codec:config.codec};
  }catch{}
}

// ACK in decode order after painting. Cancel both decoder and queued animation
// callbacks when an authority boundary changes, even on a stalled background tab.
export function annexPlayer(ack,valid,draw){
  let decoder,last,epoch,protection,disabled=false,timer;
  const pending=new Map();
  function reset(action){
    clearTimeout(timer);
    const old=decoder;decoder=null;
    if(old&&old.state!=='closed')old.close();
    if(action==='jpeg')disabled=true;
    for(const [id,row] of pending){
      cancelAnimationFrame(row.raf);row.image?.close();
      if(action)ack(id,action);
    }
    pending.clear();last=null;
  }
  function watchdog(){
    clearTimeout(timer);
    if(pending.size)timer=setTimeout(()=>reset('jpeg'),750);
  }
  function init(meta){
    const current=new VideoDecoder({
      error(){if(decoder===current)reset(last==null?undefined:'jpeg')},
      output(image){
        if(decoder!==current){image.close();return}
        const id=Math.round(image.timestamp/55556),row=pending.get(id);
        if(!row||row.image){image.close();reset('jpeg');return}
        row.image=image;
        row.raf=requestAnimationFrame(()=>{
          if(decoder!==current)return;
          if(!valid(row.meta)){reset('idr');return}
          if(pending.keys().next().value!==id){reset('jpeg');return}
          try{draw(row.meta,image)}
          catch{reset('jpeg');return}
          image.close();pending.delete(id);ack(id);watchdog();
        });
      }
    });
    decoder=current;epoch=meta.epoch;protection=meta.protection;
    current.configure(config);
  }
  function prepare(meta){
    // Configure an empty decoder during the capture fence. It has no pixel
    // history and still needs a key frame from this exact epoch and boundary.
    if(disabled||decoder||!epoch||epoch!==meta.epoch)return;
    try{init(meta)}catch{reset()}
  }
  function push(meta,bytes){
    const id=meta.frameId;
    if(disabled){ack(id,'jpeg');return}
    if(!valid(meta)){reset('idr');ack(id,'idr');return}
    if(decoder&&(epoch!==meta.epoch||protection!==meta.protection||(last!=null&&id!==last+1)))reset('idr');
    if((!decoder||last==null)&&!meta.key){ack(id,'idr');return}
    pending.set(id,{meta});last=id;
    try{
      if(meta.video!==protocol||meta.codec!==config.codec||pending.size>3)throw Error();
      if(!decoder)init(meta);
      if(pending.size===1)watchdog();
      decoder.decode(new EncodedVideoChunk({type:meta.key?'key':'delta',
        timestamp:id*55556,duration:55556,data:bytes}));
    }catch{reset('jpeg')}
  }
  return {push,reset,prepare};
}

export function windows(socket,command,note,requestWindows){
  const page=$('#screen'),canvas=$('#plane canvas'),stop=$('#control'),refresh=$('#refresh');
  let closing,leaving=false,frames,frame,lease,seq=0,choices=[],active='',watch;
  let suspended=false,selected='',caps={},privateMode=false,permitted=false;
  const video=$('video'),catalog=directory(select,refresh),receipts=new Map();
  function badge(){
    const state=control?.state;
    const text=privateMode?'隐私遮罩':masked?'受保护暂停':state==='LOCAL_READY'&&!control.autoResume?'点此恢复操控':frame?.depth?'文件对话框':permitted?'操控中':'仅观看';
    for(const b of document.querySelectorAll('[aria-controls=overlaySheet]')){
      b.title=text;
      b.firstElementChild.className='dot '+(permitted?'ok pulse':'warn');
      b.onclick=()=>{if(!resume.hidden&&!privateMode)resume.click();else openOptions()};
    }
  }
  function privacy(value){
    privateMode=value;
    $('#privacyCurtain').classList.toggle('hidden',!value);
    if(value){catalog.clear();close()}
    enableInput(!!lease&&!masked&&!screenLease?.paused);
  }
  $('.btn-diag-act.primary').onclick=()=>privacy(true);
  $('#privacyCurtain').onclick=()=>privacy(false);
  $('.btn-diag-act:not(.primary)').onclick=()=>{if(active){leave(false,true);open()}};

  let moving=0,rtcLive=false,annex,offer;
  capability().then(value=>offer=value);
  const player=playback(video,command,(m,image)=>present(m,true,image),m=>api.message(m),()=>{
    if(rtcLive){frame=null;setLease(null)}
    rtcLive=false;
    note('已切换到兼容画面');
  });
  // Why the list is empty has to be visible: the phone cannot inspect the PC.
  const reasons={console_only:'此电脑缺少窗口采集组件，仅支持控台',
    readonly:'这台手机没有控制权限，请在电脑上重新允许',
    locked:'电脑已锁屏，解锁后会自动恢复',
    busy:'电脑正在切换账号，稍后再试',
    stopped:'电脑已停止共享，请重新配对',
    empty:'电脑当前没有可控制的窗口',
    error:'读取窗口失败，点刷新重试',
    unknown:'正在读取电脑窗口…'};
  function listHint(text){
    $('#hint').textContent=text;
    $('#stateCard').hidden=!!choices.length;
    $('#stateText').textContent=text;
    $('#retry').hidden=true;
    refresh.hidden=false;

    refresh.classList.toggle('spin',refresh.hasAttribute('aria-busy'));
  }
  function finishList(text){
    refresh.removeAttribute('aria-busy');
    refresh.setAttribute('aria-label','刷新窗口列表');
    if(![reasons.empty,'请选择窗口',reasons.unknown].includes(text)){
      if(choices.length)note(text);
    }
    listHint(text);
  }
  function requestList(){
    if(page.hidden||!requestWindows())return;
    refresh.setAttribute('aria-busy','true');
    refresh.setAttribute('aria-label','读取中');
    listHint(reasons.unknown);
  }
  // Keep pointer events below the relay rate even on 120 Hz phones.
  let movement,moveTimer,sampled=-1;
  function takeMove(){
    clearTimeout(moveTimer);
    const batch=movement;movement=null;
    return batch;
  }
  function flushMove(){
    const batch=takeMove();
    if(batch)transmit('move',null,batch.args);
  }
  function inputLease(){
    return !privateMode&&!suspended&&lease&&frameReady(frame)&&!screenLease?.paused?lease:null;
  }
  function send(type,value,extras={},before){
    if(!inputLease())return;
    if(type==='move'){
      if(!movement){
        // Coalesce the endpoint, but keep the position before the first sample.
        movement={before};
        moveTimer=setTimeout(flushMove,25);
      }
      movement.args=extras;
      return true;
    }
    flushMove();return transmit(type,value,extras);
  }
  function transmit(type,value,extras){
    if(!inputLease())return;
    if((type==='text'||type==='key')&&!canType())return;
    const {follow,receipt,...args}=extras;
    if(receipt){
      const n=seq+1;
      const timer=setTimeout(()=>settle(n,false),3000);
      receipts.set(n,{receipt,timer,token:args.gestureId,input:type==='key'||type==='text'});
    }
    if(type==='move')moving++;
    player.send({type,value,...args,leaseId:lease,moveId:moving,seq:rtcLive&&type==='move'?undefined:++seq,generation:control?.generation,protection:frame.protection,windowId:active,epoch:frame.epoch,frameId:frame.frameId,...binding(frame)});
    return true;
  }
  function settle(n,ok){
    const pending=receipts.get(n);
    if(!pending)return;
    receipts.delete(n);clearTimeout(pending.timer);pending.receipt(ok);
  }
  function release(gestureId){
    if(lease)player.send({type:'mouse_up',leaseId:lease,gestureId,moveId:moving});
  }
  // The static page can outlive the host connection. Require proof on each new lease.
  let inputAck=false;
  const canType=()=>permitted&&inputAck;
  function capabilities(){
    for(const b of document.querySelectorAll('#keys button'))b.disabled=!canType();
    $('#anchorDrag').hidden=!caps.sustainedMouse;
    const needed=['multiClick',null,'middleButton','xButtons'];
    document.querySelectorAll('.aux-btn:not(#slowBtn)').forEach((b,i)=>{
      b.disabled=!permitted||!!needed[i]&&!caps[needed[i]];
    });
    for(const b of document.querySelectorAll('[data-key]')){
      const unsupported=!caps.extendedKeys&&!['Esc','Tab','Enter','Ctrl+C'].includes(b.dataset.key);
      b.disabled=!canType()||unsupported;
      if(unsupported)b.title='电脑端暂不支持';
    }

  }
  let screenLease;
  const keyboardUI=keyboard(send,canType,note,capabilities),view=viewport(send,()=>takeMove()?.before,release,inputLease),reset=view.reset;
  const {close,openOptions}=tools(()=>view.cancel(),catalog.film,keyboardUI);
  function enableInput(enabled){
    permitted=enabled=enabled&&!privateMode&&!suspended;
    view.control(enabled);badge();capabilities();
    $('#voice').disabled=$('#keyboard').disabled=$('#shortcuts').disabled=!canType();
    $('#inputUpdate').hidden=!enabled||inputAck;
    for(const b of document.querySelectorAll('.micro-anchor-hit'))b.disabled=!enabled;
    if(!enabled)for(const n of receipts.keys())settle(n,false);
    if(!enabled)keyboardUI.clear();
    else keyboardUI.refreshGuard();
  }
  // The host may keep the same lease during a transient display check.
  // Only a negotiated non-picker stream can prove that continuity.
  function syncScreenLease(){
    if(!screenLease)return;
    const {ws,windowId,epoch,generation}=screenLease;
    if(ws!==frames||windowId!==active||target||control?.state!=='CONTROLLING'||
       control.epoch!==epoch||control.generation!==generation||control.confirm||
       (frame&&frame.epoch!==epoch)){
      setLease(null);
      return;
    }
    const paused=!frameReady(frame)||frame.confirm===true;
    if(paused===screenLease.paused)return;
    screenLease.paused=paused;
    if(paused){
      view.cancel();sampled=seq;
    }
    enableInput(!paused);
  }
  function setLease(id,receipt){
    keyboardUI.clear();
    view.cancel();
    for(const n of receipts.keys())settle(n,false);
    if(id)attempt=null;
    inputAck=!!id&&receipt?.inputAck==='lease-v1';
    lease=id;seq=moving=0;sampled=-1;
    screenLease=null;
    if(id&&bound&&!target&&receipt?.state==='CONTROLLING'&&receipt.windowId===active&&
       receipt.epoch===frame?.epoch&&Number.isSafeInteger(receipt.generation)){
      screenLease={ws:frames,windowId:active,epoch:receipt.epoch,generation:receipt.generation,paused:false};
      syncScreenLease();
    }
    enableInput(!!lease&&!masked&&!screenLease?.paused);
  }
  const capsule=$('#authority'),label=capsule.querySelector('span'),resume=capsule.querySelector('button');
  let control,autoGeneration,masked=false;
  function resumeLocal(){
    const m=control;
    if(!m?.autoResume||m.state!=='LOCAL_READY'||m.confirm||masked||lease||
       document.hidden||page.hidden||privateMode||suspended||autoGeneration===m.generation||
       !frameReady(frame)||frame.epoch!==m.epoch||frame.protection!==m.protection)return;
    const proof=target?rendered:frame;
    if(target&&(!proof||proof.generation!==m.generation||proof.targetId!==m.targetId||
       proof.epoch!==m.epoch||proof.protection!==m.protection||performance.now()-renderedAt>=2000))return;
    autoGeneration=m.generation;
    player.send({type:'resume',automatic:true,windowId:active,epoch:m.epoch,generation:m.generation,
      protection:m.protection,frameId:proof.frameId,...binding(proof),shown:proof.shown});
  }
  function clearCanvas(){
    canvas.hidden=true;
    canvas.getContext('2d').clearRect(0,0,canvas.width,canvas.height);
  }
  let target,rendered,followId,requested=false,drawnAt,renderedAt,bound=false;
  // A rejected claim and the following authority snapshot may have the
  // same revision. Keep only the scope of the attempt, never replay input.
  let attempt;
  function acquiring(m,generation){
    attempt={epoch:m.epoch,targetId:m.targetId,generation:generation??control?.generation,retry:false};
  }
  function sameAttempt(m){
    return attempt&&attempt.epoch===m.epoch&&attempt.targetId===m.targetId&&
      (attempt.generation===undefined||attempt.generation===m.generation);
  }
  // Only a rendered frame can opt a non-picker stream into the new contract.
  // Older hosts must see their original acquire/resume message shape.
  function frameReady(meta){
    return meta&&meta===frame&&!masked&&!page.hidden&&!document.hidden&&performance.now()-drawnAt<2000&&
      (!bound||(meta.frameBinding===frameBinding&&Number.isSafeInteger(meta.frameId)&&meta.frameId>0&&
        Number.isSafeInteger(meta.protection)&&meta.protection>=0&&(!control||control.protection===meta.protection)));
  }
  function updateRetry(){
    if(!attempt?.retry||!control||masked)return;
    const shown=target?rendered:frame;
    resume.disabled=!sameAttempt(control)||!shown||shown.epoch!==control.epoch||
      shown.protection!==control.protection||(target?shown.targetId!==control.targetId||
      performance.now()-renderedAt>=2000:!frameReady(shown));
  }
  function claimFrame(type,meta,generation){
    if(!frameReady(meta))return;
    const proof=bound?{frameId:meta.frameId,protection:meta.protection}:{};
    if(type==='acquire')acquiring(meta,generation);
    player.send({type,windowId:active,epoch:meta.epoch,generation,...proof});
    return true;
  }
  function binding(m){
    return m?.targetId?{followId,targetId:m.targetId,targetRev:m.targetRev}:{};
  }
  function accepts(m){
    if(m.targetId&&m.followId!==followId)return false;
    return !target||m.targetRev>target.targetRev||
      (m.targetRev===target.targetRev&&m.targetId===target.targetId&&m.epoch===target.epoch);
  }
  function boundary(m){
    if(!m.targetId||target?.targetId===m.targetId)return;
    view.remember();setLease(null);clearCanvas();video.hidden=true;
    frame=rendered=attempt=null;requested=false;target=m;
    annex?.reset('idr');
  }
  function claim(type,m,generation){
    if(!rendered||rendered.targetId!==m.targetId||rendered.epoch!==m.epoch||
       rendered.protection!==m.protection||performance.now()-renderedAt>=2000||
       masked||document.hidden||page.hidden)return;
    if(type==='acquire')acquiring(m,generation);
    player.send({type,windowId:active,epoch:m.epoch,generation,...binding(m),
      protection:rendered.protection,frameId:rendered.frameId,shown:rendered.shown});
    requested=true;
    return true;
  }
  function painted(m){
    const ws=frames,when=drawnAt;
    requestAnimationFrame(()=>requestAnimationFrame(()=>{
      if(ws!==frames||!frame||masked||!accepts(m)||document.hidden||page.hidden)return;
      if(m.epoch!==frame.epoch||m.protection!==frame.protection)return;
      rendered=m;renderedAt=when;updateRetry();resumeLocal();
      if(!requested&&!attempt&&!lease&&!m.confirm&&!control?.state?.startsWith('LOCAL_'))
        claim('acquire',m,m.generation);
    }));
  }
  function authority(m){
    if(!active||m.windowId!==active||!m.state||m.revision<control?.revision)return;
    if(!accepts(m))return;
    boundary(m);
    if(m.masked||m.state==='TERMINATED'||
       (control&&m.protection!==control.protection))annex?.reset('idr');
    if(m.state!=='VIEWING'||!sameAttempt(m))attempt=null;
    else if(m.type==='rejected'&&m.error){
      attempt.generation=m.generation;
      attempt.retry=true;
    }
    if(m.masked||m.state==='TERMINATED'||(lease&&m.state!=='CONTROLLING')||control&&m.protection!==control.protection){
      catalog.clear();view.cancel();
    }
    control=m;
    const checking=m.masked&&m.checking&&!m.confirm&&!target&&m.state!=='TERMINATED';
    if(masked!==m.masked||m.masked&&!checking)player.mask(m.masked,!checking);
    masked=m.masked;
    if(masked){
      rendered=frame=null;
      if(target){
        view.remember();setLease(null);requested=false;
        player.close();rtcLive=false;
      }
      enableInput(false);
      view.cancel();keyboardUI.clear();
      clearTimeout(watch);
      if(!checking)clearCanvas();
    }
    if(m.state!=='CONTROLLING')setLease(null);
    else{
      syncScreenLease();
      // The host can coalesce a quick focus check into one safe update.
      // Prepare only after the continuing screen lease has paused input.
      if(screenLease?.paused&&!masked)annex?.prepare(m);
    }
    const ready=m.state==='LOCAL_READY';
    const manual=m.state==='VIEWING'&&(m.confirm||attempt?.retry);
    resume.hidden=masked||!(ready||manual);
    resume.disabled=false;updateRetry();
    const automatic=ready&&m.autoResume&&m.type!=='rejected'&&!m.confirm;
    capsule.hidden=checking||(!masked&&!manual&&(!ready||automatic));
    label.textContent=masked?'画面已保护':manual?'仅查看':'恢复操控';
    if(automatic)resumeLocal();
    badge();
    resume.onclick=()=>{
      if(m!==control||!frame||m.epoch!==frame.epoch)return;
      if(!ready&&(!manual||attempt&&!attempt.retry||m.protection!==frame.protection))return;
      const type=ready?'resume':'acquire';
      if(m.targetId?claim(type,m,m.generation):claimFrame(type,frame,m.generation))resume.disabled=true;
    };
  }
  function leave(disconnected=false,switching=false){
    close();view.remember();
    if(!switching){selected='';privateMode=false;$('#privacyCurtain').classList.add('hidden')}
    if(disconnected){catalog.clear();choices=[]}
    annex?.reset();annex=null;
    player.close();rtcLive=false;page.classList.remove('immersive','choosing');
    if(document.fullscreenElement===page)document.exitFullscreen().catch(()=>{});
    control=target=rendered=followId=attempt=null;bound=false;requested=false;masked=false;capsule.hidden=true;autoGeneration=undefined;
    if(page.hidden&&!disconnected){
      choices=[];catalog.clear();
      command({type:'hideWindows'});
    }
    if(disconnected){closing?.close();closing=null;frames?.close();frames=null;leaving=false;choices=[];catalog.clear()}
    if(page.hidden||disconnected)finishList('请选择窗口');
    clearTimeout(watch);
    if(frames){
      // A relay permits one video socket. Wait for both leave ACK and
      // the old socket close before dialing the next display.
      const previous=closing=frames;
      if(previous.readyState===3)closing=null;
      previous.onclose=()=>{
        if(closing!==previous)return;
        closing=null;open();
      };
      leaving=true;command({type:'leave'});
      setTimeout(()=>previous.close(),3500);
    }
    frames=frame=null;active='';setLease(null);reset(disconnected);catalog.update(choices,selected);
    clearCanvas();stop.disabled=true;$('#hint').hidden=false;
  }
  function present(meta,rtc,image){
    if(!active||masked||!accepts(meta)||meta.protection<control?.protection)return;
    if(rtc){
      if(!control||control.state==='TERMINATED'||meta.protection!==control.protection||
          meta.mediaReset!==control.mediaReset)return;
      boundary(meta);
      clearTimeout(watch);
      const [l,t,w,h]=meta.contentRect;
      if(canvas.width!==w||canvas.height!==h){canvas.width=w;canvas.height=h}
      canvas.getContext('2d').drawImage(image,l,t,w,h,0,0,w,h);
    }
    rtcLive=rtc;
    canvas.hidden=false;video.hidden=true;$('#hint').hidden=true;
    const continuing=screenLease&&screenLease.ws===frames&&screenLease.epoch===meta.epoch;
    const first=!continuing&&(!frame||frame.epoch!==meta.epoch);
    if(first){
      if(attempt&&attempt.epoch!==meta.epoch){
        if(attempt.retry&&!control?.confirm)capsule.hidden=true;
        attempt=null;
      }
      setLease(null);
      page.classList.remove('choosing');
    }
    if(frame&&(frame.depth!==meta.depth||frame.viewId!==meta.viewId))keyboardUI.clear();
    frame=meta;drawnAt=performance.now();
    if(meta.frameBinding===frameBinding)bound=true;
    syncScreenLease();resumeLocal();
    view.frame({...meta,viewId:meta.depth?meta.viewId:active,depth:meta.depth||0});
    view.control(permitted);
    if(!privateMode&&!suspended&&control?.state!=='TERMINATED'&&(!control||control.protection===meta.protection))
      catalog.snapshot(canvas,{...meta,contentRect:null});
    if(first)badge();
    if(meta.targetId){
      if(!lease)painted(meta);
      return;
    }
    // Video and control are independently ordered. A first frame can
    // outrun the protection snapshot. Wait for manual consent in that case.
    if(first&&!attempt&&!meta.confirm&&!control?.confirm&&!control?.state?.startsWith('LOCAL_')&&
       !(control?.state==='CONTROLLING'&&control.epoch===meta.epoch)){
      if(!claimFrame('acquire',meta)&&control?.state==='VIEWING'&&control.epoch===meta.epoch){
        acquiring(meta,control.generation);
        attempt.retry=true;
      }
    }
    updateRetry();
  }
  function open(){
    if(closing||leaving||page.hidden||!selected||active)return;
    active=selected;stop.disabled=false;catalog.update(choices,active);$('#hint').textContent='正在连接画面…';
    const selectedOffer=offer;
    followId=Array.from(crypto.getRandomValues(new Uint8Array(16)),b=>b.toString(16).padStart(2,'0')).join('');
    const ws=frames=socket('frames',{...selectedOffer,frameBinding,follow:'picker-v1',followId,pointer:'overlay-v1',cursor:relay?'cursor-v1':undefined,windowId:active,rtc:window.RTCPeerConnection?'rtc-v1':undefined});
    ws.binaryType='arraybuffer';
    const lost=()=>{
      if(ws!==frames)return;
      selected='';catalog.clear();leave();note('画面中断或窗口被占用，请重新选择');
    };
    watch=setTimeout(lost,18000);
    ws.onerror=ws.onclose=lost;
    const valid=meta=>ws===frames&&accepts(meta)&&!masked&&!rtcLive&&control?.state!=='TERMINATED'&&
      !(meta.protection<control?.protection);
    const ackFrame=(ack,video)=>{if(ws===frames)ws.send(JSON.stringify({ack,video}))};
    function paint(meta,image){
      const [l,t,w,h]=meta.contentRect||[0,0,image.width,image.height];
      if(canvas.width!==w||canvas.height!==h){canvas.width=w;canvas.height=h}
      canvas.getContext('2d').drawImage(image,l,t,w,h,0,0,w,h);
      present({...meta,size:meta.size||meta.encoded},false);
      clearTimeout(watch);watch=setTimeout(lost,10000);
    }
    const decoder=annex=annexPlayer(ackFrame,valid,paint);
    ws.onmessage=async e=>{
      if(ws!==frames)return;
      try{
        const len=new DataView(e.data).getUint32(0);
        const meta=JSON.parse(new TextDecoder().decode(new Uint8Array(e.data,4,len)));
        if(valid(meta))boundary(meta);
        if(meta.video){
          if(!selectedOffer){ackFrame(meta.frameId,'jpeg');return}
          decoder.push(meta,new Uint8Array(e.data,4+len));return;
        }
        decoder.reset();
        const image=await createImageBitmap(new Blob([e.data.slice(4+len)],{type:'image/jpeg'}));
        if(ws!==frames){image.close();return}
        if(!valid(meta)){
          image.close();ws.send(JSON.stringify({ack:meta.frameId}));return;
        }
        try{paint(meta,image)}finally{image.close()}
        ackFrame(meta.frameId);
      }catch{lost()}
    };
  }
  function select(id){
    if(!choices.some(w=>w.id===id))return;
    const picking=page.classList.contains('choosing');
    close();
    if(picking&&!matchMedia('(prefers-reduced-motion: reduce)').matches)
      $('#keys').animate([{transform:'translateY(5px)',opacity:.55},{transform:'none',opacity:1}],
        {duration:130,easing:'ease-out'});
    if(id===active)return;
    selected=id;
    if(active)leave(false,true);
    else catalog.update(choices,selected);
    open();
  }
  refresh.onclick=requestList;
  $('#end').onclick=()=>stop.click();
  stop.onclick=()=>{selected='';leave();listHint('请选择窗口')};
  setLease(null);
  function correct(m){
    const c=m.cursor;
    if(!relay||rtcLive||!lease||screenLease?.paused||!frame||!c||c.protocol!=='cursor-v1'||
       control?.state!=='CONTROLLING'||masked||control.masked||
       c.windowId!==active||c.epoch!==frame.epoch||c.leaseId!==lease||
       c.generation!==control.generation||c.protection!==control.protection||c.protection!==frame.protection||
       (target?c.followId!==followId||c.targetId!==target.targetId||c.targetRev!==target.targetRev:
          c.targetId!==undefined||c.followId!==undefined||c.targetRev!==undefined))return;
    if(m.type==='acquired'?c.seq!==0||m.leaseId!==lease:
       m.type!=='ack'||m.seq!==c.seq||c.seq<=0)return;
    if(c.seq!==seq||c.seq<=sampled||![c.x,c.y].every(n=>Number.isFinite(n)&&n>=0&&n<=1))return;
    // Discard rather than defer a sample received during a local gesture.
    sampled=c.seq;
    if(!movement&&!document.hidden&&!page.hidden)view.correct(c.x,c.y);
  }
  const api={bind(session){
    catalog.bind(session);caps=session.capabilities||{};capabilities();
  },suspend(value){
    suspended=value;
    if(value)view.cancel();
    enableInput(!!lease&&!masked&&!screenLease?.paused);
  },refresh:requestList,listTimeout(){finishList('读取超时，请刷新重试')},
  open(){requestList();open()},leave,message(m){
    if(m.type==='rtc-v1'){
      if(active&&m.windowId===active){
        player.signal(m);
        if(masked&&m.op==='ready')player.mask(true);
      }
      return;
    }
    if(m.type==='focus'){
      // Only a failed ordinary-window acquire emits focus. Older hosts omit its scope.
      const legacy=m.windowId===undefined&&m.epoch===undefined&&m.generation===undefined;
      if(active&&!target&&!lease&&attempt&&!attempt.retry&&attempt.epoch===frame?.epoch&&
         (legacy||m.windowId===active&&sameAttempt(m))){
        selected='';catalog.clear();leave();note('无法安全激活窗口，请重新选择');
      }
      return;
    }
    if(m.targetId&&(!active||m.windowId!==active||!accepts(m)))return;
    if(target&&['ack','obscured'].includes(m.type)&&
        (m.targetId!==target.targetId||m.targetRev!==target.targetRev||!lease||m.leaseId!==lease||m.generation!==control?.generation))return;
    if(m.type==='rejected'&&m.requestGeneration<control?.generation)return;
    if(m.generation<control?.generation&&['ack','rejected','obscured','acquired'].includes(m.type))return;
    if(['ack','rejected','obscured'].includes(m.type)&&receipts.has(m.seq)){
      const p=receipts.get(m.seq);
      if(p.input&&m.type==='ack'&&m.leaseId!==lease)return;
      if(m.type!=='ack'||p.token===m.gestureId)settle(m.seq,m.type==='ack');
    }
    if(m.type==='rejected'){
      if(m.error==='cleanup_pending')note('电脑正在释放按键，请稍候');
      view.cancel();
    }
    if(m.state&&m.windowId===active){
      // An old rejection cannot claim the new stream's revision or retry UI.
      if(m.type==='rejected'&&m.state==='VIEWING'&&
         (m.epoch!==(frame?.epoch??attempt?.epoch??target?.epoch)||m.generation<control?.generation))return;
      if(m.targetId){
        if(!(m.revision<control?.revision))authority(m);
        if(m.type==='acquired'&&control?.state==='CONTROLLING'&&control.generation===m.generation&&
           !masked&&rendered?.targetId===m.targetId&&frame?.epoch===m.epoch&&requested&&!lease)
          setLease(m.leaseId,m);
        if(m.type==='acquired')correct(m);
        return;
      }
      if(m.type==='acquired'&&m.generation===control?.generation&&control.state==='CONTROLLING'
         &&m.epoch===frame?.epoch&&!lease)setLease(m.leaseId,m);
      if(m.revision<control?.revision)return;
      authority(m);
    }
    if(m.type==='list'){
      // The control handshake announces an unrequested list. It cannot
      // complete a refresh or replace a concrete result after a timeout.
      if(page.hidden||m.note==='unknown')return;
      if(!Array.isArray(m.windows))return finishList(reasons.error);
      if(active&&!m.windows.some(w=>w.id===active)){catalog.clear();leave()}
      choices=m.windows;
      if(!choices.some(w=>w.id===selected))selected='';
      catalog.update(choices,selected);
      finishList(!choices.length?(reasons[m.note]||reasons.empty):m.stopped?reasons.stopped:m.supported
        ?m.truncated?'列表过长，仅显示部分内容':'请选择窗口'
        :reasons.console_only);
      if(!lease)setLease(null);
    }
    if(m.type==='released'&&!m.left){catalog.clear();setLease(null)}
    if(m.type==='released'&&m.left){leaving=false;closing?.close();open()}
    if(!target&&!lease&&m.type==='acquired'&&active&&(!m.windowId||m.windowId===active)&&(!m.epoch||m.epoch===frame?.epoch))setLease(m.leaseId,m);
    if(m.cursor)correct(m);
    if(m.type==='obscured')note('此处被其他窗口遮挡，请移动光标');
  }};
  return api;
}
