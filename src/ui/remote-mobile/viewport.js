const $=s=>document.querySelector(s);
const clamp=(v,limit)=>Math.max(0,Math.min(limit,v));
export function viewport(send,discardMove){
  const area=$('#pad'),plane=$('#plane'),cursor=$('#pointer'),mode=$('#mode');
  let direct=false,controlled=false,zoom=1,x=0,y=0,hold,start,multi,moved,meta,px=.5,py=.5;
  const fingers=new Map(),track=$('#trackpad'),stage=$('#screen'),work=$('#work');
  let origin,fullMode,fullSession;
  let fitKey='',fitSize=null,fitW=0,fitH=0,fitGap=0,pendingFit=false;
  const isDirect=()=>fullMode??direct;
  function updateMode(){
    if(fingers.size)cancel();
    (mode.querySelector('span')||mode).textContent=isDirect()?'点按':'触控板';
    visibility();
  }
  function syncMode(){
    const full=stage.matches(':fullscreen,.immersive');
    if(full===(fullMode!==undefined))return;
    fullSession=full?{}:null;
    fullMode=full?true:undefined;
    updateMode();
    if(!full){measureFit();applyFit()}
  }
  document.addEventListener('fullscreenchange',syncMode);
  new MutationObserver(syncMode).observe(stage,{attributeFilter:['class']});
  function defaultPad(){direct=false;updateMode()}
  $('#control').addEventListener('click',defaultPad);
  $('#windows').addEventListener('change',defaultPad);
  function bounds(){
    const a=area.getBoundingClientRect(),[w,h]=meta?.size||[16,9];
    const k=Math.min(a.width/w,a.height/h);
    return {cx:a.left+a.width/2,cy:a.top+a.height/2,w:w*k,h:h*k};
  }
  function measureFit(){
    if(!work)return;
    const r=work.getBoundingClientRect();
    if(!r.width||!r.height)return;
    fitW=r.width;fitH=r.height;
    fitGap=parseFloat(getComputedStyle(work).rowGap)||0;
  }
  function setFit(value){
    if(value){
      if(work.dataset.fit!=='wide')work.dataset.fit='wide';
    }else if(work.dataset.fit)delete work.dataset.fit;
    const next=value?value.toFixed(2)+'px':'';
    if(work.style.getPropertyValue('--stage-h')!==next){
      if(next)work.style.setProperty('--stage-h',next);
      else work.style.removeProperty('--stage-h');
    }
  }
  function applyFit(){
    if(fingers.size||document.body.classList.contains('typing')){
      if(fingers.size)pendingFit=true;
      return;
    }
    if(stage.matches(':fullscreen,.immersive'))return;
    let value=0;
    if(fitSize&&fitW>0&&fitH>0){
      const [w,h]=fitSize,aspect=w/h;
      if(Number.isFinite(aspect)&&aspect>=1.2&&fitW<fitH&&fitH>=420){
        const fit=fitW*h/w;
        const maxStage=Math.min(fitH*.65,fitH-fitGap-84);
        if(maxStage>=fit){
          const minStage=Math.min(maxStage,Math.max(fit,fitH*.45));
          value=Math.min(maxStage,Math.max(minStage,fit*2));
        }
      }
    }
    setFit(value);
  }
  function flushFit(){
    if(pendingFit&&!fingers.size&&!document.body.classList.contains('typing')){
      pendingFit=false;measureFit();applyFit();
    }
  }
  function visibility(){
    // SVG does not reflect the HTML hidden property. Only replace an omitted OS cursor.
    cursor.toggleAttribute('hidden',!controlled||isDirect()||meta?.overlay!==true);
  }
  function draw(){
    const b=bounds();
    const maxX=b.w*(zoom-1)/2,maxY=b.h*(zoom-1)/2;
    x=clamp(x+maxX,2*maxX)-maxX;y=clamp(y+maxY,2*maxY)-maxY;
    Object.assign(plane.style,{width:b.w+'px',height:b.h+'px',
      transform:'translate(-50%,-50%) translate('+x+'px,'+y+'px) scale('+zoom+')'});
    if(meta){
      const [l,t,w,h]=meta.client||[0,0,...meta.size];
      cursor.style.left=((l+px*w)/meta.size[0]*100)+'%';
      cursor.style.top=((t+py*h)/meta.size[1]*100)+'%';
      cursor.style.transform='scale('+(1/zoom)+')';
    }
  }
  function point(e){
    if(!meta)return;
    const b=bounds(),[w,h]=meta.size,[l,t,cw,ch]=meta.client||[0,0,w,h];
    const u=((e.clientX-b.cx-x)/(zoom*b.w)+.5)*w;
    const v=((e.clientY-b.cy-y)/(zoom*b.h)+.5)*h;
    if(u<l||v<t||u>=l+cw||v>=t+ch)return;
    return {x:(u-l)/cw,y:(v-t)/ch};
  }
  function tap(button){
    const pos=isDirect()?point(start):{x:px,y:py};
    if(pos)send('tap',button,pos);
  }
  function pair(){
    const [a,b=a]=fingers.values();
    return [(a.clientX+b.clientX)/2,(a.clientY+b.clientY)/2,Math.hypot(a.clientX-b.clientX,a.clientY-b.clientY)];
  }
  function cancel(){
    fingers.clear();clearTimeout(hold);start=origin=null;
    const before=discardMove();
    if(before){[px,py]=before;draw()}
    flushFit();
  }
  const views=new Map();
  function remember(){
    if(!meta?.viewId)return;
    cancel();
    const b=bounds();
    views.set(meta.viewId,{zoom,direct,fullSession,fullMode,x:x/(b.w||1),y:y/(b.h||1),px,py,depth:meta.depth});
    meta=null;
  }
  function reset(){views.clear();fitKey='';fitSize=null;pendingFit=false;cancel();zoom=1;x=y=0;meta=null;px=py=.5;setFit(0);visibility();draw()}
  mode.onclick=()=>{
    if(fullSession)fullMode=!fullMode;else direct=!direct;
    updateMode();
  };
  function down(e){
    syncMode();
    const target=e.currentTarget;
    if(!meta||e.clientX<10||e.clientX>innerWidth-10)return;
    if(fingers.size&&(origin!==target||fingers.size>=2))return;
    origin=target;
    if(!fullSession&&direct!==(origin===area)){direct=origin===area;updateMode()}
    origin.setPointerCapture(e.pointerId);
    fingers.set(e.pointerId,e);clearTimeout(hold);
    if(fingers.size>1){multi=true;return}
    start=e;moved=multi=false;
    if(controlled)hold=setTimeout(()=>{moved=true;tap('right')},500);
  }
  function move(e){
    if(!fingers.has(e.pointerId))return;
    const [a,b,d]=pair(),old=fingers.get(e.pointerId);
    fingers.set(e.pointerId,e);
    const [c,f,r]=pair(),dx=c-a,dy=f-b;
    if(multi&&fingers.size<2)return;
    if(Math.hypot(e.clientX-start.clientX,e.clientY-start.clientY)>=5){moved=true;clearTimeout(hold)}
    const rect=origin.getBoundingClientRect();
    if(!rect.width||!rect.height)return cancel();
    if(multi||isDirect()&&moved){
      const box=bounds(),z=d?Math.max(1,Math.min(6,zoom*r/d)):zoom;
      // Map the independent pad's midpoint and pan to the fitted image.
      // Pinch distance stays in physical pixels on either surface.
      const sx=origin===track?box.w/rect.width:1,sy=origin===track?box.h/rect.height:1;
      x+=dx*sx+((a-rect.left-rect.width/2)*sx-x)*(1-z/zoom);
      y+=dy*sy+((b-rect.top-rect.height/2)*sy-y)*(1-z/zoom);
      zoom=z;draw();
    }else if(moved){
      const velocity=Math.hypot(dx,dy)/Math.max(4,e.timeStamp-old.timeStamp);
      const gain=(.55+1.55*velocity/(.65+velocity))/zoom;
      const [,,w,h]=meta.client||[0,0,...meta.size];
      const next={x:clamp(px+dx*gain/rect.width,1),
                  y:clamp(py+dy*gain/(origin===track?rect.height:rect.width*h/w),1)};
      if(!send('move',null,next,[px,py]))return;
      px=next.x;py=next.y;draw();
    }
  }
  function up(e){
    if(!fingers.delete(e.pointerId))return;
    clearTimeout(hold);
    if(!multi&&!moved&&e.timeStamp-start.timeStamp<350)tap('left');
    flushFit();
  }
  for(const target of [area,track]){
    target.oncontextmenu=e=>e.preventDefault();
    target.onpointerdown=down;
    target.onpointermove=move;
    target.onpointerup=up;
    // A normal up already removed this id before implicit capture loss.
    target.onpointercancel=target.onlostpointercapture=e=>{if(fingers.has(e.pointerId))cancel()};
  }
  addEventListener('blur',cancel);
  const resize=new ResizeObserver(()=>{if(fingers.size)cancel();draw()});
  resize.observe(area);
  resize.observe(track);
  const fitObserver=new ResizeObserver(entries=>{
    const r=entries[entries.length-1]?.contentRect;
    if(!r||!r.width||!r.height||(r.width===fitW&&r.height===fitH))return;
    fitW=r.width;fitH=r.height;
    fitGap=parseFloat(getComputedStyle(work).rowGap)||0;
    applyFit();
  });
  fitObserver.observe(work);
  new MutationObserver(()=>{
    if(!document.body.classList.contains('typing')){measureFit();applyFit()}
  }).observe(document.body,{attributeFilter:['class']});
  function correct(u,v){
    if(!controlled||fingers.size||meta?.overlay!==true)return;
    px=u;py=v;draw();
  }
  function control(value){
    // A gesture begun while viewing (including a local pinch) must never
    // become input when the lease or a fresh safe frame enables control.
    if(value!==controlled)cancel();
    controlled=value;
    visibility();
  }
  return {cancel,reset,remember,correct,control,frame(m){
    const nextFit=m.size[0]+'x'+m.size[1];
    if(nextFit!==fitKey){
      fitKey=nextFit;fitSize=[m.size[0],m.size[1]];
      measureFit();applyFit();
    }
    // Feeding the rounded rendered aspect back into layout can oscillate
    // by a fraction of a pixel and cancel every gesture on resize.
    const aspect=m.size[0]+'/'+m.size[1];
    if(stage.style.getPropertyValue('--source')!==aspect)stage.style.setProperty('--source',aspect);
    if(m.viewId&&m.viewId!==meta?.viewId){
      remember();
      const saved=views.get(m.viewId);
      for(const [id,v] of views)if(v.depth>=m.depth)views.delete(id);
      cancel();meta=m;
      const b=bounds();
      zoom=saved?.zoom??1;x=(saved?.x??0)*b.w;y=(saved?.y??0)*b.h;
      px=saved?.px??.5;py=saved?.py??.5;
      if(saved){
        direct=saved.direct;
        if(fullSession&&saved.fullSession===fullSession)fullMode=saved.fullMode;
        updateMode();
      }
    }
    meta=m;
    visibility();
    draw();
  }};
}

