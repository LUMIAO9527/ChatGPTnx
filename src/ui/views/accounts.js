/* Pure view: state in, HTML out. */
'use strict';
window.NXViews ??= {};
const accountPlatforms={
  codex:'ChatGPT / Codex',antigravity:'Antigravity',dsh:'DSH',
  claude:'Claude Code',gemini:'Gemini CLI',opencode:'OpenCode',zcode:'ZCode',
  deepseek:'DeepSeek',moonshot:'Moonshot',copilot:'GitHub Copilot'
};
const addPlatforms=['codex','deepseek','moonshot','copilot'];
window.NXViews.addPlatforms=addPlatforms;
const platformRadio=(action,value,label,selected)=>`<button type="button" class="control control--small control--check" role="radio" aria-checked="${selected}" tabindex="${selected?0:-1}" data-action="${action}" data-value="${value}"><span>${label}</span></button>`;

window.NXViews.accountPlatformPicker = ({ui,icon},locked=false) => {
  const selected=ui.addPlatform,open=ui.addPlatformOpen&&!locked;
  return `<div class="account-platform-switch">
    <button type="button" class="control account-platform-trigger" data-action="toggle-account-platform"
      aria-label="切换平台（${accountPlatforms[selected]}）" title="切换平台"
      aria-expanded="${open}" aria-controls="account-platform-options" ${locked?'disabled':''}>
      ${window.NXAgentMark(selected)}${icon('chevron')}
    </button>
    <div id="account-platform-options" class="account-platform-options floating-surface" ${open?'':'inert aria-hidden="true"'}>
      <div class="account-platform-picker" role="radiogroup" aria-label="选择平台">${addPlatforms.map(id=>`
        <button type="button" role="radio" aria-checked="${id===selected}" tabindex="${id===selected?0:-1}"
          data-action="account-platform" data-value="${id}">${window.NXAgentMark(id)}<span>${accountPlatforms[id]}</span>${icon('check')}</button>`).join('')}</div>
    </div>
  </div>`;
};

function localSourceStatus(report,platform) {
  if(report?.available?.[platform])return '已检测到本机数据';
  if(!report||report.pending)return '正在读取本机数据';
  return '暂无本机数据';
}

window.NXViews.providerBinding = context => {
  const {data,ui,esc}=context,provider=ui.addPlatform;
  const copilot=provider==='copilot';
  const rows=(data.provider_accounts||[]).filter(row=>row.provider===provider);
  const control=(action,label,row,disabled=false)=>`<button type="button" class="control control--small" data-action="${action}" data-email="${esc(row.id)}" ${disabled?'disabled':''}>${label}</button>`;
  const list=rows.map(row=>{
    const {values,detail,title}=providerQuota(row);
    const confirm=ui.providerConfirm===row.id;
    return `<div class="provider-management-row"><div class="identity-copy"><strong title="${esc(row.account)}">${esc(row.account)}</strong><small title="${esc(title)}">${esc(values.join(' · '))}${detail?' · '+esc(detail):''}${row.provider==='moonshot'?' · '+(row.region==='cn'?'中国':'国际'):''}</small></div>
      <div class="provider-actions">${confirm?control('provider-unbind-confirm','确认解绑',row)+control('provider-unbind','取消',row):
        control('provider-refresh','刷新',row,row.refreshing)+control('provider-unbind','解绑',row)}</div></div>`;
  }).join('');
  return `<form class="surface-card account-source provider-form" id="provider-bind-form" autocomplete="off">
    <div class="account-source-head"><strong>${accountPlatforms[provider]}</strong>${copilot?`<span>${localSourceStatus(ui.accountSources,provider)}</span>`:''}</div>
    <div class="provider-form-fields">
      ${provider==='moonshot'?`<div class="form-row"><span id="provider-region-label">地区</span><div class="provider-regions" role="radiogroup" aria-labelledby="provider-region-label">${[['cn','中国'],['intl','国际']].map(([id,label])=>platformRadio('provider-region',id,label,id===ui.providerRegion)).join('')}</div></div>`:''}
      <label class="form-row" for="provider-account"><span>${copilot?'GitHub 用户名':'账号名称'}</span><input id="provider-account" class="field field--inline field--regular" name="account" maxlength="64" placeholder="${copilot?'用户名':'输入名称'}" required></label>
      <label class="form-row" for="provider-credential"><span>${copilot?'访问令牌':'API Key'}</span><input id="provider-credential" class="field field--inline field--regular" name="credential" type="password" maxlength="4096" autocomplete="off" placeholder="${copilot?'Fine-grained PAT':'输入 API Key'}" required></label>
    </div>
    ${copilot?'<p>绑定账单需要有 Plan 读取权限的令牌。</p>':''}</form>
    ${list?`<section class="provider-management surface-card" aria-label="已绑定账号"><h3>已绑定账号</h3>${list}</section>`:''}`;
};

