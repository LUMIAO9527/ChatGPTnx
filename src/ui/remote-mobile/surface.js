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
  new MutationObserver(layers).observe(page,{attributeFilter:['class']});
  function resize(){
    const v=window.visualViewport;
    document.body.style.height=(v?.height||innerHeight)+'px';
    document.body.style.top=(v?.offsetTop||0)+'px';
    page.style.setProperty('--visible-height',document.body.style.height);
    page.style.setProperty('--offset',document.body.style.top);
    $('full').setAttribute('aria-label',fullscreen()?'退出全屏':'全屏');
    $('full').querySelector('span').textContent=page.clientWidth>page.clientHeight*1.2?'竖屏':'横屏';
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
  let rows=[],current='',last,session,revision,permission;
  const isScreen=w=>w.kind?w.kind==='display':/^(整个桌面|屏幕)/.test(w.label);
  const name=w=>w.label.replace(/^整个桌面 · /,'').replace(/（主屏）$/,'');
  const key=id=>JSON.stringify([session?.hostName,session?.csrf,id,revision]);
  function icon(w){
    return $(isScreen(w)?'#view svg':'.c-target svg').cloneNode(true);
  }
  function expire(id){
    const record=cache.get(id);
    if(!record)return;
    clearTimeout(record.timer);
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
    list.querySelectorAll('.last').forEach(e=>e.remove());
  }
  function snapshot(source,meta){
    if(!current||document.hidden||meta.depth>0)return;
    if(revision!==meta.protection){clear();revision=meta.protection}
    const id=key(current),now=performance.now();
    last=id;
    if(now-cache.get(id)?.time<400)return;
    const [l,t,w,h]=meta.contentRect||[0,0,source.videoWidth||source.width,source.videoHeight||source.height];
    const existing=cache.get(id);
    const scale=Math.min(1,240/Math.max(w,h)),image=existing?.image||document.createElement('canvas');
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
    list.replaceChildren();hero.replaceChildren();hero.hidden=!rows.length;
    const screens=rows.filter(isScreen),apps=rows.filter(w=>!isScreen(w));
    const top=el('resume-meta');
    top.append(el('tag ok',permission),el('resume-stat',screens.length+' 块屏幕 · '+apps.length+' 个窗口'));
    hero.append(top);
    const previous=rows.find(w=>last===key(w.id));
    if(previous&&!current){
      const box=el('resume-box'),info=el('resume-info'),thumb=el('resume-thumb');
      const record=cached(last);
      if(record){thumb.append(record.image);box.append(thumb)}
      info.append(el('resume-eyebrow','上次操控目标'),el('resume-name',name(previous)));
      box.append(info,button('btn-brand','继续上次',()=>enter(previous)));hero.append(box);
    }
    $('#viewHubHome').append(refresh);
    for(const group of [screens,apps]){
      if(!group.length)continue;
      const section=el(''),head=el('sec-head'),title=el('sec-title',group===screens?'整个屏幕':'应用窗口'),card=el('list-card');
      title.append(el('sec-cnt',String(group.length)));head.append(title);
      if(!list.childElementCount)head.append(refresh);
      for(const w of group){
        const b=button('target-item','',()=>enter(w)),ico=el('target-ico'+(isScreen(w)?'':' win')),body=el('target-body'),line=el('target-row-top');
        b.dataset.target=w.id;ico.append(icon(w));line.append(el('target-name',name(w)));
        if(w.primary??w.label.includes('（主屏）'))line.append(el('tag brand','主屏'));
        if(w===previous)line.append(el('tag last','上次'));
        body.append(line,el('target-sub',isScreen(w)?'整个桌面画面':'应用窗口 · '+(w.control?permission:'仅观看')));
        b.append(ico,body,el('target-act','进入'));card.append(b);
      }
      section.append(head,card);list.append(section);
    }
    if(!$('#filmstripTray').classList.contains('hidden'))film();
  }
  function film(){
    const offset=rail.scrollLeft;
    rail.replaceChildren();
    for(const w of [...rows].sort((a,b)=>(b.id===current)-(a.id===current)||Number(cache.has(key(b.id)))-Number(cache.has(key(a.id))))){
      const active=w.id===current,record=cached(key(w.id));
      const b=button('fs-card'+(active?' current':''),'',()=>enter(w)),preview=el('fs-preview'),info=el('fs-meta');
      b.dataset.target=w.id;
      if(record)preview.append(record.image);
      else{preview.classList.add('placeholder');preview.append(icon(w),'未打开')}
      if(active||record||w.primary)preview.append(el('fs-corner'+(active||w.primary?' ok':''),active?'当前':record?'已看':'主屏'));
      const age=record&&Math.floor((performance.now()-record.time)/1000);
      info.append(el('fs-name',name(w)),el('fs-sub',(isScreen(w)?'整个桌面':'窗口')+(record?' · '+(age?age+'s 前':'刚刚'):'')));
      b.append(preview,info);rail.append(b);
    }
    const reload=button('fs-refresh-card','刷新',()=>refresh.click());
    reload.prepend(refresh.querySelector('svg').cloneNode(true));rail.append(reload);rail.scrollLeft=offset;
  }
  return {clear,snapshot,film,bind(next){
    if(session?.csrf!==next.csrf||session?.hostName!==next.hostName)clear();
    session={hostName:next.hostName,csrf:next.csrf};permission=next.write?'可操控':'仅观看';
  },update(items,selected){
    rows=items;current=selected;
    for(const id of cache.keys())if(!rows.some(w=>key(w.id)===id))expire(id);
    if(!rows.some(w=>key(w.id)===last))last=null;
    const label=rows.find(w=>w.id===selected)?.label||'';
    $('#cTargetName').textContent=$('#lsTargetName').textContent=label;
    $('#hubShell').classList.toggle('hidden',!!selected);
    $('#consoleShell').classList.toggle('hidden',!selected);
    render();
  }};
}