export function tools(){
  const stage=$('#screen'),bar=$('#bar'),grip=$('#grip'),full=$('#full'),keys=$('#keys');
  let idle,drag;
  function show(){
    clearTimeout(idle);bar.classList.remove('fold');
    idle=setTimeout(()=>{if(!drag&&!stage.classList.contains('keys'))bar.classList.add('fold')},3000);
  }
  grip.onpointerdown=e=>{
    grip.setPointerCapture(e.pointerId);
    drag=[e.clientX,e.clientY,bar.offsetLeft,bar.offsetTop];show();
  };
  grip.onpointermove=e=>{
    if(!drag)return;
    const [x,y,l,t]=drag;
    bar.style.left=(32+clamp(l+e.clientX-x-32,stage.clientWidth-bar.offsetWidth-64))+'px';
    bar.style.top=clamp(t+e.clientY-y,stage.clientHeight-bar.offsetHeight)+'px';
    bar.style.bottom='auto';
  };
  grip.onpointerup=grip.onpointercancel=()=>{drag=null;show()};
  bar.onpointerdown=show;
  keys.onclick=()=>{stage.classList.toggle('keys');show()};
  $('#pick').onclick=()=>{
    stage.classList.toggle('choosing');show();
  };
  full.onclick=async()=>{
    if(document.fullscreenElement){await document.exitFullscreen();return}
    if(stage.classList.contains('immersive')){stage.classList.remove('immersive');return}
    try{await stage.requestFullscreen();try{await screen.orientation.lock('landscape')}catch{}}
    catch{stage.classList.add('immersive')}
    show();
  };
  new ResizeObserver(()=>{bar.removeAttribute('style');show()}).observe(stage);
  return show;
}