function quotaBadge(esc, membership) {
  return membership?`<span class="badge" title="${esc(membership)}">${esc(membership)}</span>`:'';
}

function quotaSourceCard(context,{platform,membership,account,values,detail,title=detail}) {
  const {esc}=context;
  return `<div class="quota-source-row surface-card" data-platform="${esc(platform)}">${window.NXAgentMark(platform,'avatar')}
    <div class="quota-overview-main"><span class="identity-title"><strong title="${esc(account)}">${esc(account)}</strong>${quotaBadge(esc,membership)}</span>
      <div class="quota-source-values" title="${esc(title)}">${values.map(value=>`<strong class="mono">${esc(value)}</strong>`).join('<span aria-hidden="true"> · </span>')}${detail?`<small>${esc(detail)}</small>`:''}</div></div></div>`;
}

function localQuotaSources(rows) {
  return rows.flatMap(row=>{
    const label=accountPlatforms[row.platform];
    if(!label)return [];
    const values=(row.wallets||[]).map(formatBillingMoney);
    const groups=row.quota?.groups||[];
    for(const group of groups){
      const buckets=group.buckets.filter(bucket=>Number.isFinite(bucket.remaining_fraction)).map(bucket=>
        `${{weekly:'周',mcp:'MCP'}[bucket.window]||bucket.window} ${Math.min(100,Math.max(0,Number((bucket.remaining_fraction*100).toFixed(1))))}%`);
      if(buckets.length)values.push([group.name,...buckets].filter(Boolean).join(' '));
    }
    const status={reauth:'需重新授权',failed:'查询失败','signed-out':'未登录'}[row.wallet_status];
    if(!values.length&&!status)return [];
    return [{row,platform:row.platform,membership:row.plan||(row.wallets?.length?'按量':''),account:row.name||label,
      values:values.length?values:['—'],detail:status||(row.stale||row.quota?.stale||row.active===false?'上次记录':'')}];
  });
}

const quotaWindows=[['5h','5h'],['weekly','周']];

function quotaPool(accounts,local,duration) {
  const groups=new Map(),participants=new Set();
  function add(account,platform,name,window,fraction) {
    if(!quotaWindows.some(([id])=>id===window)||!Number.isFinite(fraction))return;
    const key=`${platform}:${name}`;
    if(!groups.has(key))groups.set(key,{platform,name,windows:new Map()});
    const {windows}=groups.get(key);
    if(!windows.has(window))windows.set(window,new Map());
    const fractions=windows.get(window);
    if(!fractions.has(account))fractions.set(account,Math.min(1,Math.max(0,fraction)));
    participants.add(account);
  }
  for(const a of accounts){
    if(a.ok!==true||a.archived||a.quota_legacy||a.quota_retained)continue;
    const {displayWindows,historicalWindow}=window.NXComponents;
    for(const w of displayWindows(a)){
      if(!historicalWindow(w))add(a,'codex','',({300:'5h',10080:'weekly'})[duration(w)],(100-w.used)/100);
    }
  }
  for(const row of local){
    if(row.archived||row.stale||row.quota?.stale)continue;
    for(const group of row.quota?.groups||[]){
      for(const bucket of group.buckets){
        if(bucket.reset_time&&Date.parse(bucket.reset_time)<=Date.now())continue;
        add(row,row.platform,group.name||'',bucket.window,bucket.remaining_fraction);
      }
    }
  }
  return {groups:[...groups.values()],count:participants.size};
}

