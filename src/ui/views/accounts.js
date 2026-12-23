/* Pure view: state in, HTML out. */
'use strict';
window.NXViews ??= {};
window.NXViews.accounts = context => {
  const {data,ui,esc,icon,name,plan,duration,resetTitle,compactReset,quotaValue,resetValue,segmented,remaining} = context;
  function quotaOverviewContent(){
    const sorted=[...data.accounts].sort((a,b)=>{
      if(ui.quotaScope==='relay'&&ui.quotaMetric==='quota'){
        const order=data.relay_order||[],ai=order.indexOf(a.email),bi=order.indexOf(b.email);
        return (ai<0?Infinity:ai)-(bi<0?Infinity:bi) || name(a).localeCompare(name(b),'zh-CN');
      }
      const minutes=ui.quotaScope==='week'?10080:300;
      if(ui.quotaMetric==='time')return resetValue(a,minutes)-resetValue(b,minutes) || name(a).localeCompare(name(b),'zh-CN');
      return quotaValue(b,minutes)-quotaValue(a,minutes) || name(a).localeCompare(name(b),'zh-CN');
    });
    const rows=sorted.map(a=>{
      const windows=window.NXComponents.displayWindows(a).slice(0,2).map(w=>`<span class="quota-overview-window ${100-w.used<=10?'danger':''}" data-window-minutes="${esc(duration(w))}"><em>${esc(w.label)}</em><strong class="mono">${remaining(w)}%</strong><small class="reset mono" data-reset="${w.resets_at}" data-reset-compact title="${esc(resetTitle(w.resets_at))}">${compactReset(w.resets_at)}</small></span>`).join('');
      return `<button class="quota-overview-row" data-action="detail" data-email="${esc(a.email)}">${window.NXComponents.avatar(a)}<span class="quota-overview-main"><span class="identity-title"><strong title="${esc(name(a))}">${esc(name(a))}</strong><span class="badge">${esc(plan(a.plan))}</span>${a.email===data.current?'<span class="current-chip">当前</span>':''}</span><span class="quota-overview-windows">${windows||'<span class="muted small">额度暂不可用</span>'}</span></span>${icon('chevron')}</button>`;
    }).join('');
    const metrics=[['quota','额度'],['time','时间']],scopes=[['relay','接力'],['five','5h'],['week','周']];
    return `<div class="quota-overview-toolbar">${segmented({label:'排序依据',action:'quota-metric',options:metrics,value:ui.quotaMetric,className:'quota-metric'})}${segmented({label:'额度窗口',action:'quota-scope',options:scopes,value:ui.quotaScope,className:'quota-scope'})}</div><div class="quota-overview-list" data-motion-list="quota">${rows||'<div class="empty"><h3>暂无账号</h3></div>'}</div>`;
  }
  return quotaOverviewContent()+window.NXViews.providerAccounts(context,true);
};

