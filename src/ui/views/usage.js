'use strict';
window.NXViews ??= {};
window.NXViews.usage = c => {
  const {data,ui,esc,icon,name,plan,tool,disabled,scopeUsage,math,segmented,metricsRow,countMarkup,brandMark,accountCard}=c;
  const platforms={
    all:['所有账号','所有账号'],
    codex:['Codex','Codex'],
    antigravity:['Antigravity','本机订阅账号'],
    dsh:['DSH','DeepSeek Harness'],
    zcode:['ZCode','ZCode'],
    claude:['Claude','Claude Code'],
    opencode:['OpenCode','OpenCode'],
    copilot:['Copilot','GitHub Copilot CLI'],
    gemini:['Gemini CLI','Gemini CLI'],
  };
  const badge=(p,cls='')=>p==='all'?brandMark(['usage-brand',cls].filter(Boolean).join(' ')):
    `<span class="agent-mark ${cls}" data-agent-mark="${p}" aria-hidden="true">${window.NXAgentMarks?.[p]||''}</span>`;
  const all=ui.scope==='all',period=ui.days,lifetime=period==='all';
  const original=scopeUsage(),local=ui.agentUsageDays===period?ui.agentUsage:null;
  const available=Object.keys(platforms).filter(p=>p==='all'||(p==='codex'?(ui.usage?.rows?.length||data.accounts.length||local?.available?.codex):ui.agentUsage?.available?.[p]));
  const platform=all?(available.includes(ui.usagePlatform)?ui.usagePlatform:'all'):ui.scope.startsWith('agent:')?ui.scope.split(':')[1]:'codex';
  const localRows=local?.rows||[],selected=all?localRows.filter(r=>platform==='all'||r.platform===platform):localRows.filter(r=>'agent:'+r.id===ui.scope);
  const withCodex=platform==='all'||platform==='codex';
  const account=data.accounts.find(a=>a.email===ui.scope)||ui.usage?.rows?.find(r=>r.email===ui.scope);
  const record=all?null:original?.rows?.[0];
  const summary=['ready','missing_total'].includes(record?.status)?record.usage?.summary||{}:{};
  const codexStats=local?.stats?.codex;
  const ownStats=local?.stats?.codex_accounts?.[account?.identity_key];
  const detail=withCodex?ownStats:selected[0];
  const device=all&&['all','antigravity'].includes(platform)?local?.device_usage:null;
  const counters=all?[...new Set(selected.map(r=>r.platform).concat(device?['antigravity']:[]))].flatMap(p=>{
    const total=local?.stats?.[p]||(p==='antigravity'&&device)||selected.find(r=>r.platform===p&&r.device_total);
    return total?[total]:selected.filter(r=>r.platform===p);
  }):selected;
  const detailStats=device?.cumulative||device||detail?.cumulative||detail;
  const stats=all?[...(withCodex&&codexStats?[codexStats]:[]),...counters]:detailStats?[detailStats]:[];
  const sum=values=>{
    const known=values.map(math.count).filter(v=>v!==null);
    return known.length?known.reduce((a,b)=>a+b,0n):null;
  };
  function archivedFallback(row){
    if(!row?.archived)return null;
    if(row.status==='duplicate')return {note:'重复账号'};
    if(row.status==='identity_changed')return {note:'身份已变更'};
    if(!['ready','missing_total'].includes(row.status))return {note:'暂无查询记录'};
    if(lifetime?row.included:row.period_tokens!=null)return null;
    if(row.included)return {value:row.tokens,note:'末次累计'};
    const known=sum((row.usage?.dailyUsageBuckets||[]).map(b=>b.tokens));
    return known==null?{note:'暂无查询记录'}:{value:known,note:'已记录合计'};
  }
  const fallback=archivedFallback(record);
  const historical=fallback?.value!=null&&!lifetime;
  const codexTotal=fallback?.value??(original?(lifetime?(all?original.total_tokens:summary.lifetimeTokens):original.period.recorded_tokens):null);
  // Account activity owns Codex totals. Local rollout counters enrich this view.
  const cumulative=platform==='antigravity'&&!lifetime&&(device||selected[0])?.cumulative;
  const totalValue=sum([...(withCodex?[codexTotal]:[]),...counters.map(r=>r.tokens),cumulative?.tokens]);
  const dailyMap=new Map();
  // Only a single archived report may move its chart back to the last recorded date.
  const lastDay=historical&&record.usage.dailyUsageBuckets?.at(-1)?.startDate;
  const chartSource=lastDay?math.aggregate([record],{[record.email]:record.usage},period,
    new Date(lastDay+'T12:00:00').getTime()/1000):original;
  for(const d of [...(withCodex?chartSource?.daily||[]:[]),...counters.flatMap(r=>r.daily||[])]){
    const previous=dailyMap.get(d.date);
    dailyMap.set(d.date,{date:d.date,tokens:sum([previous?.tokens,d.tokens]).toString(),complete:d.complete&&(!previous||previous.complete)});
  }
  const daily=[...dailyMap.values()].sort((a,b)=>a.date.localeCompare(b.date));
  const today=new Date(),end=chartSource?.period.end||`${today.getFullYear()}-${String(today.getMonth()+1).padStart(2,'0')}-${String(today.getDate()).padStart(2,'0')}`;
  const endMs=Date.parse(end+'T00:00:00Z');
  const start=lifetime?daily[0]?.date||null:new Date(endMs-(period-1)*86400000).toISOString().slice(0,10);
  const u={daily,period:{start,end,span_days:start?Math.round((endMs-Date.parse(start+'T00:00:00Z'))/86400000)+1:0}};
  const filters=segmented({label:'用量时间范围',action:'usage-period',options:[[7,'7天'],[30,'30天'],[180,'180天'],['all','全部']],value:period,className:'usage-filter quota-slot'});
  const accountCount=ui.usage?.unique_accounts??data.accounts.length;
  const countAccounts=rows=>rows.filter(r=>!r.device_total&&!r.grant_only).length;
  const platformCount=withCodex?accountCount:countAccounts(selected);
  const platformSummary=platformCount?platformCount+' 个账号':selected.some(r=>r.grant_only)?selected.filter(r=>r.grant_only).length+(platform==='dsh'?' 个钱包授权':' 个套餐授权'):'本机用量';
  const formal={dsh:'DeepSeek Harness',claude:'Claude Code',copilot:'GitHub Copilot'};
  const row=selected.find(r=>r.active&&r.grant_only)||selected[0];
  const balance=row?.balances?.find(b=>b.currency==='CNY')?.amount;
  const wallet=row?.wallets?.filter(b=>b.currency==='CNY');
  const funds=balance??(wallet?.length&&row.wallet_status==='ready'?wallet.reduce((n,b)=>n+Number(b.amount),0):null);
  const route={tsinghua:'清华',official:'官方',custom:'自定义'}[row?.route];
  const extra=platform==='dsh'&&row?.active!==false&&!row?.stale?(funds!=null&&Number.isFinite(Number(funds))?'余额 ¥'+Number(funds).toFixed(2):route):'';
  const title=all?formal[platform]||platforms[platform][0]:withCodex?name(account):detail?.name||platforms[platform][1];
  const sub=all ? platform==='all'?`${accountCount+countAccounts(localRows)} 个账号 · ${available.length-1} 个平台` :
    `${platformSummary}${extra?' · '+extra:''}` :
    withCodex?`${plan(account?.plan)} · Codex${account?.archived?' · 已归档':''}`:device?`Antigravity${detail?.active?' · 当前':''}`:platforms[platform][1]===title?platforms[platform][0]:platforms[platform][1];
  const refreshLabel=platform==='antigravity'&&detail?.active===false?'刷新用量与已保存额度':
    !all&&!withCodex&&!detail?.grant_only&&!(platform==='antigravity'&&detail?.active)?'刷新本机用量':'刷新用量与实时额度';
  const refresh=account?.archived||!all&&withCodex&&!account?'':tool('refresh','usage-refresh',refreshLabel,disabled()||ui.agentRefreshing?'disabled':'',
    data.operation?.kind==='usage'||ui.agentRefreshing?'spinner':'');
  const tab=p=>{
    const label=p==='all'?'Nx（所有账号）':platforms[p][0];
    return `<button class="control control--icon" aria-label="${label}" title="${label}" aria-pressed="${p===platform}" data-action="usage-platform" data-value="${p}">${badge(p)}</button>`;
  };
  const tabs=all?`${tab('all')}<div class="usage-platform-rail">${available.slice(1).map(tab).join('')}</div>`:'';
  const overviewEntry=ui.history.at(-1)?.page==='usage'&&ui.history.at(-1)?.scope==='all';
  const personalCard=!all&&withCodex&&account&&!account.archived&&!overviewEntry;

  const entries=all&&platform==='all'?local?.costs:cumulative&&all?cumulative.costs:stats.flatMap(r=>r.costs||[]);
  const costs=(entries||[]).filter(c=>c.amount!=null).map((c,i)=>{
    const unit=c.currency==='USD'?'$':'¥',low=c.amount_min??c.amount,high=c.amount_max??c.amount;
    const value=unit+low+(Number(low)<Number(high)?'–'+unit+high:'');
    return `<span>${i?'':'API 折合 '}<b class="mono">${esc(value)}</b></span>`;
  });
  const unpriced=[...new Set((entries||[]).flatMap(r=>r.unpriced_models))];
  if(unpriced.length)costs.push(`<span class="usage-unpriced" title="${esc(unpriced.join('、'))}">${costs.length?'含未定价':'未定价'}</span>`);
  const cached=sum(stats.filter(r=>r.tokens!=null).map(r=>r.cached)),input=sum(stats.filter(r=>r.tokens!=null).map(r=>r.input));
  const rate=cached!==null&&input+cached>0n?Number(cached*1000n/(cached+input))/10:null;
  const decimals=rate===null?'':`${rate.toFixed(1)}%`;
  const output=sum(stats.filter(r=>r.tokens!=null).map(r=>r.output));
  const breakdown=(all||detailStats?.tokens!=null)?`<div class="usage-breakdown">${metricsRow([
    ['输入','',{value:input,format:'tokens'}],
    [`缓存命中${decimals?' '+decimals:''}`,'',{value:cached,format:'tokens'}],
    ['输出','',{value:output,format:'tokens'}],
  ])}</div>`:'';
  const costLine=all||costs.length?`<div class="usage-cost">${costs.join('')}</div>`:'';
  const hint=cumulative?'<small>本机累计</small>':decimals?`<small>缓存命中 <b>${decimals}</b></small>`:'';
  const hero=`<div class="usage-hero"><div class="usage-headline"><div class="eyebrow">${fallback?fallback.note+(fallback.value!=null?' Tokens':''):device&&platform==='antigravity'?'本机合计 Tokens':'累计 Tokens'}</div>${hint}</div><div class="usage-total mono" data-count-key="usage-total" data-count-value="${math.count(totalValue)??''}" data-count-format="tokens" aria-label="${math.exact(totalValue)} Tokens">${countMarkup(totalValue)}</div>${costLine}</div>`;
  const noTimeline=platform==='antigravity'&&!daily.length&&(device?[device]:selected).some(r=>r.cumulative_only||r.lifetime_tokens==null&&r.quota);
  const {groups,groupLabel,chartStartLabel,chartEndLabel}=math.trendGroups(u,lifetime);
  const max=groups.reduce((m,g)=>g.tokens>m?g.tokens:m,1n);
  const bars=(!noTimeline&&(daily.length||withCodex&&original)?groups:[]).map(g=>{
    const missing=!g.recorded,partial=g.complete<g.length,isToday=!historical&&!lifetime&&g.first<=end&&g.last>=end;
    const height=missing?0:Math.max(g.tokens===0n?0:isToday?8:5,Number(g.tokens*10000n/max)/100);
    const range=g.label||`${g.first}${g.first===g.last?'':' — '+g.last}`,tip=`${range} · ${missing?'无记录':math.compactText(g.tokens)+' Tokens'}`;
    return `<i class="trend-bar ${missing?'missing':partial?'partial':g.tokens===0n?'zero':''} ${isToday?'today':''}" style="height:${height}%" tabindex="0" role="img" aria-label="${esc(tip)}" data-float-tip="${esc(tip)}"></i>`;
  }).join('');
  const todayValue=historical?null:daily.find(d=>d.date===end)?.tokens;
  const todayLabel=todayValue==null?'':` · 今日 <span class="usage-today mono" data-count-key="usage-today" data-count-value="${todayValue}" data-count-format="tokens">${countMarkup(todayValue)}</span>`;
  const chart=`<section class="usage-trend"><div class="usage-chart-heading"><strong>${lastDay?'历史趋势':lifetime?'月度用量':'用量趋势'}</strong><span>${groupLabel}${todayLabel}</span></div><div class="trend" role="group" aria-label="Token 用量趋势">${bars||`<span class="usage-chart-empty">${noTimeline?'暂无可归属的用量记录':original||local?'暂无用量记录':'正在读取…'}</span>`}</div><div class="trend-labels"><span>${noTimeline?'':chartStartLabel||''}</span><span>${noTimeline?'':chartEndLabel||''}</span></div></section>`;

  const codexWindows=withCodex&&!all?window.NXComponents.displayWindows(account?.archived?{...account,ok:true}:account).filter(w=>[300,10080].includes(w.duration_mins)):[];
  const quota=withCodex?codexWindows.length?{updated_at:account.archived?account.quota_at:account.fetched_at,groups:[{name:'',buckets:codexWindows.map(w=>({
    window:w.duration_mins===300?'5h':'weekly',remaining_fraction:1-w.used/100,reset_time:new Date(w.resets_at*1000).toISOString(),
  }))}]}:null:detail?.quota;
  const clockOptions={hour:'2-digit',minute:'2-digit',hour12:false};
  function resetLabel(w) {
    const when=w.reset_time?new Date(w.reset_time):null;
    if(!when||Number.isNaN(when.getTime()))return w.remaining_fraction===1?'已满':'';
    return when.toLocaleDateString()===today.toLocaleDateString()?when.toLocaleTimeString('zh-CN',clockOptions):
      when.toLocaleDateString('zh-CN',when-today<7*86400000?{weekday:'short'}:{month:'numeric',day:'numeric'});
  }
  const inactive=(!detail?.grant_only&&detail?.active===false)||quota?.stale;
  const quotaCard=!all&&!personalCard&&quota?.groups?.length?`<section class="agent-quota" aria-label="${account?.archived?'归档额度':inactive?'上次查询额度':'实时额度'}"><div class="agent-quota-groups">${quota.groups.map(g=>
    `<div class="agent-quota-group">${g.name?`<strong>${esc(g.name)}</strong>`:''}<div class="agent-quota-windows">${g.buckets.map(w=>{
      const pct=Math.min(100,Math.max(0,w.remaining_fraction*100));
      const label=account?.archived?'归档时':esc(resetLabel(w));
      const warning=platform==='antigravity'?(pct<=10?'low':''):(pct<=20?'low danger':'');
      return `<div class="agent-quota-window ${warning}"><div class="quota-bar-head"><span class="quota-label">${w.window==='mcp'?'MCP':w.window==='5h'?'5h':'周'}剩余</span><span class="reset mono">${label}</span><b class="mono">${Number(pct.toFixed(1))}%</b></div><div class="track"><span style="width:${pct}%"></span></div></div>`;
    }).join('')}</div></div>`).join('')}</div></section>`:'';
  const updated=platform==='antigravity'?'':quota?.stale?' · 上次查询'+(quota.updated_at?' '+new Date(quota.updated_at*1000).toLocaleString('zh-CN',{...clockOptions,month:'numeric',day:'numeric'}):''):inactive||device?'':account?.archived&&account.fetched_at?` · ${new Date(account.fetched_at*1000).toLocaleDateString('zh-CN',{month:'numeric',day:'numeric'})} 查询`:quotaCard&&quota.updated_at?` · ${new Date(quota.updated_at*1000).toLocaleTimeString('zh-CN',clockOptions)} 更新`:'';
  const identityText=`<div class="identity-copy"><span class="identity-title"><strong>${esc(title)}</strong></span><small>${esc(platform==='dsh'&&detail?.route?'默认推理 · '+({tsinghua:'清华',official:'DeepSeek 官方',custom:'自定义'}[detail?.route]||'未知'):sub+updated)}</small></div>`;
  let note='';
  if(!all&&platform==='antigravity'&&detail?.active!=null){
    const queried=quota?.updated_at&&new Date(quota.updated_at*1000).toLocaleString('zh-CN',{...clockOptions,month:'numeric',day:'numeric'});
    const saved=queried?'上次查询 '+queried+(quota.source==='orca'?' · Orca':''):'';
    note=detail.active===false?(saved?saved+' · ':'')+'实时查询仅限当前登录账号':
      inactive?saved||'等待读取实时额度':queried?'已查询 '+queried:'等待读取实时额度';
  }else if(platform==='dsh'&&!all&&(detail?.grant_only||detail?.wallets||detail?.route||detail?.balances)){
    const time=t=>t?new Date(t*1000).toLocaleTimeString('zh-CN',clockOptions):'';
    const wallet=detail?.wallets||[],failed=detail?.wallet_status==='failed',cachedWallet=detail?.stale===true;
    const status=detail?.wallet_status==='reauth'?'需要重新授权':failed?'读取失败':detail?.wallet_status==='signed-out'?'未登录':'读取中';
    note=`<span class="wallet-line">DeepSeek 账号余额<span>${wallet.length?(detail.wallet_status==='reauth'?'需授权 · 上次 ':failed?'读取失败 · 上次 ':cachedWallet?'上次查询 ':'')+time(detail.wallet_at)+(failed||cachedWallet?'':' 更新'):status}</span></span>`;
    for(const currency of new Set(wallet.map(w=>w.currency))){
      const values=wallet.filter(w=>w.currency===currency).map(w=>
        `<span>${w.kind==='bonus'?'赠金':'充值'} <b>${esc(w.currency)} ${esc(w.amount)}</b></span>`);
      note+=`<span class="wallet-line">${values.join('')}</span>`;
    }
    if(detail?.balances?.length)note+='<span class="wallet-line">API Key 余额 <span>'+detail.balances.map(v=>
      `<b>${esc(v.currency)} ${esc(v.amount)}</b>`).join(' / ')+'</span></span>';
  }
  if(!all&&platform==='zcode'&&detail?.wallet_status)note=detail.wallet_status==='reauth'?'套餐授权已失效':detail.wallet_status==='failed'?(quota?'查询失败，显示上次额度':'套餐查询失败，请重试'):detail.wallet_status==='cached'?'本机套餐快照':'按套餐授权查询';
  if(!all&&platform==='dsh'&&detail?.grant_only)note+='<br>按授权查询余额，Token 仅统计到本机';
  if(!all&&!withCodex&&detail&&!detail.device_total&&!detail.grant_only&&detail.tokens==null)
    note+=(note?'<br>':'')+'暂无可归属到此账号的用量';
  const sourceNote=note?`<p class="usage-source-note">${note}</p>`:'';
  const profile=all?`<div class="usage-platform-line usage-platforms" role="group" aria-label="用量平台">${tabs}${refresh}</div><div class="usage-scope-line"><strong>${esc(title)}</strong><small>${esc(sub)}</small></div>`:
    `<div class="current-identity detail-profile usage-top"><div class="identity usage-source">${badge(platform,'usage-platform-mark')}${identityText}</div>${refresh}</div>${sourceNote}${quotaCard}`;
  const header=personalCard?accountCard(account,true,account.email===data.current?'正在使用':'')
    .replace('data-action="refresh-one"','data-action="usage-refresh"').replace('aria-label="刷新此账号额度"','aria-label="刷新个人用量"'):
    `<section class="card current-card detail-overview usage-context ${all?'usage-hero':''}" data-motion-surface="account-context" data-motion-identity="${esc(ui.scope)}">${profile}</section>`;

  const totals=new Map();
  for(const row of stats)for(const m of row.models||[])totals.set(m.name,(totals.get(m.name)||0n)+BigInt(m.tokens));
  const models=(platform==='all'&&local?.stats?.models)||[...totals].sort((a,b)=>Number(b[1]-a[1])).slice(0,5).map(([name,tokens])=>({name,tokens}));
  const modelTotal=sum(stats.map(r=>r.tokens))||0n;
  const modelBlock=models.length?`<section class="usage-models"><h3>模型分布</h3>${models.map(m=>{
    const pct=modelTotal?Number(BigInt(m.tokens)*1000n/modelTotal)/10:0;
    return `<div class="usage-model"><strong title="${esc(m.name)}">${esc(m.name)}</strong><span class="mono">${countMarkup(m.tokens)} <small>${pct.toFixed(1)}%</small></span><div class="agent-meter"><i style="width:${pct}%"></i></div></div>`;
  }).join('')}</section>`:'';
  let lower;
  if(all){
    const rows=[
      ...(withCodex?(ui.usage?.rows||[]).map(r=>{
        const saved=archivedFallback(r);
        return {account:data.accounts.find(a=>a.email===r.email)||r,id:r.email,
          platform:'codex',archived:r.archived,fallback:saved?.value,note:saved?.note,
          periodValue:lifetime?(r.included?r.tokens:null):r.period_tokens};
      }):[]),
      ...selected.map(r=>({id:'agent:'+r.id,platform:r.platform,label:r.device_total&&!r.quota&&!r.wallets?platforms[r.platform][0]+' · 本机合计':r.name,active:r.active,periodValue:r.tokens,fallback:r.cumulative_only?r.lifetime_tokens:null,
        note:r.wallet_status?(r.wallet_status==='reauth'?'需要授权':r.wallet_status==='failed'?'查询失败':r.stale?'上次查询':r.platform==='zcode'?'查看额度':'查看余额'):r.active!=null?(r.quota?(r.quota.stale?'上次查询':'查看额度'):r.active?'当前账号':'已记录'):r.cumulative_only&&!lifetime?'本机累计':r.tokens==null&&r.quota?'实时额度':''})),
    ].sort((a,b)=>{const diff=(math.count(b.periodValue)??-1n)-(math.count(a.periodValue)??-1n);return diff<0n?-1:diff>0n?1:0;});
    const markup=rows.map(r=>{
      const isCodex=r.platform==='codex',label=isCodex?name(r.account):r.label;
      const sub=isCodex?`${plan(r.account.plan)}${platform==='all'?' · Codex':''}`:
        ({antigravity:r.active?'Antigravity · 当前':'Antigravity',dsh:r.active===false?'DeepSeek · 已记录':r.active?'DeepSeek · 当前':'DeepSeek · 本机',claude:'Claude Code'})[r.platform]||platforms[r.platform][1];
      const value=math.count(r.periodValue??r.fallback),share=value!==null&&totalValue>0n?Number(value*1000n/totalValue)/10:null;
      return `<button class="account-usage-row usage-account${r.archived?' archived':''}" data-platform="${r.platform}" data-action="usage-account" data-email="${esc(r.id)}">${badge(r.platform,'avatar')}<span class="identity-copy"><strong>${esc(label)}${r.archived?' <span class="archive-mark">· 已归档</span>':''}</strong><small>${esc(sub)}</small></span><span class="usage-number mono" data-count-key="${esc(r.id)}" data-count-value="${value??''}" data-count-format="tokens">${countMarkup(value)}<small>${r.note||(share==null?'查看详情':share.toFixed(1)+'%')}</small></span>${icon('chevron')}</button>`;
    }).join('');
    lower=`<section class="usage-accounts"><div class="section-title"><h3>分账号用量</h3></div><div class="account-usage-list" aria-label="分账号用量列表">${markup||'<div class="inline-empty">暂无账号记录</div>'}</div></section>`;
  } else {
    const legacy=withCodex?metricsRow([
      ['单日峰值','',{value:lifetime?summary.peakDailyTokens:daily.length?daily.reduce((m,d)=>math.count(d.tokens)>m?math.count(d.tokens):m,0n):null,format:'tokens'}],
      ['连续使用','',{value:summary.currentStreakDays,format:'days'}],
      ['日均用量','',{value:daily.length?sum(daily.map(d=>d.tokens))/BigInt(daily.length):null,format:'tokens'}],
    ]):'';
    lower=(modelBlock||legacy?`<section class="usage-account-details">${modelBlock}${legacy}</section>`:'')+
      (overviewEntry?'':`<button class="control usage-bottom-back" data-action="usage-all"><span class="usage-bottom-back-label">全部账号</span>${icon('chevron')}</button>`);
  }
  const billing=all&&platform==='all'?window.NXViews.providerAccounts(c):all?'':window.NXViews.providerSavings(c);
  return header+filters+`<section class="usage-summary" aria-label="用量统计">${hero}${chart}</section>`+breakdown+billing+lower+(all?modelBlock:"")+'<div id="float-tip" class="float-tip" hidden></div>';
};