function quotaPercentage(fractions) {
  if(!fractions)return null;
  return Number(([...fractions.values()].reduce((sum,value)=>sum+value,0)*100/fractions.size).toFixed(1));
}

function moneyTotals(values) {
  // The provider bridge serializes decimal amounts with up to 12 fractional digits.
  const scale=1_000_000_000_000n,totals=new Map();
  for(const value of values){
    if(!value||!['CNY','USD'].includes(value.currency))continue;
    const match=/^(-?)(\d+)(?:\.(\d{1,12}))?$/.exec(String(value.amount));
    if(!match)continue;
    const [_,sign,whole,fraction='']=match;
    const amount=(BigInt(whole)*scale+BigInt(fraction.padEnd(12,'0')))*(sign?-1n:1n);
    totals.set(value.currency,(totals.get(value.currency)||0n)+amount);
  }
  return [...totals].sort(([a],[b])=>a.localeCompare(b)).map(([currency,amount])=>{
    const absolute=amount<0n?-amount:amount;
    const fraction=String(absolute%scale).padStart(12,'0').replace(/0+$/,'').padEnd(2,'0');
    return formatBillingMoney({currency,amount:`${amount<0n?'-':''}${absolute/scale}.${fraction}`});
  });
}

function quotaSort({ui,icon}) {
  const {quotaSortOpen:open,quotaMetric,quotaScope}=ui;
  const choices=(label,action,options,value)=>`<div class="quota-sort-row" role="group" aria-label="${label}">
    <span aria-hidden="true">${label}</span>${options.map(([id,text])=>`<button type="button" class="control quota-sort-choice"
      data-action="${action}" data-value="${id}" aria-pressed="${id===value}">${text}</button>`).join('')}</div>`;
  return `<div class="quota-sort">
    <button type="button" class="control control--icon quota-sort-trigger" data-action="toggle-quota-sort"
      aria-label="排序" title="排序" aria-expanded="${open}" aria-controls="quota-sort-options">${icon('sort')}</button>
    <div id="quota-sort-options" class="quota-sort-options floating-surface" ${open?'':'hidden'}>
      ${choices('排序依据','quota-metric',[['quota','额度'],['time','时间']],quotaMetric)}
      ${choices('额度窗口','quota-scope',[['relay','接力'],['five','5h'],['week','周']],quotaScope)}
    </div></div>`;
}

