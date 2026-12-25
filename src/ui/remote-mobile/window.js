import {mountIcons} from './icons.js?v=__NXV__';
import {shortcuts} from './shortcuts.js?v=__NXV__';
import {files} from './files.js?v=__NXV__';
import {directory,presence,segmentedChoice} from './surface.js?v=__NXV__';
import {keyboard} from './keyboard.js?v=__NXV__';
const $=s=>document.querySelector(s);
import {viewport,tools} from './viewport.js?v=__NXV__';
import {playback} from './rtc.js?v=__NXV__';
import {relay} from './relay.js?v=__NXV__';
import {frameFragments,fragmentsProtocol,physicalPicture} from './media.js?v=__NXV__';

const protocol='annexb-v1',frameBinding='protection-v1';
const config={codec:'avc1.42401F',codedWidth:1056,codedHeight:704,
  hardwareAcceleration:'prefer-hardware',optimizeForLatency:true};
const baselineProtocol='annexb-v2',hdCodec='avc1.42C01F',fullHdCodec='avc1.42C028';
async function supported(videoConfig){
  try{
    if((await VideoDecoder.isConfigSupported(videoConfig)).supported)return true;
    videoConfig.hardwareAcceleration='no-preference';
    return (await VideoDecoder.isConfigSupported(videoConfig)).supported;
  }catch{return false}
}
async function capability(){
  if(!isSecureContext||typeof window.VideoDecoder?.isConfigSupported!=='function'||
    typeof window.EncodedVideoChunk!=='function')return;
  const full={...config,codec:fullHdCodec,codedWidth:1920,codedHeight:1080};
  const hd={...config,codec:hdCodec,codedWidth:1280,codedHeight:720};
  const [v1,vhd,vfull]=await Promise.all([supported({...config}),supported(hd),supported(full)]);
  if(vfull)return {annexFullHD:fullHdCodec,annexHD:hdCodec,...(v1?{video:protocol,codec:config.codec}:{})};
  if(vhd)return {annexHD:hdCodec};
  if(v1&&relay)return {video:protocol,codec:config.codec};
}

function baselineConfig(meta,offer){
  const hd=meta.codec===hdCodec&&offer?.annexHD===hdCodec;
  const full=meta.codec===fullHdCodec&&offer?.annexFullHD===fullHdCodec;
  if((!hd&&!full)||meta.version!==2||
    !Array.isArray(meta.encoded)||meta.encoded.length!==2||
    !Number.isSafeInteger(meta.configRev)||meta.configRev<1)return;
  const [w,h]=meta.encoded;
  if(![w,h].every(n=>Number.isInteger(n)&&n>=16&&n<=(full?1920:1280)&&n%2===0)||
    Math.ceil(w/16)*Math.ceil(h/16)>(full?8192:3600))return;
  return {...config,codec:meta.codec,codedWidth:w,codedHeight:h,hardwareAcceleration:'no-preference'};
}

// ACK in decode order after painting. Cancel both decoder and queued animation
// callbacks when an authority boundary changes, even on a stalled background tab.
export function annexPlayer(ack,valid,draw,offer){
  let decoder,last,epoch,protection,format,revision,width,height,disabled=false,timer;
  let stalls=0;
  const pending=new Map();
  function reset(action){
    clearTimeout(timer);
    const old=decoder;decoder=null;
    if(old&&old.state!=='closed')old.close();
    if(action==='jpeg')disabled=true;
    for(const [id,row] of pending){
      cancelAnimationFrame(row.raf);row.image?.close();
      if(action)ack(id,action,row.meta);
    }
    pending.clear();last=null;
  }
  function watchdog(){
    clearTimeout(timer);
    if(!pending.size)return;
    const versioned=Number.isSafeInteger(pending.values().next().value.meta.media_epoch);
    timer=setTimeout(()=>reset(versioned&&++stalls<2?'idr':'jpeg'),versioned?1000:750);
  }
  function init(meta,videoConfig){
    const current=new VideoDecoder({
      error(){if(decoder===current)reset(last==null?undefined:'jpeg')},
      output(image){
        if(decoder!==current){image.close();return}
        if(format===baselineProtocol&&(image.displayWidth!==width||image.displayHeight!==height)){
          image.close();reset('jpeg');return;
        }
        const id=Math.round(image.timestamp/55556),row=pending.get(id);
        if(!row||row.image){image.close();reset('jpeg');return}
        row.image=image;
        row.raf=requestAnimationFrame(()=>{
          if(decoder!==current)return;
          if(!valid(row.meta)){reset('idr');return}
          if(pending.keys().next().value!==id){reset('jpeg');return}
          try{draw(row.meta,image)}
          catch{reset('jpeg');return}
          image.close();pending.delete(id);stalls=0;ack(id,undefined,row.meta);watchdog();
        });
      }
    });
    decoder=current;epoch=meta.epoch;protection=meta.protection;
    format=meta.video;
    revision=meta.configRev;
    width=videoConfig.codedWidth;height=videoConfig.codedHeight;
    current.configure(videoConfig);
  }
  function prepare(meta){
    // Configure an empty decoder during the capture fence. It has no pixel
    // history and still needs a key frame from this exact epoch and boundary.
    if(disabled||decoder||!epoch||epoch!==meta.epoch)return;
    if(format===protocol)try{init({...meta,video:protocol},config)}catch{reset()}
  }
  function push(meta,bytes){
    const id=meta.frameId;
    if(disabled){ack(id,'jpeg',meta);return}
    if(!valid(meta)){reset('idr');ack(id,'idr',meta);return}
    const videoConfig=meta.video===baselineProtocol?baselineConfig(meta,offer):
      meta.video===protocol&&meta.codec===config.codec&&offer?.video===protocol?config:null;
    if(!videoConfig){reset('jpeg');ack(id,'jpeg',meta);return}
    if(decoder&&(epoch!==meta.epoch||protection!==meta.protection||format!==meta.video||
      revision!==meta.configRev||width!==videoConfig.codedWidth||height!==videoConfig.codedHeight||
      (last!=null&&id!==last+1)))reset('idr');
    if((!decoder||last==null)&&!meta.key){ack(id,'idr',meta);return}
    pending.set(id,{meta});last=id;
    try{
      if(pending.size>3)throw Error();
      if(!decoder)init(meta,videoConfig);
      if(pending.size===1)watchdog();
      decoder.decode(new EncodedVideoChunk({type:meta.key?'key':'delta',
        timestamp:id*55556,duration:55556,data:bytes}));
    }catch{reset('jpeg')}
  }
  return {push,reset,prepare};
}

