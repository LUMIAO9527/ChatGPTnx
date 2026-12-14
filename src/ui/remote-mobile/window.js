import {keyboard} from './keyboard.js?v=__NXV__';
const $=s=>document.querySelector(s);
function gestures(area,canvas,send){
  let fingers=new Map(),hold,expiry,multi,moved,start,zoom=1,x=0,y=0,scroll=0,tap=0;
  const draw=()=>{area.querySelector('canvas').style.transform='translate('+x+'px,'+y+'px) scale('+zoom+')'};
  function clear(){clearTimeout(hold);clearTimeout(expiry);fingers.clear();scroll=0}
  const points=()=>{
    const [a,b=a]=[...fingers.values()];
    return [(a.clientX+b.clientX)/2,(a.clientY+b.clientY)/2,Math.hypot(a.clientX-b.clientX,a.clientY-b.clientY)];
  };
  area.oncontextmenu=e=>e.preventDefault();
  area.onpointerdown=e=>{
    area.setPointerCapture(e.pointerId);
    fingers.set(e.pointerId,e);
    clearTimeout(hold);clearTimeout(expiry);expiry=setTimeout(clear,8000);
    if(fingers.size>1){multi=true;return}
    start=e;moved=multi=false;
    if(!canvas)hold=setTimeout(()=>{moved=true;send('tap','right')},550);
  };
  area.onpointermove=e=>{
    if(!fingers.has(e.pointerId))return;
    const [a,b,d]=points();fingers.set(e.pointerId,e);
    const [c,f,r]=points(),dx=c-a,dy=f-b;
    if(multi&&fingers.size<2)return;
    if(Math.hypot(e.clientX-start.clientX,e.clientY-start.clientY)>=6){moved=true;clearTimeout(hold)}
    if(canvas){
      const box=area.getBoundingClientRect();
      const z=d?Math.min(4,Math.max(1,zoom*r/d)):zoom;
      x=z===1?0:x+dx+(a-box.left-box.width/2-x)*(1-z/zoom);
      y=z===1?0:y+dy+(b-box.top-box.height/2-y)*(1-z/zoom);
      zoom=z;draw();
    }else if(multi){
      scroll+=dy;
      if(Math.abs(scroll)>20){send('wheel',Math.sign(scroll));scroll=0}
    }else if(moved)send('move',null,{dx:Math.round(dx*2),dy:Math.round(dy*2)});
  };
  area.onpointerup=e=>{
    if(!fingers.delete(e.pointerId))return;
    clearTimeout(hold);
    if(!multi&&!moved&&e.timeStamp-start.timeStamp<=220){
      if(!canvas)send('tap','left');
      else if(Date.now()-tap<320){zoom=1;x=y=0;draw()}
      tap=Date.now();
    }
    if(!fingers.size)clear();
  };
  area.onpointercancel=clear;
  addEventListener('blur',clear);
  return ()=>{clear();if(canvas){zoom=1;x=y=0;draw()}};
}