function quotaSummaryCard(context,platform,accounts,providers,local) {
  const {esc,duration}=context;
  const all=platform==='all';
  const {groups,count}=quotaPool(accounts,local,duration);
  const balances=moneyTotals([
    ...providers.filter(row=>row.status==='fresh'&&!row.snapshot?.stale&&!row.snapshot?.billing)
      .flatMap(row=>row.snapshot?.wallets?.map(wallet=>wallet.available)||[]),
    ...local.filter(row=>!row.archived&&!row.stale&&row.wallet_status==='ready').flatMap(row=>row.wallets||[])
  ]);
  const windows=groups.filter(group=>!all||group.platform==='codex').map(({name,windows})=>`<div class="quota-summary-group">
    ${name?`<small>${esc(name)}</small>`:''}
    <div class="quota-bars duo">${quotaWindows.map(([id,label])=>{
      const percentage=quotaPercentage(windows.get(id));
      return `<div data-summary-window="${id}" class="${percentage!==null&&percentage<=10?'low':''}">
        <div class="quota-bar-head"><span class="quota-label">${label} 剩余</span><b class="mono">${percentage===null?'—':percentage+'%'}</b></div>
        <div class="track" aria-hidden="true"><span style="width:${percentage??0}%"></span></div>
      </div>`;
    }).join('')}</div></div>`).join('');
  const localWindows=all?groups.filter(group=>group.platform!=='codex').map(({platform,name,windows})=>{
    const source=[accountPlatforms[platform],name].filter(Boolean).join(' · ');
    return `<div class="quota-summary-local" data-platform="${esc(platform)}"><small title="${esc(source)}">${esc(source)}</small>
      ${quotaWindows.map(([id,label])=>{
        const percentage=quotaPercentage(windows.get(id));
        return `<span data-summary-window="${id}">${percentage===null?'':`<small>${label}</small> <b class="mono">${percentage}%</b>`}</span>`;
      }).join('')}</div>`;
  }).join(''):'';
  return `<section class="quota-summary surface-card" aria-label="综合额度换算">
    <div class="quota-summary-head"><strong>综合额度换算</strong>${count?`<small>共 ${count} 个账号</small>`:''}${all||platform==='codex'?quotaSort(context):''}</div>
    ${windows}
    ${localWindows}
    ${balances.length?`<div class="quota-summary-money"><small>可用余额</small><strong class="mono">${esc(balances.join(' · '))}</strong></div>`:''}
    ${!windows&&!localWindows&&!balances.length?'<small>暂无可汇总额度</small>':''}
  </section>`;
}

window.NXViews.accounts = context => {
  const {data,ui,esc,icon,name,plan,duration,resetTitle,compactReset,quotaValue,resetValue,remaining} = context;
  function quotaOverviewContent(){
    const providers=data.provider_accounts||[],local=localQuotaSources(ui.accountSources?.rows||[]);
    const ordered=[...new Set(['antigravity','deepseek','moonshot','copilot',...Object.keys(accountPlatforms)])];
    const sources=new Set([...providers.map(row=>row.provider),...local.map(source=>source.platform)]);
    const platforms=['all','codex',...ordered.filter(id=>id!=='codex'&&sources.has(id))];
    const platform=platforms.includes(ui.quotaPlatform)?ui.quotaPlatform:'all';
    const all=platform==='all',accept=id=>all||id===platform;
    const selectedProviders=providers.filter(row=>accept(row.provider));
    const selectedLocal=local.filter(row=>accept(row.platform));
    const sorted=(accept('codex')?[...data.accounts]:[]).sort((a,b)=>{
      if(ui.quotaScope==='relay'&&ui.quotaMetric==='quota'){
        const order=data.relay_order||[],ai=order.indexOf(a.email),bi=order.indexOf(b.email);
        return (ai<0?Infinity:ai)-(bi<0?Infinity:bi) || name(a).localeCompare(name(b),'zh-CN');
      }
      const minutes=ui.quotaScope==='week'?10080:300;
      if(ui.quotaMetric==='time')return resetValue(a,minutes)-resetValue(b,minutes) || name(a).localeCompare(name(b),'zh-CN');
      return quotaValue(b,minutes)-quotaValue(a,minutes) || name(a).localeCompare(name(b),'zh-CN');
    });
    const rows=sorted.map(a=>{
      const {displayWindows,historicalWindow,quotaStatus,quotaPlaceholder}=window.NXComponents;
      const status=quotaStatus(a);
      const windows=displayWindows(a).slice(0,2).map(w=>`<span class="quota-overview-window ${historicalWindow(w)?'quota-history':100-w.used<=10?'danger':''}" data-window-minutes="${esc(duration(w))}"><em>${esc(w.label)}</em><strong class="mono">${remaining(w)}%</strong><small class="reset mono" data-reset="${w.resets_at}" data-reset-compact title="${esc(resetTitle(w.resets_at))}">${compactReset(w.resets_at)}</small></span>`).join('');
      return `<button class="quota-overview-row surface-card" data-platform="codex" data-action="detail" data-email="${esc(a.email)}">${window.NXAgentMark('codex','avatar')}<span class="quota-overview-main"><span class="identity-title"><strong title="${esc(name(a))}">${esc(name(a))}</strong>${quotaBadge(esc,a.plan&&a.plan!=='unknown'?plan(a.plan):'')}${a.email===data.current?'<span class="current-chip">当前</span>':''}</span><span class="quota-overview-windows" ${windows&&status?`title="${esc(status)}"`:''}>${windows||`<span class="muted small">${esc(quotaPlaceholder(a))}</span>`}</span></span>${icon('chevron')}</button>`;
    }).join('');
    const providerCards=selectedProviders.map(row=>quotaSourceCard(context,{
      ...providerQuota(row),platform:row.provider,membership:row.plan||row.snapshot?.plan||
        (row.provider==='deepseek'||row.provider==='moonshot'?'按量':''),account:row.account
    })).join('');
    const cards=rows+providerCards+selectedLocal.map(source=>quotaSourceCard(context,source)).join('');
    const filters=platforms.map(id=>{
      const label=id==='all'?'全部账号':accountPlatforms[id];
      return `<button type="button" class="control control--icon quota-platform-filter" data-action="quota-platform"
        data-value="${id}" aria-pressed="${id===platform}" aria-label="${label}" title="${label}">${id==='all'?context.brandMark():window.NXAgentMark(id)}</button>`;
    }).join('');
    const rail=`<div class="quota-platform-rail" role="group" aria-label="按平台筛选">${filters}</div>`;
    const summary=quotaSummaryCard(context,platform,sorted,selectedProviders,selectedLocal.map(source=>source.row));
    const body=summary+`<div class="quota-overview-list" data-motion-list="quota">${cards||'<div class="empty surface-card"><h3>暂无账号</h3></div>'}</div>`;
    return {rail,body};
  }
  return quotaOverviewContent();
};

