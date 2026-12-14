/* Relay page rendering, navigation, and cancellable bridge coordination. */
'use strict';
(() => {
  const config = window.NX_CONFIG;
  const math = window.NXMath;
  const {readEpoch, coalescedRefresh, focusKey, restoreFocus, captureScroll, restoreScroll, patchHTML} = window.NXRuntime;
  const navigation = readEpoch();
  const poll = coalescedRefresh(performPoll);
  // The desktop shell keeps no browser storage between launches, so the home
  // mode and the first-scan flag are persisted through backend settings.
  // localStorage stays the offline fallback for the standalone demo panel.
  const modeKey='nx.home.'+(config.demo?'demo':'desktop'),scanKey=modeKey+'.scanned';
  const localRead=key=>{try { return localStorage.getItem(key); } catch { return null; }};
  const localWrite=(key,value)=>{try { localStorage.setItem(key,value); } catch {}};
  const storedMode=localRead(modeKey),storedScan=localRead(scanKey);
  let multi=storedMode==='multi',homeTransition;
  let scanned=storedScan==='1',scanning=false;
  let modeKnown=storedMode!==null,scanKnown=storedScan!==null;
  // Only a first load without browser storage adopts the persisted settings, so
  // a mode the user just clicked is never reverted by a late read.
  function adoptHomeSettings(settings) {
    let changed=false;
    if(!modeKnown){
      modeKnown=true;
      const stored=settings?.home_mode;
      if((stored==='multi')!==multi&&(stored==='multi'||stored==='chatgpt')){multi=stored==='multi';changed=true;}
    }
    if(!scanKnown){
      scanKnown=true;
      if(settings?.home_scanned===true&&!scanned){scanned=true;changed=true;}
    }
    return changed;
  }
  function saveHomeMode() {
    localWrite(modeKey,multi?'multi':'chatgpt');
    preferences.set('home_mode',multi?'multi':'chatgpt');
  }
  function saveHomeScan() {
    localWrite(scanKey,scanned?'1':'0');
    preferences.set('home_scanned',scanned);
  }

  async function scanHome() {
    if(scanning)return;
    scanning=true;
    renderHome();
    try {
      // A forced read starts the collectors. Subsequent reads only check their cache.
      let report=await api('read_agent_usage',30,'all',null,true,false);
      for(let i=0;report?.pending&&i<60;i++){
        await new Promise(resolve=>setTimeout(resolve,1000));
        report=await api('read_agent_usage',30,'all',null,false,false);
      }
      if(!Array.isArray(report?.rows)||report.pending)throw new Error('暂未取得扫描结果，请稍后刷新');
      if(!ui.page){ui.agentUsage=report;ui.agentUsageDays=30;}
      scanned=true;
      saveHomeScan();
    } catch(error) {
      notify(error.message||'扫描失败，请重试');
    } finally {
      scanning=false;
      renderHome();
    }
  }
  function scanGuide() {
    const label=scanning?'正在扫描…':'一键扫描本机 Agent';
    return `<section class="card mq-card mq-guide" aria-busy="${scanning}">
      <strong>发现更多 Agent</strong>
      <p>自动发现本机已登录 Agent 的额度和余额。</p>
      ${actionButton({action:'home-scan',content:icon('refresh',scanning?'spinner':'')+label,tone:'primary',attrs:scanning?'disabled':''})}
    </section>`;
  }
  // Cached agent reports are untrusted: only a number or a non-blank numeric
  // string carries a quota. null, whitespace, arrays, objects and booleans are
  // unknown, so a real 0 stays 0% while everything else renders as —.
  const quotaNumber=value=>typeof value==='number'?value:
    typeof value==='string'&&value.trim()!==''?Number(value):NaN;
  function meter(label,value,time) {
    const number=quotaNumber(value);
    const pct=Number.isFinite(number)?Math.max(0,Math.min(100,Math.round(number))):null;
    return `<span class="mq-meter ${pct!==null&&pct<=20?'low danger':''}" title="${esc(label)} · ${time?'重置 '+compactReset(time):'重置时间未知'}"><em>${esc(label)}</em><span class="track"><span style="width:${pct||0}%"></span></span><b>${pct===null?'—':pct+'%'}</b></span>`;
  }
  function chatMeters(a) {
    return displayWindows(a).slice(0,2).map(w=>meter(w.label,remaining(w),w.resets_at)).join('')||'暂无额度';
  }
  const chatMark=`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linejoin="round">
    ${Array.from({length:6},(_,i)=>`<path transform="rotate(${i*60} 12 12)" d="M12 8.5 5.94 12V7.5a5.9 5.9 0 0 1 11.02-2.93"/>`).join('')}</svg>`;
  const homeLabels={codex:'ChatGPT',antigravity:'Antigravity',dsh:'DeepSeek Harness',zcode:'ZCode',
    claude:'Claude Code',opencode:'OpenCode',copilot:'GitHub Copilot CLI',gemini:'Gemini CLI'};
  function platformCard(platform,body,extra='') {
    const mark=platform==='codex'?chatMark:Object.hasOwn(window.NXAgentMarks,platform)?window.NXAgentMarks[platform]:'';
    return `<section class="card mq-card" data-platform="${esc(platform)}">
      <div class="mq-head"><span class="agent-mark" aria-hidden="true">${mark}</span><strong>${esc(homeLabels[platform]||platform)}</strong>${extra}</div>
      ${body}</section>`;
  }
  const compactTokens=new Intl.NumberFormat('en-US',{notation:'compact',maximumFractionDigits:2});
  const money=new Intl.NumberFormat('en-US',{minimumFractionDigits:2,maximumFractionDigits:2});
  function walletRows(r) {
    const route=({tsinghua:'清华',official:'DeepSeek 官方',custom:'自定义'})[r.route];
    const amounts=[...(r.wallets||[]).map(w=>[w.kind==='bonus'?'官方赠金':'官方充值',w]),
      ...(r.balances||[]).map(w=>['API Key',w])];
    const status=({'signed-out':'未登录',failed:'读取失败',pending:'读取中'})[r.wallet_status];
    return (route?`<span class="mq-line">默认推理<b>${route}</b></span>`:'')+
      (status?`<span class="mq-line">官方钱包<small>${status}</small></span>`:'')+
      amounts.map(([label,w])=>{
        const amount=quotaNumber(w.amount);
        const currency=({CNY:'¥',USD:'$'})[w.currency]||w.currency;
        const value=Number.isFinite(amount)?esc(currency)+money.format(amount):'—';
        return `<span class="mq-line">${label}${w.kind&&status?' · 上次':''}<b>${value}</b></span>`;
      }).join('');
  }
  function agentRow(r) {
    // A malformed cache entry must cost this one row, never the whole panel.
    const element=item=>item!==null&&typeof item==='object';
    const groups=Array.isArray(r.quota?.groups)?r.quota.groups.filter(element):[];
    const stale=r.quota?.stale||r.active===false&&groups.length>0;
    const buckets=g=>Array.isArray(g.buckets)?g.buckets.filter(element):[];
    // Scale only a real fraction; anything else stays unknown instead of 0%.
    const percent=w=>{
      const fraction=quotaNumber(w.remaining_fraction);
      return Number.isFinite(fraction)?fraction*100:NaN;
    };
    let lines=groups.map(g=>`<span class="mq-line">${g.name?`<span class="mq-model">${esc(g.name)}</span>`:''}${buckets(g).map(w=>
      meter(w.window==='weekly'?'周':w.window==='mcp'?'MCP':w.window,percent(w),Date.parse(w.reset_time)/1000)).join('')}</span>`).join('');
    if(r.platform==='dsh')lines=walletRows(r);
    const tokens=quotaNumber(r.lifetime_tokens);
    if(!lines&&Number.isFinite(tokens)&&tokens>0)
      lines=`<span class="mq-line">本机累计<b>${compactTokens.format(tokens)} tokens</b></span>`;
    if(!lines&&r.active==null)return '';
    const note=stale?'上次查询':r.active?'当前':!lines?'未查询':'';
    const action=`class="mq-agent" data-action="usage-account" data-email="agent:${esc(r.id)}"`;
    return {action, lines, name:r.name, note};
  }
  function agentCard(platform,rows) {
    const first=rows[0];
    if(rows.length===1&&first.lines&&['本机账号','本机用量','本机订阅账号'].includes(first.name)){
      const label=esc(homeLabels[platform]||platform);
      const detail=`<button ${first.action} aria-label="查看 ${label} 用量">${first.note}${icon('chevron')}</button>`;
      return platformCard(platform,first.lines,detail);
    }
    return platformCard(platform,rows.map(({action,name,note,lines})=>
      `<button ${action}><span class="mq-line"><strong>${esc(name)}</strong><small>${note}</small></span>${lines}</button>`
    ).join(''));
  }
  function multiHome(c,accounts) {
    const next=relay(),cards=new Map();
    for(const r of ui.agentUsage?.rows||[]){
      if(r.platform==='codex')continue;
      const row=agentRow(r);
      if(!row)continue;
      if(!cards.has(r.platform))cards.set(r.platform,[]);
      cards.get(r.platform).push(row);
    }
    const others=accounts.slice().sort((a,b)=>Number(b===next)-Number(a===next));
    const detail=a=>`data-action="detail" data-email="${esc(a.email)}"`;
    const chat=`<div class="mq-top">
        <button ${detail(c)}><span class="mq-line"><strong>${esc(name(c))}</strong><small>当前</small></span><span class="mq-line">${chatMeters(c)}</span></button>
        <button class="mq-next" data-action="${next?'relay':'refresh'}" ${disabled()} title="${next?'切换到 '+esc(name(next)):'刷新额度'}">${next?'下一棒':'刷新'}${icon(next?'arrow':'refresh')}</button>
      </div>`+others.map(a=>`<div class="mq-chat">
        <button class="mq-line" ${detail(a)}><strong>${esc(name(a))}</strong>${chatMeters(a)}</button>
        <button data-action="switch" data-email="${esc(a.email)}" aria-label="切换到${esc(name(a))}" ${disabled()}>${icon('arrow')}</button></div>`).join('');
    const refresh=next?`<button data-action="refresh" aria-label="刷新全部额度" title="刷新全部额度"
      aria-busy="${scanning}" ${scanning?'disabled':disabled()}>${icon('refresh',scanning?'spinner':'')}</button>`:'';
    const all=refresh+`<button data-action="quota-overview">查看全部 ${icon('chevron')}</button>`;
    const guide=!scanned&&(config.demo||!cards.size);
    const order=[...Object.keys(homeLabels),...cards.keys()];
    const platforms=[...cards.keys()].sort((a,b)=>order.indexOf(a)-order.indexOf(b));
    return header()+statusRegion(notice())+`<section class="mq-list">
      ${platformCard('codex',chat,all)}${guide?scanGuide():platforms.map(p=>agentCard(p,cards.get(p))).join('')}
      ${!guide&&!cards.size?`<p class="mq-empty">${scanning||ui.agentUsage?.pending?'正在扫描…':'暂未发现其他 Agent，可点击上方刷新重试'}</p>`:''}</section>`;
  }
  function homeContent() {
    const c=current()||(data.adding?data.accounts.find(a=>a.email===data.add_state?.previous):null);
    const accounts=data.accounts.filter(a=>a.email!==c?.email);
    if(multi&&c&&!data.adding)return multiHome(c,accounts);
    const main=c?accountCard(c,false,data.adding?'添加前账号':'正在使用'):'';
    return header()+statusRegion(notice())+main+(data.adding?'':relayButton())+`<section class="roster"><button class="section-head control section-link" data-action="quota-overview" aria-label="查看全部账号额度"><span>全部账号</span><span>${data.accounts.length} 个 · 查看全部 ${icon('chevron')}</span></button><div class="account-list">${accounts.map(accountRow).join('')||'<div class="roster-empty" role="status"><span>没有其他账号</span></div>'}</div></section>`+footer();
  }
  const $ = (q, root = document) => root.querySelector(q);
  const {esc, icon, tool, actionButton, selectionButton, switchButton, segmented, systemSettings, autoRelaySetting, taskContinuationSetting,
         notificationSettings, quotaSummary, quotaColumns, remaining, displayWindows, readableQuota, planLabel, accountName, accountChoice, creditValue, brandMark, avatar, accountIdentity} = window.NXComponents;
  const defaults = {appearance:'system', window_material:'glass', autostart:false,
    auto_relay:false, auto_relay_excluded:[], early_anchor:false, early_anchor_accounts:[], task_continuation:true, resume_message:'继续',
    notify_credential:true, notify_low:false, notify_reset_expiry:true, relay_pick:null,
    home_mode:'chatgpt', home_scanned:false};
  let data = {accounts:[], current:null, updated:null, settings:{...defaults}, hotkeys:[], location:window.NX_SETUP||null};
  let workflowResume = false;
  let lastLoginResult = '';
  const ui = {page:null, email:null, locationTarget:null, history:[], scope:'all', usagePlatform:'all', agentUsage:null, agentUsageDays:null, agentRefreshing:false, days:30, usage:null, usageRevision:-1, submitted:null, recording:null, switchKind:'manual', quotaMetric:'quota', quotaScope:'relay', resumeDetails:[], resumePage:1, resumeClearConfirm:false, resumeClearPending:false, settingsScrollFloor:0, resumeExpanded:new Set(), resumeCollapsed:new Set(), resetExpanded:new Set(), vaultExpanded:new Set(), vaultReveal:null, vaultDraft:'', vaultEditor:null, disclosures:new Set(), collectionPages:{}, inlineLoading:{archives:'idle'}, inlineRequests:{}, messageDraft:null, metaDrafts:new Map(), fieldRevisions:new Map(),
    binding:null};
  let connected = false, bridgeError = '', acting = false, nativeDialog = false, previousFocus = null, previousFocusKey = null, freshSignature = '', lastErrorId = '', pollTimer = null, panelVisible = !!config.demo;
  let addAccountOpen = false, credentialsExpanded = false, remoteOpen = false, focusGuardRevision = 0;
  const app = $('#app');
  app.innerHTML = '<main id="home"></main><section id="sheet" class="sheet" role="dialog" aria-modal="true" aria-labelledby="sheet-title" hidden></section><div id="announcer" class="sr-only" role="status" aria-live="polite" aria-atomic="true"></div>';
  const home = $('#home'), sheet = $('#sheet');
  window.NXRuntime.installScrollFades(app);
  // Pages that show one account's own saved password and 2FA through the vault.
  const credentialPages = new Set(['detail', 'reauth']);
  // Keep inline disclosure headings in place when the natural scroll range shrinks.
  function holdContentScroll(body,top=body?.scrollTop||0) {
    const content=body?.querySelector(':scope > .settings-content');
    if(!content)return;
    const css=getComputedStyle(body),inset=parseFloat(css.paddingTop)+parseFloat(css.paddingBottom);
    ui.settingsScrollFloor=Math.ceil(top+body.clientHeight-inset+1);
    content.style.minHeight=ui.settingsScrollFloor+'px';
    body.scrollTop=top;
  }
  app.addEventListener('scroll',event=>{
    const body=event.target;
    if(!ui.settingsScrollFloor)return;
    const content=body.querySelector?.(':scope > .settings-content');
    if(!content||[...content.querySelectorAll('[data-disclosure]')].some(n=>n.__nxDisclosureIntent!==undefined))return;
    const css=getComputedStyle(body),inset=parseFloat(css.paddingTop)+parseFloat(css.paddingBottom);
    const intrinsic=(content.lastElementChild?.getBoundingClientRect().bottom||0)-content.getBoundingClientRect().top;
    const floor=Math.ceil(body.scrollTop+body.clientHeight-inset+1);
    const next=floor>intrinsic+1?floor:0;
    if(next!==ui.settingsScrollFloor){ui.settingsScrollFloor=next;content.style.minHeight=next+'px';}
  },true);

  const {status:statusBar} = window.NXFeedback;
  const feedback = window.NXFeedback.create({root:app,announce:message=>{$('#announcer').textContent=message;}});
  let controlOperation=null;
  let resetConfirmation=null,resetSubmission=null;
  function resetRequestId(){
    if(crypto.randomUUID)return crypto.randomUUID();
    const bytes=crypto.getRandomValues(new Uint8Array(16));bytes[6]=(bytes[6]&15)|64;bytes[8]=(bytes[8]&63)|128;
    return [...bytes].map(b=>b.toString(16).padStart(2,'0')).join('').replace(/(.{8})(.{4})(.{4})(.{4})(.{12})/,'$1-$2-$3-$4-$5');
  }
  let notification=null,notificationTimer=null,dismissedStatus=null,activeStatusKey='',lastAnnouncedStatus='';
  const statusDock=window.NXFeedback.createDock({root:app});
  function settingValue(key,source=data) {
    if(key.startsWith('anchor:'))return (source.settings.early_anchor_accounts||[]).includes(key.slice(7));
    return key.startsWith('account:')?!(source.settings.auto_relay_excluded||[]).includes(key.slice(8)):source.settings[key];
  }
  function projectSetting(key,value,target=data) {
    if(key.startsWith('anchor:')){
      const selected=new Set(target.settings.early_anchor_accounts||[]),email=key.slice(7);
      value?selected.add(email):selected.delete(email);target.settings.early_anchor_accounts=[...selected];return;
    }
    if(key.startsWith('account:')){
      const excluded=new Set(target.settings.auto_relay_excluded||[]),email=key.slice(8);
      value?excluded.delete(email):excluded.add(email);target.settings.auto_relay_excluded=[...excluded];
    }else target.settings[key]=value;
  }
  const preferences=window.NXPreferences.create({
    read:key=>settingValue(key),project:projectSetting,
    write:(key,value)=>key.startsWith('anchor:')?api('set_early_anchor_account',key.slice(7),value):key.startsWith('account:')?api('set_auto_relay_account',key.slice(8),value):api('set_preferences',{[key]:value}),
    changed:()=>{applyAppearance(data.settings.appearance);render();},
    failed:(error,key)=>{
      // A rejected write must not leave the panel claiming a mode that will not
      // survive a restart; the local copy follows the value the backend kept.
      if(key==='home_mode'){multi=data.settings.home_mode==='multi';localWrite(modeKey,multi?'multi':'chatgpt');}
      if(key==='home_scanned'){scanned=data.settings.home_scanned===true;localWrite(scanKey,scanned?'1':'0');}
      notify(error.message||'设置未保存，已恢复原状态',{tone:'error'});
    },
    settled:()=>poll(true)
  });
  // Inert metadata carries workflow-specific status; visible feedback exists
  // exactly once, in the active surface's dock (inside the modal when open).
  function statusRegion(fallback='') {
    return `<template class="status-source" data-default="${esc(fallback)}"></template>`;
  }
  function wrapStatus(html,action='dismiss-status') {
    return `<div class="status-notification">${html}${actionButton({content:icon('close'),action,size:'small',iconOnly:true,className:'status-dismiss',label:'收起状态提示',title:'收起提示，记录仍保留'})}</div>`;
  }
  function notificationMarkup() {
    if(!notification)return '';
    return wrapStatus(statusBar({text:notification.text,tone:notification.tone,action:'feedback-details'}),'dismiss-feedback');
  }
  function paintNotifications() {
    const surface=ui.page&&!sheet.hidden?sheet:home;
    const contextual=[...surface.querySelectorAll('template.status-source')].map(n=>n.dataset.default).find(Boolean);
    const fallback=controlOperation?statusBar({text:controlOperation.text,tone:'progress'}):bridgeError?notice():contextual||(['error','resume'].includes(ui.page)?'':notice());
    activeStatusKey=fallback+'|'+(data.last_error?.id||'')+'|'+(data.resume?.id||'');
    const html=notificationMarkup()||(fallback&&dismissedStatus!==activeStatusKey?wrapStatus(fallback):'');
    statusDock.paint(surface,html);
    if(html&&html!==lastAnnouncedStatus){lastAnnouncedStatus=html;$('#announcer').textContent=statusDock.host.querySelector('.status-text')?.textContent||'';}
    if(!html)lastAnnouncedStatus='';
  }
  function clearNotification(){clearTimeout(notificationTimer);notification=null;paintNotifications();}

  const now = () => Math.floor(Date.now()/1000);
  const name = accountName;
  const email = a => a?.email || '';
  const plan = planLabel;
  const current = () => data.accounts.find(a=>a.email===data.current);
  const hotkey = raw => data.hotkeys?.find(item=>item.email===raw) || {};
  const hotkeyLabel = value => value ? value.split('+').map(part=>part==='ctrl'?'Ctrl':part[0].toUpperCase()+part.slice(1)).join(' + ') : '设置快捷键';
  const busy = () => acting || !!data.operation || !!data.switching;
  const disabled = () => busy() ? 'disabled' : '';
  const valid = a => displayWindows(a).length>0 && Number.isFinite(a.fetched_at) && a.fetched_at>=0 && a.fetched_at<=now()+60 && displayWindows(a).every(w=>w.resets_at>now());
  const duration = w => w.duration_mins || ({'5h':300,'周':10080}[w.label] || w.label);
  const remainingFor = (a,minutes) => {const w=displayWindows(a).find(w=>duration(w)===minutes);return w?100-w.used:null;};
  function relay() {
    return data.accounts.find(a=>a.email===data.relay_email && a.email!==data.current) || null;
  }
  function age(ts) {
    if (!ts) return '尚未更新';
    const n=Math.max(0,now()-ts); return n<60?'刚刚更新':n<3600?`${Math.floor(n/60)} 分钟前更新`:`${Math.floor(n/3600)} 小时前更新`;
  }
  function reset(ts) {
    if (!Number.isFinite(ts)) return '时间未知';
    const sec=Math.max(0,Math.ceil(ts-now())); if (!sec) return '到点待核验';
    const mins=Math.ceil(sec/60), h=Math.floor(mins/60), m=mins%60;
    return h>=24?`${Math.floor(h/24)}天${h%24}时${String(m).padStart(2,'0')}分`:`${h}时${String(m).padStart(2,'0')}分`;
  }
  function compactReset(ts) {
    if(!Number.isFinite(ts))return '未知';
    const seconds=Math.max(0,Math.ceil(ts-now()));if(!seconds)return '待核验';
    const minutes=Math.ceil(seconds/60),hours=Math.floor(minutes/60);
    return hours>=24?`${Math.floor(hours/24)}天${hours%24}时`:hours?`${hours}时${minutes%60?`${minutes%60}分`:''}`:`${minutes}分`;
  }
  const dt=ts=>ts?new Date(ts*1000).toLocaleDateString('zh-CN',{year:'numeric',month:'2-digit',day:'2-digit'}):'未提供';
  const recordedDate=value=>typeof value==='string'&&/^\d{4}-\d{2}-\d{2}$/.test(value)?value.replaceAll('-','/'):null;
  const dateTime=ts=>new Date(ts*1000).toLocaleString('zh-CN',{year:'numeric',month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',hour12:false});
  function failure(a) {
    const code=a?.error_code;
    if(code==='query_policy_unavailable')return {title:'查询保护暂不可用',detail:'检查目录权限后，点击恢复查询',action:'retry-query',label:'恢复查询'};
    if(code==='reauth_required'||code===401)return {title:'登录需要恢复',detail:'重新登录后更新额度',action:'reauth',label:'重新登录'};
    if(code===403)return {title:'查询已暂停',detail:'服务拒绝访问；确认权限恢复后再试',action:'retry-query',label:'恢复查询'};
    if(a?.retry_at>now())return {title:code===429?'请求过频，已暂停':'连接异常，稍后再试',detail:`下次查询：${dateTime(a.retry_at)}`};
    if(code===-32603||code==='-32603')return {title:'查询暂未完成',detail:'查询服务暂时不可用',action:'refresh-one',label:'重试'};
    if(code===-32601||code==='-32601')return {title:'暂不支持额度查询',detail:'请检查桌面端版本'};
    if(code==='timeout')return {title:'查询超时',detail:'请稍后重试',action:'refresh-one',label:'重试'};
    if(code==='missing_snapshot')return {title:'登录快照缺失',detail:'重新登录以恢复凭据',action:'reauth',label:'重新登录'};
    return {title:'额度暂不可用',detail:a?.err||'请稍后重试',action:'refresh-one',label:'重试'};
  }
  function bars(a,retry=false) {
    if (!displayWindows(a).length) {
      const state=failure(a);
      return `<div class="quota-failure quota-slot" role="group" aria-label="${esc(state.title)}">${icon('info')}<span class="quota-failure-copy"><strong>${esc(state.title)}</strong><small title="${esc(state.detail)}">${esc(state.detail)}</small></span>${retry&&state.action?`<button class="control control--large secondary" data-action="${state.action}" data-email="${esc(a.email)}" ${disabled()}>${esc(state.label)}</button>`:''}</div>`;
    }
    const duo=displayWindows(a).length>1;
    return `<div class="quota-bars quota-slot ${duo?'duo':''}" aria-label="剩余额度">${displayWindows(a).slice(0,2).map(w=>`<div class="${100-w.used<=10?'low':''}"><div class="quota-bar-head" title="${esc(w.label)}剩余 ${remaining(w)}% · ${esc(reset(w.resets_at))}后重置"><span class="quota-label">${esc(w.label)}剩余</span><span class="reset mono" data-reset="${w.resets_at}" data-reset-compact>${compactReset(w.resets_at)}</span><b class="mono">${remaining(w)}%</b></div><div class="track"><span style="width:${remaining(w)}%"></span></div></div>`).join('')}</div>`;
  }
  const identity=accountIdentity;
  function accountCard(a, detail=false, note='') {
    const top=detail
      ? `<div class="current-identity detail-profile">${identity(a,note)}${tool('refresh','refresh-one','刷新此账号额度',`data-email="${esc(a.email)}" ${disabled()}`)}</div>`
      : `<button class="current-identity" data-action="detail" data-email="${esc(a.email)}">${identity(a,note)}${icon('chevron')}</button>`;
    return `<section class="card current-card${detail?' detail-overview':''}" data-motion-surface="account-context" data-motion-identity="${esc(a?.email||'')}">${top}${bars(a,detail&&!a.archived)}</section>`;
  }
  function header() {
    const label=multi?'返回 ChatGPT 首页':'多 Agent 额度';
    const mode=tool('grid','home-mode',label,`aria-pressed="${multi}" title="${label}"`);
    return `<header class="header"><div class="brand pywebview-drag-region">${brandMark()}ChatGPTnx${config.demo?'<span class="demo-tag">演示</span>':''}</div>${mode}${tool('phone','remote','远程连接')}${tool('chart','usage-all','用量总览与分账号')}${tool('settings','settings','设置')}</header>`;
  }
  function relayButton(a=relay()) {
    if (!data.accounts.length) return '';
    // A pure CLI or Orca user never opens the desktop app. Replacing this
    // button with "启动 ChatGPT" would hide the only way to hand over the baton,
    // so the switch itself never depends on the desktop running.
    const exhausted=data.accounts.filter(item=>item.email!==data.current);
    const waiting=exhausted.length>0&&exhausted.every(item=>displayWindows(item).some(w=>w.used>=100));
    if (!a) return `<button class="relay" data-action="refresh" ${disabled()}><span><strong class="relay-label">${icon('baton')}等待可用接力账号</strong><small>${waiting?'等待额度恢复 · 点击刷新':'点击刷新账号额度'}</small></span>${icon('refresh')}</button>`;
    return `<button class="relay" data-action="relay" ${busy()||data.adding?'disabled':''} aria-label="下一棒，切换到${esc(name(a))}"><span><strong class="relay-label">${icon('baton')}下一棒 · ${esc(name(a))}</strong><small>${esc(plan(a.plan))} · ${displayWindows(a).map(w=>`${esc(w.label)} 剩 ${remaining(w)}%`).join('　')}</small></span><span class="relay-arrow">${icon('arrow')}</span></button>`;
  }
  function accountRow(a) {
    return `<button class="row" data-action="detail" data-email="${esc(a.email)}">${avatar(a)}<span class="meta"><strong class="account-name" title="${esc(name(a))}">${esc(name(a))}</strong><small>${esc(plan(a.plan))}</small></span>${quotaColumns(a)}</button>`;
  }
  function footer() {
    const refreshing=data.operation?.kind==='refresh';
    return `<footer class="footer slim">${actionButton({content:icon('refresh',refreshing?'spinner':'')+`<span>${refreshing?esc(data.operation.phase):age(data.updated)}</span>`,action:'refresh',label:'刷新全部额度',className:'refresh-status',attrs:disabled()})}${actionButton({content:icon('plus')+'添加账号',action:'add',className:'add',attrs:disabled()})}</footer>`;
  }
  const quotaValue=(a,minutes)=>remainingFor(a,minutes) ?? -1;
  const resetValue=(a,minutes)=>displayWindows(a).find(w=>duration(w)===minutes)?.resets_at ?? Number.MAX_SAFE_INTEGER;
  const quotaOverviewContent=()=>window.NXViews.accounts(viewContext());
  function resumeNotice() {
    const r=data.resume;if(!r)return '';
    const active=['switching','resuming'].includes(r.phase),waiting=r.phase==='waiting_account';
    const text=waiting?`等待可用接力账号 ${r.done}/${r.total}`:active?`任务接续中 ${r.done}/${r.total}`:r.blocked?`未发送 ${r.blocked}/${r.total}`:r.failed?`任务接续失败 ${r.failed}/${r.total}`:`任务接续完成 ${r.done}/${r.total}`;
    return statusBar({text,tone:waiting?'neutral':active?'progress':r.failed||r.blocked?'error':'success',symbol:waiting?'clock':'',action:'resume-details',className:'resume-notice'});
  }
  function notice() {
    if(bridgeError)return statusBar({text:'本地连接中断 · 点击重新连接',tone:'warning',action:'refresh-state'});
    if(data.reauth)return statusBar({text:data.login_progress?.message||'等待重新登录',action:'reauth',symbol:'user',attrs:`data-email="${esc(data.reauth.email)}"`});
    if(data.adding)return statusBar({text:'正在添加账号，返回完成',action:'add',symbol:'user'});
    if(data.operation&&data.operation.kind!=='refresh')return statusBar({text:data.operation.phase,tone:'progress'});
    if(data.monitor_health?.state==='degraded')return statusBar({text:'任务监控暂不可用 · 正在延迟重试',tone:'warning'});
    if(data.resume)return resumeNotice();
    if(data.last_error)return statusBar({text:data.last_error.message||'上次操作未完成',tone:'error'});
    if(data.relay_wait&&!(ui.page==='detail'&&ui.email===data.relay_wait.email)){
      const waiting=data.accounts.find(a=>a.email===data.relay_wait.email);
      if(waiting)return statusBar({text:`${name(waiting)} · 等待额度恢复后接力`,action:'detail',symbol:'clock',attrs:`data-email="${esc(waiting.email)}"`});
    }
    const c=current();
    if(!data.settings.auto_relay&&valid(c)&&c.windows.some(w=>w.used>=100))
      return statusBar({text:'额度已耗尽 · 自动接力未开启',action:'settings',symbol:'info'});
    if(data.update?.available&&!['downloading','installing'].includes(data.update.status)&&ui.page!=='update')
      return statusBar({text:`发现 ${data.update.version} 更新 · 点击查看`,action:'open-update',symbol:'download'});
    return '';
  }
  const resumeContent=()=>window.NXViews.resume(viewContext());
  async function api(method,...args) {
    if (config.demo) return window.NXDemo.call(method,...args);
    const bridge=window.pywebview?.api;
    if (typeof bridge?.[method]!=='function') throw new Error('本地接口尚未就绪或版本不匹配');
    const opensDialog=['backup_choose','backup_export','authenticator_choose','mfa_choose','credential_import_choose',
      'account_export_credential','account_save_login','account_import_credential'].includes(method);
    if(opensDialog)nativeDialog=true;
    try{return await bridge[method](...args);}finally{if(opensDialog)nativeDialog=false;}
  }
  function setSize(view) {
    const size=config.sizes[view] || config.sizes.home;
    if (config.demo) {
      const requested=Number(new URLSearchParams(window.NX_PREVIEW_QUERY??location.search).get('width'));
      const width=[300,312,327].includes(requested)?requested:size[0];
      app.style.width=Math.min(width, Math.max(280, window.innerWidth-16))+'px';
      app.style.height=size[1]+'px';
    } else api('resize_panel',view).catch(()=>{});
  }
  function notify(message,{tone='neutral',duration=5000}={}) {
    clearTimeout(notificationTimer);
    notification={text:String(message||'操作未完成'),tone};
    $('#announcer').textContent=notification.text;paintNotifications();
    notificationTimer=setTimeout(clearNotification,duration);
  }
  function formError(message,id='form-error') {
    const label=$('#'+id);if(label)label.textContent=message;
    $('#announcer').textContent=message;
  }
  async function copyValue(source,value,{duration=1200,label='已复制'}={}) {
    const token=feedback.begin(source,'正在复制…');
    try{
      if(config.demo)await navigator.clipboard.writeText(value);
      else {
        const result=await api('copy_text',value);
        if(!result?.ok)throw new Error(result?.error||'复制失败');
      }
      feedback.finish(token,{text:label,duration});
    }catch(error){feedback.finish(token,{text:error.message||'复制失败',tone:'error'});}
  }
  function fieldError(field,message) {
    const input=$(field),label=$('#form-error');if(!input||!label)return false;
    label.textContent=message;input.setAttribute('aria-invalid','true');input.setAttribute('aria-describedby','form-error');
    input.focus({preventScroll:true});return true;
  }
  function renderHome() {
    const position=captureScroll(home),key=focusKey(document.activeElement);
    const wasOnboarding=home.classList.contains('is-onboarding');
    const onboarding=!data.accounts.length&&!data.adding;
    home.classList.toggle('is-onboarding',onboarding);
    patchHTML(home,onboarding?window.NXViews.onboarding({...viewContext(),busy:busy(),connected,bridgeError}):homeContent());
    if(onboarding||wasOnboarding)setSize('home');
    if(!ui.page)paintNotifications();restoreScroll(home,position);restoreFocus(home,key);feedback.paint();
    if(!ui.page)window.NXMotion?.paint(home);
  }
  function render() {
    const focused=document.activeElement, key=focusKey(focused);
    renderHome();
    if(ui.page) renderSheet();
    if(key&&!focused?.isConnected) restoreFocus(ui.page?sheet:home,key);
    feedback.paint();paintNotifications();
  }
  function pageHead(title,actions='') {
    return `<header class="sheet-head">${tool('back','back','返回')}<h2 id="sheet-title" tabindex="-1">${esc(title)}</h2>${actions}${config.demo?'<span class="demo-tag">演示</span>':''}</header>`;
  }
  function sheetHistory() {
    const saved={page:ui.page,email:ui.email,scope:ui.scope,usagePlatform:ui.usagePlatform,
      scroll:captureScroll(sheet),focus:focusKey(document.activeElement)};
    if(['settings','detail','data-transfer','account-transfer'].includes(ui.page)){
      saved.disclosures=[...ui.disclosures];
      saved.collectionPages={...ui.collectionPages};
    }
    if(ui.page==='settings')saved.settingsScrollFloor=ui.settingsScrollFloor;
    if(ui.page==='detail'){
      saved.resetOpen=ui.resetExpanded.has(ui.email);
      saved.vaultOpen=ui.vaultExpanded.has(ui.email);
    }
    return saved;
  }
  const revealedPasswordSelector='.vault-value-slot.is-revealed';
  app.addEventListener('wheel',event=>{
    const viewport=event.target.closest?.(revealedPasswordSelector);
    const delta=event.deltaX||event.deltaY;
    if(!viewport||event.ctrlKey||!delta||viewport.scrollWidth<=viewport.clientWidth)return;
    const unit=event.deltaMode===WheelEvent.DOM_DELTA_LINE?16:
      event.deltaMode===WheelEvent.DOM_DELTA_PAGE?viewport.clientWidth:1;
    event.preventDefault();
    viewport.scrollLeft+=delta*unit;
  },{passive:false});
  let addDraft=null, addPending=null;
  function clearCredentialForms() {
    addDraft=null;addPending=null;
    sheet.querySelector('.add-fields')?.replaceChildren();
    const error=$('#credential-error');if(error)error.textContent='';
    ui.vaultEditor=null;
    clearBinding();
  }
  function clearBinding() {
    const binding=ui.binding;
    ui.binding=null;
    if(binding?.pending)api('mfa_cancel',{email:binding.email,token:binding.pending.token}).catch(()=>{});
  }
  function syncPanelFocusGuard() {
    const details=sheet.querySelector('#vault-details');
    const sheetVisible=panelVisible&&!sheet.hidden;
    const addOpen=sheetVisible&&ui.page==='add';
    const expanded=sheetVisible&&!!details&&!details.closest('[hidden]');
    const remote=sheetVisible&&ui.page==='remote';
    if(addOpen===addAccountOpen&&expanded===credentialsExpanded&&remote===remoteOpen)return;
    const newlyExpanded=expanded&&!credentialsExpanded;
    addAccountOpen=addOpen;
    credentialsExpanded=expanded;
    remoteOpen=remote;
    if(!config.demo)api('set_panel_focus_guard',addOpen,expanded,++focusGuardRevision,remote).catch(()=>{});
    if(newlyExpanded)poll(true);
  }
  function revealCredentialActions(selector,isActive) {
    const reveal=()=>{
      if(!isActive())return;
      const viewport=sheet.querySelector('.sheet-body');
      const actions=viewport?.querySelector(selector);
      if(!actions)return;
      if(actions.closest('.detail-vault')?.__nxDisclosureOwned){
        requestAnimationFrame(reveal);
        return;
      }
      const overflow=actions.getBoundingClientRect().bottom-viewport.getBoundingClientRect().bottom+12;
      if(overflow>0)viewport.scrollBy({top:overflow,behavior:window.NXMotion?.enabled()?'smooth':'instant'});
    };
    requestAnimationFrame(reveal);
  }
  async function readBinding(method,image=null) {
    const binding=ui.binding;
    if(!credentialPages.has(ui.page)||!binding||binding.email!==ui.email||binding.busy||binding.pending)return;
    const ticket=navigation.ticket();
    binding.error='';binding.busy=true;renderSheet();
    try {
      const result=await api(method,{email:binding.email,...(image?{image}:{})});
      if(!navigation.current(ticket)||ui.binding!==binding){
        if(result?.token)await api('mfa_cancel',{email:binding.email,token:result.token});
        return;
      }
      if(result?.cancelled)return;
      if(!result?.ok){binding.error=result?.error||'二维码读取未完成';return;}
      binding.pending=result;
    }catch(error){binding.error=error.message||'二维码读取未完成';}
    finally{
      binding.busy=false;
      if(ui.binding===binding){
        disclose(()=>renderSheet());
        if(config.demo&&method==='mfa_clipboard'&&binding.error&&!image)
          sheet.querySelector('[data-action="binding-read"]')?.focus({preventScroll:true});
      }
    }
  }
  function show(page, target=null, push=true, saved=null, expand='') {
    if(window.NXDataTransfer?.busy(ui.page))return;
    const previous=push&&ui.page?sheetHistory():null;
    resetConfirmation=null;ui.resumeClearConfirm=false;
    clearCredentialForms();
    if(!credentialPages.has(page))ui.vaultExpanded.clear();
    const aliases={automation:null,notifications:'notifications','relay-accounts':'relay',hotkeys:'hotkeys',archives:'archives','resume-message':'message','resume-clear':'resume-history'};
    const initial=page;
    if(Object.hasOwn(aliases,page))page='settings';
    if(page==='edit')page='detail';
    if(!credentialPages.has(page)||target!==ui.email)ui.vaultReveal=null;
    window.NXDataTransfer?.leave(ui.page,page,{api});
    if(ui.page==='remote'&&page!=='remote')window.NXRemote.leave(api);
    window.NXMotion?.begin(ui.page ? sheet : home, saved ? -1 : 1, page==='usage'?ui.scope:['detail','confirm','remove','reauth'].includes(page)?target:null,{from:ui.page||'home',to:page});
    if(page==='settings'||page==='data-transfer'){
      ui.disclosures=new Set(saved?.disclosures);
      ui.collectionPages=saved?.collectionPages||{};
      ui.settingsScrollFloor=saved?.settingsScrollFloor||0;
    }
    if(page==='detail'){
      ui.disclosures=new Set(saved?.disclosures);
      ui.resetExpanded.clear();
      ui.vaultExpanded.clear();
      ui.collectionPages['reset:'+target]=saved?.collectionPages?.['reset:'+target]||1;
      if(saved?.resetOpen||expand==='reset')ui.resetExpanded.add(target);
      if(saved?.vaultOpen||expand==='vault')ui.vaultExpanded.add(target);
    }
    if(page==='resume'){ui.resumeExpanded.clear();ui.resumeCollapsed.clear();}
    if(Object.hasOwn(aliases,initial)&&aliases[initial])selectSettingDisclosure(aliases[initial]);
    if(initial==='edit')ui.disclosures.add('meta:'+target);
    feedback.clear();clearNotification();
    if (!ui.page) {previousFocus=document.activeElement;previousFocusKey=focusKey(previousFocus);}
    if (previous) ui.history.push(previous);
    navigation.invalidate();ui.recording=null;
    ui.page=page;ui.email=target;
    home.inert=true;sheet.hidden=false;
    setSize('workspace');renderSheet(false);
    if(saved){restoreScroll(sheet,saved.scroll);restoreFocus(sheet,saved.focus);}
    if(!saved?.focus) $('#sheet-title')?.focus({preventScroll:true});
    window.NXMotion?.paint(sheet);
    if(ui.page==='remote')window.NXRemote.enter(remoteContext());
  }
  function closeSheet(animate=true) {
    if(window.NXDataTransfer?.busy(ui.page))return;
    clearCredentialForms();
    ui.vaultReveal=null;
    window.NXDataTransfer?.leave(ui.page,null,{api});
    if(ui.page==='remote')window.NXRemote.leave(api);
    if(ui.page&&animate)window.NXMotion?.begin(sheet, -1,null,{from:ui.page,to:'home'});
    else window.NXMotion?.stop();
    resetConfirmation=null;ui.resumeClearConfirm=false;
    feedback.clear();clearNotification();navigation.invalidate();ui.recording=null;
    ui.vaultExpanded.clear();ui.vaultDraft='';ui.page=null;ui.email=null;ui.history=[];sheet.hidden=true;home.inert=false;
    syncPanelFocusGuard();
    setSize('home');renderHome();
    restoreFocus(home,previousFocusKey);
    if(!home.contains(document.activeElement))home.querySelector('button')?.focus({preventScroll:true});
  }
  function back() {
    if(window.NXDataTransfer?.busy(ui.page))return;
    const saved=ui.history.pop();if(!saved){closeSheet();return;}
    ui.scope=saved.scope;ui.usagePlatform=saved.usagePlatform||'all';show(saved.page,saved.email,false,saved);
  }
  const link=(i,label,action,attrs='',description='')=>`<button class="link-row" data-action="${action}" ${attrs}>${i?icon(i):''}<span${description?' class="settings-link-copy"':''}>${esc(label)}${description?`<small>${esc(description)}</small>`:''}</span>${icon('chevron')}</button>`;
  const dataTransferPages=['data-transfer','account-transfer'];
  const settingsGroup=(label,...groups)=>`<section class="settings-section"><h3 class="settings-heading">${esc(label)}</h3>${groups.map(content=>`<div class="settings-list${dataTransferPages.includes(ui.page)?' panel-list':''}">${content}</div>`).join('')}</section>`;
  const detail=(label,value,hint='')=>`<div class="detail-line detail-item detail-value-row"><span>${esc(label)}</span><span class="right"><strong>${esc(value)}</strong>${hint?`<small>${esc(hint)}</small>`:''}</span></div>`;
  function resetCredits(a) {
    const bank=readableQuota(a)?a.banked_resets:null;
    const count=Number.isSafeInteger(bank?.available_count)&&bank.available_count>=0?bank.available_count:null;
    const expanded=ui.resetExpanded.has(a.email);
    const items=Array.isArray(bank?.items)?bank.items:[];
    let entries=[],empty=count===null?'暂未读到重置次数。':count===0?'暂无可用的额度重置次数。':'到期时间暂未提供。';
    if(count!==null&&count>0&&items.length) {
      entries=items.map((item,index)=>{
        const expiry=!item.expires_known?'未提供':item.expires_at===null?'无到期时间':dateTime(item.expires_at);
        const status=item.status==='redeeming'?' · 使用中':item.status==='redeemed'?' · 已使用':'';
        const pending=a.reset_attempt?.credit_id===item.id;
        const available=item.id&&(item.status==='available'||pending);
        const confirming=resetConfirmation?.email===a.email&&resetConfirmation?.creditId===item.id;
        const button=available?`<button class="control ${confirming?'primary control--confirmation':'secondary'} small-action control--small reset-use" data-action="use-reset" data-email="${esc(a.email)}" data-credit="${esc(item.id)}" ${disabled()}>${confirming?'确认':pending?'重试':'使用'}</button>`:'';
        return `<div class="reset-credit collection-row"><span class="reset-credit-copy"><span>第 ${index+1} 次${status}</span><strong>${esc(expiry)}${item.expires_known&&item.expires_at!==null?' 到期':''}</strong></span>${button}</div>`;
      });
      if(count>items.length) entries.push(`<div class="collection-row reset-credit"><span>另有 ${count-items.length} 次未提供逐项详情。</span></div>`);
    }
    if(a.reset_attempt&&!items.some(item=>item.id===a.reset_attempt.credit_id)){
      const confirming=resetConfirmation?.email===a.email&&resetConfirmation?.creditId===a.reset_attempt.credit_id;
      entries.push(`<div class="reset-credit collection-row"><span>上次重置待确认</span><button class="control ${confirming?'primary control--confirmation':'secondary'} small-action control--small reset-use" data-action="use-reset" data-email="${esc(a.email)}" data-credit="${esc(a.reset_attempt.credit_id)}" ${disabled()}>${confirming?'确认':'重试'}</button></div>`);
    }
    if(a.query_warning?.scope==='reset_credits'&&a.query_warning.paused) entries.push(`<div class="reset-credit collection-row"><span title="重置详情查询已暂停，主额度查询正常">详情查询已暂停</span><button class="control secondary control--small" data-action="retry-query" data-email="${esc(a.email)}">恢复查询</button></div>`);
    const content=expanded?window.NXComponents.pagedList(viewContext(),'reset:'+a.email,entries,markup=>markup,{label:'重置次数',empty}):'';
    return `<div class="detail-reset detail-item control-container" data-disclosure="reset:${esc(a.email)}"><button class="detail-line detail-action reset-summary control-header" data-action="toggle-reset-credits" data-email="${esc(a.email)}" aria-expanded="${expanded}" aria-controls="reset-credit-details"><span>重置 · Credits</span><span class="right"><strong>${count===null?'暂不可用':`${count} 次`}${creditValue(a)&&creditValue(a)!=='—'?` · ${esc(creditValue(a))}`:''}</strong>${icon('chevron')}</span></button>${expanded?`<div id="reset-credit-details" class="reset-credit-details" role="region" aria-label="重置次数详情">${content}</div>`:''}</div>`;
  }
  function scopeUsage() {
    if (!ui.usage) return null;
    if(ui.scope==='all')return ui.usage;
    const r=ui.usage.rows.find(r=>r.email===ui.scope), a=data.accounts.find(a=>a.email===ui.scope)||r;
    return a?math.aggregate([a],{[a.email]:r?.usage},ui.days):null;
  }
  function countMarkup(value,format='tokens') {
    const count=math.count(value),formatted=format==='days'?{main:count===null?'—':String(count),unit:count===null?'':'天'}:math.compact(count);
    return `<span class="count-number">${esc(formatted.main)}</span><span class="count-unit">${esc(formatted.unit)}</span>`;
  }
  function metric(label,value,counter=null) {
    const attrs=counter?` data-count-key="${esc(label)}" data-count-value="${math.count(counter.value)??''}" data-count-format="${esc(counter.format)}"`:'';
    return `<div class="metric"><small>${esc(label)}</small><strong class="mono"${attrs}>${counter?countMarkup(counter.value,counter.format):esc(value)}</strong></div>`;
  }
  const metricsRow=items=>`<div class="metrics-row">${items.map(item=>metric(...item)).join('')}</div>`;
  const durText=s=>{if(s==null)return '—';const d=Math.floor(s/86400),h=Math.floor(s%86400/3600),m=Math.floor(s%3600/60);return d?`${d}天${h}小时`:h?`${h}小时${m}分`:`${m}分钟`;};
  const short=math.compactText;
  const statuses={ready:'已计入',pending:'尚未读取',unavailable:'查询失败',missing_total:'未提供累计',duplicate:'重复身份 · 未重复计入',identity_changed:'身份已变 · 请重查'};
  const usageContent=()=>window.NXViews.usage(viewContext());
  function viewContext(){
    return {data,ui,config,api,refresh:()=>poll(true),esc,icon,tool,name,plan,now,duration,reset,compactReset,quotaValue,resetValue,
      remaining,segmented,actionButton,selectionButton,switchButton,disabled,scopeUsage,math,metricsRow,countMarkup,short,durText,statuses,
      link,settingsGroup,systemSettings,autoRelaySetting,taskContinuationSetting,
      notificationSettings,quotaSummary,accountChoice,statusBar,statusRegion,hotkeyLabel,dt,resumeContent,
      accountCard,accountRow,header,footer,notice,relayButton,current,relay,age,creditValue,brandMark,avatar,accountIdentity};
  }
  function remoteContext(){return {api,active:()=>ui.page==='remote'&&panelVisible,render:()=>renderSheet(),
    copy:(node,value)=>copyValue(node,value,{duration:1500}),
    notify:(message,options)=>notify(message,options)};}
  let composingField=null, deferredSheet=false;
  let usageOffset=0;
  function bindUsageRail(rail){
    if(!rail)return;
    rail.scrollLeft=usageOffset;
    const sync=()=>{
      usageOffset=rail.scrollLeft;
      rail.toggleAttribute('data-fade-left',usageOffset>0);
      rail.toggleAttribute('data-fade-right',usageOffset+rail.clientWidth<rail.scrollWidth-.5);
    };
    rail.onscroll=sync;
    rail.onwheel=e=>{
      if(!e.shiftKey||!e.deltaY||rail.scrollWidth<=rail.clientWidth)return;
      e.preventDefault();
      rail.scrollLeft+=e.deltaY*(e.deltaMode?30:1);
      sync();
    };
    const reveal=e=>{
      const box=e.target.getBoundingClientRect(),view=rail.getBoundingClientRect();
      rail.scrollLeft+=Math.min(0,box.left-view.left)+Math.max(0,box.right-view.right);
      sync();
    };
    for(const button of rail.children)button.onfocus=reveal;
    sync();
  }
  function renderSheet(preserve=true,usageTransition=false) {
    const oldRail=sheet.querySelector('.usage-platform-rail');
    if(oldRail)usageOffset=oldRail.scrollLeft;
    if(preserve&&composingField?.isConnected&&sheet.contains(composingField)){deferredSheet=true;return;}
    const rangePose=preserve&&ui.page==='usage'?window.NXUsageMotion?.beforePatch(sheet,true):null;
    const position=preserve?captureScroll(sheet):null;
    const key=preserve?focusKey(document.activeElement):null;
    const a=data.accounts.find(a=>a.email===ui.email), attr=`data-email="${esc(a?.email||'')}"`;
    let title='',body='',foot='',cls='',headActions='',footClass='';
    switch(ui.page){
      case 'usage': {
        const overview=ui.scope==='all', detail=ui.history.at(-1)?.page==='usage';
        title=overview?'用量总览':detail?'账号详情':'个人用量';
        cls='usage-body usage-report '+(overview?'all-usage':detail?'personal-usage usage-account-report':'personal-usage');
        body=usageContent();foot='';break;
      }
      case 'quota-overview':
        title='额度总览';headActions=tool('plus','add','添加账号',disabled());
        body=quotaOverviewContent();cls='quota-overview-body';break;
      case 'detail': {
        if(!a){closeSheet();return;}
        title='账号详情';
        // One glyph in the top-right: the account's own import and export page.
        headActions=tool('exchange','account-transfer-open','导入与导出',attr);const m=a.membership||{},isCurrent=a.email===data.current;
        const manualDate=recordedDate(a.manual_subscription_date);
        const expiryNote=manualDate?`${manualDate} 到期`:m.date?`${dt(m.date)} 到期`:'未录入到期时间';
        const waiting=data.relay_wait?.email===a.email,picked=data.settings.relay_pick===a.email;
        const exhausted=displayWindows(a).some(w=>w.used>=100);
        const free=plan(a.plan)==='Free';
        const pickLabel=free&&!waiting&&!picked?'Free 不参与接力':waiting?'取消等待':picked?'取消下一棒':exhausted?'恢复后接力':'设为下一棒';
        const pickIcon=waiting||picked?'close':exhausted?'clock':'baton';
        const actionArea=isCurrent?
          `<div class="detail-actions is-current"><button class="control control--large primary current-status" data-action="home" aria-label="当前使用，返回首页">${icon('check')}当前使用</button></div>`:
          `<div class="detail-actions"><button class="control control--large primary" data-action="pick" ${attr} ${!waiting&&!picked&&(free||busy()||data.adding||data.reauth)?'disabled':''} aria-pressed="${waiting||picked}" title="${exhausted&&!waiting&&!free?'额度恢复并核验后自动接力':pickLabel}">${icon(pickIcon)}${pickLabel}</button><button class="control control--large secondary" data-action="switch" ${attr} ${busy()||data.adding?'disabled':''}>切换到此账号 ${icon('arrow')}</button></div>`;
        const archive=isCurrent?`<button class="danger-row unavailable" disabled title="切换到其他账号后可归档">${icon('archive')}归档账号</button>`:`<button class="danger-row" data-action="remove" ${attr}>${icon('archive')}归档账号</button>`;
        body=`${accountCard(a,true,isCurrent?'正在使用':'')}${actionArea}<div class="detail-compact"><button class="link-row detail-item detail-usage" data-action="usage-account" ${attr}>${icon('chart')}<span>个人用量</span>${icon('chevron')}</button>${window.NXEditors.account(viewContext(),a)}${resetCredits(a)}${window.NXVault.row(viewContext(),a)}<div class="detail-archive">${archive}<div class="detail-expiry-note">${esc(expiryNote)}</div></div></div>`;
        cls=`detail-body ${isCurrent?'is-current':''} has-credits${ui.resetExpanded.has(a.email)?' reset-expanded':''}${ui.vaultExpanded.has(a.email)?' vault-expanded':''}`;break;}
      case 'confirm': {
        const quota=quotaSummary(a);
        // The window is restarted only when it is already open; a pure CLI or
        // Orca user gets a silent credential swap, so never promise a restart.
        const desktopOpen=data.chatgpt_running!==false;
        const scope=desktopOpen?'将重启 ChatGPT 桌面端。':'桌面端未运行；只替换账号凭据，不打开 ChatGPT。';
        title=ui.switchKind==='relay'?'账号接力':'切换账号';body=`<div class="confirm-mark">${icon('baton')}</div><h3 class="confirm-title">${ui.switchKind==='relay'?'下一棒，交给':'切换到'}<br>${esc(name(a))}</h3><p class="note">${esc(scope)}</p><button class="confirm-account" data-action="detail" ${attr} aria-label="查看 ${esc(name(a))} 的账号详情">${avatar(a)}<span class="confirm-account-copy"><span class="identity-title"><strong title="${esc(name(a))}">${esc(name(a))}</strong><span class="badge">${esc(plan(a?.plan))}</span></span><span class="confirm-account-quota">${quota}</span></span><span class="confirm-account-more">详情 ${icon('chevron')}</span></button>${data.operation?statusRegion(statusBar({text:data.operation.phase,tone:'progress',className:'operation-notice'})):''}`;
        foot=`<button class="control control--large secondary" data-action="back" ${data.switching?'disabled':''}>返回</button><button class="control control--large primary control--confirmation" data-action="execute-switch" ${attr} ${disabled()}>${ui.switchKind==='relay'?'开始接力':'确认切换'} ${icon('arrow')}</button>`;break;
      }
      case 'remote':
        ({title,body,cls,headActions}=window.NXRemote.view());break;
      case 'settings':
        ({title,body,cls}=window.NXViews.settings(viewContext()));break;
      case 'purchase':
        ({title,body,cls}=window.NXViews.purchase(viewContext()));break;
      case 'support-qr':({title,body,cls}=window.NXViews.supportQr(viewContext()));break;
      case 'update':({title,body,cls,foot,footClass}=window.NXViews.update(viewContext()));break;
      case 'resume':
        title='任务接续';body=resumeContent();cls='resume-body';headActions=`<span class="resume-inline-clear-slot">${window.NXSettingsContent.resumeClearControl(viewContext())}</span>`;break;
      case 'remove':
        title='归档账号';body=`<div class="confirm-mark">${icon('archive')}</div><h3 class="confirm-title">收起 ${esc(name(a))}？</h3><p class="note">凭据归档保留，可以恢复；该账号的快捷键分配也会保留。</p>`;foot=`<button class="control control--large secondary" data-action="back">保留</button><button class="control control--large primary control--confirmation" data-action="execute-remove" ${attr} ${disabled()}>确认归档</button>`;break;
      case 'add': {
        footClass='add-footer';
        title='添加账号'; cls='add-body';
        const button=(action,label,tone='secondary',off=false)=>actionButton({
          action,content:label,tone,confirmation:action==='start-add',className:tone==='secondary'?'secondary':'',size:'large',attrs:busy()||addPending||off?'disabled':''});
        const draft=addDraft??={fields:{email:data.add_state?.target||ui.email||'',password:'',material:''},problem:''};
        if(draft.completed){
          title='添加账号';
          body=`<div class="confirm-mark">${icon('check')}</div><h3 class="confirm-title">账号已添加</h3><p class="note">${esc(draft.completed)}</p>`;
          foot=button('finish-add-view','完成','primary');
          break;
        }
        const locked=!!(data.adding||ui.email||addPending||busy());
        const ready=data.add_login_status==='ready';
        const messages={existing:'这个账号已经在清单里',unchanged:'仍是原账号'};
        const progress=data.operation?.phase||data.login_progress?.message||messages[data.add_login_status]||(ready?'正在验证账号':'等待桌面端登录');
        const message=data.adding?progress:draft.problem||draft.message||'等待打开登录窗口';
        const email=ui.email||data.add_state?.target||'';
        const entry=window.NXVault.find(data,email);
        const expanded=draft.expanded??!!entry;
        const savingForm=expanded&&!entry&&!data.adding;
        body=`<div class="confirm-mark">${icon('plus')}</div>
          <h3 class="confirm-title">添加新账号</h3><p class="note">将重启 ChatGPT 桌面端。</p>
          <section class="add-material" aria-label="账号资料">
            <div class="confirm-account add-card interaction-row">
              <button class="add-import control--embedded" data-action="add-paste" aria-label="从剪贴板导入账号资料" ${data.adding||busy()||addPending?'disabled':''}>
                <span class="avatar">${icon('copy')}</span>
                <span class="confirm-account-copy"><span class="identity-title"><strong>${esc(email||'从剪贴板导入')}</strong></span>
                  <span class="confirm-account-quota"><span class="unavailable">${email?esc(draft.savedNotice||'已存登录资料'):'邮箱、密码和 2FA 密钥'}</span></span></span>
              </button>
              <button class="confirm-account-more add-toggle control--embedded" data-action="toggle-add-fields" aria-expanded="${expanded}" aria-controls="add-fields">${expanded?'收起':locked?'查看':'填写'} ${icon('chevron')}</button>
            </div>
            <div id="add-fields" ${expanded?'':'hidden'}>${entry?window.NXVault.credentialDetails(viewContext(),entry,false):window.NXVault.addForm(draft,esc,locked)}</div></section>
          ${data.adding||draft.problem||draft.message?statusRegion(statusBar({text:message,className:'flow-status',
            tone:draft.problem?'error':data.operation?'progress':ready||ui.email&&!data.adding?'success':'neutral',
            symbol:draft.problem?'info':ready||ui.email&&!data.adding?'check':'clock'})):''}`;
        foot=data.adding?button('cancel-add','取消并恢复')+button('finish-add','重试验证','primary',!ready)
          :button('import-credential-open','导入已有凭据')+(savingForm
            ?button('add-save','保存资料','primary')
            :button('start-add','打开登录窗口 '+icon('arrow'),'primary'));
        break;
      }
      case 'reauth': {
        if(!a){closeSheet();return;}
        title='重新登录';const pending=data.reauth?.email===a.email,started=pending&&data.reauth.phase!=='ready';
        // The account's own saved login material travels with the flow: one
        // click opens the e-mail, password and the live 2FA code. The title
        // replaces the decorative mark so all three rows fit without scrolling.
        body=`<h3 class="confirm-title">重新登录<br>${esc(name(a))}。</h3>${started?'':'<p class="note">将重启 ChatGPT 桌面端。</p>'}<div class="detail-compact flow-credential-card">${window.NXVault.row(viewContext(),a)}</div>${statusRegion(started||data.operation?statusBar({text:data.operation?.phase||data.login_progress?.message||'等待登录',tone:data.operation?'progress':'neutral',className:'flow-status'}):'')}`;
        foot=started?`<button class="control control--large secondary" data-action="cancel-reauth">取消并恢复</button><button class="control control--large primary" data-action="finish-reauth" ${disabled()}>重试验证</button>`:`<button class="control control--large secondary" data-action="${pending?'cancel-reauth':'back'}">返回</button><button class="control control--large primary control--confirmation" data-action="start-reauth" ${attr} ${disabled()}>打开登录窗口</button>`;break;}
      case 'scenarios':
        title='演示场景';body=`<div class="menu-list">${[['default','正常 · 含 1 个失败账号'],['detail-dense','详情含双额度与 Credits'],['banked-partial','重置次数有部分详情'],['banked-unknown','重置次数未提供'],['resume-progress','任务接续中'],['resume-waiting','等待可用接力账号'],['resume-failed','任务接续失败'],['reauth','账号需要重新登录'],['chatgpt-off','ChatGPT 桌面端未运行'],['complete','所有账号用量可读'],['usage-empty','所有用量均未提供'],['stale','额度缓存过期'],['expired','窗口到点待核验'],['fail-switch','下一次接力失败'],['many','14 个账号'],['empty','空账号清单'],['member-none','会员日期未提供']].map(([key,label])=>`<button class="control control--large secondary" data-action="scenario" data-value="${key}">${label}</button>`).join('')}</div>`;break;
      case 'error':
        closeSheet();return;
      default:{
        const proposal=window.NXDataTransfer?.view(ui.page,viewContext());
        if(!proposal){closeSheet();return;}
        ({title,body,cls,foot,footClass}=proposal);break;
      }
    }
    sheet.dataset.page=ui.page;
    const oldErrors=preserve?[...sheet.querySelectorAll('#form-error,#credential-error')].map(node=>[node.id,node.textContent]):[];
    const oldFields=[...sheet.querySelectorAll('.field')].map(n=>({node:n,id:n.id,value:n.value,invalid:n.getAttribute('aria-invalid'),focused:n===document.activeElement,start:n.selectionStart,end:n.selectionEnd}));
    const bodyClass=foot&&ui.page!=='update'?`${cls} flow-body`:cls;
    const markup=pageHead(title,headActions)+`<div class="sheet-body ${bodyClass}">${statusRegion()}${body}</div>`+(foot?`<footer class="sheet-foot ${footClass}">${foot}</footer>`:'');
    // Keep shared identity nodes alive across routes. New routes reset input
    // nodes and scroll; passive state refreshes preserve both.
    patchHTML(sheet,markup,{preserveFields:preserve});
    syncPanelFocusGuard();
    if(window.NXDataTransfer?.busy(ui.page))sheet.querySelector('.sheet-head [data-action="back"]').disabled=true;
    if(!preserve){const body=sheet.querySelector('.sheet-body');if(body)body.scrollTop=0;}
    if(preserve)for(const saved of oldFields){const node=document.getElementById(saved.id);if(node&&sheet.contains(node)){if(node!==saved.node)node.replaceWith(saved.node);const live=saved.node;live.value=saved.value;if(saved.invalid)live.setAttribute('aria-invalid',saved.invalid);if(saved.focused){live.focus({preventScroll:true});try{live.setSelectionRange(saved.start,saved.end);}catch{}}}}
    if(ui.page==='add'&&addDraft)for(const [field,value] of Object.entries(addDraft.fields)){
      const input=sheet.querySelector('#add-'+field);
      if(input&&input.value!==value)input.value=value;
    }
    for(const [id,text] of oldErrors){const node=sheet.querySelector('#'+id);if(node)node.textContent=text;}
    paintNotifications();restoreScroll(sheet,position);restoreFocus(sheet,key);feedback.paint();
    bindUsageRail(sheet.querySelector('.usage-platform-rail'));
    if(preserve)window.NXMotion?.paint(sheet);
    window.NXUsageMotion?.afterPatch(sheet,rangePose);
  }
  const inlineWrites=new Map();
  async function saveInline(source,{id,key,method,args,value,commit,clear,errorId='form-error'}) {
    if(inlineWrites.has(key))return;
    const ticket=navigation.ticket(),revision=ui.fieldRevisions.get(key)||0;
    const error=$('#'+errorId);if(error)error.textContent='';
    const write={};inlineWrites.set(key,write);const token=feedback.begin(source,'正在保存…');
    try {
      const result=await api(method,...args);
      if(!result||result.ok!==true)throw new Error(result?.error||'保存未完成，请重试');
      commit(result);
      if(inlineWrites.get(key)===write)inlineWrites.delete(key);
      const unchanged=(ui.fieldRevisions.get(key)||0)===revision;
      if(unchanged)clear();
      if(navigation.current(ticket)){
        if(unchanged){const field=$('#'+id);if(field)field.value=value;}
        render();
        feedback.finish(token,{text:unchanged?'已保存':'先前内容已保存，当前修改尚未保存'});
      }else feedback.finish(token);
      // Refresh is observation after a committed write, never a second save.
      await poll(true);
    } catch(error) {
      feedback.finish(token);
      if(navigation.current(ticket))formError(error.message||'保存未完成，输入已保留',errorId);
    } finally {if(inlineWrites.get(key)===write)inlineWrites.delete(key);}
  }
  async function saveAccountField(source,email,field) {
    const id=field==='alias'?'alias':'manual-date',node=$('#'+id);
    if(!node)return;
    const value=field==='alias'?node.value.trim():node.value;
    if(field==='alias'&&([...value].length>config.limits.alias||/\p{C}/u.test(value))){fieldError('#'+id,`昵称最多 ${config.limits.alias} 个可显示字符`);return;}
    if(field==='subscription_date'&&!node.validity.valid){fieldError('#'+id,'请输入有效的到期日期');return;}
    await saveInline(source,{id,key:email+':'+id,method:'update_account_meta',args:[email,{[field]:value|| (field==='alias'?'':null)}],value,
      commit:result=>{const a=data.accounts.find(a=>a.email===email);if(a){if(field==='alias')a.alias=result.meta.alias;else a.manual_subscription_date=result.meta.subscription_date;}},
      clear:()=>{const draft=ui.metaDrafts.get(email);if(draft){delete draft[field];if(!Object.keys(draft).length)ui.metaDrafts.delete(email);}}});
  }
  const actionLabels={
    retry_query:'正在恢复查询…',
    launch_chatgpt:'正在打开 ChatGPT…',refresh:'正在刷新…',refresh_one:'正在刷新…',
    check_update:'正在检查…',download_update:'正在准备下载…',cancel_update_download:'正在取消下载…',install_update:'正在重启…',
    set_preferences:'正在保存…',set_account_meta:'正在保存…',set_auto_relay_account:'正在保存…',
    set_relay_pick:'正在设置…',cancel_relay_pick:'正在取消…',consume_reset:'正在重置…',set_account_hotkey:'正在保存…',adopt_current:'正在保存…',
    add_start:'正在打开登录窗口',add_finish:'正在保存…',add_cancel:'正在恢复…',
    reauth_start:'正在打开登录窗口',reauth_finish:'正在验证…',reauth_cancel:'正在恢复…',
    switch:'正在切换…',relay:'正在接力…',remove:'正在归档…',restore:'正在恢复…',
    clear_resume_history:'正在清理…',open_resume_task:'正在定位…',retry_resume_task:'正在排队…',copy_text:'正在复制…'
  };
  const actionResults={launch_chatgpt:'已请求打开',set_preferences:'已保存',set_auto_relay_account:'已保存',set_relay_pick:'已设置',cancel_relay_pick:'已取消',copy_text:'已复制'};
  async function actionFrom(source,method,...args) {
    if(acting)return null;
    const ticket=navigation.ticket();
    if(['set_preferences','set_account_meta'].includes(method)){const error=$('#form-error');if(error)error.textContent='';}
    acting=true;
    const dockAction=new Set(['launch_chatgpt','adopt_current','add_start','add_finish','add_cancel','reauth_start','reauth_finish','reauth_cancel','switch','relay','consume_reset','remove','restore','open_resume_task']);
    const usesDock=dockAction.has(method),operation={text:actionLabels[method]||'处理中…',ticket};
    if(usesDock)controlOperation=operation;
    const token=usesDock?null:feedback.begin(source,actionLabels[method]||'处理中…');render();
    try {
      const result=await api(method,...args);
      if(result?.ok===false)throw new Error(result.error||result.err||'操作未被接受');
      await poll(true);
      feedback.finish(token,{text:method==='set_relay_pick'?result?.message||actionResults[method]:actionResults[method]||''});
      return result;
    } catch(error) {
      feedback.finish(token);
      if(navigation.current(ticket)) {
        if($('#form-error')&&['set_account_meta','set_preferences'].includes(method))formError(error.message||'保存失败，请重试');
        else notify(error.message||'本地操作失败',{tone:'error'});
      }
      return null;
    } finally {if(controlOperation===operation)controlOperation=null;acting=false;render();}
  }
  const action=(method,...args)=>actionFrom(null,method,...args);
  async function performPoll() {
    try{
      const settingsTicket=preferences.readTicket();
      const preload=(multi&&!ui.page)||!ui.agentUsage||(!ui.page&&ui.days===30&&ui.agentUsage.pending);
      const value=await api('get_data',Boolean(preload));if(!value||!Array.isArray(value.accounts))throw new Error('状态格式不正确');
      const homeChanged=multi&&!ui.page&&value.agent_usage&&JSON.stringify(ui.agentUsage)!==JSON.stringify(value.agent_usage);
      if(value.agent_usage){
        if((multi||ui.days===30)&&!ui.page){ui.agentUsage=value.agent_usage;ui.agentUsageDays=30;}
        delete value.agent_usage;
      }
      const previousAddStatus=data.add_login_status,revealAdd=workflowResume,recovered=!!bridgeError;
      const prev=JSON.stringify(data);data={...value,settings:{...defaults,...value.settings}};preferences.reconcile(data,settingsTicket);connected=true;bridgeError='';workflowResume=false;
      applyAppearance(data.settings.appearance);
      const homeAdopted=adoptHomeSettings(data.settings);
      let extraChanged=homeChanged||homeAdopted;
      const ticket=navigation.ticket(),period=ui.days;
      const usageRevision=Number(value.usage_revision||0);
      if(ui.page?.startsWith('usage') && (ui.usage==null || usageRevision!==ui.usageRevision)) {
        const usage=await api('read_usage_all',ui.days);
        const signature=v=>JSON.stringify(v ? {...v,generated_at:0} : v);
        if(navigation.current(ticket)&&ui.page==='usage'&&ui.days===period){extraChanged=signature(usage)!==signature(ui.usage);ui.usage=usage;ui.usageRevision=usageRevision;}
      }
      if(ui.page==='usage'&&!ui.agentRefreshing)void loadAgentUsage(ticket,period);
      if(ui.page==='settings'&&ui.disclosures.has('archives')&&ui.inlineLoading.archives==='ready') {
        const archives=await api('get_archives');
        if(navigation.current(ticket)&&(ui.page==='settings'&&ui.disclosures.has('archives')&&ui.inlineLoading.archives==='ready')){extraChanged=JSON.stringify(archives)!==JSON.stringify(ui.archives);ui.archives=archives;}
      }
      if(ui.page==='resume'||ui.page==='settings'&&ui.disclosures.has('resume-history')) {
        const details=await api('get_resume_details');
        if(navigation.current(ticket)&&(ui.page==='resume'||ui.page==='settings'&&ui.disclosures.has('resume-history'))){
        extraChanged=JSON.stringify(details)!==JSON.stringify(ui.resumeDetails)||extraChanged;
        ui.resumeDetails=details;
        const ids=new Set(details.map(s=>s.id));
        ui.resumeExpanded=new Set([...ui.resumeExpanded].filter(id=>ids.has(id)));
        ui.resumeCollapsed=new Set([...ui.resumeCollapsed].filter(id=>ids.has(id)));
        }
      }
      if(prev!==JSON.stringify(data)||extraChanged||recovered)render();
      // A restored multi-Agent home needs one read with agent usage preloaded.
      if(homeAdopted&&multi&&!ui.page)void poll(true);
      if(navigation.current(ticket)&&data.adding&&(revealAdd||data.add_login_status==='ready'&&previousAddStatus!=='ready')&&ui.page!=='add')show('add');
      if(revealAdd&&data.reauth&&ui.page!=='reauth')show('reauth',data.reauth.email);
      if(data.login_result?.id&&data.login_result.id!==lastLoginResult){
        lastLoginResult=data.login_result.id;
        if(ui.page==='add'&&addDraft&&data.login_result.kind==='adding'&&!data.adding){addDraft.completed=data.login_result.email||data.current||data.login_result.message;renderSheet();}
        else if(ui.page==='reauth')closeSheet();
        notify(data.login_result.message,{tone:data.login_result.quota_ok?'success':'warning'});
      }
      const terminal=ui.submitted&&((data.recent_results||[]).find(r=>r.id===ui.submitted)||(data.last_result?.id===ui.submitted?data.last_result:null));
      if(terminal){
        const done=terminal;ui.submitted=null;
        if(done.ok && data.current===done.target){if(navigation.current(ui.submittedEpoch))closeSheet();notify('已切换到 '+name(current()),{tone:'success'});}
        else if(!done.ok){if(data.reauth&&navigation.current(ui.submittedEpoch))show('reauth',data.reauth.email);notify(data.last_error?.message||'接力未完成',{tone:'error'});}
      }
      const resetDone=resetSubmission&&((data.recent_results||[]).find(r=>r.id===resetSubmission)||(data.last_result?.id===resetSubmission?data.last_result:null));
      if(resetDone){resetSubmission=null;if(resetDone.ok)notify(resetDone.message||'重置已完成',{tone:'success'});}
      // Backend errors already have one persistent status entry; never echo a second toast.
    }catch(e){bridgeError=e.message;renderHome();}
    finally{schedulePoll();}
  }
  const agentUsageReads=new Map();
  async function loadAgentUsage(ticket=navigation.ticket(),period=ui.days,force=false,platform='all') {
    try {
      let request=force?null:agentUsageReads.get(period);
      if(!request){
        request=api('read_agent_usage',period,platform,null,force,false);
        if(!force){
          request=request.finally(()=>agentUsageReads.delete(period));
          agentUsageReads.set(period,request);
        }
      }
      const report=await request;
      if(!navigation.current(ticket)||ui.page!=='usage'||ui.days!==period)return;
      if(platform!=='all')return loadAgentUsage(ticket,period);
      if(ui.agentUsageDays!==period||JSON.stringify(report)!==JSON.stringify(ui.agentUsage)){
        ui.agentUsage=report;ui.agentUsageDays=period;
        if(!['all','codex'].includes(ui.usagePlatform)&&!report.available[ui.usagePlatform])ui.usagePlatform='all';
        if(!ui.usage||ui.usage.period.days===period||ui.scope.startsWith('agent:'))renderSheet(true);
      }
    } catch(error) {
      if(force&&navigation.current(ticket))notify(error.message||'本机用量读取失败');
    }
  }
  async function loadUsage(animate=false) {
    const ticket=navigation.ticket(),period=ui.days;
    if(!ui.agentRefreshing)void loadAgentUsage(ticket,period);
    try {
      const result=await api('read_usage_all',period);
      if(navigation.current(ticket)&&ui.page==='usage'&&period===ui.days){ui.usage=result;ui.usageRevision=Number(data.usage_revision||0);renderSheet(true,animate);}
    } catch(error){if(navigation.current(ticket))notify(error.message||'用量读取失败');}
  }
  async function openUsage(scope='all',force=false) {
    if(scope!=='all'&&!ui.agentUsage?.rows?.some(r=>'agent:'+r.id===scope)&&!data.accounts.some(a=>a.email===scope)&&!ui.usage?.rows?.some(r=>r.email===scope&&r.archived))scope='all';
    if(ui.page!=='usage'||ui.scope!==scope){
      if(ui.page)ui.history.push(sheetHistory());
      if(ui.page!=='usage'&&scope==='all')ui.usagePlatform='all';
      ui.scope=scope;show('usage',null,false);
    }
    const ticket=navigation.ticket();
    await loadUsage();
    if(!navigation.current(ticket))return;
    if(scope!=='all'&&ui.usage?.rows?.some(r=>r.email===scope&&r.archived))return;
    // Refresh is a bridge transaction; leaving the screen never causes navigation.
    const platform=scope.startsWith('agent:')?scope.split(':')[1]:scope==='all'?ui.usagePlatform:'codex';
    if(force) {
      ui.agentRefreshing=true;renderSheet(true);
      try {
        const local=loadAgentUsage(ticket,ui.days,true,platform);
        if(['all','codex'].includes(platform)){
          await action('refresh_usage_scope',scope==='all'?null:scope);
        }
        await local;
      } finally {ui.agentRefreshing=false;if(ui.page==='usage')renderSheet(true);}
    }
    else if(['all','codex'].includes(platform)){try{await api(scope==='all'?'get_usage_all':'get_usage',...(scope==='all'?[false]:[scope,false]));}catch(error){if(navigation.current(ticket))notify(error.message);}}
  }
  async function openResumeDetails() {
    let ticket=navigation.ticket();
    try {
      const details=await api('get_resume_details');
      if(!navigation.current(ticket))return;
      ui.resumeDetails=details;ui.resumePage=1;
      show('settings');selectSettingDisclosure('resume-history');ui.inlineLoading['resume-history']='ready';renderSheet();
      ticket=navigation.ticket();
      const body=sheet.querySelector('.sheet-body'),history=body.querySelector('[data-disclosure="resume-history"]');
      body.scrollTop+=history.getBoundingClientRect().top-body.getBoundingClientRect().top-4;
      if(data.resume?.id) await api('mark_resume_seen',data.resume.id);
      await poll(true);
    }catch(error){if(navigation.current(ticket))notify(error.message||'接续记录读取失败');}
  }
  async function loadInline(key,force=false) {
    const spec={archives:['get_archives','archives'],'resume-history':['get_resume_details','resumeDetails']}[key];
    const ticket=navigation.ticket(),previous=ui.inlineRequests[key];
    if(!spec||!force&&ui.inlineLoading[key]==='ready'||!force&&ui.inlineLoading[key]==='loading'&&previous?.ticket===ticket)return;
    const request={ticket};ui.inlineRequests[key]=request;ui.inlineLoading[key]='loading';renderSheet();
    try {
      const value=await api(spec[0]);
      if(ui.inlineRequests[key]!==request)return;
      if(!navigation.current(ticket)){ui.inlineLoading[key]='idle';return;}
      ui[spec[1]]=value;ui.inlineLoading[key]='ready';renderSheet();
    }catch(error){
      if(ui.inlineRequests[key]!==request)return;
      ui.inlineLoading[key]=navigation.current(ticket)?'error':'idle';
      if(navigation.current(ticket))renderSheet();
    }
  }
  const settingDisclosureKeys=new Set(['appearance','notifications','relay','early-anchor','message','hotkeys','archives','resume-history']);
  function disclose(change){
    if(window.NXDisclosure)window.NXDisclosure.transact(sheet,change);
    else change();
  }
  function selectSettingDisclosure(key) {
    for(const k of settingDisclosureKeys)if(k!==key)ui.disclosures.delete(k);
    ui.disclosures.add(key);
    for(const node of sheet.querySelectorAll('.settings-body details[data-disclosure]')) {
      if(node.dataset.disclosure!==key){if(node.__nxDisclosureIntent===undefined)node.open=false;node.querySelector('summary')?.setAttribute('aria-expanded','false');}
    }
    if(key!=='hotkeys')ui.recording=null;
  }
  function syncDisclosure(d) {
    const key=d.dataset?.disclosure;if(!key||!d.isConnected||!sheet.contains(d))return;
    if(window.NXDisclosure?.isOpen(d)??d.open){
      if(ui.page==='settings'&&settingDisclosureKeys.has(key))selectSettingDisclosure(key);
      else {
        ui.disclosures.add(key);
        if(ui.page==='detail'&&key.startsWith('meta:')&&(ui.resetExpanded.size||ui.vaultExpanded.size)){
          ui.resetExpanded.clear();
          ui.vaultExpanded.clear();
          clearCredentialForms();
          renderSheet();
        }
      }
      if(ui.inlineLoading[key]!=='error')loadInline(key);
    }else {
      ui.disclosures.delete(key);
      if(key==='hotkeys')ui.recording=null;
    }
    statusDock.refresh();
  }
  // Native toggle events are queued. Record clicks synchronously so a fast
  // save or refresh cannot rebuild an accordion using its previous state.
  app.addEventListener('toggle',event=>syncDisclosure(event.target),true);
  async function requestSwitch(target, kind='manual') {
    if(!target||target===data.current||busy()||data.adding)return;
    ui.switchKind=kind;
    show('confirm',target);
  }
  async function executeSwitch(target,source=null) {
    if(ui.page!=='confirm')show('confirm',target);
    ui.submittedEpoch=navigation.ticket();
    const r=await actionFrom(source,ui.switchKind==='relay'?'relay':'switch',target);
    if(r?.already_current){closeSheet();return;}
    if(r?.operation_id){ui.submitted=r.operation_id;await poll();}
  }
  function paintResumeClearControl() {
    for(const slot of sheet.querySelectorAll('.resume-inline-clear-slot'))
      patchHTML(slot,window.NXSettingsContent.resumeClearControl(viewContext()));
    feedback.paint();
  }
  function cancelResumeClear() {
    if(!ui.resumeClearConfirm)return false;
    ui.resumeClearConfirm=false;paintResumeClearControl();return true;
  }
  app.addEventListener('pointerdown',event=>{
    if(ui.resumeClearConfirm&&!event.target.closest('[data-action="resume-clear"]'))cancelResumeClear();
  },true);
  app.addEventListener('focusout',event=>{
    if(ui.resumeClearConfirm&&event.target.closest('[data-action="resume-clear"]')&&!event.relatedTarget?.closest?.('[data-action="resume-clear"]'))cancelResumeClear();
  });

  app.addEventListener('click',async e=>{
    if(ui.resumeClearConfirm&&!e.target.closest('[data-action="resume-clear"]'))cancelResumeClear();
    const summary=e.target.closest('details[data-disclosure] > summary');
    if(summary){
      e.preventDefault();const d=summary.parentElement,opening=!(window.NXDisclosure?.isOpen(d)??d.open),body=d.closest('.sheet-body');
      const preservedScroll=body?.scrollTop||0;
      summary.focus({preventScroll:true});
      if(ui.page==='settings')holdContentScroll(body,preservedScroll);
      disclose(()=>{
        if(opening&&ui.page==='settings')selectSettingDisclosure(d.dataset.disclosure);
        d.open=opening;summary.setAttribute('aria-expanded',String(opening));syncDisclosure(d);
      });
      // Reveal a partially clipped heading on open.
      if(opening&&d.isConnected){const r=summary.getBoundingClientRect(),v=body?.getBoundingClientRect();if(v&&r.top<v.top)body.scrollTop-=v.top-r.top;}
      return;
    }
    const b=e.target.closest('[data-action]');if(!b||b.disabled)return;
    if(b.dataset.rootNav==='true'&&ui.page)closeSheet();
    const target=b.dataset.email,val=b.dataset.value;
    const ticket=navigation.ticket(),run=(method,...args)=>actionFrom(b,method,...args);
    if(window.NXDataTransfer?.handle(b,{...viewContext(),show,back,disclose,render:()=>renderSheet()}))return;
    if(ui.page==='remote'&&b.dataset.action.startsWith('remote-')){await window.NXRemote.handle(b,remoteContext(),sheet);return;}
    try { switch(b.dataset.action){
      case 'refresh-state':{const token=feedback.begin(b,'正在检测…');await poll(true);feedback.finish(token,{text:bridgeError?'':'已重新检测'});break;}
      case 'home-scan':await scanHome();break;
      case 'refresh':
        if(multi&&!ui.page&&current()&&!data.adding)void scanHome();
        if(data.accounts.length)await run('refresh');else show('add');break;
      case 'refresh-one':await run('refresh_one',target);break;
      case 'retry-query':await run('retry_query',target);break;
      case 'reauth':show('reauth',target);break;
      case 'hide':if(config.demo){app.style.opacity='.35';notify('演示：窗口已隐藏，点击任意位置恢复');app.onclick=()=>{app.style.opacity='1';app.onclick=null;};}else await api('hide');break;
      case 'dismiss-status':
        dismissedStatus=activeStatusKey;paintNotifications();
        if(data.resume&&!['switching','resuming','waiting_account'].includes(data.resume.phase)){
          try{await api('mark_resume_seen',data.resume.id);await poll(true);}
          catch(error){notify(error.message||'提示收起未保存，请稍后重试');}
        }
        break;
      case 'dismiss-feedback':clearNotification();break;
      case 'feedback-details':{clearNotification();break;}
      case 'remote':show('remote');break;
      case 'settings':show('settings');break;
      case 'purchase-account':show('purchase');break;
      case 'support-qr':show('support-qr');break;
      case 'open-update':show('update');break;
      case 'toggle-update-notes':disclose(()=>{const key='update-notes';ui.disclosures.has(key)?ui.disclosures.delete(key):ui.disclosures.add(key);renderSheet();});break;
      case 'open-github':await actionFrom(b,'open_github');break;
      case 'check-update':await actionFrom(b,'check_update');break;
      case 'download-update':await actionFrom(b,'download_update');break;
      case 'cancel-update-download':await actionFrom(b,'cancel_update_download');break;
      case 'install-update':await actionFrom(b,'install_update');break;
      case 'copy-purchase-qq':{
        const field=$('#purchase-qq');if(!field)break;
        let copied=false;
        try {if(navigator.clipboard?.writeText){await navigator.clipboard.writeText(field.value);copied=true;}}catch{}
        if(!navigation.current(ticket))break;
        if(!copied&&field.isConnected){
          field.focus({preventScroll:true});field.select();
          try {copied=document.execCommand('copy');}catch{}
          if(copied&&b.isConnected)b.focus({preventScroll:true});
        }
        notify(copied?'QQ号已复制':'复制未完成，请选中QQ号手动复制',{tone:copied?'success':'error'});
        break;
      }
      case 'automation':show('automation');break;
      case 'notifications':show('notifications');break;
      case 'resume-clear':{
        if(acting||ui.resumeClearPending)break;
        if(!ui.resumeClearConfirm){
          ui.resumeClearConfirm=true;paintResumeClearControl();
          $('#announcer').textContent='再次点击确认，清理已结束的接续记录。';break;
        }
        holdContentScroll(sheet.querySelector('.sheet-body'));
        ui.resumeClearConfirm=false;ui.resumeClearPending=true;
        try {
          if(await run('clear_resume_history')&&navigation.current(ticket)){
            ui.resumePage=1;
            renderSheet();
            (sheet.querySelector('[data-disclosure="resume-history"] > summary')||$('#sheet-title'))?.focus({preventScroll:true});
            $('#announcer').textContent='已清理已结束的接续记录，进行中的接续已保留。';
          }
        } finally {
          ui.resumeClearPending=false;
          if(navigation.current(ticket))renderSheet();
        }
        break;
      }
      case 'relay-accounts':show('relay-accounts');break;
      case 'resume-details':await openResumeDetails();break;
      case 'resume-message':show('resume-message');break;
      case 'save-resume-message':{
        const message=$('#resume-message').value.trim();
        if(!message||[...message].length>200||!/^\P{C}+$/u.test(message)){
          fieldError('#resume-message','请输入 1–200 个可显示字符，不能换行');break;
        }
        await saveInline(b,{id:'resume-message',key:'message',method:'set_preferences',args:[{resume_message:message}],value:message,
          commit:()=>{data.settings.resume_message=message;},clear:()=>{ui.messageDraft=null;}});
        break;}
      case 'resume-toggle':{
        const session=ui.resumeDetails.find(s=>s.id===val);
        if(!session)break;
        disclose(()=>{const set=ui.resumeExpanded;if(set.has(val))set.clear();else {set.clear();set.add(val);}renderSheet();});break;}
      case 'open-resume-task':await run('open_resume_task',val);break;
      case 'ack-resume-task':
        if(window.confirm('请先核对原任务和排队消息。确认这条接续从未发送？确认将记入日志，之后仍需手动重试。'))
          await run('retry_resume_task',b.dataset.revision,val,true);
        break;
      case 'retry-resume-task':await run('retry_resume_task',b.dataset.revision,val);break;
      case 'home-mode':
        multi=!multi;
        modeKnown=true;
        saveHomeMode();
        renderHome();
        if(document.documentElement.dataset.motion==='on'){
          home.dataset.enter=multi?'agents':'chat';
          clearTimeout(homeTransition);
          homeTransition=setTimeout(()=>delete home.dataset.enter,220);
        }
        if(multi)poll(true);break;
      case 'home':closeSheet();break;
      case 'detail':show('detail',target);break;
      case 'toggle-reset-credits':disclose(()=>{resetConfirmation=null;if(ui.resetExpanded.has(target))ui.resetExpanded.delete(target);else {ui.resetExpanded.add(target);ui.vaultExpanded.delete(target);clearCredentialForms();ui.disclosures.delete('meta:'+target);}renderSheet();});break;
      case 'toggle-vault':disclose(()=>{if(ui.vaultExpanded.has(target)){ui.vaultExpanded.delete(target);clearCredentialForms();}else {ui.vaultExpanded.add(target);ui.disclosures.delete('meta:'+target);ui.resetExpanded.delete(target);ui.collectionPages['reset:'+target]=1;}renderSheet();});break;
      case 'vault-import-authenticator': {
        if(credentialPages.has(ui.page)&&target===ui.email&&data.accounts.some(account=>account.email===target)){
          const binding=window.NXBinding.initial(target);
          disclose(()=>{clearCredentialForms();ui.binding=binding;renderSheet();});
          revealCredentialActions('.binding-actions',()=>ui.binding===binding);
        }
        break;}
      case 'binding-cancel':
        disclose(()=>{clearBinding();renderSheet();});break;
      case 'binding-file':await readBinding('mfa_choose');break;
      case 'binding-read':await readBinding('mfa_clipboard');break;
      case 'binding-reselect':{
        const binding=ui.binding;
        if(!binding||binding.busy)break;
        disclose(()=>{clearBinding();ui.binding=window.NXBinding.initial(binding.email);renderSheet();});break;}
      case 'binding-copy':{
        const code=window.NXVault.codeWindow(window.NXBinding.preview(ui.binding,data))?.code;
        if(code)await copyValue(b,code);break;}
      case 'binding-confirm':{
        const binding=ui.binding;
        const preview=window.NXBinding.preview(binding,data);
        if(!credentialPages.has(ui.page)||!binding||binding.email!==ui.email||binding.busy||!preview?.code)break;
        binding.error='';binding.busy=true;renderSheet();
        try{
          const result=await api('mfa_commit',{email:binding.email,token:binding.pending.token,confirmed:true});
          if(!navigation.current(ticket)||ui.binding!==binding)break;
          if(!result?.ok){binding.error=result?.error||'保存未完成';break;}
          await poll(true);
          if(ui.binding===binding)disclose(()=>{ui.binding=null;renderSheet();});
        }catch(error){binding.error=error.message||'保存未完成';}
        finally{binding.busy=false;if(ui.binding===binding)renderSheet();}
        break;}
      case 'vault-edit':{
        if(!credentialPages.has(ui.page)||target!==ui.email||!ui.vaultExpanded.has(target))break;
        const editor={email:target,password:'',saving:false};
        disclose(()=>{clearCredentialForms();ui.vaultEditor=editor;renderSheet();});
        $('#vault-password')?.focus({preventScroll:true});
        revealCredentialActions('.credential-editor > .vault-inline-actions',()=>ui.vaultEditor===editor&&!editor.saving);
        break;}
      case 'vault-cancel':{
        clearCredentialForms();disclose(()=>renderSheet());sheet.querySelector('[data-action="vault-edit"]')?.focus({preventScroll:true});break;}
      case 'vault-save':{
        const editor=ui.vaultEditor;
        if(!editor||editor.email!==ui.email||!editor.password||editor.saving)break;
        editor.saving=true;
        renderSheet();
        const input=$('#vault-password');
        if(input)input.readOnly=true;
        try{
          const result=await api('vault_save',{email:editor.email,password:editor.password});
          if(!navigation.current(ticket)||ui.vaultEditor!==editor)break;
          if(!result?.ok){formError(result?.error||'密码保存未完成','credential-error');break;}
          if(ui.vaultReveal?.email===editor.email)ui.vaultReveal.value=editor.password;
          await poll(true);
          if(ui.vaultEditor===editor){
            disclose(()=>{clearCredentialForms();renderSheet();});
            sheet.querySelector('[data-action="vault-edit"]')?.focus({preventScroll:true});
            $('#announcer').textContent='密码已保存';
          }
        }catch(error){
          if(ui.vaultEditor===editor)formError(error.message||'密码保存未完成','credential-error');
        }finally{
          editor.saving=false;
          if(ui.vaultEditor===editor){
            if(input)input.readOnly=false;
            renderSheet();
          }
        }
        break;}
      case 'vault-reveal':{
        const who=target;
        if(ui.vaultReveal?.email===who){ui.vaultReveal=null;renderSheet();break;}
        const secret=await api('vault_secret',{email:who,field:'password'});
        if(!navigation.current(ticket)||ui.vaultEditor||!(ui.page==='add'?sheet.querySelector('#add-fields:not([hidden]) [data-action="vault-reveal"]')?.dataset.email===who:ui.vaultExpanded.has(who)))break;
        if(!secret||secret.ok===false||!secret.value){notify(secret?.error||'没有保存这个账号的密码',{tone:'error'});break;}
        ui.vaultReveal={email:who,value:secret.value};
        renderSheet();
        break;}
      case 'vault-copy':{
        let copyText='';
        if(val==='email')copyText=target;
        else if(val==='code')copyText=window.NXVault.codeWindow(window.NXVault.find(data,target))?.code||'';
        else {const secret=await api('vault_secret',{email:target,field:val});copyText=secret?.value||'';}
        if(!navigation.current(ticket))break;
        if(!copyText){notify('没有可复制的内容',{tone:'error'});break;}
        await copyValue(b,copyText);break;}
      case 'vault-import':{
        const result=await api('vault_import',{text:ui.vaultDraft||''});
        if(result?.ok===false){notify(result.error||'导入未完成',{tone:'error'});break;}
        ui.vaultDraft='';const input=$('#vault-import');if(input)input.value='';await poll(true);renderSheet();notify(`已导入 ${result?.added??0} 个账号${result?.skipped?`，第 ${result.lines.join('、')} 行格式需修改`:''}`);break;}
      case 'toggle-add-fields':addDraft.expanded=b.getAttribute('aria-expanded')!=='true';ui.vaultReveal=null;renderSheet();break;
      case 'add-save':
      case 'start-add':
      case 'add-paste':{
        if(addPending||!addDraft)break;
        const action=b.dataset.action, request={};
        addPending=request;renderSheet();
        try {
          if(action==='add-paste'){
            let text='';
            try{text=config.demo?await navigator.clipboard.readText():await api('read_account_clipboard');}catch{}
            if(addPending!==request||!navigation.current(ticket))break;
            if(!text){addDraft.expanded=true;addDraft.problem='剪贴板为空';break;}
            ui.email=null;
            addDraft=window.NXVault.readDelivery(text);
            if(addDraft.problem){addDraft.expanded=true;break;}
          }
          const fields=addDraft.fields;
          if(!ui.email && (action!=='start-add'||Object.values(fields).some(Boolean))){
            if(!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(fields.email.trim())||!fields.password){
              addDraft.problem='邮箱或密码无效';break;
            }
            const result=await api('vault_save',{...fields,email:fields.email.trim(),create_only:true});
            if(addPending!==request||!navigation.current(ticket))break;
            if(!result?.ok&&!result?.existing){addDraft.expanded=true;addDraft.problem=result?.error||'导入未完成，请重试。';break;}
            ui.email=fields.email.trim();
            fields.password='';fields.material='';addDraft.expanded=true;ui.vaultReveal=null;
            addDraft.original='';addDraft.problem='';
            await poll(true);
            if(addPending!==request||!navigation.current(ticket))break;
            addDraft.savedNotice=result.existing?'使用已存资料':'登录资料已保存';
          }
          if(action==='start-add'){
            const result=await run('add_start',ui.email||null);
            if(result&&ui.page==='add'&&data.reauth?.email)show('reauth',data.reauth.email);
          }
        }finally{
          if(addPending===request){addPending=null;if(navigation.current(ticket))renderSheet();}
        }
        break;}
      case 'use-reset':{
        const account=data.accounts.find(a=>a.email===target),creditId=b.dataset.credit;
        if(!account||busy()||acting)break;
        if(resetConfirmation?.email!==target||resetConfirmation?.creditId!==creditId||resetConfirmation?.identityKey!==account.identity_key){
          resetConfirmation={email:target,creditId,identityKey:account.identity_key,
            requestId:account.reset_attempt?.credit_id===creditId?account.reset_attempt.request_id:resetRequestId()};
          renderSheet();break;
        }
        const requestId=resetConfirmation.requestId;resetConfirmation=null;
        const result=await run('consume_reset',target,creditId,requestId);
        if(result?.accepted){resetSubmission=result.operation_id;await poll(true);}
        break;}
      case 'back':back();break;
      case 'relay':
        if(config.demo&&b.closest('.mq-top')){await run('relay',relay()?.email);break;}
        await requestSwitch(relay()?.email,'relay');break;
      case 'launch-chatgpt':await run('launch_chatgpt');break;
      case 'switch':
        if(config.demo&&b.closest('.mq-chat')){await run('switch',target);break;}
        await requestSwitch(target);break;
      case 'execute-switch':await executeSwitch(target,b);break;
      case 'toggle':preferences.set(b.dataset.key,!data.settings[b.dataset.key]);break;
      case 'auto-relay-account':preferences.set('account:'+target,b.getAttribute('aria-checked')!=='true');break;
      case 'early-anchor-account':preferences.set('anchor:'+target,b.getAttribute('aria-checked')!=='true');break;
      case 'pref':window.NXMotion?.settlePage();preferences.set(b.dataset.key,val);break;
      case 'collection-page':{
        const key=b.dataset.key,position=captureScroll(sheet),focus=focusKey(b);
        ui.collectionPages[key]=Math.max(1,(Number(ui.collectionPages[key])||1)+(val==='next'?1:-1));
        ui.recording=null;renderSheet();restoreScroll(sheet,position);
        const list=[...sheet.querySelectorAll('[data-collection]')].find(n=>n.dataset.collection===key);
        const control=list?.querySelector(`[data-action="collection-page"][data-value="${focus.value}"]`);
        (control&&!control.disabled?control:list?.querySelector('.resume-inline-pager'))?.focus({preventScroll:true});
        break;}
      case 'resume-page':{
        const body=sheet.querySelector('[data-disclosure="resume-history"] .disclosure-body');
        if(!body)break;
        const position=captureScroll(sheet),key=focusKey(document.activeElement);
        ui.resumePage=Math.max(1,(Number(ui.resumePage)||1)+(val==='next'?1:-1));
        patchHTML(body,window.NXSettingsContent.resumeHistory(viewContext()));
        if(key?.action==='resume-page'){
          const control=body.querySelector(`[data-action="resume-page"][data-value="${key.value}"]`);
          (control&&!control.disabled?control:body.querySelector('.resume-inline-pager'))?.focus({preventScroll:true});
        }
        restoreScroll(sheet,position);
        break;}
      case 'inline-reload':await loadInline(val,true);break;
      case 'hotkeys':show('hotkeys');break;
      case 'record-hotkey':ui.recording=target;renderSheet();break;
      case 'pick':{const clearing=data.settings.relay_pick===target||data.relay_wait?.email===target;await run(clearing?'cancel_relay_pick':'set_relay_pick',target);break;}
      case 'quota-overview':show('quota-overview');break;
      case 'quota-metric':window.NXMotion?.settlePage();ui.quotaMetric=val;if(val==='time'&&ui.quotaScope==='relay')ui.quotaScope='five';renderSheet();break;
      case 'quota-scope':window.NXMotion?.settlePage();ui.quotaScope=val;if(val==='relay')ui.quotaMetric='quota';renderSheet();break;
      case 'usage-all':{
        const previous=ui.history.at(-1);
        if(ui.page==='usage'&&ui.scope!=='all'&&previous?.page==='usage'&&previous.scope==='all')back();
        else await openUsage('all');
        break;
      }
      case 'usage-account':await openUsage(target);break;
      case 'usage-platform':
        if(ui.usagePlatform!==val) {ui.usagePlatform=val;renderSheet(true,true);}
        break;
      case 'usage-refresh':await openUsage(ui.scope,true);break;
      case 'usage-period':{
        const days=val==='all'?'all':Number(val);if(days===ui.days)break;
        ui.days=days;navigation.invalidate();window.NXUsageMotion?.select(sheet,days);
        await loadUsage(true);
        break;
      }
      case 'edit':{if(ui.page!=='detail'||ui.email!==target)show('detail',target);ui.disclosures.add('meta:'+target);renderSheet();$('#alias')?.focus({preventScroll:true});break;}
      case 'save-alias':await saveAccountField(b,target,'alias');break;
      case 'save-expiry':await saveAccountField(b,target,'subscription_date');break;
      case 'remove':show('remove',target);break;
      case 'execute-remove':if(await run('remove',target)&&navigation.current(ticket))closeSheet();break;
      case 'add':show('add');break;
      case 'adopt':await run('adopt_current');break;
      case 'location-browse':{
        if(nativeDialog)break;
        nativeDialog=true;
        try{
          const picked=await api('choose_program_folder');
          if(picked?.ok&&picked.path){ui.locationTarget=picked.path;render();}
          else if(picked&&picked.ok===false)notify(picked.error||'无法选择文件夹',{tone:'error'});
        }finally{nativeDialog=false;}
        break;}
      case 'location-keep':await run('keep_current_location');break;
      case 'location-install':{
        const target=ui.locationTarget||data.location?.recommended;
        const token=feedback.begin(b,'正在安装…');
        try{
          const result=await api('install_location',target);
          if(result?.ok===false)throw new Error(result.error||'安装未完成');
          if(config.demo)await poll(true);
        }catch(error){notify(error.message||'安装未完成',{tone:'error'});}
        finally{feedback.finish(token);}
        break;}
      case 'cancel-add':if(await run('add_cancel')&&navigation.current(ticket))closeSheet();break;
      case 'finish-add-view':closeSheet();break;
      case 'finish-add':await run('add_finish');break;
      case 'start-reauth':await run('reauth_start',target);break;
      case 'cancel-reauth':if(await run('reauth_cancel')&&navigation.current(ticket))closeSheet();break;
      case 'finish-reauth':if(await run('reauth_finish')&&navigation.current(ticket))closeSheet();break;
      case 'archives':show('archives');await loadInline('archives');break;
      case 'restore':if(await run('restore',val)&&navigation.current(ticket)){const archives=await api('get_archives');if(navigation.current(ticket)){ui.archives=archives;renderSheet();}}break;
      case 'scenarios':show('scenarios');break;
      case 'scenario':window.NXDemo.scenario(val);ui.usage=null;closeSheet();await poll();break;
      case 'error':if(data.last_error?.id)await run('dismiss_error',data.last_error.id);else {clearNotification();render();}break;
    }} catch(error){if(navigation.current(ticket))notify(error.message||'操作未完成，请重试',{tone:'error'});}
  });
  app.addEventListener('compositionstart',event=>{if(event.target.matches('.field'))composingField=event.target;});
  app.addEventListener('compositionend',()=>{composingField=null;if(deferredSheet){deferredSheet=false;renderSheet();}});
  if(config.demo)app.addEventListener('paste',event=>{
    if(!credentialPages.has(ui.page)||!ui.binding||ui.binding.busy||ui.binding.pending||event.target.closest?.('input,textarea'))return;
    const image=[...(event.clipboardData?.files||[])].find(file=>file.type.startsWith('image/'));
    if(!image)return;
    event.preventDefault();
    void readBinding('mfa_clipboard',image);
  });
  app.addEventListener('input',event=>{
    if(!event.target.matches('.field'))return;
    const id=event.target.id;
    if(addDraft && id.startsWith('add-')){addDraft.fields[id.slice(4)]=event.target.value;return;}
    if(id==='vault-password'&&ui.vaultEditor){
      ui.vaultEditor.password=event.target.value;
      const save=sheet.querySelector('[data-action="vault-save"]');
      if(save)save.disabled=!ui.vaultEditor.password||ui.vaultEditor.saving;
      const error=$('#credential-error');
      if(error)error.textContent='';
      return;
    }
    if(id==='vault-import'){
      ui.vaultDraft=event.target.value;
      const trigger=document.querySelector('[data-action="vault-import"]');
      if(trigger)trigger.disabled=!ui.vaultDraft.trim();
      return;
    }
    if(id==='resume-message')ui.messageDraft=event.target.value;
    if(ui.page==='detail'&&['alias','manual-date'].includes(id)){
      const field=id==='alias'?'alias':'subscription_date',draft=ui.metaDrafts.get(ui.email)||{};
      ui.metaDrafts.set(ui.email,{...draft,[field]:event.target.value});
    }
    const key=id==='resume-message'?'message':ui.email+':'+id;
    ui.fieldRevisions.set(key,(ui.fieldRevisions.get(key)||0)+1);
    event.target.removeAttribute('aria-invalid');const error=$('#form-error');if(error)error.textContent='';
  });
  function floatTip(el){
    const tip=$('#float-tip');if(!tip||!el?.dataset.floatTip)return;
    if(window.NXDisclosure)window.NXDisclosure.popup(tip,esc(el.dataset.floatTip));else {tip.textContent=el.dataset.floatTip;tip.hidden=false;}
    const r=el.getBoundingClientRect();requestAnimationFrame(()=>{
      // #app contains fixed motion and tooltip painting. Work in its CSS
      // coordinates, including a scaled/off-centre standalone preview.
      const box=app.getBoundingClientRect(),css=getComputedStyle(app);
      const width=parseFloat(css.width)||app.clientWidth,height=parseFloat(css.height)||app.clientHeight;
      const sx=box.width/width,sy=box.height/height;
      const w=tip.offsetWidth,h=tip.offsetHeight;
      tip.style.left=Math.max(8,Math.min(width-w-8,(r.left+r.width/2-box.left)/sx-w/2))+'px';
      tip.style.top=Math.max(8,(r.top-box.top)/sy-h-8)+'px';
    });
  }
  for(const event of ['mouseover','focusin'])app.addEventListener(event,e=>{const el=e.target.closest('[data-float-tip]');if(el)floatTip(el);});
  app.addEventListener('mousemove',e=>{const el=e.target.closest('[data-float-tip]');if(el)floatTip(el);});
  for(const event of ['mouseout','focusout'])app.addEventListener(event,e=>{if(e.target.closest('[data-float-tip]')){const tip=$('#float-tip');if(tip){if(window.NXDisclosure)window.NXDisclosure.popup(tip,'');else tip.hidden=true;}}});
  document.addEventListener('keydown',async e=>{
    if(e.key==='Escape'&&ui.resumeClearConfirm){e.preventDefault();cancelResumeClear();return;}
    if(ui.recording){
      e.preventDefault();e.stopPropagation();
      if(e.key==='Escape'){ui.recording=null;renderSheet();return;}
      const target=ui.recording;
      if(e.key==='Backspace'||e.key==='Delete'){ui.recording=null;await action('set_account_hotkey',target,null);return;}
      if(!/^[1-9]$/.test(e.key)||e.metaKey){notify('请按两个以上修饰键加数字 1–9');return;}
      const modifiers=[e.ctrlKey?'ctrl':null,e.altKey?'alt':null,e.shiftKey?'shift':null].filter(Boolean);
      if(modifiers.length<2){notify('至少同时使用 Ctrl、Alt、Shift 中的两个');return;}
      ui.recording=null;await action('set_account_hotkey',target,[...modifiers,e.key].join('+'));return;
    }
    const passwordViewport=e.target.closest?.(revealedPasswordSelector);
    if(passwordViewport&&passwordViewport.scrollWidth>passwordViewport.clientWidth&&!e.ctrlKey&&!e.metaKey&&!e.altKey){
      const offsets={ArrowLeft:-32,ArrowRight:32,Home:-passwordViewport.scrollWidth,End:passwordViewport.scrollWidth};
      if(Object.hasOwn(offsets,e.key)){
        e.preventDefault();
        passwordViewport.scrollLeft+=offsets[e.key];
        return;
      }
    }
    if(ui.page==='remote'&&e.key==='Enter'&&!e.isComposing&&e.keyCode!==229&&e.target.id==='remote-name'){
      e.preventDefault();sheet.querySelector('[data-action="remote-save"]')?.click();return;
    }
    if(e.key==='Enter'&&!e.isComposing&&e.keyCode!==229&&e.target.matches('.inline-field input')){e.preventDefault();e.target.closest('.inline-field').querySelector('.save-check:not(:disabled)')?.click();return;}
    if(e.key==='Escape'){e.preventDefault();if(ui.page)back();else api('hide').catch(()=>{});}
    if(e.key==='Tab'&&ui.page&&sheet.getAttribute('aria-modal')==='true'){const items=[...sheet.querySelectorAll('button:not(:disabled),input,textarea,summary,[tabindex="0"]')].filter(n=>n.offsetParent!==null);if(!items.length)return;const first=items[0],last=items.at(-1);if(e.shiftKey&&(document.activeElement===first||document.activeElement.id==='sheet-title')){e.preventDefault();last.focus();}else if(!e.shiftKey&&document.activeElement===last){e.preventDefault();first.focus();}}
  });
  window.addEventListener('blur',()=>{if(!config.demo&&ui.page!=='add'&&!remoteOpen&&!credentialsExpanded&&!nativeDialog&&!data.adding&&!data.reauth&&!data.operation&&!document.hasFocus())api('hide','blur').catch(()=>{});});
  function refreshVerifierCountdown() {
    if(panelVisible&&!window.NXVault.updateCountdown(sheet))poll(true);
  }
  window.addEventListener('focus',refreshVerifierCountdown);
  window.nxRequestSwitch=target=>requestSwitch(target);
  const systemAppearance=window.matchMedia('(prefers-color-scheme: dark)');
  let publishedNativeAppearance='';
  function applyAppearance(value){
    const appearance=['light','dark'].includes(value)?value:systemAppearance.matches?'dark':'light';
    const material=data.settings.window_material==='solid'?'solid':'glass';
    window.NXMaterial.preference(material);
    const changed=document.documentElement.dataset.appearance!==appearance;
    // A palette change does not cancel local movement or an open disclosure.
    if(changed)window.NXMotion?.settlePage();
    document.documentElement.dataset.appearance=appearance;
    const nativeKey=appearance+':'+material;
    if(nativeKey!==publishedNativeAppearance&&!config.demo&&window.pywebview?.api?.native_appearance){
      publishedNativeAppearance=nativeKey;
      window.pywebview.api.native_appearance(appearance,material).catch(()=>{publishedNativeAppearance='';});
    }
  }
  systemAppearance.addEventListener('change',()=>applyAppearance(data.settings.appearance));
  window.nxOpenUninstall=()=>{panelVisible=true;window.NXDataTransfer.handle({dataset:{action:"uninstall-open"}},{...viewContext(),show,back,render:()=>renderSheet()});poll();};
  window.nxOpenUpdate=()=>{panelVisible=true;show('update');poll();};
  window.nxShown=()=>{panelVisible=true;workflowResume=true;closeSheet(false);setSize('home');poll();};
  window.nxHidden=()=>{clearCredentialForms();ui.vaultReveal=null;ui.vaultDraft='';window.NXDataTransfer?.hidden(ui.page,{api});if(ui.page==='remote')window.NXRemote.leave(api);window.NXMotion?.stop();panelVisible=false;syncPanelFocusGuard();resetConfirmation=null;ui.resumeClearConfirm=false;clearTimeout(pollTimer);pollTimer=null;};
  window.addEventListener('pywebviewready',poll);
  window.addEventListener('resize',()=>{window.NXMotion?.stop();if(config.demo)setSize(ui.page?'workspace':'home');});
  setInterval(()=>{
    if(!panelVisible && !config.demo) return;
    refreshVerifierCountdown();
    if(ui.page==='remote')window.NXRemote.tick(remoteContext(),sheet);
    for(const el of app.querySelectorAll('[data-reset]')){
      const ts=Number(el.dataset.reset);el.textContent=el.hasAttribute('data-reset-compact')?compactReset(ts):reset(ts);
      if(el.hasAttribute('data-reset-compact'))el.title=reset(ts)+'后重置';
    }
    const sig=data.accounts.map(a=>`${a.email}:${valid(a)}`).join('|');if(sig!==freshSignature){freshSignature=sig;renderHome();}
  },1000);
  function schedulePoll(delay=null){
    clearTimeout(pollTimer);pollTimer=null;
    if(!panelVisible && !config.demo) return;
    const wait=delay ?? ((ui.vaultExpanded.size)?1000:(busy()||ui.submitted||data.adding||data.reauth||['checking','downloading','installing'].includes(data.update?.status))?800:5000);
    pollTimer=setTimeout(()=>poll(),wait);
  }
  applyAppearance(data.settings.appearance);
  setSize('home');renderHome();poll();
  if(config.demo) {
    window.NXPreview={
      async open(params) {
        await poll(true);
        const page=params.get('open');
        window.NXDataTransfer?.init(params,viewContext());
        if(!page)return;
        if(page==='usage'){
          const period=params.get('days');ui.days=period==='all'?'all':[7,30,180].includes(Number(period))?Number(period):30;
          await openUsage(params.get('email')||'all');return;
        }
        if(page==='resume'){await openResumeDetails();return;}
        const target=['detail','edit','remove','reauth','account-transfer','account-fill'].includes(page)?data.accounts.find(a=>a.email===params.get('email'))||current()||data.accounts.find(a=>a.error_code==='reauth_required'):page==='confirm'?relay():null;
        if(page==='confirm')ui.switchKind=params.get('kind')==='relay'?'relay':'manual';
        show(page,target?.email||null,true,null,params.get('expand')||'');
        if(page==='settings'&&params.get('expand')==='resume-history'){ui.disclosures.add('resume-history');await loadInline('resume-history');}
        if(page==='archives')await loadInline('archives');
      },
      home:()=>closeSheet(),
      refresh:()=>poll(true),
      appearance:async value=>{window.NXDemo.appearance(value);applyAppearance(value);},
      material:value=>{if(['glass','solid'].includes(value))preferences.set('window_material',value);},
      info:()=>({page:ui.page||(home.classList.contains('is-onboarding')?'onboarding':'home'),width:app.clientWidth,height:app.clientHeight,version:config.version,update_state:data.update?.status||'idle',login_state:data.adding?'adding':data.reauth?'reauth':'idle'})
    };
    window.NXPreviewReady=window.NXPreview.open(new URLSearchParams(window.NX_PREVIEW_QUERY??location.search));
  }
})();
