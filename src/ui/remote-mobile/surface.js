import {icon} from './icons.js?v=__NXV__';
import {el,button} from './control.js?v=__NXV__';

const visibility=new WeakMap(),feedback=new Map();
const reducedMotion=globalThis.matchMedia?.('(prefers-reduced-motion: reduce)');
reducedMotion?.addEventListener('change',()=>{
  if(reducedMotion.matches)for(const animation of feedback.values())animation.cancel();
});

export function presence(node,shown){
  if((visibility.get(node)?.shown??false)===shown)return;
  const state={shown};
  visibility.set(node,state);
  if(shown)node.hidden=false;
  node.classList.toggle('is-shown',shown);
  node.inert=!shown;
  if(shown)return;
  const transitions=node.getAnimations().filter(a=>['transform','opacity'].includes(a.transitionProperty));
  const hide=()=>{if(visibility.get(node)===state)node.hidden=true};
  if(!transitions.length)hide();
  else Promise.allSettled(transitions.map(animation=>animation.finished)).then(hide);
}

export function motion(node,frames,duration,ease='--ease-standard'){
  feedback.get(node)?.cancel();
  if(reducedMotion?.matches)return;
  const tokens=getComputedStyle(document.documentElement);
  const animation=node.animate(frames,{
    duration:parseFloat(tokens.getPropertyValue(duration)),
    easing:tokens.getPropertyValue(ease).trim(),
  });
  feedback.set(node,animation);
  const clear=()=>{if(feedback.get(node)===animation)feedback.delete(node)};
  animation.finished.then(clear,clear);
}

export function segmentedChoice(group,onChange){
  const options=[...group.querySelectorAll('[role="radio"]')];
  let selected=options.find(option=>option.getAttribute('aria-checked')==='true');
  function set(value){
    selected=options.find(option=>option.dataset.value===value);
    for(const option of options){
      option.setAttribute('aria-checked',String(option===selected));
      option.tabIndex=option===selected?0:-1;
    }
  }
  function choose(option){
    if(option===selected)return;
    set(option.dataset.value);
    onChange(option.dataset.value,option.textContent);
  }
  for(const option of options)option.onclick=()=>choose(option);
  group.addEventListener('keydown',event=>{
    const step={ArrowLeft:-1,ArrowUp:-1,ArrowRight:1,ArrowDown:1}[event.key];
    if(!step)return;
    event.preventDefault();
    const index=options.indexOf(event.target);
    const option=options[(index+step+options.length)%options.length];
    option.focus();
    choose(option);
  });
  return {get value(){return selected.dataset.value},set};
}

export function surface(){
  const $=id=>document.getElementById(id);
  const page=$('screen');
  const fullscreen=()=>document.fullscreenElement===page||page.classList.contains('immersive');
  // Mirror only the two in-page layers in history. A normal page has
  // no guard entry. Never traverse history that belongs to another page.
  let depth=0,cleanup,exiting=false;
  function layers(){
    cancelAnimationFrame(cleanup);
    if(!fullscreen())exiting=false;
    if(exiting)return;
    const next=fullscreen()?(page.classList.contains('choosing')?2:1):0;
    // A concurrent browser Back may already be traversing the history.
    // Retire only one owned entry, then reconcile at the next popstate.
    if(next<depth){
      cleanup=requestAnimationFrame(()=>{
        if(history.state?.nxLayer===depth)history.back();
      });
    }
    while(depth<next)history.pushState({nxLayer:++depth},'');
  }
  addEventListener('popstate',()=>{
    const next=history.state?.nxLayer||0;
    if(next>=depth)return;
    cancelAnimationFrame(cleanup);
    depth=next;
    if(page.classList.contains('choosing'))$('pick').click();
    if(!depth){
      page.classList.remove('immersive');
      if(document.fullscreenElement===page){
        // Until fullscreenchange the browser still reports :fullscreen.
        exiting=true;
        document.exitFullscreen().catch(()=>{exiting=false;layers()});
      }
    }
    layers();
  });
  let fullMode;
  function syncFullscreen(){
    layers();
    const next=fullscreen();
    if(fullMode===next)return;
    if(fullMode!==undefined)
      motion(next?$('bar'):document.querySelector('.c-top'),[{opacity:.65},{opacity:1}],'--dur-ui','--ease-spring');
    fullMode=next;
    const full=$('full');
    full.setAttribute('aria-label',next?'退出全屏':'全屏');
    full.replaceChildren(icon(next?'shrink':'full'));
  }
  document.addEventListener('fullscreenchange',syncFullscreen);
  new MutationObserver(syncFullscreen).observe(page,{attributeFilter:['class']});
  function resize(){
    const v=window.visualViewport;
    document.body.style.height=(v?.height||innerHeight)+'px';
    document.body.style.top=(v?.offsetTop||0)+'px';
    page.style.setProperty('--visible-height',document.body.style.height);
    page.style.setProperty('--offset',document.body.style.top);
  }
  window.visualViewport?.addEventListener('resize',resize);
  window.visualViewport?.addEventListener('scroll',resize);
  addEventListener('resize',resize);
  document.addEventListener('fullscreenchange',resize);
  resize();
  syncFullscreen();

  const split=$('split'),work=$('work'),picture=$('stage'),track=$('trackpad');
  let drag,scale=1;
  const clampScale=value=>Math.min(1,Math.max(.55,value));
  function setScale(value){
    scale=clampScale(value);
    work.style.setProperty('--frame-scale',scale);
    split.setAttribute('aria-valuenow',Math.round(scale*100));
  }
  split.setAttribute('aria-valuemin','55');
  split.onpointerdown=event=>{
    if(!event.isPrimary||event.button!==0)return;
    split.setPointerCapture(event.pointerId);
    drag={id:event.pointerId,y:event.clientY,height:picture.offsetHeight,padHeight:track.offsetHeight,value:scale};
    work.classList.add('split-dragging');
  };
  split.onpointermove=event=>{
    if(drag?.id!==event.pointerId)return;
    drag.value=clampScale(scale*(1+(event.clientY-drag.y)/Math.max(1,drag.height)));
    const preview=drag.value/scale;
    const offset=drag.height*(preview-1);
    // Keep video geometry and relay viewport stable until pointer release.
    work.style.setProperty('--split-preview-scale',preview);
    work.style.setProperty('--split-preview-offset',offset+'px');
    work.style.setProperty('--split-preview-pad-scale',Math.max(.01,1-offset/Math.max(1,drag.padHeight)));
  };
  split.onpointerup=split.onpointercancel=split.onlostpointercapture=event=>{
    if(drag?.id!==event.pointerId)return;
    if(event.type==='pointerup')setScale(drag.value);
    drag=null;
    work.classList.remove('split-dragging');
    work.style.removeProperty('--split-preview-scale');
    work.style.removeProperty('--split-preview-offset');
    work.style.removeProperty('--split-preview-pad-scale');
  };
  split.onkeydown=event=>{
    const value={ArrowUp:scale-.05,ArrowDown:scale+.05,Home:.55,End:1}[event.key];
    if(value===undefined)return;
    event.preventDefault();setScale(value);
  };
}