function providerQuota(row) {
  const status={pending:'待刷新',reauthorize:'需要重新绑定',rate_limited:'请求受限',
    forbidden:'权限不足',identity_mismatch:'账号不匹配',unavailable:'刷新失败',vault:'凭据不可用',
    disconnected:'已解绑',unsupported_platform:'平台暂不支持'};
  const snapshot=row.snapshot,billing=snapshot?.billing;
  const values=(billing?[billing.net_amount]:snapshot?.wallets?.map(w=>w.available)||[]).map(formatBillingMoney);
  if(billing?.net_credits!=null)values.push(billing.net_credits+' credits');
  const captured=snapshot?.captured_at?new Date(snapshot.captured_at*1000):null;
  const time=captured?.toLocaleTimeString('zh-CN',{hour:'2-digit',minute:'2-digit'});
  const prior=billing&&billing.current_period!==true?(billing.start?billing.start.slice(0,7)+' 账单':'上次账单'):'';
  const state=row.refreshing?'正在刷新':status[row.status]||'';
  const detail=[prior,state].filter(Boolean).join(' · ')||(snapshot?.available_for_api===false?'API 不可用':snapshot?.stale?'上次记录':time?time+' 更新':'');
  const title=[billing?.start&&billing?.end?`${billing.start}–${billing.end}（不含）`:snapshot&&!billing?'可用余额':'',
    captured?.toLocaleString('zh-CN'),snapshot?.delayed?'账务延迟':'',state].filter(Boolean).join(' · ');
  return {values:values.length?values:['—'],detail,title};
}

window.NXViews.providerAccounts = ({data,esc}) => {
  const rows=data.provider_accounts||[];
  if(!rows.length)return '';
  const list=rows.map(row=>{
    const {values,detail,title}=providerQuota(row);
    return `<div class="provider-row"><div class="identity-copy"><strong>${esc(accountPlatforms[row.provider]||row.provider)}</strong><small>${esc(row.account)}${row.provider==='moonshot'?(row.region==='cn'?' · 中国':' · 国际'):''}</small></div>
      <div class="provider-value mono" title="${esc(title)}">${values.map(value=>`<span>${esc(value)}</span>`).join(' · ')}<small>${esc(detail)}</small></div>
      <div class="provider-actions"><button type="button" class="control control--small" data-action="provider-refresh" data-email="${esc(row.id)}" ${row.refreshing?'disabled':''}>刷新</button></div></div>`;
  }).join('');
  return `<section class="usage-accounts provider-section"><div class="section-title"><h3>账单账号</h3><button type="button" class="control control--small" data-action="manage-provider" data-value="${esc(rows[0].provider)}">管理</button></div>
    <div class="account-usage-list">${list}</div></section>`;
};

