export function el(cls,text='',tag='div'){
  const node=document.createElement(tag);
  node.className=cls;
  node.textContent=text;
  return node;
}
export function button(cls,text,click){
  const node=el(cls,text,'button');
  node.onclick=click;
  return node;
}
const clock=t=>t?new Date(t*1000).toLocaleTimeString('zh-CN',{hour:'2-digit',minute:'2-digit'}):'—';
const $=s=>document.querySelector(s);
const percent=w=>Number.isFinite(w?.remaining)?w.remaining+'%':'—';
function quota(w,mini){
  const track=el(mini?'m-track':'q-track'),fill=el(mini?'m-fill':'q-fill');
  fill.style.width=Number.isFinite(w.remaining)?percent(w):'0';
  track.append(fill);
  if(mini){
    const line=el('m-bar',w.label);
    line.append(track,percent(w));return line;
  }
  const head=el('q-head'),box=el('');
  head.append(el('q-lbl',w.label+' 额度'),el('q-pct',percent(w)));
  box.append(head,track,el('q-reset',w.resetsAt?new Date(w.resetsAt*1000).toLocaleString('zh-CN',
    {month:'numeric',day:'numeric',hour:'2-digit',minute:'2-digit'})+' 重置':'—'));
  return box;
}
function usageCard(usage){
  const card=el('card usage-summary'),number=n=>n?.toLocaleString('zh-CN')??'—';
  const names={codex:'Codex',claude:'Claude',dsh:'DSH',antigravity:'Antigravity',
    zcode:'ZCode',opencode:'OpenCode',copilot:'Copilot',gemini:'Gemini'};
  const costs=usage?.costs.map(c=>(c.currency==='USD'?'$':'¥')+c.min+
    (c.min===c.max?'':'–'+c.max)+(c.partial?'（部分）':'')).join(' · ');
  for(const [label,value] of [['今日 Token',number(usage?.today)],['近 7 日 Token',number(usage?.week)],['近 7 日估算费用',costs||'—']]){
    const line=el('');
    line.append(el('',label,'span'),el('',value,'strong'));
    card.append(line);
  }
  if(usage)card.append(el('',Object.entries(usage.agents).map(([k,v])=>names[k]+' '+number(v)).join(' · '),'small'));
  return card;
}
export function render(s,write,post,refresh,info){
  const a=s.current,r=s.resume;
  const peek=$('#accountPeek');
  peek.replaceChildren(el('',a?.name||'暂无账号','strong'),
    ...(a?.windows||[]).map(w=>el('tag ok',w.label+' '+percent(w))),
    button('btn-soft','账号详情',()=>$('#ovTabAcct').click()));
  function dashboard(panel,overview){
    const hero=el('card','','article'),top=el('acct-top'),name=el(''),tags=el('acct-tags');
    if(a)tags.append(el('tag ok','当前主用'),el('tag',a.plan||'—'));
    tags.append(el('acct-time',clock(s.quotaUpdatedAt)+' 同步'));
    name.append(el('acct-title',a?.name||'暂无主用账号'),tags);
    const sync=button('btn-refresh','刷新',refresh);
    sync.prepend($('#refresh svg').cloneNode(true));
    top.append(name,sync);
    const stack=el('q-stack');
    for(const w of a?.windows||[])stack.append(quota(w,false));
    if(!stack.childElementCount)stack.append(el('q-reset','额度暂不可用'));
    hero.append(top,stack);
    panel.replaceChildren(hero);
    const pool=el('card pool-list'),section=el(''),title=el('sec-title','账号池与接力'),heading=el('sec-head');
    for(const other of s.accounts.filter(o=>!o.current&&o.id!==a?.id).sort((x,y)=>(y.id===s.nextId)-(x.id===s.nextId))){
      const next=other.id===s.nextId,item=el('pool-item'),row=el('pool-main'),box=el(''),bars=el('pool-bars');
      box.append(el('pool-name',other.name,'span'));
      if(next)box.append(el('tag ok','下一棒'));
      if(other.plan)box.append(el('tag',other.plan));
      for(const w of other.windows)bars.append(quota(w,true));
      if(!bars.childElementCount)bars.textContent='额度暂不可用';
      box.append(bars);
      const bar=el('confirm-bar'),actions=el('confirm-btns');
      bar.hidden=true;
      actions.append(button('btn-cfm-cancel','取消',()=>bar.hidden=true),
        button('btn-cfm-ok','确认',()=>{if(!bar.hidden&&bar.isConnected)post('accounts/switch',{id:other.id,revision:s.revision})}));
      bar.append(el('confirm-msg','切至「'+other.name+'」将重置当前远控连接'),actions);
      const change=button('btn-sw'+(next?'':' alt'),'切换',()=>{
        for(const b of document.querySelectorAll('.confirm-bar'))b.hidden=true;
        bar.hidden=false;
      });
      change.disabled=!write||s.switching.active;
      row.append(box,change);item.append(row,bar);pool.append(item);
    }
    title.append(el('sec-cnt',String(pool.childElementCount)));heading.append(title);
    section.append(heading,pool);
    if(pool.childElementCount)panel.append(section);
    if(s.switching.active)panel.append(el('card','正在切换至 '+s.switching.target));
    else if(s.lastSwitch)panel.append(el('acct-time',s.lastSwitch.ok?'上次切换成功':'上次切换未完成'));
    const card=el('card'),line=el('pool-main'),desc=el('');
    desc.append(el('pool-name','自动接续'),el('target-sub','切号后继续任务 · 自动换号'+(r.autoRelay?'已开':'已关')));
    const toggle=button('toggle'+(r.enabled?' on':''),'',()=>{
      if(r.enabled&&(r.active||r.latest?.waiting)&&!confirm('关闭将取消等待中的接续，确定关闭？'))return;
      post('resume/toggle',{enabled:!r.enabled});
    });
    toggle.disabled=!write;toggle.setAttribute('role','switch');toggle.setAttribute('aria-label','自动接续');
    toggle.setAttribute('aria-checked',String(r.enabled));toggle.append(el('toggle-knob'));
    line.append(desc,toggle);card.append(line);
    for(const g of [r.active,r.latest].filter(Boolean)){
      const stats=el('handoff-note stats',clock(g.updatedAt)+' · '+g.label);
      for(const [k,v] of Object.entries({done:'完成',failed:'失败',blocked:'受阻',waiting:'等待'})){
        const stat=el('','· '+v+' ','small');stat.append(el('',String(g[k]),'strong'));stats.append(stat);
      }
      card.append(stats);
    }
    if(!r.active&&!r.latest)card.append(el('handoff-note',r.unavailable?'暂时无法读取':'暂无接续记录'));
    panel.append(card);
    if(overview){
      panel.append(el('sec-title','用量统计'),usageCard(s.usage));
      const grid=el('card kv-grid');
      for(const [key,value] of Object.entries(info)){
        const cell=el('kv');cell.append(el('kv-k',key),el('kv-v',value));grid.append(cell);
      }
      panel.append(el('sec-title','连接与安全概况'),grid);
    }
  }
  dashboard($('#panel'),true);dashboard($('#ovBodyAcct'),false);
}