const $=s=>document.querySelector(s);
export function directory(select){
  const list=$('#choices'),search=$('#windowSearch'),main=$('#mainDisplay');
  const cache=new Map();
  let rows=[],current='',session,revision;
  const isScreen=w=>w.kind?w.kind==='display':/^(整个桌面|屏幕)/.test(w.label);
  const key=id=>JSON.stringify([session?.hostName,session?.csrf,id,revision]);
  function expire(id){
    const record=cache.get(id);
    if(!record)return;
    clearTimeout(record.timer);
    record.image.width=0;
    cache.delete(id);
  }
  function clear(){
    for(const id of cache.keys())expire(id);
  }
  $('#screen').addEventListener('clearpreview',clear);
  function snapshot(source,meta){
    if(!current||document.hidden||meta.depth>0)return;
    if(revision!==meta.protection){clear();revision=meta.protection}
    const id=key(current),now=performance.now(),previous=cache.get(id);
    if(now-previous?.time<400)return;
    const [l,t,w,h]=meta.contentRect||[0,0,source.videoWidth||source.width,source.videoHeight||source.height];
    const scale=Math.min(1,560/Math.max(w,h)),image=previous?.image||document.createElement('canvas');
    image.width=Math.max(1,Math.round(w*scale));image.height=Math.max(1,Math.round(h*scale));
    try{image.getContext('2d').drawImage(source,l,t,w,h,0,0,image.width,image.height)}catch{return}
    clearTimeout(previous?.timer);cache.delete(id);
    cache.set(id,{image,time:now,timer:setTimeout(()=>expire(id),60000)});
    if(cache.size>8)expire(cache.keys().next().value);
  }
  function enter(w){
    if(rows.includes(w)&&!document.hidden)select(w.id);
  }
  function identity(w){
    const badge=el('win-icon',isScreen(w)?'':Array.from(w.app||w.label)[0]);
    if(isScreen(w))badge.append(icon('desktop'));
    if(!isScreen(w)&&typeof w.iconPng==='string'&&w.iconPng.length<=3200&&w.iconPng.startsWith('iVBORw0KGgo')){
      try{
        const bytes=Uint8Array.from(atob(w.iconPng),c=>c.charCodeAt(0));
        const header=new DataView(bytes.buffer);
        if(header.getUint32(16)===24&&header.getUint32(20)===24){
          createImageBitmap(new Blob([bytes],{type:'image/png'})).then(image=>{
            const canvas=document.createElement('canvas');
            canvas.width=canvas.height=24;
            canvas.getContext('2d').drawImage(image,0,0);
            image.close();badge.replaceChildren(canvas);
          }).catch(()=>{});
        }
      }catch{}
    }
    return badge;
  }
  let primary;
  main.onclick=()=>{if(primary)enter(primary)};
  function film(){
    const offset=list.scrollTop,query=search.value.trim().toLocaleLowerCase();
    const groups=new Map();
    for(const row of rows){
      const screen=isScreen(row),name=screen?'其他屏幕':'应用窗口';
      if((row===primary&&!query)||!([row.label,row.title,row.app].filter(Boolean).join(' ').toLocaleLowerCase().includes(query)))continue;
      if(!groups.has(name))groups.set(name,[]);
      groups.get(name).push(row);
    }
    list.replaceChildren();
    for(const [label,items] of groups){
      const group=el('win-section'),card=el('card win-list');
      for(const w of items){
        const active=w.id===current,b=button('target-item fs-card win-row','',()=>enter(w));
        b.dataset.target=w.id;
        if(active)b.setAttribute('aria-current','true');
        const title=el('target-name',w.app||w.label,'span');
        if(w.app&&w.app!==w.label)title.append(el('window-title',w.title||w.label,'small'));
        b.append(identity(w),title);
        if(active)b.append(el('dot ok'));
        const preview=cache.get(key(w.id))?.image;
        if(preview){
          preview.className='window-preview';
          b.insertBefore(preview,active?b.lastChild:null);
        }
        card.append(b);
      }
      if(groups.size>1)group.append(el('section-label',label,'h3'));
      group.append(card);list.append(group);
    }
    if(!groups.size)list.append(el('empty-windows',query?'没有匹配的窗口':'暂无可选窗口'));
    list.scrollTop=offset;
  }
  search.oninput=film;
  $('#filmstripTray').addEventListener('sheetclose',()=>{search.value=''});
  main.disabled=true;
  return {clear,snapshot,film,bind(next){
    if(session?.csrf!==next.csrf||session?.hostName!==next.hostName)clear();
    session={hostName:next.hostName,csrf:next.csrf};
  },update(items,selected,fallbackTitle=''){
    rows=items;current=selected;
    for(const id of cache.keys())if(!rows.some(w=>key(w.id)===id))expire(id);
    const displays=rows.filter(isScreen);
    primary=displays.find(w=>w.primary)||displays[0];
    main.disabled=!primary;
    if(primary)main.dataset.target=primary.id;else delete main.dataset.target;
    const target=rows.find(w=>w.id===selected);
    $('#cTargetName').textContent=target?.app||target?.label||fallbackTitle||'选择窗口';
    film();
  }};
}

