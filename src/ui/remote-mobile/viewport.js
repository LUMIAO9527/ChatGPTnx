import {icon} from './icons.js?v=__NXV__';
import {motion,presence} from './surface.js?v=__NXV__';
const $=s=>document.querySelector(s);
const clamp=(v,limit)=>Math.max(0,Math.min(limit,v));
export function viewport(send,discardMove,release,inputLease,changed,horizontalWheel){
  const area=$('#pad'),plane=$('#plane'),cursor=$('#pointer');
  const split=$('#split');
  let direct=false,controlled=false,zoom=1,x=0,y=0,hold,start,multi,moved,meta,px=.5,py=.5;
  const fingers=new Map(),track=$('#trackpad'),stage=$('#screen'),work=$('#work');
  let origin,fullMode,fullSession;
  const isDirect=()=>fullMode??direct;
  function updateMode(){
    if(fingers.size||anchor)cancel();
    work.classList.toggle('direct',isDirect());
    const touch=$('#touchMode'),directMode=isDirect();
    touch.setAttribute('aria-pressed',String(directMode));
    touch.setAttribute('aria-label',directMode?'切换为触控板':'切换为直触');
    touch.replaceChildren(icon(directMode?'touch':'trackpad'));
    visibility();
  }
  function syncMode(){
    const full=stage.matches(':fullscreen,.immersive');
    if(full===(fullMode!==undefined))return;
    fullSession=full?{}:null;
    fullMode=full?direct:undefined;
    updateMode();
  }
  document.addEventListener('fullscreenchange',syncMode);
  new MutationObserver(syncMode).observe(stage,{attributeFilter:['class']});
  function defaultPad(){direct=false;updateMode()}
  $('#control').addEventListener('click',defaultPad);

  function padRect(){
    const box=area.getBoundingClientRect();
    const scale=Number(work.style.getPropertyValue('--split-preview-scale'));
    if(!scale||scale===1)return box;
    // The split preview has a top-center origin. Report the committed area to the media path.
    const width=box.width/scale,height=box.height/scale;
    const left=box.left+(box.width-width)/2,top=box.top;
    return {width,height,left,top,right:left+width,bottom:top+height};
  }
  function bounds(a=padRect()){
    const [w,h]=meta?.size||[16,10];
    const k=Math.min(a.width/w,a.height/h);
    return {cx:a.left+a.width/2,cy:a.top+a.height/2,w:w*k,h:h*k};
  }
  function geometry(){
    const box=padRect(),b=bounds(box);
    const w=b.w*zoom,h=b.h*zoom;
    const left=b.cx+x-w/2,top=b.cy+y-h/2;
    const rect=[clamp((box.left-left)/w,1),clamp((box.top-top)/h,1),
      clamp((box.right-left)/w,1),clamp((box.bottom-top)/h,1)];
    const [l,t,r,d]=rect;
    const cssWidth=(r-l)*w,cssHeight=(d-t)*h;
    if(!(cssWidth>=1&&cssHeight>=1))return;
    const dpr=Math.max(.25,Math.min(8,window.devicePixelRatio||1));
    const physical=[cssWidth,cssHeight].map(n=>Math.max(1,Math.min(3072,Math.round(n*dpr))));
    return {rect,physical,cssWidth:Math.round(cssWidth),cssHeight:Math.round(cssHeight),
      dpr:Math.round(dpr*100),zoom:zoom>1.05?Math.max(106,Math.round(zoom*100)):100,
      orientation:innerWidth>innerHeight?'landscape':'portrait',
      roi:zoom>1.05?rect.map(n=>Math.round(n*10000)):undefined};
  }
  function zoomHome(){zoom=1;x=y=0;draw()}
  $('#zoomPill').onclick=zoomHome;
  const marker=document.createElement('span');
  marker.style.cssText='position:absolute;pointer-events:none;width:16px;height:16px;border-radius:50%;border:2px solid white;box-shadow:0 0 0 1px #0009,inset 0 0 0 1px #0009';
  marker.hidden=true;cursor.after(marker);
  let fade;
  function visibility(){
    if(!controlled||isDirect()||meta?.overlay)marker.hidden=true;
    // SVG does not reflect the HTML hidden property. Only replace an omitted OS cursor.
    cursor.toggleAttribute('hidden',!controlled||isDirect()||meta?.overlay!==true);
  }
  function draw(){
    $('#zoomPill').classList.toggle('hidden',zoom<=1.05);
    $('#zoomPill span').textContent=zoom.toFixed(1)+'× · 复原';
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
      marker.style.left=cursor.style.left;marker.style.top=cursor.style.top;
      marker.style.transform='translate(-50%,-50%) '+cursor.style.transform;
    }
    if(changed)changed(geometry());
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
    const pos=isDirect()&&origin===area?point(start):{x:px,y:py};
    if(!pos||!send('tap',button,pos)||origin!==track)return;
    const rect=track.getBoundingClientRect(),ripple=$('#padRipple');
    const center='translate3d('+(start.clientX-rect.left)+'px,'+(start.clientY-rect.top)+'px,0)';
    motion(ripple,[{transform:center+' scale(.45)',opacity:.15},{transform:center+' scale(1.2)',opacity:0}],'--dur-ripple');
  }
  function pair(){
    const [a,b=a]=fingers.values();
    return [(a.clientX+b.clientX)/2,(a.clientY+b.clientY)/2,Math.hypot(a.clientX-b.clientX,a.clientY-b.clientY)];
  }
  let two;
  let auxiliary;
  function cancel(){
    marker.hidden=true;
    auxiliary=null;
    two=null;
    const previous=anchor;
    anchor=null;
    clearTimeout(previous?.timeout);
    if(previous?.gestureId)release(previous.gestureId);
    visual();
    fingers.clear();clearTimeout(hold);start=origin=null;
    const before=discardMove();
    if(before){[px,py]=before;draw()}
  }
  const views=new Map();
  function remember(){
    if(!meta?.viewId)return;
    cancel();
    const b=bounds();
    if(views.size>=32)views.delete(views.keys().next().value);
    views.set(meta.viewId,{zoom,direct,fullSession,fullMode,x:x/(b.w||1),y:y/(b.h||1),px,py,depth:meta.depth});
    meta=null;
  }
  function reset(clear=true){
    if(clear)views.clear();
    cancel();zoom=1;x=y=0;meta=null;px=py=.5;direct=false;fullMode=undefined;fullSession=null;
    work.style.removeProperty('--frame-aspect');
    updateMode();draw();
  }
  function setMode(value){
    cancel();
    if(fullSession)fullMode=value;else direct=value;
    updateMode();
  }

  $('#touchMode').onclick=()=>setMode(!isDirect());
  $('#assistPad').onclick=event=>{
    cancel();
    const enabled=track.classList.toggle('assist-on'),button=event.currentTarget;
    button.setAttribute('aria-checked',String(enabled));
    button.querySelector('span').textContent=enabled?'已开启':'未开启';
  };
  let anchor,slow=false;
  $('#slowBtn').onclick=()=>{slow=!slow;$('#slowBtn').classList.toggle('active',slow)};
  const actions=[['double_click'],['tap','right'],['middle_click'],['xbutton','back']];
  document.querySelectorAll('.aux-btn:not(#slowBtn)').forEach((b,i)=>{
    // A native button click can outlive the lease that saw pointerdown.
    // cancel() retires the press on lease, target or protection changes.
    b.onpointerdown=e=>{
      const lease=controlled&&!anchor&&!b.disabled&&inputLease();
      const overlap=auxiliary&&!auxiliary.up;
      auxiliary=lease&&!overlap&&e.isPrimary&&e.button===0?{button:b,id:e.pointerId,lease}:null;
    };
    b.onpointerup=e=>{
      if(auxiliary?.button===b&&auxiliary.id===e.pointerId)auxiliary.up=true;
    };
    b.onblur=()=>{if(auxiliary?.button===b)auxiliary=null};
    b.onpointercancel=e=>{if(auxiliary?.id===e.pointerId)auxiliary=null};
    b.onlostpointercapture=e=>{
      // Touch implicitly releases capture between pointerup and click.
      if(auxiliary?.id===e.pointerId&&!auxiliary.up)auxiliary=null;
    };
    b.onclick=e=>{
      if(anchor||!controlled||b.disabled)return;
      const keyboard=e.isTrusted&&e.detail===0&&!e.pointerType;
      if(!keyboard){
        const press=auxiliary;
        if(!press?.up||press.button!==b||press.lease!==inputLease())return;
        // Older engines expose native click as MouseEvent without an id.
        if(e.pointerId==null ? !e.isTrusted : e.pointerId!==press.id)return;
        auxiliary=null;
      }
      send(actions[i][0],actions[i][1],{x:px,y:py});
    };
  });
  // A mouse released outside its button does not deliver pointerup there.
  const releaseAuxiliary=e=>{
    if(auxiliary?.id!==e.pointerId)return;
    if(e.type==='pointercancel'||!auxiliary.button.contains(e.target))auxiliary=null;
  };
  document.addEventListener('pointerup',releaseAuxiliary,true);
  document.addEventListener('pointercancel',releaseAuxiliary,true);
  function visual(){
    const drag=anchor?.kind==='drag',scroll=anchor?.kind==='scroll';
    track.classList.toggle('drag-on',drag);
    track.classList.toggle('scroll-on',scroll);
  }
  // A third contact aborts the gesture before it reaches a toolbar or pad.
  document.addEventListener('pointerdown',e=>{
    if(anchor&&fingers.size&&e.pointerId!==anchor.id&&!fingers.has(e.pointerId)){
      e.stopPropagation();e.preventDefault();cancel();
    }
  },true);
  for(const kind of ['drag','scroll']){
    const b=$(kind==='drag'?'#anchorDrag':'#anchorScroll');
    b.oncontextmenu=e=>e.preventDefault();
    b.onpointerdown=e=>{
      e.stopPropagation();
      // A second contact landing on an edge must not turn the first into a tap.
      if(fingers.size||anchor)return cancel();
      if(!meta||!controlled||e.clientX<10||e.clientX>innerWidth-10)return;
      b.setPointerCapture(e.pointerId);
      anchor={kind,id:e.pointerId,line:e.clientY,rest:0,dir:0};
      b.style.setProperty('--touch-y',e.clientY-track.getBoundingClientRect().top+'px');
      if(kind==='drag')dragTo(null);
      visual();
    };
    b.onpointermove=e=>{
      if(kind!=='scroll'||anchor?.id!==e.pointerId||fingers.size)return;
      b.style.setProperty('--touch-y',e.clientY-track.getBoundingClientRect().top+'px');
      if(Math.abs(e.clientY-anchor.line)>=5)anchor.sliding=true;
      if(anchor.sliding)wheel(anchor,e.clientY);
    };
    b.onpointerup=b.onpointercancel=b.onlostpointercapture=e=>{if(anchor?.id===e.pointerId)cancel()};
  }
  let lastTick=-Infinity;
  function wheel(state,y,axis){
    const ticks=Math.max(-4,Math.min(4,Math.trunc((y-state.line)/22)));
    const now=performance.now();
    if(!controlled||!ticks||now-lastTick<32)return;
    if(send('wheel',ticks,{x:px,y:py,...(axis?{axis}:{})})){
      lastTick=now;
      state.line=Math.abs(ticks)===4?y:state.line+ticks*22;
    }
  }
  function rotate(e){
    const x=e.clientX-start.clientX,y=e.clientY-start.clientY,a=anchor;
    if(Math.abs(x)>14)a.circular=true;
    if(!a.circular){
      const ticks=Math.trunc((a.secondY-e.clientY)/24);
      if(ticks&&performance.now()-lastTick>=80&&send('wheel',Math.sign(ticks),{x:px,y:py})){
        lastTick=performance.now();a.secondY=e.clientY;
      }
      return;
    }
    if(Math.hypot(x,y)<18){a.angle=null;a.rest=0;return}
    const angle=Math.atan2(y,x),delta=angle-(a.angle??angle);
    a.angle=angle;

    const diff=Math.atan2(Math.sin(delta),Math.cos(delta)),dir=Math.sign(diff);
    if(!dir)return;
    if(a.dir&&dir!==a.dir){
      a.rest=0;
      if(Math.abs(diff)<.045)return;
    }
    a.dir=dir;a.rest+=diff;
    const now=performance.now();
    if(Math.abs(a.rest)+1e-6<Math.PI/4)return;
    a.rest-=dir*Math.PI/4;
    if(now-lastTick<1000/12){a.rest=0;return}
    if(!send('wheel',-dir,{x:px,y:py}))return;
    lastTick=now;

  }
  function dragTo(next){
    const a=anchor;
    a.next=next;
    function commit(){
      clearTimeout(a.timeout);a.timeout=setTimeout(cancel,8200);
      if(a.next&&send('move',null,{...a.next,gestureId:a.gestureId},[px,py])){
        px=a.next.x;py=a.next.y;draw();
      }
    }
    if(a.ready)return commit();
    if(a.gestureId)return;
    a.gestureId=crypto.getRandomValues(new Uint32Array(4)).join('-');
    if(!send('mouse_down',null,{button:'left',gestureId:a.gestureId,...(a.direct?point(start):{x:px,y:py}),
      receipt(ok){
        if(anchor!==a)return;
        if(!ok)return cancel();
        a.ready=true;visual();commit();
      }}))cancel();
  }
  function down(e){
    syncMode();
    const target=e.currentTarget;
    if(!meta||e.clientX<10||e.clientX>innerWidth-10)return;
    if(fingers.size&&(origin!==target||fingers.size>=2))return;
    if(anchor&&(target!==track||fingers.size||anchor.sliding))return;
    if(anchor){anchor.angle=null;anchor.rest=0;anchor.secondY=e.clientY;anchor.circular=false}

    origin=target;
    origin.setPointerCapture(e.pointerId);
    fingers.set(e.pointerId,e);clearTimeout(hold);
    if(fingers.size>1){
      multi=true;
      if(origin===track){
        const [cx,cy,gap]=pair();
        two={cx,cy,gap,initial:[...fingers.values()],time:start.timeStamp,tap:true};
      }
      return;
    }
    start=e;moved=multi=false;
    if(controlled&&!anchor)hold=setTimeout(()=>{moved=true;tap('right')},500);
  }
  function move(e){
    if(!fingers.has(e.pointerId))return;
    const [a,b,d]=pair(),old=!multi&&!moved?start:fingers.get(e.pointerId);
    fingers.set(e.pointerId,e);
    const [c,f,r]=pair(),dx=c-(!multi&&!moved?start.clientX:a),dy=f-(!multi&&!moved?start.clientY:b);
    if(two?.tap){
      const finger=two.initial.find(t=>t.pointerId===e.pointerId);
      if(Math.hypot(e.clientX-finger.clientX,e.clientY-finger.clientY)>=5)two.tap=false;
    }
    if(multi&&fingers.size<2)return;
    if(Math.hypot(e.clientX-start.clientX,e.clientY-start.clientY)>=5){moved=true;clearTimeout(hold)}
    const rect=origin.getBoundingClientRect();
    if(!rect.width||!rect.height)return cancel();
    if(anchor?.kind==='scroll')return rotate(e);
    if(multi&&origin===track&&two){
      if(!two.kind){
        const horizontal=Math.abs(c-two.cx)>Math.abs(f-two.cy);
        const axis=horizontal?'clientX':'clientY';
        const [first,second]=two.initial.map(t=>fingers.get(t.pointerId)[axis]-t[axis]);
        if(Math.max(Math.abs(c-two.cx),Math.abs(f-two.cy),Math.abs(r-two.gap))<5)return;
        two.tap=false;
        if(Math.min(Math.abs(first),Math.abs(second))<2)return;
        two.kind=first*second<0?'pinch':horizontal?'horizontal':'vertical';
        two.line=horizontal?two.cx:two.cy;
      }
      if(two.kind==='vertical')return wheel(two,f);
      if(two.kind==='horizontal'){
        if(horizontalWheel())wheel(two,c,'horizontal');
        return;
      }
    }
    if(!multi&&origin===area&&isDirect()&&moved&&controlled&&!$('#anchorDrag').hidden&&point(start)){
      anchor??={direct:true,id:e.pointerId};
      const next=point(e);
      if(next)dragTo(next);
      return;
    }
    if(multi||origin===area&&isDirect()&&moved){
      const box=bounds(),z=d?Math.max(1,Math.min(6,zoom*r/d)):zoom;
      // Map the independent pad's midpoint and pan to the fitted image.
      // Pinch distance stays in physical pixels on either surface.
      const sx=origin===track?box.w/rect.width:1,sy=origin===track?box.h/rect.height:1;
      x+=dx*sx+((a-rect.left-rect.width/2)*sx-x)*(1-z/zoom);
      y+=dy*sy+((b-rect.top-rect.height/2)*sy-y)*(1-z/zoom);
      zoom=z;draw();
    }else if(moved){
      const velocity=Math.hypot(dx,dy)/Math.max(4,e.timeStamp-old.timeStamp);
      const gain=(slow?.32:1)*(.55+1.55*velocity/(.65+velocity))/zoom;
      const [,,w,h]=meta.client||[0,0,...meta.size];
      const next={x:clamp((anchor?.next?.x??px)+dx*gain/rect.width,1),
                  y:clamp((anchor?.next?.y??py)+dy*gain/(rect.width*h/w),1)};
      if(anchor)return dragTo(next);
      if(!send('move',null,next,[px,py]))return;
      px=next.x;py=next.y;draw();
      if(!meta.overlay){
        marker.hidden=false;clearTimeout(fade);
        fade=setTimeout(()=>{marker.hidden=true},240);
      }
    }
  }
  function up(e){
    if(!fingers.delete(e.pointerId))return;
    clearTimeout(hold);
    if(two){
      if(!fingers.size&&two.tap&&!moved&&e.timeStamp-two.time<350&&controlled&&!anchor)tap('right');
      if(!fingers.size)two=null;
    }
    if(anchor?.direct)return cancel();
    if(anchor)return;
    if(!multi&&!moved&&e.timeStamp-start.timeStamp<350)tap('left');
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
  split.addEventListener('pointerdown',e=>{if(e.isPrimary&&e.button===0)cancel()});
  function resizeView(){
    if((fingers.size||anchor)&&!$('#kbdSheet').getAnimations?.().length)cancel();
    draw();
  }
  if(typeof ResizeObserver==='function'){
    const resize=new ResizeObserver(resizeView);
    resize.observe(area);
    resize.observe(track);
  }
  addEventListener('resize',resizeView);
  function correct(u,v){
    if(!controlled||anchor||fingers.size||meta?.overlay!==true)return;
    px=u;py=v;draw();
  }
  function control(value){
    // A gesture begun while viewing (including a local pinch) must never
    // become input when the lease or a fresh safe frame enables control.
    if(value!==controlled)cancel();
    controlled=value;
    visibility();
  }
  return {cancel,reset,remember,correct,control,geometry,frame(m){
    const [width,height]=m.size;
    const ratio=String(width/height);
    if(work.style.getPropertyValue('--frame-aspect')!==ratio)
      work.style.setProperty('--frame-aspect',ratio);
    if(m.viewId&&m.viewId!==meta?.viewId){
      remember();
      const saved=views.get(m.viewId);
      for(const [id,v] of views)if(v.depth>=m.depth&&v.depth>0)views.delete(id);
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

export function tools(cancel,film,keyboard){
  const page=$('#screen'),backdrop=$('.sheet-backdrop'),deck=$('#work'),header=$('.c-top');
  let dialog,opener,workspaceOpener,drag,suppressClick;
  function close(restore=false,replacing=false){
    cancel();keyboard.cancelVoice();
    if(dialog){
      endDrag();
      presence(dialog,false);
      dialog.dispatchEvent(new Event('sheetclose'));
      opener?.setAttribute('aria-expanded','false');
      dialog=null;
      if(!replacing){
        presence(backdrop,false);
        header.inert=deck.inert=false;
      }
      if(restore===true)workspaceOpener?.focus({preventScroll:true});
      opener=null;
      workspaceOpener=null;
    }
    page.classList.remove('choosing');
    keyboard.toggle(false);
    for(const b of document.querySelectorAll('.confirm-bar'))b.hidden=true;
  }
  function open(id,from){
    if(dialog?.id===id){close(true);return}
    const root=workspaceOpener||from;
    close(false,true);
    dialog=$('#'+id);opener=from;workspaceOpener=root;
    presence(backdrop,true);
    presence(dialog,true);
    opener?.setAttribute('aria-expanded','true');
    header.inert=deck.inert=true;
    if(id==='filmstripTray'){page.classList.add('choosing');film()}
    dialog.dispatchEvent(new Event('sheetopen'));
    dialog.querySelector('[data-close]').focus({preventScroll:true});
  }
  $('#pick').onclick=()=>open('filmstripTray',$('#pick'));
  backdrop.onclick=()=>close(true);
  page.addEventListener('click',e=>{
    const source=e.target.closest('[data-open]');
    if(source)open(source.dataset.open,source);
    const back=e.target.closest('[data-back]');
    if(back)open(back.dataset.back,workspaceOpener);
    const dismiss=e.target.closest('[data-close]');
    if(dismiss&&!(e.detail&&dismiss===suppressClick))close(true);
  });
  page.addEventListener('keydown',e=>{
    if(!dialog)return;
    if(e.key==='Escape'){e.preventDefault();close(true)}
    if(e.key!=='Tab')return;
    const stops=[...dialog.querySelectorAll('button, input, a[href]')]
      .filter(el=>!el.disabled&&el.tabIndex>=0&&el.getClientRects().length);
    if(!stops.length)return;
    const edge=e.shiftKey?stops[0]:stops.at(-1);
    if(document.activeElement===edge){
      e.preventDefault();(e.shiftKey?stops.at(-1):stops[0]).focus();
    }
  });
  function endDrag(){
    if(!drag)return;
    drag.sheet.removeAttribute('data-dragging');
    drag.sheet.style.removeProperty('--sheet-drag');
    drag=null;
  }
  for(const handle of page.querySelectorAll('.sh-handle')){
    handle.onpointerdown=e=>{
      if(!dialog?.contains(handle)||!e.isPrimary||e.button!==0)return;
      suppressClick=null;
      const offset=new DOMMatrixReadOnly(getComputedStyle(dialog).transform).m42;
      drag={id:e.pointerId,y:e.clientY,offset,sheet:dialog};
      dialog.style.setProperty('--sheet-drag',offset+'px');
      dialog.setAttribute('data-dragging','');
      handle.setPointerCapture(e.pointerId);
    };
    handle.onpointermove=e=>{
      if(drag?.id!==e.pointerId)return;
      const delta=e.clientY-drag.y;
      if(Math.abs(delta)>6)suppressClick=handle;
      drag.sheet.style.setProperty('--sheet-drag',Math.max(0,drag.offset+delta)+'px');
    };
    handle.onpointerup=e=>{
      if(drag?.id!==e.pointerId)return;
      if(e.clientY-drag.y>42){suppressClick=handle;close(true)}
      else endDrag();
    };
    handle.onpointercancel=handle.onlostpointercapture=e=>{if(drag?.id===e.pointerId)endDrag()};
  }
  $('#keyboard').onclick=()=>{
    const show=$('#kbdSheet').inert;
    close();
    if(show)keyboard.toggle(true);
  };
  $('#voice').onclick=()=>{
    if(keyboard.listening())return keyboard.stopVoice();
    keyboard.dictate();
  };
  $('#zoomPill').addEventListener('click',()=>close(true));
  $('#full').onclick=async()=>{
    close(true);
    if(document.fullscreenElement){await document.exitFullscreen();return}
    if(page.classList.contains('immersive')){page.classList.remove('immersive');return}
    try{await page.requestFullscreen()}
    catch{page.classList.add('immersive')}
  };
  return {close};
}
