'use strict';
window.NXViews ??= {};
window.NXViews.usage = c => {
  const {data,ui,esc,icon,name,plan,tool,disabled,scopeUsage,math,segmented,metricsRow,countMarkup,brandMark,avatar,accountCard}=c;
  const platforms={
    all:['所有账号','所有账号',''],
    codex:['Codex','Codex','<path d="m8 7-4 5 4 5m8-10 4 5-4 5M14 5l-4 14"/>'],
    antigravity:['Antigravity','本机订阅账号','<path d="M3 18 10.3 5.7a2 2 0 0 1 3.4 0L21 18m-14 0h10"/>'],
    dsh:['DSH','DeepSeek Harness','<path d="M3 12c2-1 4 0 5 2a8 8 0 0 1 11-6l2-3v6c-2 5-6 8-11 8-4 0-6-2-7-7Z"/><path d="M16 11h.01"/>'],
    claude:['Claude','Claude Code','<path d="M12 3v18M3 12h18M5.6 5.6l12.8 12.8m0-12.8L5.6 18.4M8.5 3.8l7 16.4m4.7-11.7-16.4 7"/>'],
  };
  const badge=(p,cls='')=>p==='all'?brandMark(['usage-brand',cls].filter(Boolean).join(' ')):
    `<span class="agent-mark ${cls}" aria-hidden="true"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round">${platforms[p][2]}</svg></span>`;
  const all=ui.scope==='all',period=ui.days,lifetime=period==='all';
  const original=scopeUsage(),local=ui.agentUsageDays===period?ui.agentUsage:null;
  const available=Object.keys(platforms).filter(p=>p==='all'||(p==='codex'?(ui.usage?.rows?.length||data.accounts.length||local?.available?.codex):ui.agentUsage?.available?.[p]));
  const platform=all?(available.includes(ui.usagePlatform)?ui.usagePlatform:'all'):ui.scope.startsWith('agent:')?ui.scope.slice(6):'codex';
  const localRows=local?.rows||[],selected=all?localRows.filter(r=>platform==='all'||r.platform===platform):localRows.filter(r=>'agent:'+r.id===ui.scope);
  const withCodex=platform==='all'||platform==='codex';
  const account=data.accounts.find(a=>a.email===ui.scope)||ui.usage?.rows?.find(r=>r.email===ui.scope);
  const record=all?null:original?.rows?.[0];
  const summary=['ready','missing_total'].includes(record?.status)?record.usage?.summary||{}:{};
  const codexStats=local?.stats?.codex;
  const ownStats=local?.stats?.codex_accounts?.[account?.identity_key];
  const detail=withCodex?ownStats:selected[0];
  const detailStats=detail?.cumulative||detail;
  const stats=all?[...(withCodex&&codexStats?[codexStats]:[]),...selected]:detailStats?[detailStats]:[];
  const sum=values=>{
    const known=values.map(math.count).filter(v=>v!==null);
    return known.length?known.reduce((a,b)=>a+b,0n):null;
  };
  const codexTotal=original?(lifetime?(all?original.total_tokens:summary.lifetimeTokens):original.period.recorded_tokens):null;
  // Account activity owns Codex totals. Local rollout counters enrich this view.
  const cumulative=platform==='antigravity'&&!lifetime&&selected[0]?.cumulative;
  const totalValue=sum([...(withCodex?[codexTotal]:[]),...selected.map(r=>r.tokens),cumulative?.tokens]);
  const dailyMap=new Map();
  for(const d of [...(withCodex?original?.daily||[]:[]),...selected.flatMap(r=>r.daily)]){
    const previous=dailyMap.get(d.date);
    dailyMap.set(d.date,{date:d.date,tokens:sum([previous?.tokens,d.tokens]).toString(),complete:d.complete&&(!previous||previous.complete)});
  }
  const daily=[...dailyMap.values()].sort((a,b)=>a.date.localeCompare(b.date));
  const today=new Date(),end=original?.period.end||`${today.getFullYear()}-${String(today.getMonth()+1).padStart(2,'0')}-${String(today.getDate()).padStart(2,'0')}`;
  const endMs=Date.parse(end+'T00:00:00Z');
  const start=lifetime?daily[0]?.date||null:new Date(endMs-(period-1)*86400000).toISOString().slice(0,10);
  const u={daily,period:{start,end,span_days:start?Math.round((endMs-Date.parse(start+'T00:00:00Z'))/86400000)+1:0}};
  const filters=segmented({label:'用量时间范围',action:'usage-period',options:[[7,'7天'],[30,'30天'],[180,'180天'],['all','全部']],value:period,className:'usage-filter quota-slot'});
  const accountCount=ui.usage?.unique_accounts??data.accounts.length;
  const title=all?platforms[platform][0]:withCodex?name(account):detail?.name||platforms[platform][1];
  const sub=all ? platform==='all'?`${accountCount+localRows.length} 个账号 · ${available.length-1} 个平台` :
    platform==='codex'?`${accountCount} 个账号`:platforms[platform][1] :
    withCodex?`${plan(account?.plan)} · Codex${account?.archived?' · 已归档':''}`:platforms[platform][1]===title?platforms[platform][0]:platforms[platform][1];
  const refresh=account?.archived||!all&&withCodex&&!account?'':tool('refresh','usage-refresh','刷新用量与实时额度',disabled()||ui.agentRefreshing?'disabled':'',
    data.operation?.kind==='usage'||ui.agentRefreshing?'spinner':'');
  const tabs=all?`<div class="usage-platforms" role="group" aria-label="用量平台">${available.map(p=>{
    const label=p==='all'?'Nx（所有账号）':platforms[p][0];
    return `<button class="control control--icon" aria-label="${label}" title="${label}" aria-pressed="${p===platform}" data-action="usage-platform" data-value="${p}">${badge(p)}</button>`;
  }).join('')}</div>`:'';
  const overviewEntry=ui.history.at(-1)?.page==='usage'&&ui.history.at(-1)?.scope==='all';
  const personalCard=!all&&withCodex&&account&&!account.archived&&!overviewEntry;
  const header=personalCard?accountCard(account,true,account.email===data.current?'正在使用':'')
    .replace('data-action="refresh-one"','data-action="usage-refresh"').replace('aria-label="刷新此账号额度"','aria-label="刷新个人用量"'):
    `<section class="card current-card detail-overview usage-context ${all?'usage-hero':''}" data-motion-surface="account-context" data-motion-identity="${esc(ui.scope)}"><div class="current-identity detail-profile usage-top"><div class="identity usage-source">${badge(platform,'usage-platform-mark')}<div class="identity-copy"><span class="identity-title"><strong>${esc(title)}</strong></span><small>${esc(sub)}</small></div></div>${refresh}</div>${tabs}</section>`;

  const entries=all&&platform==='all'?local?.costs:cumulative&&all?cumulative.costs:stats.flatMap(r=>r.costs);
  const costs=(entries||[]).map(cost=>`<span>${cost.amount==null?'':`${cost.currency==='USD'?'订阅折合':'按量估算'} <b class="mono">${cost.currency==='USD'?'$':'¥'}${esc(cost.amount)}</b>`}</span>`).filter(s=>s!=='<span></span>');
  const unpriced=[...new Set((entries||[]).flatMap(r=>r.unpriced_models))];
  if(unpriced.length)costs.push(`<span class="usage-unpriced" title="${esc(unpriced.join('、'))}">${costs.length?'含未定价':'未定价'}</span>`);
  const cached=sum(stats.filter(r=>r.tokens!=null).map(r=>r.cached)),input=sum(stats.filter(r=>r.tokens!=null).map(r=>r.input));
  const rate=cached!==null&&input+cached>0n?Number(cached*1000n/(cached+input))/10:null;
  const decimals=rate===null?'':`${rate.toFixed(1)}%`;
  const breakdown=!all&&detailStats?.tokens!=null?`<div class="usage-breakdown">${metricsRow([
    ['输入','',{value:detailStats.input,format:'tokens'}],
    [`缓存命中${decimals?' '+decimals:''}`,'',{value:detailStats.cached,format:'tokens'}],
    ['输出','',{value:detailStats.output,format:'tokens'}],
  ])}</div>`:'';
  const hero=`<div class="usage-hero"><div class="usage-headline"><div class="eyebrow">累计 Tokens</div>${cumulative?'<small>本机累计</small>':all&&decimals?`<small>缓存命中 <b>${decimals}</b></small>`:''}</div><div class="usage-total mono" data-count-key="usage-total" data-count-value="${math.count(totalValue)??''}" data-count-format="tokens" aria-label="${math.exact(totalValue)} Tokens">${countMarkup(totalValue)}</div>${breakdown}${costs.length?`<div class="usage-cost">${costs.join('')}</div>`:''}</div>`;
  const noTimeline=platform==='antigravity'&&selected.some(r=>r.cumulative_only||r.lifetime_tokens==null&&r.quota);
  const {groups,groupLabel,chartStartLabel,chartEndLabel}=math.trendGroups(u,lifetime);
  const max=groups.reduce((m,g)=>g.tokens>m?g.tokens:m,1n);
  const bars=(!noTimeline&&(daily.length||withCodex&&original)?groups:[]).map(g=>{
    const missing=!g.recorded,partial=g.complete<g.length,isToday=!lifetime&&g.first<=end&&g.last>=end;
    const height=missing?0:Math.max(g.tokens===0n?0:isToday?8:5,Number(g.tokens*10000n/max)/100);
    const range=g.label||`${g.first}${g.first===g.last?'':' — '+g.last}`,tip=`${range} · ${missing?'无记录':math.compactText(g.tokens)+' Tokens'}`;
    return `<i class="trend-bar ${missing?'missing':partial?'partial':g.tokens===0n?'zero':''} ${isToday?'today':''}" style="height:${height}%" tabindex="0" role="img" aria-label="${esc(tip)}" data-float-tip="${esc(tip)}"></i>`;
  }).join('');
  const todayValue=daily.find(d=>d.date===end)?.tokens;
  const todayLabel=todayValue==null?'':` · 今日 <span class="usage-today mono" data-count-key="usage-today" data-count-value="${todayValue}" data-count-format="tokens">${countMarkup(todayValue)}</span>`;
  const chart=`<section class="usage-trend"><div class="usage-chart-heading"><strong>${lifetime?'月度用量':'用量趋势'}</strong><span>${groupLabel}${todayLabel}</span></div><div class="trend" role="group" aria-label="Token 用量趋势">${bars||`<span class="usage-chart-empty">${noTimeline?'该平台暂仅支持累计与实时额度':original||local?'暂无用量记录':'正在读取…'}</span>`}</div><div class="trend-labels"><span>${noTimeline?'':chartStartLabel||''}</span><span>${noTimeline?'':chartEndLabel||''}</span></div></section>`;

  const codexWindows=withCodex&&!all?window.NXComponents.displayWindows(account).filter(w=>[300,10080].includes(w.duration_mins)):[];
  const quota=withCodex?codexWindows.length?{updated_at:account.fetched_at,groups:[{name:'',buckets:codexWindows.map(w=>({
    window:w.duration_mins===300?'5h':'weekly',remaining_fraction:1-w.used/100,reset_time:new Date(w.resets_at*1000).toISOString(),
  }))}]}:null:detail?.quota;
  const clockOptions={hour:'2-digit',minute:'2-digit',hour12:false};
  function resetLabel(w) {
    const when=w.reset_time?new Date(w.reset_time):null;
    if(!when||Number.isNaN(when.getTime()))return w.remaining_fraction===1?'已满':'';
    const label=when.toLocaleDateString()===today.toLocaleDateString()?when.toLocaleTimeString('zh-CN',clockOptions):
      when.toLocaleDateString('zh-CN',when-today<7*86400000?{weekday:'short'}:{month:'numeric',day:'numeric'});
    return label+' 重置';
  }
  const quotaCard=!all&&!personalCard&&quota?.groups?.length?`<section class="agent-quota" aria-label="实时额度"><div class="agent-quota-heading"><strong>实时额度</strong>${quota.updated_at?`<small>${new Date(quota.updated_at*1000).toLocaleTimeString('zh-CN',clockOptions)} 更新</small>`:''}</div>${quota.groups.map(g=>
    `<div class="agent-quota-group">${g.name?`<strong>${esc(g.name)}</strong>`:''}<div class="agent-quota-windows">${g.buckets.map(w=>{
      const pct=Math.min(100,Math.max(0,w.remaining_fraction*100));
      return `<div class="agent-quota-window ${pct<=20?'danger':''}"><div><span>${w.window==='5h'?'5h':'周'}</span> <b class="mono">${Number(pct.toFixed(1))}%</b><small>${esc(resetLabel(w))}</small></div><div class="agent-meter"><i style="width:${pct}%"></i></div></div>`;
    }).join('')}</div></div>`).join('')}</section>`:'';

  const models=detailStats?.models||[],modelTotal=math.count(detailStats?.tokens)||0n;
  const modelBlock=!all&&models.length?`<section class="usage-models"><h3>模型分布</h3>${models.map(m=>{
    const pct=modelTotal?Number(BigInt(m.tokens)*1000n/modelTotal)/10:0;
    return `<div class="usage-model"><strong title="${esc(m.name)}">${esc(m.name)}</strong><span class="mono">${countMarkup(m.tokens)} <small>${pct.toFixed(1)}%</small></span><div class="agent-meter"><i style="width:${pct}%"></i></div></div>`;
  }).join('')}</section>`:'';
  let lower;
  if(all){
    const rows=[
      ...(withCodex?(ui.usage?.rows||[]).map(r=>({account:data.accounts.find(a=>a.email===r.email)||r,id:r.email,
        platform:'codex',archived:r.archived,periodValue:lifetime?(r.included?r.tokens:null):r.period_tokens})):[]),
      ...selected.map(r=>({id:'agent:'+r.id,platform:r.platform,label:r.name,periodValue:r.tokens,fallback:r.cumulative_only?r.lifetime_tokens:null,
        note:r.cumulative_only&&!lifetime?'本机累计':r.tokens==null&&r.quota?'实时额度':''})),
    ].sort((a,b)=>{const diff=(math.count(b.periodValue)??-1n)-(math.count(a.periodValue)??-1n);return diff<0n?-1:diff>0n?1:0;});
    const markup=rows.map(r=>{
      const isCodex=r.platform==='codex',label=isCodex?name(r.account):r.label;
      const sub=isCodex?`${plan(r.account.plan)}${platform==='all'?' · Codex':''}`:
        ({antigravity:'Antigravity',dsh:'DeepSeek · 本机',claude:'Claude Code'})[r.platform];
      const value=math.count(r.periodValue??r.fallback),share=value!==null&&totalValue>0n?Number(value*1000n/totalValue)/10:null;
      return `<button class="account-usage-row usage-account${r.archived?' archived':''}" data-platform="${r.platform}" data-action="usage-account" data-email="${esc(r.id)}">${isCodex?avatar(r.account):badge(r.platform,'avatar')}<span class="identity-copy"><strong>${esc(label)}${r.archived?' <span class="archive-mark">· 已归档</span>':''}</strong><small>${esc(sub)}</small></span><span class="usage-number mono" data-count-key="${esc(r.id)}" data-count-value="${value??''}" data-count-format="tokens">${countMarkup(value)}<small>${r.note||(share==null?'查看详情':share.toFixed(1)+'%')}</small></span>${icon('chevron')}</button>`;
    }).join('');
    lower=`<section class="usage-accounts"><div class="section-title"><h3>分账号用量</h3></div><div class="account-usage-list" aria-label="分账号用量列表">${markup||'<div class="inline-empty">暂无账号记录</div>'}</div></section>`;
  } else {
    const legacy=withCodex?metricsRow([
      ['单日峰值','',{value:lifetime?summary.peakDailyTokens:daily.length?daily.reduce((m,d)=>math.count(d.tokens)>m?math.count(d.tokens):m,0n):null,format:'tokens'}],
      ['连续使用','',{value:summary.currentStreakDays,format:'days'}],
      ['日均用量','',{value:daily.length?sum(daily.map(d=>d.tokens))/BigInt(daily.length):null,format:'tokens'}],
    ]):'';
    const back=ui.history.at(-1)?.page==='usage'&&ui.history.at(-1).scope==='all';
    lower=`<section class="usage-account-details">${modelBlock}${legacy}</section><button class="control usage-bottom-back" data-action="usage-all">${back?icon('back')+'<span class="usage-bottom-back-label">返回总览</span>':'<span class="usage-bottom-back-label">全部账号</span>'+icon('chevron')}</button>`;
  }
  return header+quotaCard+filters+`<section class="usage-summary" aria-label="用量统计">${hero}${chart}</section>`+lower+'<div id="float-tip" class="float-tip" hidden></div>';
};
