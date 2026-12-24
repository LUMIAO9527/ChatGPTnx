import {el,button} from './control.js?v=__NXV__';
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
  document.addEventListener('fullscreenchange',layers);
  new MutationObserver(()=>{layers();resize()}).observe(page,{attributeFilter:['class']});
  function resize(){
    const v=window.visualViewport;
    document.body.style.height=(v?.height||innerHeight)+'px';
    document.body.style.top=(v?.offsetTop||0)+'px';
    page.style.setProperty('--visible-height',document.body.style.height);
    page.style.setProperty('--offset',document.body.style.top);
    $('full').setAttribute('aria-label',fullscreen()?'退出全屏':'全屏');
    $('full').querySelector('span').textContent=fullscreen()?'退出全屏':'全屏';
  }
  window.visualViewport?.addEventListener('resize',resize);
  window.visualViewport?.addEventListener('scroll',resize);
  addEventListener('resize',resize);
  document.addEventListener('fullscreenchange',resize);
  resize();
}

const $=s=>document.querySelector(s);
export function directory(select,refresh){
  const list=$('#switchList'),rail=$('.filmstrip-rail'),hero=$('#resumeCard'),cache=new Map();
  let rows=[],current='',last,session,revision,readOnly;
  const isScreen=w=>w.kind?w.kind==='display':/^(整个桌面|屏幕)/.test(w.label);
  const name=w=>w.label.replace(/^整个桌面 · /,'').replace(/（主屏）$/,'');
  const key=id=>JSON.stringify([session?.hostName,session?.csrf,id,revision]);
  function expire(id){
    const record=cache.get(id);
    if(!record)return;
    clearTimeout(record.timer);
    for(const canvas of record.copies||[])canvas.width=0;
    record.image.width=0;
    cache.delete(id);
  }
  function cached(id){
    const record=cache.get(id);
    if(!record)return;
    if(performance.now()-record.time>=60000){expire(id);return}
    cache.delete(id);cache.set(id,record);
    return record;
  }
  function clear(){
    for(const id of cache.keys())expire(id);
    rail.replaceChildren();hero.querySelector('.preview')?.remove();last=null;
    if(!current)render();
  }
  $('#screen').addEventListener('clearpreview',clear);
  function snapshot(source,meta){
    if(!current||document.hidden||meta.depth>0)return;
    if(revision!==meta.protection){clear();revision=meta.protection}
    const id=key(current),now=performance.now();
    last=id;
    if(now-cache.get(id)?.time<400)return;
    const [l,t,w,h]=meta.contentRect||[0,0,source.videoWidth||source.width,source.videoHeight||source.height];
    const existing=cache.get(id);
    const scale=Math.min(1,560/Math.max(w,h)),image=existing?.image||document.createElement('canvas');
    image.width=Math.max(1,Math.round(w*scale));image.height=Math.max(1,Math.round(h*scale));
    try{image.getContext('2d').drawImage(source,l,t,w,h,0,0,image.width,image.height)}catch{return}
    clearTimeout(existing?.timer);cache.delete(id);
    cache.set(id,{image,time:now,timer:setTimeout(()=>{expire(id);render()},60000)});
    if(cache.size>8)expire(cache.keys().next().value);
    if(!existing&&!$('#filmstripTray').classList.contains('hidden'))film();
  }
  function enter(w){
    if(rows.includes(w)&&!document.hidden)select(w.id);
  }
  const mark=id=>$('#mark-'+id).content.firstElementChild.cloneNode(true);
  const base=w=>name(w).replace(/ · \d+$/,'');
  function identity(w){
    const title=base(w),icon=el('win-icon');
    icon.append(isScreen(w)?$('#screenIcon svg').cloneNode(true):mark('app'));
    if(!isScreen(w)&&typeof w.iconPng==='string'&&w.iconPng.length<=3200&&w.iconPng.startsWith('iVBORw0KGgo')){
      try{
        const bytes=Uint8Array.from(atob(w.iconPng),c=>c.charCodeAt(0));
        const header=new DataView(bytes.buffer);
        if(header.getUint32(16)===24&&header.getUint32(20)===24){
          createImageBitmap(new Blob([bytes],{type:'image/png'})).then(image=>{
            const canvas=document.createElement('canvas');
            canvas.width=canvas.height=24;
            canvas.getContext('2d').drawImage(image,0,0);
            image.close();icon.replaceChildren(canvas);
          }).catch(()=>{});
        }
      }catch{}
    }
    const duplicate=rows.filter(item=>base(item)===base(w)).length>1;
    return [icon,el('target-name',duplicate?name(w):title,'span')];
  }
  function target(w,cls){
    const b=button('target-item '+cls,'',()=>enter(w));
    b.dataset.target=w.id;
    return b;
  }
  function render(){
    // A list refresh can replace the visible copy before the cache expires.
    const previousImage=hero.querySelector('.preview canvas');
    if(previousImage)previousImage.width=0;
    list.replaceChildren();hero.replaceChildren();hero.hidden=true;
    const screens=rows.filter(isScreen),apps=rows.filter(w=>!isScreen(w));
    const previous=rows.find(w=>last===key(w.id));
    const focus=previous||apps[0]||screens.find(w=>w.primary)||screens[0];
    const desktop=screens.find(w=>w.primary)||screens[0];
    if(focus){
      hero.hidden=false;
      const record=cached(key(focus.id));
      if(record&&!current){
        const box=el('preview'),image=record.image.cloneNode();
        image.getContext('2d').drawImage(record.image,0,0);
        record.copies=[image];box.append(image);hero.append(box);
      }
      const info=el('hero-meta-row'),actions=el('hero-actions');
      info.append(...identity(focus));
      const main=target(focus,'cta-continue');
      main.append(el('target-name',isScreen(focus)?(readOnly?'观看整屏':'进入整屏'):readOnly?'进入观看':previous?'继续远控':'开始远控','span'),mark('arrow'));
      main.setAttribute('aria-label',main.textContent+' '+name(focus));
      actions.append(main);
      if(desktop&&desktop!==focus){
        const full=target(desktop,'cta-fullscreen');
        full.append($('#screenIcon svg').cloneNode(true),el('target-name','整屏','span'));
        full.setAttribute('aria-label','整屏 '+name(desktop));
        actions.append(full);
      }
      hero.append(info,actions);
    }
    for(const group of [apps,screens]){
      const others=group.filter(w=>w!==focus&&w!==desktop);
      if(!others.length)continue;
      const section=el('win-section'),card=el('glass-panel win-list');
      for(const w of others){
        const b=target(w,'win-row');
        b.append(...identity(w),mark('chevron'));card.append(b);
      }
      section.append(el('section-label',group===apps?'切换窗口':'其他屏幕'),card);list.append(section);
    }
    if(!$('#filmstripTray').classList.contains('hidden'))film();
  }
  function film(){
    const offset=rail.scrollLeft;
    rail.replaceChildren();
    for(const w of rows){
      const b=button('fs-card'+(w.id===current?' current':''),name(w),()=>enter(w));
      b.dataset.target=w.id;rail.append(b);
    }
    const reload=button('fs-refresh-card','刷新',()=>refresh.click());
    reload.prepend(refresh.querySelector('svg').cloneNode(true));rail.append(reload);
    rail.scrollLeft=offset;
  }
  return {clear,snapshot,film,bind(next){
    if(session?.csrf!==next.csrf||session?.hostName!==next.hostName)clear();
    session={hostName:next.hostName,csrf:next.csrf};readOnly=next.write===false;
  },update(items,selected,fallbackTitle=''){
    rows=items;current=selected;
    for(const id of cache.keys())if(!rows.some(w=>key(w.id)===id))expire(id);
    if(!rows.some(w=>key(w.id)===last))last=null;
    const label=rows.find(w=>w.id===selected)?.label||fallbackTitle;
    $('#cTargetName').textContent=label;
    $('#hubShell').classList.toggle('hidden',!!selected);
    $('#consoleShell').classList.toggle('hidden',!selected);
    render();
  }};
}