export function windows(socket,command,note,requestWindows,reconnectControl,upload){
  mountIcons();
  let acquireTimeouts=0,viewOnly=false,draftSession='';
  const page=$('#screen'),canvas=$('#plane canvas'),stop=$('#control'),refresh=$('#refresh');
  const picture=physicalPicture(canvas),qualityStatus=$('#qualityStatus');
  const qualityGroup=$('#qualityPreset'),qualityLabel=$('#qualityLabel');
  const qualityStorage='nx-mobile-quality-preset';
  const preset=segmentedChoice(qualityGroup,(value,label)=>{
    try{localStorage.setItem(qualityStorage,value)}catch{}
    qualityLabel.textContent=label;
    viewportChanged(view.geometry());
  });
  let savedPreset;
  try{savedPreset=localStorage.getItem(qualityStorage)}catch{}
  const initialPreset=['auto','hd','smooth'].includes(savedPreset)?savedPreset:'auto';
  preset.set(initialPreset);
  qualityLabel.textContent=qualityGroup.querySelector('[aria-checked="true"]').textContent;
  let qualityNoticeTimer;
  let viewportRevision=0,viewportKey,viewportReport,viewportTimer,fragments,hdPicture=false;
  function viewportChanged(layout){
    if(!layout)return;
    const {cssWidth,cssHeight,dpr,zoom,orientation,roi}=layout;
    const report={cssWidth,cssHeight,dpr,zoom,orientation,roi,preset:preset.value};
    const key=JSON.stringify(report),changed=key!==viewportKey;
    if(changed){
      viewportKey=key;
      viewportReport={...report,revision:++viewportRevision};
      clearTimeout(viewportTimer);
      if(versioned&&frames)viewportTimer=setTimeout(()=>{
        if(frames&&!selection)command({type:'viewport',...mediaVersion(),viewport:viewportReport});
      },40);
    }
    if(hdPicture&&changed)picture.viewport(layout,true);
  }
  let closing,leaving=false,frames,frame,lease,seq=0,choices=[],active='',watch;
  let activeTitle='';
  let versioned=false,mediaEpoch=0,nextMediaEpoch=0,captureEpoch=0,selection,selectionTimer,framePing,restoring=false;
  let claimSerial=0,releasing=false;
  let reconnectTimer,recoverTarget='',failures=0,stableSince=0;
  function stopRecovery(){
    clearTimeout(reconnectTimer);recoverTarget='';failures=0;stableSince=0;
  }
  let suspended=false,selected='',caps={},privateMode=false,permitted=false;
  const video=$('video'),catalog=directory(select),receipts=new Map();
  function badge(){
    syncCapsules();
    $('#releaseControl').hidden=!lease;
    $('#stagePaste').disabled=!canType();
  }
  function privacy(value){
    privateMode=value;
    $('#privacyCurtain').classList.toggle('hidden',!value);
    if(value){
      catalog.clear();close();
      if(versioned&&active){command({type:'leave',...mediaVersion()});retireMedia();protectedMedia=true}
    }else if(protectedMedia){
      protectedMedia=false;
      open();
    }
    enableInput(!!lease&&!masked&&!screenLease?.paused);
  }
  $('.btn-diag-act.primary').onclick=()=>privacy(true);
  $('#privacyCurtain').onclick=()=>privacy(false);
  $('.btn-diag-act:not(.primary)').onclick=()=>{
    if(!active)return;
    if(versioned){retireMedia();scheduleMedia()}
    else {leave(false,true);open()}
  };

  let moving=0,rtcLive=false,annex,offer;
  const videoCapability=capability().then(value=>offer=value);
  const player=playback(video,command,(m,image)=>present(m,true,image),m=>api.message(m),()=>{
    if(rtcLive){frame=null;setLease(null)}
    rtcLive=false;
    note('已切换到兼容画面');
  });
  // Why the list is empty has to be visible: the phone cannot inspect the PC.
  const reasons={console_only:'此电脑缺少窗口采集组件，仅支持控台',
    readonly:'这台手机没有控制权限，请在电脑上重新允许',
    locked:'电脑已锁屏，解锁后会自动恢复',
    busy:'电脑切号中',
    stopped:'电脑已停止共享，请重新配对',
    empty:'电脑当前没有可控制的窗口',
    error:'读取窗口失败，点刷新重试',
    unknown:'正在读取电脑窗口…'};
  function listHint(text){
    $('#hint').textContent=text;
    $('#stateText').textContent=text;
    $('#retry').hidden=true;
    refresh.hidden=false;
    $('#stateCard').hidden=!!choices.length||!text||text==='请选择窗口';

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
  let movement,moveTimer,sampled=-1,lastMove=-Infinity;
  function takeMove(){
    clearTimeout(moveTimer);
    const batch=movement;movement=null;
    return batch;
  }
  function flushMove(){
    const batch=takeMove();
    if(batch){lastMove=performance.now();transmit('move',null,batch.args)}
  }
  function inputLease(){
    return !selection&&!privateMode&&!suspended&&lease&&frameReady(frame)&&!screenLease?.paused?lease:null;
  }
  function send(type,value,extras={},before){
    if(!inputLease())return;
    if(type==='move'){
      if(!movement){
        // Coalesce the endpoint, but keep the position before the first sample.
        movement={before,args:extras};
        // Keep room for paint receipts on the ordered socket. Keep the
        // leading sample immediate and coalesce intermediate absolute
        // positions instead of queuing stale moves ahead of taps.
        const cadence=relay&&!rtcLive&&bound?1000/18:22;
        const delay=cadence-(performance.now()-lastMove);
        if(delay<=0)flushMove();
        else moveTimer=setTimeout(flushMove,delay);
      }else movement.args=extras;
      return true;
    }
    flushMove();return transmit(type,value,extras);
  }
  function transmit(type,value,extras){
    if(!inputLease())return;
    if((type==='text'||type==='key')&&!canType())return;
    const {follow,receipt,...args}=extras;
    const nextSeq=rtcLive&&type==='move'?undefined:seq+1;
    const moveId=moving+Number(type==='move');
    if(player.send({type,value,...args,leaseId:lease,moveId,seq:nextSeq,generation:control?.generation,protection:frame.protection,windowId:active,epoch:frame.epoch,frameId:frame.frameId,...binding(frame),...mediaVersion()})===false)return;
    moving=moveId;
    if(nextSeq!==undefined)seq=nextSeq;
    if(receipt&&nextSeq!==undefined){
      const timer=setTimeout(()=>settle(nextSeq,false),3000);
      receipts.set(nextSeq,{receipt,timer,token:args.gestureId,input:type==='key'||type==='text'});
    }
    return true;
  }
  function settle(n,ok){
    const pending=receipts.get(n);
    if(!pending)return;
    receipts.delete(n);clearTimeout(pending.timer);pending.receipt(ok);
  }
  function release(gestureId){
    if(lease)player.send({type:'mouse_up',leaseId:lease,gestureId,moveId:moving,...mediaVersion()});
  }
  // The static page can outlive the host connection. Require proof on each new lease.
  let inputAck=false;
  const canType=()=>permitted&&inputAck;
  function capabilities(){
    shortcutUI.capabilities(caps,canType());
    $('#anchorDrag').hidden=!caps.sustainedMouse;
    const needed=['multiClick',null,'middleButton','xButtons'];
    document.querySelectorAll('.aux-btn:not(#slowBtn)').forEach((b,i)=>{
      b.disabled=!permitted||!!needed[i]&&!caps[needed[i]];
    });
  }
  let screenLease;
  const keyboardUI=keyboard(send,canType,note);
  const shortcutUI=shortcuts(keyboardUI.runShortcut),fileUI=files(upload);
  const view=viewport(send,()=>takeMove()?.before,release,inputLease,viewportChanged,()=>caps.horizontalWheel===true),reset=view.reset;
  const {close}=tools(()=>view.cancel(),catalog.film,keyboardUI);
  $('#stagePaste').onclick=()=>{close(true);keyboardUI.paste()};
  $('#reconnectStage').onclick=()=>{close(true);reconnectControl()};
  $('#releaseControl').onclick=()=>{
    const current=inputLease();
    if(!current)return;
    viewOnly=true;
    close(true);
    if(versioned)command({type:'releaseTargetInput',...mediaVersion(),epoch:frame.epoch});
    else player.send({type:'release',leaseId:current,windowId:active,epoch:frame.epoch});
    setLease(null);
    attempt={epoch:frame.epoch,generation:frame.generation,frameId:frame.frameId};
    setTakeover(true,'仅观看');
  };
  function enableInput(enabled){
    permitted=enabled=enabled&&!selection&&!privateMode&&!suspended;
    view.control(enabled);badge();capabilities();
    $('#voice').disabled=$('#keyboard').disabled=!canType();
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
    if(id){acquireTimeouts=0;attempt=null;clearFocusNotice()}
    inputAck=!!id&&receipt?.inputAck==='lease-v1';
    lease=id;seq=moving=0;sampled=-1;lastMove=-Infinity;
    screenLease=null;
    if(id&&bound&&!target&&receipt?.state==='CONTROLLING'&&receipt.windowId===active&&
       receipt.epoch===frame?.epoch&&Number.isSafeInteger(receipt.generation)){
      screenLease={ws:frames,windowId:active,epoch:receipt.epoch,generation:receipt.generation,paused:false};
      syncScreenLease();
    }
    enableInput(!!lease&&!masked&&!screenLease?.paused);
  }
  let control,masked=false,protectedMedia=false;
  const mediaVersion=()=>versioned?{media_epoch:mediaEpoch}:{};
  function clearCanvas(){
    fragments?.clear();
    picture.reset();hdPicture=false;
    clearTimeout(qualityNoticeTimer);qualityStatus.hidden=true;
    canvas.hidden=true;
    canvas.getContext('2d').clearRect(0,0,canvas.width,canvas.height);
  }
  let target,rendered,followId,requested=false,drawnAt,renderedAt,bound=false;
  // A rejected claim and the following authority snapshot may have the
  // same revision. Keep only the scope of the attempt, never replay input.
  let attempt;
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
  let recoveryView=false,takeoverStatus='';
  const retryFocus=$('#retryFocus');
  function syncCapsules(){
    const status=$('#stageStatus');
    status.textContent=restoring?'重新连接中':privateMode||masked?'隐私遮罩':takeoverStatus||'仅观看';
    presence($('#viewBar'),!!active&&!permitted);
    presence($('#quickBar'),permitted);
  }
  function setTakeover(visible,text=''){
    retryFocus.hidden=!visible;
    takeoverStatus=text;
    syncCapsules();
  }
  function clearFocusNotice(){setTakeover(false)}
  // Retain the original attempt identity until pointer release. A delayed
  // compatibility click must never acquire a different window.
  let retryPress;
  retryFocus.onpointerdown=e=>{
    if(e.isPrimary&&e.button===0)retryPress={id:e.pointerId,attempt};
  };
  retryFocus.onpointercancel=()=>{retryPress=null};
  retryFocus.onpointerup=e=>{
    const press=retryPress;
    if(press?.id!==e.pointerId||press.attempt!==attempt||
       !retryFocus.contains(document.elementFromPoint(e.clientX,e.clientY))){
      retryPress=null;return;
    }
    // Keep the button under the finger until click dispatch. Otherwise
    // Chrome can send the compatibility click to the options underneath.
    press.released=true;
    setTimeout(()=>{
      if(retryPress===press&&press.attempt===attempt&&!retryFocus.hidden){
        retryPress=null;retryControl();
      }
    },400);
  };
  retryFocus.onclick=e=>{
    const press=retryPress;retryPress=null;
    if(!e.detail||press?.released&&press.attempt===attempt)retryControl();
  };
  function retryControl(){
    if(!active||target||lease||!attempt||!frameReady(frame)||privateMode||suspended)
      return note('等待最新画面后重试');
    viewOnly=false;recoveryView=false;attempt=null;close(true);claimControl(true);
  }
  function claimControl(explicit=false){
    if(viewOnly||selection||lease||releasing||privateMode||suspended||!frameReady(frame))return;
    const proof=target||versioned?rendered:frame;
    if(!proof||(target&&(proof.targetId!==target.targetId||proof.epoch!==frame.epoch||
       proof.protection!==frame.protection||performance.now()-renderedAt>=2000)))return;
    if(versioned&&(proof.media_epoch!==mediaEpoch||proof.epoch!==frame.epoch||
       performance.now()-renderedAt>=1000))return;
    const m=control;
    if(m&&(m.epoch!==proof.epoch||m.protection!==proof.protection||
       m.state!=='VIEWING'&&!(m.state==='LOCAL_READY'&&m.autoResume&&!m.confirm)))return;
    if(!m&&proof.confirm)return;
    if(target&&m&&proof.generation!==m.generation)return;
    const generation=m?.generation??proof.generation;
    const previous=sameAttempt({...proof,generation});
    if(previous&&(!attempt.retry||attempt.frameId===proof.frameId))return;
    const resume=m?.state==='LOCAL_READY';
    // Only the takeover button carries activation intent across the wire.
    const automatic=versioned?!explicit:recoveryView||resume||m?.confirm||proof.confirm||attempt?.retry;
    const evidence=target||bound?{protection:proof.protection,frameId:proof.frameId}:{};
    attempt={epoch:proof.epoch,targetId:proof.targetId,generation,frameId:proof.frameId,retry:false,claimId:++claimSerial};
    setTakeover(false);
    requested=true;
    if(!target&&bound){
      const sent=attempt,socket=frames;
      setTimeout(()=>{
        if(socket!==frames||attempt!==sent||lease||!retryFocus.hidden||!active)return;
        // Retire a possibly granted lease via the normal leave handshake.
        // Re-enter in automatic mode, without replaying any input.
        if(versioned){
          attempt=null;requested=false;releasing=true;
          command({type:'releaseTargetInput',...mediaVersion(),epoch:proof.epoch});
          recoveryView=true;
          setTimeout(()=>{
            if(socket===frames&&proof.media_epoch===mediaEpoch&&proof.epoch===captureEpoch&&releasing){
              retireMedia();scheduleMedia();
            }
          },2500);
          return;
        }
        if(document.hidden||page.hidden||privateMode||suspended||masked||++acquireTimeouts>1){
          leave();note('未收到操控确认，请重新选择窗口');return;
        }
        recoveryView=true;leave(false,true);open();
      },versioned?8000:2500);
    }
    const sent=player.send({type:resume?'resume':'acquire',windowId:active,epoch:proof.epoch,generation,
      ...(versioned||automatic?{automatic}:{}),...evidence,...binding(proof),...mediaVersion(),
      ...(versioned?{claim_id:attempt.claimId}:{}),shown:proof.shown});
    if(sent===false){attempt=null;requested=false}
  }
  function binding(m){
    return m?.targetId?{followId,targetId:m.targetId,targetRev:m.targetRev}:{};
  }
  function accepts(m){
    if(versioned&&(m.media_epoch!==mediaEpoch||m.epoch<captureEpoch))return false;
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
  function painted(m){
    const ws=frames,when=drawnAt;
    requestAnimationFrame(()=>requestAnimationFrame(()=>{
      if(ws!==frames||!frame||masked||!accepts(m)||document.hidden||page.hidden)return;
      if(m.epoch!==frame.epoch||m.protection!==frame.protection)return;
      rendered=m;renderedAt=when;claimControl();
    }));
  }
  function authority(m){
    if(!active||m.windowId!==active||!m.state||m.revision<control?.revision)return;
    if(!accepts(m))return;
    boundary(m);
    if(m.masked||m.state==='TERMINATED'||
       (control&&m.protection!==control.protection))annex?.reset('idr');
    if(!['VIEWING','LOCAL_READY'].includes(m.state)||!sameAttempt(m))attempt=null;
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
    claimControl();
    badge();
  }
  function leave(disconnected=false,switching=false){
    stopRecovery();
    clearInterval(framePing);clearTimeout(selectionTimer);selection=null;
    protectedMedia=restoring=releasing=false;
    close();view.remember();
    if(!switching){selected='';viewOnly=false;privateMode=false;$('#privacyCurtain').classList.add('hidden')}
    if(disconnected){catalog.clear();choices=[]}
    annex?.reset();annex=null;
    player.close();rtcLive=false;page.classList.remove('immersive','choosing');
    if(document.fullscreenElement===page)document.exitFullscreen().catch(()=>{});
    clearFocusNotice();
    control=target=rendered=followId=attempt=null;bound=false;requested=false;masked=false;
    if(page.hidden&&!disconnected){
      choices=[];catalog.clear();
      command({type:'hideWindows'});
    }
    if(disconnected){closing?.close();closing=null;frames?.close();frames=null;leaving=false;choices=[];catalog.clear()}
    if(page.hidden||disconnected)finishList('请选择窗口');
    clearTimeout(watch);
    if(frames){
      if(versioned){
        command({type:'leave',...mediaVersion()});
        const previous=frames;frames=null;
        previous.onclose=previous.onerror=null;previous.close();
      }else{
        // A legacy relay permits one video socket. Wait for its two close events.
        const previous=closing=frames;
        if(previous.readyState===3)closing=null;
        previous.onclose=()=>{
          if(closing!==previous)return;
          closing=null;open();
        };
        leaving=previous;command({type:'leave'});
        setTimeout(()=>{
          if(leaving!==previous&&closing!==previous)return;
          const id=!document.hidden&&!page.hidden&&!privateMode&&!suspended&&selected;
          reconnectControl();
          if(id)recoverTarget=id;
        },3500);
      }
    }
    frames=frame=null;active=activeTitle='';setLease(null);reset(disconnected);updateCatalog();
    clearCanvas();fragments=undefined;stop.disabled=true;$('#hint').hidden=false;
  }
  function resetBinding(){
    view.remember();setLease(null);takeMove();
    annex?.reset();player.close();rtcLive=false;
    control=target=rendered=frame=attempt=null;requested=false;
    masked=bound=releasing=false;captureEpoch=0;stableSince=0;
    catalog.clear();clearCanvas();video.hidden=true;
    $('#hint').textContent='正在连接画面…';$('#hint').hidden=false;
    clearFocusNotice();badge();
  }
  function retireMedia(){
    clearTimeout(watch);clearTimeout(selectionTimer);clearInterval(framePing);
    selection=null;
    const previous=frames;frames=null;
    resetBinding();
    fragments=undefined;
    if(previous){previous.onerror=previous.onclose=null;previous.close()}
  }
  function scheduleMedia(){
    clearTimeout(reconnectTimer);
    if(!selected||restoring||protectedMedia||suspended||privateMode||document.hidden||page.hidden)return;
    const delay=Math.min(8000,500*2**Math.min(failures++,4));
    reconnectTimer=setTimeout(open,Math.max(500,Math.min(8000,delay*(.8+Math.random()*.4))));
  }
  function selectVersioned(id){
    const request={type:'selectTarget',windowId:id,request_id:crypto.randomUUID?.()??
      crypto.getRandomValues(new Uint32Array(4)).join('-'),media_epoch:++nextMediaEpoch};
    clearTimeout(selectionTimer);
    selection=request;
    fragments?.clear();
    setLease(null);takeMove();
    attempt=null;requested=false;
    clearFocusNotice();
    let tries=0;
    function retry(){
      if(selection!==request)return;
      if(++tries>4){note('仍在等待所选窗口，可以重新选择');return}
      command(request);
      selectionTimer=setTimeout(retry,Math.min(4000,500*2**(tries-1)));
    }
    retry();
  }
  function updateCatalog(){
    keyboardUI.targetDraft(selected,draftSession);
    catalog.update(choices,selected,selected===active?activeTitle:undefined);
    syncCapsules();
  }
  function commitSelection(binding){
    selection=null;clearTimeout(selectionTimer);
    if(!binding){
      retireMedia();selected=active=activeTitle='';
    }else{
      const sameCapture=binding.windowId===active&&binding.media_epoch===mediaEpoch&&binding.epoch===captureEpoch;
      if(!sameCapture){
        resetBinding();
        captureEpoch=binding.epoch;
      }else{
        attempt=control=rendered=null;requested=false;
        if(frameReady(frame))painted(frame);
      }
      active=selected=binding.windowId;
      activeTitle=binding.title??choices.find(w=>w.id===active)?.label??'';
      mediaEpoch=binding.media_epoch;
      if(viewportReport)command({type:'viewport',...mediaVersion(),viewport:viewportReport});
    }
    updateCatalog();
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
      if(attempt&&attempt.epoch!==meta.epoch)attempt=null;
      setLease(null);
      if(failures)note('画面已恢复');
      if(!versioned)page.classList.remove('choosing');
    }
    if(frame&&(frame.depth!==meta.depth||frame.viewId!==meta.viewId))keyboardUI.clear();
    frame=meta;drawnAt=performance.now();
    if(meta.frameBinding===frameBinding)bound=true;
    syncScreenLease();
    view.frame({...meta,viewId:meta.depth?meta.viewId:active,depth:meta.depth||0});
    view.control(permitted);
    if(!privateMode&&!suspended&&control?.state!=='TERMINATED'&&(!control||control.protection===meta.protection))
      catalog.snapshot(hdPicture?picture.base()||canvas:canvas,{...meta,contentRect:null});
    if(first)badge();
    if(meta.targetId||versioned){
      if(!lease)painted(meta);
      return;
    }
    claimControl();
  }
  let probingVideo=false,videoReady=false;
  function open(){
    if(closing||leaving||page.hidden||!selected||frames||restoring||protectedMedia||privateMode||suspended)return;
    if(versioned&&!videoReady){
      if(!probingVideo){
        probingVideo=true;
        Promise.race([videoCapability,new Promise(resolve=>setTimeout(resolve,200))]).then(()=>{
          videoReady=true;open();
        });
      }
      return;
    }
    if(active!==selected)activeTitle='';
    active=selected;stop.disabled=false;updateCatalog();$('#hint').textContent='正在连接画面…';
    if(versioned){
      clearTimeout(selectionTimer);selection=null;
      mediaEpoch=++nextMediaEpoch;
    }
    const selectedOffer=offer;
    viewportChanged(view.geometry());
    // A hidden or just-mounted stage can have a zero layout until the next paint.
    const initialViewport=viewportReport??{cssWidth:Math.max(1,innerWidth),cssHeight:Math.max(1,innerHeight),
      dpr:Math.round(Math.max(1,Math.min(8,devicePixelRatio||1))*100),zoom:100,orientation:innerWidth>innerHeight?'landscape':'portrait',preset:preset.value,revision:++viewportRevision};
    followId=Array.from(crypto.getRandomValues(new Uint8Array(16)),b=>b.toString(16).padStart(2,'0')).join('');
    const ws=frames=socket('frames',{...selectedOffer,paintOrder:relay||versioned?'control-v1':undefined,frameBinding,follow:'picker-v1',followId,pointer:'overlay-v1',cursor:relay?'cursor-v1':undefined,windowId:active,rtc:!versioned&&window.RTCPeerConnection?'rtc-v1':undefined,...mediaVersion(),
      ...(versioned?{mediaFragments:fragmentsProtocol,viewport:initialViewport}:{})});
    ws.binaryType='arraybuffer';
    const lost=()=>{
      if(ws!==frames)return;
      if(versioned){
        const switching=selection;
        retireMedia();
        if(switching){selection=switching;selected=switching.windowId}
        note('画面中断，正在重新连接…');
        scheduleMedia();
        return;
      }
      const id=active,count=failures+1,hadFrame=!!frame;
      const retry=id&&!document.hidden&&!page.hidden&&!privateMode&&!masked&&!suspended&&!target&&
        !leaving&&count<=2&&control?.state!=='TERMINATED';
      selected='';catalog.clear();leave();
      if(!retry){note(hadFrame?'画面连接已断开，请重新选择窗口':'未收到画面，请检查电脑端窗口和捕获权限');return}
      failures=count;
      note('画面中断，正在重新连接…');
      reconnectTimer=setTimeout(()=>{
        if(selected||active||document.hidden||page.hidden||suspended)return;
        recoverTarget=id;
        requestList();
      },count*450);
    };
    if(versioned){
      framePing=setInterval(()=>{
        if(ws===frames&&ws.readyState===1)ws.send(JSON.stringify({type:'framePing'}));
      },2000);
    }
    watch=setTimeout(lost,18000);
    ws.onerror=ws.onclose=lost;
    const valid=meta=>ws===frames&&accepts(meta)&&!masked&&!rtcLive&&control?.state!=='TERMINATED'&&
      !(meta.protection<control?.protection)&&(!meta.fragmented||assembler.current(meta.media_epoch,meta.epoch,meta.frameId));
    let orderedEpoch,lastPing=-Infinity;
    const ackFrame=(ack,video,meta)=>{
      if(ws!==frames)return;
      if(video==='jpeg'&&selectedOffer){
        qualityStatus.hidden=false;
        clearTimeout(qualityNoticeTimer);
        qualityNoticeTimer=setTimeout(()=>{qualityStatus.hidden=true},2600);
      }
      if(versioned){
        if(meta&&accepts(meta))command({type:'painted',windowId:active,epoch:meta.epoch,ack,video,...mediaVersion()});
        return;
      }
      if(orderedEpoch===undefined){ws.send(JSON.stringify({ack,video}));return}
      // The ordered control socket carries paint fences and inputs in
      // the exact order the browser observed them, even under jitter.
      command({type:'painted',windowId:active,epoch:orderedEpoch,ack,video});
      if(performance.now()-lastPing>1500){
        ws.send(JSON.stringify({type:'framePing'}));lastPing=performance.now();
      }
    };
    function paint(meta,image){
      if(versioned&&(!valid(meta)||meta.epoch!==captureEpoch||
         (frame?.epoch===meta.epoch&&frame.frameId>=meta.frameId)))return;
      if(!stableSince)stableSince=performance.now();
      if(failures&&performance.now()-stableSince>5000){failures=0;note('')}
      if(meta.fragmented){
        hdPicture=true;
        view.frame({...meta,viewId:active,depth:0});
        picture.viewport(view.geometry(),false);
        picture.draw(meta,image);
      }else{
        const [l,t,w,h]=meta.contentRect||[0,0,image.width,image.height];
        if(canvas.width!==w||canvas.height!==h){canvas.width=w;canvas.height=h}
        canvas.getContext('2d').drawImage(image,l,t,w,h,0,0,w,h);
      }
      present({...meta,size:meta.size||meta.encoded},false);
      clearTimeout(watch);
      if(!versioned)watch=setTimeout(lost,10000);
    }
    const decoder=annex=annexPlayer(ackFrame,valid,paint,selectedOffer);
    const assembler=fragments=frameFragments((media,epoch)=>ws===frames&&versioned&&!masked&&
      (selection?media===selection.media_epoch:media===mediaEpoch&&epoch>=captureEpoch));
    let latest;
    ws.onmessage=async e=>{
      if(ws!==frames)return;
      try{
        const record=assembler.push(e.data);
        if(!record)return;
        const {buffer,frameId,epoch,mediaEpoch:logicalEpoch}=record;
        const len=new DataView(buffer).getUint32(0);
        if(len<2||len>4096||len+4>buffer.byteLength)return;
        const meta=JSON.parse(new TextDecoder().decode(new Uint8Array(buffer,4,len)));
        if(frameId!==undefined){
          if(meta.frameId!==frameId||meta.epoch!==epoch||meta.media_epoch!==logicalEpoch)return;
          if(!Array.isArray(meta.size)||meta.size.length!==2||!meta.size.every(n=>Number.isInteger(n)&&n>=1&&n<=3840))return;
          const roi=meta.image?.roi;
          if(roi){
            if(meta.image.kind!=='png'||!Array.isArray(roi)||roi.length!==4||!roi.every(Number.isSafeInteger))return;
            const [x,y,w,h]=roi;
            if(x<0||y<0||w<1||h<1||x+w>meta.size[0]||y+h>meta.size[1])return;
          }
          meta.fragmented=true;
        }
        if(versioned){
          if(!Number.isSafeInteger(meta.epoch)||meta.epoch<1)return;
          // The new capture and its receipt can arrive on different carriers.
          if(selection&&meta.media_epoch===selection.media_epoch)
            commitSelection({...selection,epoch:meta.epoch});
          if(!valid(meta))return;
          if(meta.epoch>captureEpoch){
            resetBinding();captureEpoch=meta.epoch;
            annex=decoder;
          }
        }
        if(relay&&meta.paintOrder==='control-v1')orderedEpoch=meta.epoch;
        if(valid(meta))boundary(meta);
        if(meta.video){
          if(!selectedOffer){ackFrame(meta.frameId,'jpeg',meta);return}
          latest=meta;decoder.push(meta,new Uint8Array(buffer,4+len));return;
        }
        decoder.reset('idr');latest=meta;
        const kind=meta.image?.kind;
        if(kind==='repeat'){
          const shown=frame?.fragmented&&frame.frameId===meta.image.base&&frame.epoch===meta.epoch&&
            frame.media_epoch===meta.media_epoch&&meta.image.revision===viewportReport?.revision;
          if(shown)paint(meta,null);
          ackFrame(meta.frameId,shown?undefined:'idr',meta);
          return;
        }
        const isStill=kind==='png';
        const image=await createImageBitmap(new Blob([buffer.slice(4+len)],{type:isStill?'image/png':'image/jpeg'}));
        if(ws!==frames){image.close();return}
        if(!valid(meta)||(meta.fragmented&&latest!==meta)||
           (isStill&&meta.image.revision!==viewportReport?.revision)){
          image.close();ackFrame(meta.frameId,versioned||orderedEpoch!==undefined?'idr':undefined,meta);return;
        }
        try{paint(meta,image)}finally{image.close()}
        ackFrame(meta.frameId,undefined,meta);
      }catch{lost()}
    };
  }
  function select(id){
    if(!choices.some(w=>w.id===id))return;
    stopRecovery();
    close();
    if(id===active&&frames&&!selection)return;
    acquireTimeouts=0;recoveryView=viewOnly=false;selected=id;
    if(versioned){
      updateCatalog();
      if(frames)selectVersioned(id);
      else open();
      return;
    }
    if(active)leave(false,true);
    else updateCatalog();
    open();
  }
  refresh.onclick=requestList;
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
  const api={stopFiles:fileUI.stop,get mediaSessions(){return versioned},transport(ready){
    if(!versioned){if(!ready)leave(true);return}
    if(restoring===!ready)return;
    restoring=!ready;badge();
    if(!ready){stopRecovery();retireMedia();return}
    recoveryView=true;open();
  },bind(session){
    catalog.bind(session);fileUI.bind(session);
    draftSession=session.csrf;
    keyboardUI.targetDraft(selected,draftSession);
    caps=session.capabilities||{};capabilities();badge();
  },suspend(value){
    suspended=value;
    if(value){stopRecovery();view.cancel();}
    enableInput(!!lease&&!masked&&!screenLease?.paused);
    if(!value)claimControl();
  },refresh:requestList,listTimeout(){stopRecovery();finishList('读取超时，请刷新重试')},
  open(){requestList();open()},leave,message(m){
    if(m.type==='targetSelected'){
      if(!selection||m.request_id!==selection.request_id||m.media_epoch!==selection.media_epoch||m.windowId!==selection.windowId)return;
      if(m.error==='target_pending'){
        note('暂时未找到所选窗口，正在重试…');
        return;
      }
      if(!m.error){commitSelection(m);return}
      const binding=m.binding;
      const validBinding=typeof binding?.windowId==='string'&&binding.windowId&&
        Number.isSafeInteger(binding.media_epoch)&&binding.media_epoch>=mediaEpoch&&binding.media_epoch<m.media_epoch&&
        Number.isSafeInteger(binding.epoch)&&binding.epoch>=Math.max(1,captureEpoch);
      if(!validBinding){
        // A later selection must not short-circuit against an obsolete local target.
        commitSelection(null);
      }else{
        recoveryView=true;
        commitSelection(binding);
      }
      note(m.error==='target_gone'?'所选窗口已关闭，请选择其他窗口':'无法连接该窗口，请选择窗口');
      if(!page.classList.contains('choosing'))$('#pick').click();
      requestList();
      return;
    }
    if(versioned&&m.targetGone===mediaEpoch){
      const pending=selection?.windowId;
      retireMedia();selected=active=activeTitle='';
      if(pending){selected=pending;scheduleMedia();return}
      note('原窗口已关闭，请选择窗口');
      if(!page.classList.contains('choosing'))$('#pick').click();
      requestList();
      return;
    }
    if(versioned&&m.mediaProtected){
      protectedMedia=true;retireMedia();
      return;
    }
    if(versioned&&m.type==='pong'&&protectedMedia&&!privateMode){
      protectedMedia=false;open();
    }
    if(versioned&&m.media_epoch!==undefined&&(!accepts(m)||m.epoch!==captureEpoch))return;
    if(versioned&&m.type==='pong'&&m.inputPaused&&lease){
      setLease(null);attempt=control=null;recoveryView=true;
      if(m.inputPaused==='focus_lost'&&frame){
        attempt={epoch:frame.epoch,generation:frame.generation,frameId:frame.frameId,retry:false};
        setTakeover(true,'窗口在后台 · 仅观看');
      }
    }
    if(versioned&&['acquired','released','focus','rtc-v1'].includes(m.type)&&m.media_epoch===undefined)return;
    if(versioned&&['acquired','focus'].includes(m.type)&&
       (!requested||!attempt||m.claim_id!==attempt.claimId||!frameReady(frame)))return;
    if(versioned&&m.type==='released')releasing=false;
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
        if(versioned&&m.error==='stale_frame'){
          attempt.retry=true;recoveryView=true;
          return;
        }
        setTakeover(true,'窗口在后台 · 仅观看');
      }
      return;
    }
    if(m.targetId&&(!active||m.windowId!==active||!accepts(m)))return;
    if(target&&['ack','obscured'].includes(m.type)&&
        (m.targetId!==target.targetId||m.targetRev!==target.targetRev||!lease||m.leaseId!==lease||m.generation!==control?.generation))return;
    if(m.type==='rejected'&&m.requestGeneration<control?.generation)return;
    if(m.generation<control?.generation&&['ack','rejected','obscured','acquired'].includes(m.type))return;
    if(m.type==='rejected'&&m.error==='focus_lost'){
      if(target||!lease||m.leaseId!==lease||m.windowId!==active||
         m.epoch!==frame?.epoch||m.generation!==control?.generation||m.protection!==frame.protection)return;
      setLease(null);
      control={...m,confirm:false};
      attempt={epoch:m.epoch,generation:m.generation,frameId:frame.frameId,retry:false};
      setTakeover(true,'窗口在后台 · 仅观看');
      return;
    }
    if(['ack','rejected','obscured'].includes(m.type)&&receipts.has(m.seq)){
      const p=receipts.get(m.seq);
      if(p.input&&m.type==='ack'&&m.leaseId!==lease)return;
      if(m.type!=='ack'||p.token===m.gestureId)settle(m.seq,m.type==='ack');
    }
    if(m.type==='rejected'){
      if(m.error==='move_skipped'&&lease&&m.leaseId===lease&&m.windowId===active&&m.epoch===frame?.epoch)return;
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
      if(m.mediaSessions===true)versioned=true;
      if(!versioned&&active&&!m.windows.some(w=>w.id===active)){catalog.clear();leave()}
      choices=m.windows;
      if(m.stopped||!m.supported||['readonly','stopped','locked','busy','error'].includes(m.note))stopRecovery();
      if(recoverTarget){
        const id=recoverTarget;recoverTarget='';
        if(!selected&&!active&&!privateMode&&!document.hidden&&!suspended&&choices.some(w=>w.id===id&&w.control!==false)){
          recoveryView=true;selected=id;open();
        }else stopRecovery();
      }
      if(!versioned&&!choices.some(w=>w.id===selected))selected='';
      updateCatalog();
      finishList(!choices.length?(Object.hasOwn(reasons,m.note)?reasons[m.note]:reasons.empty):m.stopped?reasons.stopped:m.supported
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
