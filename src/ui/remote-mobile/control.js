export function el(cls,text='',tag='div'){
  const node=document.createElement(tag);
  node.className=cls;
  node.textContent=text;
  return node;
}
export function button(cls,text,click){
  const node=el(cls,text,'button');
  node.type='button';
  node.onclick=click;
  return node;
}
const $=s=>document.querySelector(s);
const percent=w=>Number.isFinite(w?.remaining)?w.remaining+'%':'—';
function quota(w,mini){
  const track=el(mini?'m-track':'q-track'),fill=el(mini?'m-fill':'q-fill');
  fill.style.width=Number.isFinite(w.remaining)?percent(w):'0';
  if(w.remaining!=null&&w.remaining<=10)fill.style.background='var(--danger)';
  track.append(fill);
  if(mini){
    const line=el('m-bar',w.label);
    line.append(track,percent(w));return line;
  }
  const head=el('q-head'),box=el('');
  head.append(el('q-lbl',w.label+' 剩余'),el('q-pct',percent(w)));
  box.append(head,track,el('q-reset',w.resetsAt?new Date(w.resetsAt*1000).toLocaleString('zh-CN',
    {month:'numeric',day:'numeric',hour:'2-digit',minute:'2-digit'})+' 重置':'—'));
  return box;
}
function billingMoney(value){
  if(!value)return '—';
  const raw=String(value.amount),negative=raw.startsWith('-');
  const [whole,fraction='']=(negative?raw.slice(1):raw).split('.');
  return (negative?'−':'')+(value.currency==='USD'?'$':'¥')+whole+'.'+fraction.padEnd(2,'0');
}
function providerAccounts(rows,write,post){
  const list=el('card pool-list'),section=el('');
  const labels={deepseek:'DeepSeek',moonshot:'Moonshot',copilot:'GitHub Copilot'};
  const statuses={pending:'待刷新',reauthorize:'需要重新绑定',forbidden:'权限不足',
    identity_mismatch:'账号不匹配',rate_limited:'请求受限',unavailable:'刷新失败',vault:'凭据不可用'};
  for(const item of rows){
    const row=el('pool-main'),copy=el(''),itemCard=el('pool-item'),s=item.snapshot;
    const billing=s?.billing,amounts=(billing?[billing.net_amount]:s?.wallets?.map(w=>w.available)||[]).map(billingMoney);
    if(billing?.net_credits!=null)amounts.push(billing.net_credits+' credits');
    const captured=s?.captured_at?new Date(s.captured_at*1000):null;
    const time=captured?.toLocaleTimeString('zh-CN',{hour:'2-digit',minute:'2-digit'});
    const prior=billing&&billing.current_period!==true?(billing.start?billing.start.slice(0,7)+' 账单':'上次账单'):'';
    const state=item.refreshing?'正在刷新':statuses[item.status];
    const hint=[prior,state].filter(Boolean).join(' · ')||(s?.available_for_api===false?'API 不可用':s?.stale?'上次记录':time?time+' 更新':'');
    const values=el('pool-bars billing-values');
    (amounts.length?amounts:['—']).forEach((amount,i)=>{
      if(i)values.append(' · ');
      values.append(el('',amount,'span'));
    });
    const info=el('target-sub',hint);
    info.title=[billing?.start&&billing?.end?billing.start+'–'+billing.end+'（不含）':'',
      captured?.toLocaleString('zh-CN'),s?.delayed?'账务延迟':'',state].filter(Boolean).join(' · ');
    copy.append(el('pool-name',labels[item.provider]||item.provider),
      el('target-sub',item.account+(item.provider==='moonshot'?(item.region==='cn'?' · 中国':' · 国际'):'')),
      values,info);
    const refresh=button('btn-soft','刷新',()=>post('providers/refresh',{providerId:item.id}));
    refresh.disabled=!write||item.refreshing;
    row.append(copy,refresh);itemCard.append(row);list.append(itemCard);
  }
  section.append(el('sec-title','厂商账号'),list);
  return section;
}
function subscriptionCard(summary){
  const section=el(''),card=el('card usage-summary billing-summary');
  const minimum=summary.minimum_savings;
  const net=minimum?'':summary.difference?.amount??'',negative=net.startsWith('-');
  const difference=negative?{...summary.difference,amount:net.slice(1)}:summary.difference;
  for(const [label,value] of [['API 等价折算',billingMoney(summary.api_equivalent)],
    [(negative?'订阅多支出':'相当于省了多少')+(!minimum&&summary.difference_scope==='covered'?'（已覆盖部分）':''),
      minimum?'至少省 '+billingMoney(minimum):billingMoney(difference)],
    ...(summary.paid?[['订阅实付',billingMoney(summary.paid)]]:[])]){
    const line=el('');
    line.append(el('',label,'span'),el('',value,'strong'));
    card.append(line);
  }
  const short=date=>date.slice(5).replace('-','/');
  const range=short(summary.start)+'–'+short(summary.end);
  const observed=BigInt(summary.observed_tokens??'0');
  const share=summary.unattributed_tokens!=null&&observed>0n?BigInt(summary.priced_tokens)*100n/observed:null;
  const coverage=share===null?'部分估值':share===100n?'100% 已知量定价':share+'% 已定价估值';
  const unattributed=BigInt(summary.unattributed_tokens??'0');
  const compact=new Intl.NumberFormat('zh-CN',{notation:'compact',maximumFractionDigits:1});
  const unknown=unattributed>0n?' · '+compact.format(unattributed)+' 归属未知':summary.unattributed_records?' · 归属待确认':'';
  const caption=el('target-sub billing-coverage',range+(summary.status==='partial'?' · '+coverage+unknown:
    summary.status==='unavailable'?' · 暂无可定价用量'+unknown:''),'small');
  caption.title=[summary.start+'–'+summary.end+'（不含）',
    summary.status==='partial'&&summary.unattributed_tokens!=null?'分母含订阅覆盖及归属未知的已知 Token':'',
    summary.sampled?'账期样本':'',summary.unknown_token_fields?'有 Token 计数缺失':'',
    summary.unmatched_records?summary.unmatched_records+' 条未匹配单价':''].filter(Boolean).join(' · ');
  card.append(caption);
  section.append(el('sec-title','订阅成本'),card);
  return section;
}
function usageCard(usage){
  const card=el('card usage-summary'),number=n=>n?.toLocaleString('zh-CN')??'—';
  const costs=usage?.costs?.map(c=>(c.currency==='USD'?'$':'¥')+c.min+
    (c.min===c.max?'':'–'+c.max)+(c.partial?'（部分）':'')).join(' · ');
  for(const [label,value] of [['今日 Token',number(usage?.today)],['近 7 日',number(usage?.week)],['估算费用',costs||'—']]){
    const line=el('');
    line.append(el('',label,'span'),el('',value,'strong'));
    card.append(line);
  }
  return card;
}
export function render(s,write,post,refresh){
  const a=s.current,r=s.resume;
  const peek=$('#accountPeek');
  peek.replaceChildren(el('',a?.name||'暂无账号','strong'),
    ...(a?.windows||[]).map(w=>el('tag ok',w.label+' '+percent(w))),
    button('btn-soft','账号详情',()=>$('#ovTabAcct').click()));
  function dashboard(panel,overview){
    // The tab refresh and the catalogue can deliver the same revision while
    // a tap is in flight. Keep confirmation only for this unchanged account set.
    const pending=write&&!s.switching.active&&s.revision!=null&&panel.dataset.revision===String(s.revision)
       &&panel.querySelector('.confirm-bar:not([hidden])')?.dataset.account;
    panel.dataset.revision=String(s.revision);
    const hero=el('card','','article'),top=el('acct-top'),name=el(''),tags=el('acct-tags');
    if(a)tags.append(el('tag ok','当前主用'),el('tag',a.plan||'—'));
    name.append(el('acct-title',a?.name||'暂无主用账号'),tags);
    const sync=button('btn-refresh','刷新',async()=>{
      sync.disabled=true;sync.classList.add('spin');
      try{await refresh()}finally{sync.disabled=false;sync.classList.remove('spin')}
    });
    sync.prepend($('#refresh svg').cloneNode(true));
    top.append(name,sync);
    const stack=el('q-stack');
    for(const w of a?.windows||[])stack.append(quota(w,false));
    if(!stack.childElementCount)stack.append(el('q-reset','额度暂不可用'));
    hero.append(top,stack);
    panel.replaceChildren(hero);
    const pool=el('card pool-list'),section=el(''),title=el('sec-title','账号池'),heading=el('sec-head');
    for(const other of s.accounts.filter(o=>!o.current&&o.id!==a?.id).sort((x,y)=>(y.id===s.nextId)-(x.id===s.nextId))){
      const next=other.id===s.nextId,item=el('pool-item'),row=el('pool-main'),box=el(''),bars=el('pool-bars');
      box.append(el('pool-name',other.name,'span'));
      if(next)box.append(el('tag ok','下一棒'));
      if(other.plan)box.append(el('tag',other.plan));
      for(const w of other.windows)bars.append(quota(w,true));
      if(!bars.childElementCount)bars.textContent='额度暂不可用';
      box.append(bars);
      const bar=el('confirm-bar'),actions=el('confirm-btns');
      bar.dataset.account=other.id;
      bar.hidden=pending!==String(other.id);
      actions.append(button('btn-cfm-cancel','取消',()=>bar.hidden=true),
        button('btn-cfm-ok','确认',()=>{if(!bar.hidden&&bar.isConnected)post('accounts/switch',{id:other.id,revision:s.revision})}));
      bar.append(el('confirm-msg','确认切换至「'+other.name+'」？'),actions);
      const change=button('btn-sw'+(next?'':' alt'),'切换',()=>{
        for(const b of document.querySelectorAll('.confirm-bar'))b.hidden=true;
        bar.hidden=false;
      });
      change.disabled=!write||s.switching.active;
      row.append(box,change);item.append(row,bar);pool.append(item);
    }
    heading.append(title);
    section.append(heading,pool);
    if(!pool.childElementCount)pool.append(el('target-sub','暂无其他账号'));
    panel.append(section);
    if(s.provider_accounts?.length)panel.append(providerAccounts(s.provider_accounts,write,post));
    if(s.provider_savings?.ok)panel.append(subscriptionCard(s.provider_savings));
    if(s.switching.active)tags.append(el('tag','切换中'));
    if(overview)panel.append(usageCard(s.usage));
    const card=el('card'),line=el('pool-main'),desc=el('');
    desc.append(el('pool-name','自动接续'));
    const toggle=button('toggle'+(r.enabled?' on':''),'',()=>{
      if(r.enabled&&(r.active||r.latest?.waiting)&&!confirm('关闭将取消等待中的接续，确定关闭？'))return;
      post('resume/toggle',{enabled:!r.enabled});
    });
    toggle.disabled=!write;toggle.setAttribute('role','switch');toggle.setAttribute('aria-label','自动接续');
    toggle.setAttribute('aria-checked',String(r.enabled));toggle.append(el('toggle-knob'));
    line.append(desc,toggle);card.append(line);
    panel.append(card);
    if(overview){
      const compact=el('glass-panel quota-strip'),row=el('qs-top'),bars=el('qs-bars');
      const identity=el('qs-identity');
      identity.append(el('qs-name',a?.name||'暂无账号'));
      if(a?.plan)identity.append(el('qs-plan',a.plan));
      row.append(el('qs-avatar',Array.from(a?.name||'—')[0]),identity);
      row.append(button('qs-switch','切号',()=>$('#home').click()));
      for(const label of ['5h','周']){
        const w=a?.windows?.find(item=>item.label===label);
        const metric=el('qs-metric'),head=el('qs-metric-row'),track=el('qs-track'),fill=el('qs-fill');
        head.append(el('qs-label',label+' 剩余'),el('qs-val',percent(w)));
        fill.style.width=Number.isFinite(w?.remaining)?Math.max(0,Math.min(100,w.remaining))+'%':'0';
        track.append(fill);metric.append(head,track);bars.append(metric);
      }
      compact.append(row,bars);
      $('#primary').replaceChildren(el('section-label','账号额度','h2'),compact);
    }
  }
  dashboard($('#panel'),true);dashboard($('#ovBodyAcct'),false);
}
