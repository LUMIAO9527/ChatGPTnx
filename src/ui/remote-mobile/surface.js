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
  const list=$('#choices'),rail=$('.filmstrip-rail'),hero=$('#resumeCard'),cache=new Map();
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
    rail.replaceChildren();hero.replaceChildren();hero.hidden=true;last=null;
    list.querySelectorAll('canvas').forEach(c=>c.remove());
  }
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
  function render(){
    list.replaceChildren();hero.replaceChildren();hero.hidden=true;
    const screens=rows.filter(isScreen),apps=rows.filter(w=>!isScreen(w));
    const previous=rows.find(w=>last===key(w.id)),focus=previous||apps[0]||screens[0];
    function preview(w){
      const box=el('preview art'+(rows.indexOf(w)%4)),record=cached(key(w.id));
      if(record){
        const image=record.image.cloneNode();
        image.getContext('2d').drawImage(record.image,0,0);
        record.copies=(record.copies||[]).filter(c=>c.isConnected);
        record.copies.push(image);box.append(image);
      }else{
        const mock=el('mock');
        mock.append(el('traffic'),el('mock-title',name(w)));
        for(const width of [71,56,76,42,65,48]){
          const line=el('stroke');line.style.width=width+'%';mock.append(line);
        }
        box.append(mock);
      }
      return box;
    }
    if(focus&&!current){
      hero.hidden=false;
      const info=el('hero-info'),title=el('');
      title.append(el('target-name',name(focus)),el('target-sub',previous?'最近操控':'可用窗口'));
      info.append(title,button('btn-brand',readOnly?'进入观看 →':'进入操控 →',()=>enter(focus)));
      hero.append(preview(focus),info);
    }
    for(const group of [apps,screens]){
      if(!group.length)continue;
      const section=el(''),head=el('sec-head'),card=el('tiles');
      head.append(el('sec-title',group===screens?'整个屏幕':'活跃窗口'),el('target-sub',group.length+(group===screens?' 个屏幕':' 个窗口')));
      for(const w of group){
        const b=button('target-item','',()=>enter(w));
        b.dataset.target=w.id;
        b.append(preview(w),el('target-name',name(w)));card.append(b);
      }
      section.append(head,card);list.append(section);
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
    rail.append(button('fs-refresh-card','刷新',()=>refresh.click()));
    rail.scrollLeft=offset;
  }
  return {clear,snapshot,film,bind(next){
    if(session?.csrf!==next.csrf||session?.hostName!==next.hostName)clear();
    session={hostName:next.hostName,csrf:next.csrf};readOnly=next.write===false;
  },update(items,selected){
    rows=items;current=selected;
    for(const id of cache.keys())if(!rows.some(w=>key(w.id)===id))expire(id);
    if(!rows.some(w=>key(w.id)===last))last=null;
    const label=rows.find(w=>w.id===selected)?.label||'';
    $('#cTargetName').textContent=label;
    $('#hubShell').classList.toggle('hidden',!!selected);
    $('#consoleShell').classList.toggle('hidden',!selected);
    render();
  }};
}