export function windows(socket,command,note){
  const page=$('#screen'),selector=$('#windows'),canvas=$('canvas'),stop=$('#control'),refresh=$('#refresh');
  let closing,leaving=false,frames,frame,lease,seq=0,choices=[],active='',ack,watch;
  // Why the list is empty has to be visible: the phone cannot inspect the PC.
  const reasons={console_only:'此电脑缺少窗口采集组件，仅支持控台',
    readonly:'这台手机没有控制权限，请在电脑上重新允许',
    locked:'电脑已锁屏，解锁后会自动恢复',
    busy:'电脑正在切换账号，稍后再试',
    stopped:'电脑已停止共享，请重新配对',
    empty:'电脑当前没有可控制的窗口',
    error:'读取窗口失败，点刷新重试',
    unknown:'正在读取电脑窗口…'};
  let listTimer;
  function listHint(text){
    $('#hint').textContent=text;
    if(!choices.length)selector.replaceChildren(new Option(text,''));
  }
  function finishList(text){
    clearTimeout(listTimer);
    refresh.removeAttribute('aria-busy');
    refresh.textContent='刷新';
    if(![reasons.empty,'请选择窗口',reasons.unknown].includes(text)){
      note(text);text='请选择窗口';
    }
    listHint(text);
  }
  function requestList(){
    if(page.hidden)return;
    clearTimeout(listTimer);
    refresh.setAttribute('aria-busy','true');
    refresh.textContent='读取中';
    listHint(reasons.unknown);
    listTimer=setTimeout(()=>finishList('读取超时，请刷新重试'),6000);
    command({type:'windows'});
  }
  // Keep pointer events below the relay rate even on 120 Hz phones.
  let movement,moveTimer;
  function flushMove(){
    clearTimeout(moveTimer);
    if(!movement)return;
    const args=movement;movement=null;
    transmit('move',null,args);
  }
  function send(type,value,extras={}){
    if(masked||!lease||!frame)return;
    if(type==='move'){
      if(!movement){
        movement={dx:0,dy:0};
        moveTimer=setTimeout(flushMove,25);
      }
      movement.dx+=extras.dx;movement.dy+=extras.dy;
      return;
    }
    flushMove();transmit(type,value,extras);
  }
  function transmit(type,value,extras){
    if(masked||!lease||!frame)return;
    const {follow,...args}=extras;
    if(type==='move'&&!args.dx&&!args.dy)return;
    if(value==='继续')ack={seq:seq+1,follow};
    command({type,value,...args,leaseId:lease,seq:++seq,generation:control?.generation,protection:frame.protection,windowId:active,epoch:frame.epoch,frameId:frame.frameId});
  }
  const keyboardUI=keyboard(send,()=>lease),clearPad=gestures($('#pad'),false,send),reset=gestures($('#stage'),true,send);
  function setLease(id){
    clearTimeout(moveTimer);movement=null;
    lease=id;seq=0;ack=null;
    for(const b of document.querySelectorAll('footer button'))b.disabled=!id;
    if(!id){keyboardUI.clear();clearPad()}
  }
  const capsule=$('#authority'),label=capsule.querySelector('span'),resume=capsule.querySelector('button');
  let control,countdown,masked=false;
  function authority(m){
    if(!active||m.windowId!==active||!m.state||m.revision<control?.revision)return;
    control=m;
    clearInterval(countdown);
    masked=m.masked;
    if(masked){
      clearTimeout(moveTimer);movement=null;ack=null;clearPad();keyboardUI.clear();
      clearTimeout(watch);
      canvas.hidden=true;
      canvas.getContext('2d').clearRect(0,0,canvas.width,canvas.height);
    }
    if(m.state!=='CONTROLLING')setLease(null);
    const local=m.state==='LOCAL_BUSY',ready=m.state==='LOCAL_READY';
    const manual=m.state==='VIEWING'&&(m.confirm||m.error);
    resume.hidden=masked||!(ready||manual);
    resume.disabled=false;
    capsule.hidden=!masked&&!local&&!ready&&!manual;
    label.textContent=masked?'画面已保护':manual?'仅查看':'电脑已空闲';
    if(local&&!masked){
      const until=performance.now()+m.remainingMs;
      const tick=()=>{
        const left=Math.max(0,until-performance.now());
        const text=m.reason==='source'?'输入来源未知':'电脑正在操作';
        label.textContent=text+(left?' · '+(Math.ceil(left/100)/10).toFixed(1)+' 秒':m.held?' · 等待松开':'');
      };
      tick();countdown=setInterval(tick,100);
    }
    resume.onclick=()=>{
      if(m!==control||!frame||m.epoch!==frame.epoch)return;
      resume.disabled=true;
      command({type:ready?'resume':'acquire',windowId:active,epoch:m.epoch,generation:m.generation});
    };
  }
  function leave(disconnected=false){
    control=null;masked=false;capsule.hidden=true;clearInterval(countdown);
    if(page.hidden&&!disconnected){
      selector.value='';
      command({type:'hideWindows'});
    }
    if(disconnected){closing?.close();closing=null;frames?.close();frames=null;leaving=false;choices=[];selector.replaceChildren()}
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
    frames=frame=null;active='';setLease(null);reset();
    canvas.hidden=true;stop.disabled=true;$('#hint').hidden=false;
  }
  function open(){
    if(closing||leaving||page.hidden||!selector.value||active)return;
    active=selector.value;stop.disabled=false;
    const ws=frames=socket('frames',{windowId:active});
    ws.binaryType='arraybuffer';
    const lost=()=>{
      if(ws!==frames)return;
      selector.value='';leave();note('画面中断或窗口被占用，请重新选择');
    };
    watch=setTimeout(lost,18000);
    ws.onerror=ws.onclose=lost;
    ws.onmessage=async e=>{
      try{
        const len=new DataView(e.data).getUint32(0);
        const meta=JSON.parse(new TextDecoder().decode(new Uint8Array(e.data,4,len)));
        const image=await createImageBitmap(new Blob([e.data.slice(4+len)],{type:'image/jpeg'}));
        if(ws!==frames){image.close();return}
        if(masked||meta.protection<control?.protection){
          image.close();ws.send(JSON.stringify({ack:meta.frameId}));return;
        }
        if(canvas.width!==image.width||canvas.height!==image.height){
          canvas.width=image.width;canvas.height=image.height;
        }
        const [width,height]=meta.size||meta.encoded;
        $('#stage').style.aspectRatio=width+' / '+height;
        canvas.getContext('2d').drawImage(image,0,0);image.close();
        canvas.hidden=false;$('#hint').hidden=true;
        if(frame&&frame.epoch!==meta.epoch){setLease(null);reset()}
        const first=!frame||frame.epoch!==meta.epoch;
        frame=meta;
        if(first&&!meta.confirm&&!control?.state?.startsWith('LOCAL_'))command({type:'acquire',windowId:active,epoch:meta.epoch});
        clearTimeout(watch);watch=setTimeout(lost,10000);
        ws.send(JSON.stringify({ack:meta.frameId}));
      }catch{lost()}
    };
  }
  selector.onchange=()=>{if(selector.value!==active){leave();open()}};
  refresh.onclick=requestList;
  stop.onclick=()=>{selector.value='';leave();listHint('请选择窗口')};
  setLease(null);
  return {open(){requestList();open()},leave,message(m){
    if(m.state&&m.windowId===active){
      if(m.type==='acquired'&&m.generation===control?.generation&&control.state==='CONTROLLING'
         &&m.epoch===frame?.epoch&&!lease)setLease(m.leaseId);
      if(m.revision<control?.revision)return;
      authority(m);
    }
    if(m.type==='list'){
      // The control handshake announces an unrequested list. It cannot
      // complete a refresh or replace a concrete result after a timeout.
      if(page.hidden||m.note==='unknown')return;
      if(!Array.isArray(m.windows))return finishList(reasons.error);
      const selected=selector.value;
      if(active&&!m.windows.some(w=>w.id===active)){selector.value='';leave()}
      if(JSON.stringify(choices)!==JSON.stringify(m.windows)||!m.windows.length){
        choices=m.windows;
        selector.replaceChildren(new Option(choices.length?'选择窗口':reasons[m.note]||'暂无可用窗口',''),
          ...choices.map(w=>new Option(w.label,w.id)));
        if(choices.some(w=>w.id===selected))selector.value=selected;
      }
      keyboardUI.option(m.autoEnter);
      finishList(!choices.length?(reasons[m.note]||reasons.empty):m.stopped?reasons.stopped:m.supported
        ?'请选择窗口'
        :reasons.console_only);
      if(!lease)setLease(null);
    }
    if(m.type==='released'&&m.left){leaving=false;closing?.close();open()}
    if(m.type==='acquired'&&active&&(!m.windowId||m.windowId===active)&&(!m.epoch||m.epoch===frame?.epoch))setLease(m.leaseId);
    if(m.type==='focus'&&active){selector.value='';leave();note('无法安全激活窗口，请重新选择')}
    if(!leaving&&(m.type==='revoked'||m.type==='busy')){selector.value='';leave();note('控制已停止，请检查前台、光标和本机操作')}
    if(m.type==='obscured')note('此处被其他窗口遮挡，请移动光标');
    if(m.type==='ack'&&ack?.seq===m.seq){
      if(ack.follow)send('key','Enter');
      else note('已输入「继续」，未提交。可点 Enter 提交');
      ack=null;
    }
  }};
}