export function scanPairing(){
  const sheet=$('#pairSheet'),start=$('#startScan'),video=$('#scanPreview'),input=$('#pairLink'),message=$('#scanMessage');
  const canScan=window.BarcodeDetector&&navigator.mediaDevices?.getUserMedia;
  start.hidden=!canScan;
  let stream,sequence=0;
  function stop(){
    sequence++;
    stream?.getTracks().forEach(track=>track.stop());
    stream=null;video.srcObject=null;video.hidden=true;start.disabled=false;
    input.value='';message.hidden=true;
  }
  function report(text){
    message.textContent=text;message.hidden=false;
  }
  function open(value){
    let url;
    try{url=new URL(value.trim())}catch{return false}
    const fields=new URLSearchParams(url.hash.slice(1)),ticket=fields.get('pair'),key=fields.get('k');
    const token=/^[\w-]{43}$/;
    if(url.username||url.password||url.search||!token.test(ticket||'')||
      !(/^\/$/.test(url.pathname)&&['http:','https:'].includes(url.protocol)||
        url.protocol==='https:'&&/^\/h\/[\w-]{22}\/[\w-]{22}\/$/.test(url.pathname)&&token.test(key||'')))return false;
    stop();location.assign(url.href);return true;
  }
  $('#scanForm').onsubmit=event=>{
    event.preventDefault();
    if(!open(input.value))report('请使用电脑端生成的配对链接。');
  };
  start.onclick=async()=>{
    const attempt=++sequence;
    start.disabled=true;message.hidden=true;
    try{
      const detector=new BarcodeDetector({formats:['qr_code']});
      const camera=await navigator.mediaDevices.getUserMedia({video:{facingMode:{ideal:'environment'}},audio:false});
      if(attempt!==sequence){camera.getTracks().forEach(track=>track.stop());return}
      stream=camera;video.srcObject=camera;video.hidden=false;
      await video.play();
      const scan=async()=>{
        if(attempt!==sequence)return;
        try{
          const result=await detector.detect(video);
          if(attempt!==sequence)return;
          if(result.some(code=>open(code.rawValue)))return;
        }catch{
          if(attempt!==sequence)return;
          stop();report('相机扫码不可用。请使用系统相机，或粘贴配对链接。');return;
        }
        setTimeout(scan,180);
      };
      scan();
    }catch{
      if(attempt!==sequence)return;
      stop();report('相机不可用。请使用系统相机，或粘贴配对链接。');
    }
  };
  sheet.addEventListener('sheetclose',stop);
  addEventListener('pagehide',stop);
  document.addEventListener('visibilitychange',()=>{if(document.hidden)stop()});
}
