const el=(name,text,cls)=>{
  const e=document.createElement(name); e.textContent=text||'';e.className=cls||'';return e;
};
const clock=t=>t?new Date(t*1000).toLocaleTimeString('zh-CN',{hour:'2-digit',minute:'2-digit'}):'待查询';
export function render(s,write,post){
  const panel=document.querySelector('#panel');
  const children=[];
  function account(a,label){
    const row=el('article','','row'), box=el('div','','account');
    row.append(box);
    box.append(el('strong',a?.name||'暂无候选'),el('small',[label,a?.plan].filter(Boolean).join(' · ')));
    if(a){
      for(const w of a.windows){
        const bar=el('div','','quota'),meter=el('meter');
        meter.max=100;meter.value=w.remaining;
        bar.append(el('span',w.label),meter,el('span',w.remaining+'%'));
        box.append(bar,el('small',new Date(w.resetsAt*1000).toLocaleString('zh-CN',{month:'numeric',day:'numeric',hour:'2-digit',minute:'2-digit'})+' 重置'));
      }
      if(!a.windows.length)box.append(el('p',a.available?'额度 —':'额度暂不可用'));
      if(!a.current){
        const b=el('button','切换',label?'primary':'');
        b.disabled=!write||s.switching.active;
        b.onclick=()=>post('accounts/switch',{id:a.id,revision:s.revision});
        row.append(b);
      }
    }
    children.push(row);
  }
  children.push(el('h2','额度 · '+clock(s.quotaUpdatedAt)));
  if(!s.accounts.length)children.push(el('p','暂无账号'));
  else{
    account(s.current,'当前');
    account(s.accounts.find(a=>a.id===s.nextId),'下一棒');
  }
  if(s.switching.active) children.push(el('p','正在切换至 '+s.switching.target));
  else if(s.lastSwitch)children.push(el('small',s.lastSwitch.ok?'上次切换成功':'上次切换未完成'));
  const r=s.resume,card=el('article'),row=el('div','','row'),toggle=el('button',r.enabled?'已开启':'已关闭');
  toggle.disabled=!write;
  toggle.setAttribute('aria-pressed',String(r.enabled));
  toggle.onclick=()=>{
    if(r.enabled&&(r.active||r.latest?.waiting)&&!confirm('关闭将取消等待中的接续，确定关闭？'))return;
    post('resume/toggle',{enabled:!r.enabled});
  };
  const column=el('div');
  column.append(el('strong','切号后接续'),el('br'),el('small','额度耗尽自动换号 · '+(r.autoRelay?'开':'关')+'（只读）'));
  row.append(column,toggle);card.append(row);
  if(!r.latest)card.append(el('p',r.unavailable?'暂时无法读取':'暂无接续记录'));
  for(const g of [r.active,r.latest].filter(Boolean)){
    const stats=el('div','','stats');
    card.append(el('small',g.label+' · '+clock(g.updatedAt)),stats);
    for(const [k,v] of Object.entries({done:'完成',failed:'失败',blocked:'受阻',waiting:'等待'})){
      const item=el('small',v);item.append(el('strong',String(g[k])));stats.append(item);
    }
  }
  children.push(card);
  const rest=s.accounts.filter(a=>!a.current&&a.id!==s.nextId);
  if(rest.length)children.push(el('h2','其他账号'));
  rest.forEach(a=>account(a,''));
  panel.replaceChildren(...children);
}