function formatBillingMoney(value) {
  if(!value)return '—';
  const raw=String(value.amount),negative=raw.startsWith('-');
  const [whole,fraction='']=(negative?raw.slice(1):raw).split('.');
  return (negative?'−':'')+(value.currency==='USD'?'$':'¥')+whole+'.'+fraction.padEnd(2,'0');
}

function savingsCaption(s) {
  if(!s?.start)return '暂无账期数据';
  const short=date=>date.slice(5).replace('-','/');
  const range=short(s.start)+'–'+short(s.end);
  if(s.status!=='partial'&&s.status!=='unavailable')return range;
  const unattributed=BigInt(s.unattributed_tokens??'0');
  const compact=new Intl.NumberFormat('zh-CN',{notation:'compact',maximumFractionDigits:1});
  const unknown=unattributed>0n?' · '+compact.format(unattributed)+' 归属未知':s.unattributed_records?' · 归属待确认':'';
  if(s.status==='unavailable')return range+' · 暂无可定价用量'+unknown;
  const observed=BigInt(s.observed_tokens??'0');
  const share=s.unattributed_tokens!=null&&observed>0n?BigInt(s.priced_tokens)*100n/observed:null;
  const coverage=share===null?'部分估值':share===100n?'100% 已知量定价':share+'% 已定价估值';
  return range+' · '+coverage+unknown;
}

window.NXViews.providerSavings = ({data,ui,esc}) => {
  const account=data.accounts.find(a=>a.email===ui.scope);
  const agent=ui.agentUsage?.rows?.find(row=>'agent:'+row.id===ui.scope);
  if(!(account&&account.plan!=='free')&&agent?.platform!=='antigravity')return '';
  const s=ui.providerSavings?.account===ui.scope?ui.providerSavings.result:null;
  const minimum=s?.minimum_savings;
  const net=minimum?null:s?.difference?.amount;
  const label=net?.startsWith('-')?'订阅多支出':'相当于省了多少';
  const diff=minimum?'至少省 '+formatBillingMoney(minimum):formatBillingMoney(net?.startsWith('-')?{...s.difference,amount:net.slice(1)}:s?.difference);
  const coverageTitle=s?.start?[
    `${s.start}–${s.end}（不含）`,s.status==='partial'&&s.unattributed_tokens!=null?'分母含订阅覆盖及归属未知的已知 Token':'',
    s.sampled?'账期样本':'',s.unknown_token_fields?'有 Token 计数缺失':'',
    s.unmatched_records?`${s.unmatched_records} 条未匹配单价`:''
  ].filter(Boolean).join(' · '):'';
  return `<section class="usage-accounts provider-section"><div class="section-title"><h3>订阅成本</h3>
    <label class="control control--small secondary provider-import">导入账期<input type="file" accept="application/json,.json" data-provider-statement aria-label="导入账期"></label></div>
    <div class="account-usage-list provider-estimate">
      <div><span>API 等价折算</span><strong class="mono">${esc(formatBillingMoney(s?.api_equivalent))}</strong></div>
      <div><span>${label}${!minimum&&s?.difference_scope==='covered'?'（已覆盖部分）':''}</span><strong class="mono">${esc(diff)}</strong></div>
      ${s?.paid?`<div><span>订阅实付</span><strong class="mono">${esc(formatBillingMoney(s.paid))}</strong></div>`:''}
      <small title="${esc(coverageTitle)}">${esc(savingsCaption(s))}</small>
    </div></section>`;
};