window.NXViews.providerAccounts = ({data,ui,esc},manage=false) => {
  const rows=data.provider_accounts||[];
  if(!manage&&!rows.length)return '';
  const titles={deepseek:'DeepSeek',moonshot:'Moonshot',copilot:'GitHub Copilot'};
  const status={pending:'待刷新',reauthorize:'需要重新绑定',rate_limited:'请求受限',
    forbidden:'权限不足',identity_mismatch:'账号不匹配',unavailable:'刷新失败',vault:'凭据不可用',
    disconnected:'已解绑',unsupported_platform:'平台暂不支持'};
  const control=(action,label,id='',disabled=false)=>`<button class="control control--small secondary" data-action="${action}" data-email="${esc(id)}" ${disabled?'disabled':''}>${label}</button>`;
  const list=rows.map(row=>{
    const snapshot=row.snapshot,billing=snapshot?.billing;
    const values=snapshot?.wallets.map(w=>formatBillingMoney(w.available)).join(' · ');
    const time=snapshot?.captured_at?new Date(snapshot.captured_at*1000).toLocaleString('zh-CN',{month:'numeric',day:'numeric',hour:'2-digit',minute:'2-digit'}):'';
    const state=row.refreshing?'正在刷新':status[row.status]||'';
    return `<div class="provider-row"><div class="identity-copy"><strong>${esc(titles[row.provider]||row.provider)}</strong><small>${esc(row.account)}${row.provider==='moonshot'?(row.region==='cn'?' · 中国':' · 国际'):''}</small></div>
      <div class="provider-value mono">${esc(values||formatBillingMoney(billing?.net_amount))}<small>${esc([billing?'本期净账单':snapshot?'可用余额':'',snapshot?.available_for_api===false?'API 不可用':'',snapshot?.delayed?'账务延迟':'',snapshot?.stale?'上次记录':'',time,state].filter(Boolean).join(' · '))}</small>${billing?.net_credits!=null?`<small>${esc(billing.net_credits)} AI credits</small>`:''}</div>
      <div class="provider-actions">${control('provider-refresh','刷新',row.id,row.refreshing)}
      ${manage?ui.providerConfirm===row.id?control('provider-unbind-confirm','确认解绑',row.id)+control('provider-unbind','取消',row.id):control('provider-unbind','解绑',row.id):''}</div></div>`;
  }).join('');
  const form=manage&&ui.providerForm?`<form class="provider-form" id="provider-bind-form" autocomplete="off">
    <label>厂商<select id="provider-choice" class="field" name="provider"><option value="deepseek">DeepSeek</option><option value="moonshot">Moonshot</option><option value="copilot">GitHub Copilot</option></select></label>
    <label data-provider-region hidden>地区<select id="provider-region" class="field" name="region"><option value="cn">中国</option><option value="intl">国际</option></select></label>
    <label><span data-provider-account>账号名称</span><input id="provider-account" class="field" name="account" maxlength="64" required></label>
    <label><span data-provider-credential>API Key</span><input id="provider-credential" class="field" name="credential" type="password" maxlength="4096" autocomplete="off" required></label>
    <button type="submit" class="control control--small primary">绑定</button></form>`:'';
  return `<section class="usage-accounts provider-section"><div class="section-title"><h3>厂商账号</h3>${manage?control('provider-form',ui.providerForm?'取消':'绑定账号'):control('quota-overview','管理')}</div>
    ${form}${list?`<div class="account-usage-list">${list}</div>`:''}</section>`;
};

function formatBillingMoney(value) {
  if(!value)return '—';
  const [whole,fraction='']=String(value.amount).split('.');
  const amount=whole+'.'+fraction.padEnd(2,'0');
  return (value.currency==='USD'?'USD ':'CNY ')+amount;
}

window.NXViews.providerSavings = ({data,ui,esc}) => {
  const account=data.accounts.find(a=>a.email===ui.scope);
  const agent=ui.agentUsage?.rows?.find(row=>'agent:'+row.id===ui.scope);
  if(!(account&&account.plan!=='free')&&agent?.platform!=='antigravity')return '';
  const s=ui.providerSavings?.account===ui.scope?ui.providerSavings.result:null;
  const net=s?.difference?.amount;
  const label=net?.startsWith('-')?'订阅多支出':'相当于省了多少';
  const coverage=s?.status==='partial'?[BigInt(s.observed_tokens)>0n?
    `已定价 ${(BigInt(s.priced_tokens)*100n/BigInt(s.observed_tokens)).toString()}% 已观测 Token`:'',
    s.sampled?'样本估值':'',s.unknown_token_fields?'部分 Token 字段缺失':'',
    s.unmatched_records?`${s.unmatched_records} 条记录未匹配价表`:''].filter(Boolean).join(' · '):'';
  const diff=formatBillingMoney(net?.startsWith('-')?{...s.difference,amount:net.slice(1)}:s?.difference);
  return `<section class="usage-accounts provider-section"><div class="section-title"><h3>订阅成本</h3>
    <label class="control control--small secondary provider-import">导入账期<input type="file" accept="application/json,.json" data-provider-statement aria-label="导入账期"></label></div>
    <div class="account-usage-list provider-estimate">
      <div><span>API 等价折算</span><strong class="mono">${esc(formatBillingMoney(s?.api_equivalent))}</strong></div>
      <div><span>${label}${s?.difference_scope==='covered'?'（已覆盖部分）':''}</span><strong class="mono">${esc(diff)}</strong></div>
      ${s?.paid?`<div><span>订阅实付</span><strong class="mono">${esc(formatBillingMoney(s.paid))}</strong></div>`:''}
      <small>${esc(s?.start?`${s.start} 至 ${s.end}（不含）${coverage?' · '+coverage:s.status==='unavailable'?' · 暂无可定价用量':''}`:'暂无账期数据')}</small>
    </div></section>`;
};
