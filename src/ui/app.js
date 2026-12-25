/* Relay page rendering, navigation, and cancellable bridge coordination. */
'use strict';
(() => {
  const config = window.NX_CONFIG;
  const math = window.NXMath;
  const {failure, progress: progressText, tone: failureTone} = window.NXNotifications;
  function notifyFailure(error, fallback) {
    const text=failure(error,fallback);
    notify(text,{tone:failureTone(text)});
  }
  const {readEpoch, coalescedRefresh, focusKey, restoreFocus, captureScroll, restoreScroll, patchHTML} = window.NXRuntime;
  const navigation = readEpoch();
  const poll = coalescedRefresh(performPoll);
  function homeContent() {
    const c=current()||(data.adding?data.accounts.find(a=>a.email===data.add_state?.previous):null);
    const accounts=data.accounts.filter(a=>a.email!==c?.email);
    const main=c?accountCard(c,false,data.adding?'添加前账号':'正在使用'):'';
    return header()+snapshotNotice()+main+(data.switch_recovery_needed?recoveryButton():data.adding?'':relayButton())+`<section class="roster"><button class="section-head control section-link" data-action="quota-overview" aria-label="查看全部账号额度"><span>全部账号</span><span>${data.accounts.length} 个 · 查看全部 ${icon('chevron')}</span></button><div class="account-list">${accounts.map(accountRow).join('')||'<div class="roster-empty" role="status"><span>没有其他账号</span></div>'}</div></section>`+footer();
  }
  let dismissedSnapshotNotice=false;
  function snapshotNotice() {
    if(dismissedSnapshotNotice||!data.snapshot_notice)return '';
    const detail=data.snapshot_notice==='unreadable'
      ? '本地凭据快照无法读取。请用原 Windows 用户打开，或从备份恢复凭据。'
      : '未找到本地凭据快照。请放回原程序目录，或补齐 _data 和 snapshots。';
    return `<aside class="snapshot-notice surface-card" aria-label="本地凭据提示">${icon('info')}<span role="status">${esc(detail)}</span>${actionButton({content:icon('close'),action:'dismiss-snapshot-notice',size:'small',iconOnly:true,label:'关闭本地凭据提示'})}</aside>`;
  }
  function recoveryButton() {
    return `<button class="control control--large primary" data-action="recover-switch" ${disabled()}>恢复账号</button>`;
  }
  const $ = (q, root = document) => root.querySelector(q);
  const {esc, icon, tool, link, settingsGroup, actionButton, selectionButton, switchButton, segmented, systemSettings, autoRelaySetting, taskContinuationSetting,
         notificationSettings, quotaSummary, quotaColumns, remaining, displayWindows, historicalWindow, quotaStatus, readableQuota, planLabel, accountName, accountChoice, creditValue, brandMark, avatar, accountIdentity} = window.NXComponents;
  const defaults = {appearance:'system', window_material:'glass', autostart:false,
    auto_relay:false, auto_relay_excluded:[], early_anchor:false, early_anchor_accounts:[], task_continuation:true, resume_message:'继续',
    notify_credential:true, notify_low:false, notify_reset_expiry:true, relay_pick:null};
  let data = {accounts:[], current:null, updated:null, settings:{...defaults}, hotkeys:[], location:window.NX_SETUP||null};
  let workflowResume = false;
  let lastLoginResult = '';
  const ui = {page:null, email:null, locationTarget:null, history:[], scope:'all', usagePlatform:'all', agentUsage:null, agentUsageDays:null, agentRefreshing:false, days:30, usage:null, usageRevision:-1, submitted:null, recording:null, switchKind:'manual', quotaMetric:'quota', quotaScope:'relay', resumeDetails:[], resumePage:1, resumeClearConfirm:false, resumeClearPending:false, settingsScrollFloor:0, resumeExpanded:new Set(), resumeCollapsed:new Set(), resetExpanded:new Set(), vaultExpanded:new Set(), vaultReveal:null, vaultDraft:'', vaultEditor:null, disclosures:new Set(), collectionPages:{}, inlineLoading:{archives:'idle'}, inlineRequests:{}, messageDraft:null, metaDrafts:new Map(), fieldRevisions:new Map(),
    useExistingBrowser:false,
    loginBrowserMenuOpen:false,
    codexPrompt:null,
    codexCapability:"unknown",
    codexBrowserChosen:false,
    binding:null,connectionForm:null,addPlatformOpen:false,quotaPlatform:'all',quotaSortOpen:false};
  let connected = false, bridgeError = '', acting = false, previousFocus = null, previousFocusKey = null, freshSignature = '', pollTimer = null, panelVisible = !!config.demo;
  let focusFlags=[], focusGuardRevision=0, statementDialog=null, folderPickerPending=false;
  const panelEditorSelector='input:not([type=checkbox],[type=radio],[type=file]),textarea,select,[contenteditable=true]';
  const browserDialogs=new Set();
  const app = $('#app');
  app.innerHTML = `<main id="home"></main><section id="sheet" class="sheet" role="dialog" aria-modal="true" aria-labelledby="sheet-title" hidden></section>
    <div id="announcer" class="sr-only" role="status" aria-live="polite" aria-atomic="true"></div>
    <dialog class="panel-confirm floating-surface" aria-labelledby="panel-confirm-text">
      <p id="panel-confirm-text"></p><form method="dialog">
        <button class="control secondary" value="cancel" autofocus>取消</button>
        <button class="control primary" value="confirm">确认</button>
      </form>
    </dialog>`;
  const home = $('#home'), sheet = $('#sheet'), panelConfirm = app.querySelector('.panel-confirm');
  for(const phase of ['input','change'])sheet.addEventListener(phase,event=>
    NXConnection.edit(ui.connectionForm,event.target,phase,sheet,()=>renderSheet()));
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
  let notification=null,notificationTimer=null,activeStatusKey='',lastAnnouncedStatus='';
  let switchNotice=null,switchNoticeTimer=null,switchInProgress=false;
  const switchResults=new Set();
  const pendingSwitchNotices=[];
  let sequence=0,bridgeId=0,refreshId=null;
  let backgroundRefreshKey=null,quotaFailureKeys=new Map();
  const dismissed=new Set();
  function dismiss(key){
    dismissed.add(key);
    if(dismissed.size>64)dismissed.delete(dismissed.values().next().value);
  }
  const statusDock=window.NXFeedback.createDock();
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
    failed:error=>notifyFailure(error,'设置未保存'),
    settled:()=>poll(true)
  });
  // Inert metadata carries workflow-specific status; visible feedback exists
  // exactly once, in the active surface's dock (inside the modal when open).
  function statusRegion(fallback='') {
    return fallback?`<template class="status-source" data-default="${esc(fallback)}"></template>`:'';
  }
  function wrapStatus(html,action='dismiss-status') {
    return `<div class="status-notification floating-surface">${html}${actionButton({content:icon('close'),action,size:'small',iconOnly:true,className:'status-dismiss',label:'收起状态提示',title:'收起状态提示'})}</div>`;
  }
  const quotaRefreshOperation=()=>data.operation?.kind==='refresh'?data.operation:null;
  const quotaRefreshRequested=()=>['refresh','refresh_one'].includes(controlOperation?.method);
  const loginPage=()=>['add','reauth'].includes(ui.page);
  const codexResult=()=>{
    const result=data.codex_download_result;
    return result?.kind===ui.page&&(ui.page!=='reauth'||result.email===ui.email)?result:null;
  };
  const codexFailure=result=>failure({code:result.failure_category&&'codex_download_'+result.failure_category,
    error_code:result.failure_category==='login'?result.error_code:undefined},'下载登录组件失败');
  const desktopLoginActive=()=>ui.page==='add'?data.adding:!!(data.reauth&&data.reauth.phase!=='ready');
  const codexCardActive=()=>loginPage()&&(data.login?.phase==='downloading'||
    (!data.login&&!desktopLoginActive()&&(ui.codexCapability!=='available'||codexResult())));
  function selectStatus(surface){
    if(bridgeError)return {key:'bridge:'+bridgeId,bar:statusBar({text:'本地连接中断 · 点击重新连接',tone:'warning',action:'refresh-state'})};
    if(codexCardActive())return;
    if(switchNotice)return {key:switchNotice.key,bar:statusBar(switchNotice)};
    const op=data.operation;
    if(quotaRefreshOperation()){
      const text=op.phase==='准备中'?'正在刷新 · 准备中':Number.isInteger(op.completed)&&op.total>0
        ?`正在刷新额度 ${op.completed}/${op.total}`:'正在刷新…';
      return {key:'operation:'+op.id,bar:statusBar({text,tone:'progress'})};
    }
    if(controlOperation&&!controlOperation.id)return {key:controlOperation.key,bar:statusBar({text:controlOperation.text,tone:'progress'})};
    if(notification)return {key:notification.key,temporary:true,bar:statusBar({...notification,action:'feedback-details'})};
    const contextual=surface.querySelector('template.status-source')?.dataset.default;
    if(contextual)return {key:op?'operation:'+op.id:'flow:'+(data.login?.id||navigation.ticket()+':'+(data.login_progress?.status||data.add_login_status||data.pending||'')),bar:contextual};
    if(backgroundRefreshKey&&!op)return {key:backgroundRefreshKey,bar:statusBar({text:'正在刷新…',tone:'progress'})};
    if(!['error','resume'].includes(ui.page))return notice();
  }

  function advanceSwitchNotice() {
    switchNoticeTimer=null;
    const next=pendingSwitchNotices.shift();
    if(next){
      switchNotice=next;
      switchNoticeTimer=setTimeout(advanceSwitchNotice,next.active?350:pendingSwitchNotices.length?650:3000);
    }else if(!switchNotice?.active){
      switchNotice=null;
    }
    paintNotifications();
  }

  function clearSwitchProgress() {
    switchInProgress=false;
    if(!switchNotice?.active&&!pendingSwitchNotices.some(notice=>notice.active))return;
    clearTimeout(switchNoticeTimer);
    switchNoticeTimer=null;
    if(switchNotice?.active)switchNotice=null;
    for(let i=pendingSwitchNotices.length-1;i>=0;i--) {
      if(pendingSwitchNotices[i].active)pendingSwitchNotices.splice(i,1);
    }
    if(pendingSwitchNotices.length)advanceSwitchNotice();
  }

  function presentSwitchNotice(event){
    const key=event.result&&event.operation_id?'result:'+event.operation_id:'switch-notice:'+(++sequence);
    if(event.result&&event.operation_id){
      if(switchResults.has(key))return;
      switchResults.add(key);
      if(switchResults.size>64)switchResults.delete(switchResults.values().next().value);
    }
    switchInProgress=event.active===true;
    if(event.start){
      clearTimeout(switchNoticeTimer);
      switchNoticeTimer=null;
      pendingSwitchNotices.length=0;
    }else if(switchNotice&&!switchNotice.active&&!pendingSwitchNotices.length){
      clearTimeout(switchNoticeTimer);
      switchNoticeTimer=null;
    }
    pendingSwitchNotices.push({key,text:event.text,tone:event.tone,active:switchInProgress});
    if(switchNoticeTimer===null)advanceSwitchNotice();
    render();
  }
  window.chrome?.webview?.addEventListener('message',({data:event})=>{
    if(event?.event==='switch_notice'&&typeof event.text==='string'&&
       ['progress','success','warning'].includes(event.tone))presentSwitchNotice(event);
  });
  function presentSwitchResult(id,text,tone){
    presentSwitchNotice({operation_id:id,result:true,text,tone});
  }
  function paintNotifications() {
    const surface=ui.page&&!sheet.hidden?sheet:home;
    const event=selectStatus(surface);
    activeStatusKey=event?.key||'';
    const html=event&&!dismissed.has(event.key)?wrapStatus(event.bar,event.temporary?'dismiss-feedback':'dismiss-status'):'';
    const host=statusDock.host;
    const loginText=host.parentElement===surface&&!host.hidden&&!host.inert&&['add','reauth'].includes(ui.page)
      ?host.querySelector('.status-text')?.textContent:null;
    statusDock.paint(surface,html);
    if(html)window.NXLocalMotion?.loginStatus(loginText,host.querySelector('.status-text'));
    const text=html?statusDock.host.querySelector('.status-text')?.textContent:'';
    const signature=text?activeStatusKey+'|'+text:'';
    if(signature&&signature!==lastAnnouncedStatus)$('#announcer').textContent=text;
    lastAnnouncedStatus=signature;
  }
  function clearNotification(){clearTimeout(notificationTimer);notification=null;paintNotifications();}

  const now = () => Math.floor(Date.now()/1000);
  const name = accountName;
  const email = a => a?.email || '';
  const plan = planLabel;
  const current = () => data.accounts.find(a=>a.email===data.current);
  const hotkey = raw => data.hotkeys?.find(item=>item.email===raw) || {};
  const hotkeyLabel = value => value ? value.split('+').map(part=>part==='ctrl'?'Ctrl':part[0].toUpperCase()+part.slice(1)).join(' + ') : '设置快捷键';
  const busy = () => acting || switchInProgress || !!data.operation || !!data.switching;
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
    const sec=Math.max(0,Math.ceil(ts-now())); if (!sec) return '—';
    const mins=Math.ceil(sec/60), h=Math.floor(mins/60), m=mins%60;
    return h>=24?`${Math.floor(h/24)}天${h%24}时${String(m).padStart(2,'0')}分`:`${h}时${String(m).padStart(2,'0')}分`;
  }
  function compactReset(ts) {
    if(!Number.isFinite(ts))return '未知';
    const seconds=Math.max(0,Math.ceil(ts-now()));if(!seconds)return '—';
    const minutes=Math.ceil(seconds/60),hours=Math.floor(minutes/60);
    return hours>=24?`${Math.floor(hours/24)}天${hours%24}时`:hours?`${hours}时${minutes%60?`${minutes%60}分`:''}`:`${minutes}分`;
  }
  const resetTitle=ts=>Number.isFinite(ts)?`重置时间 ${dateTime(ts)}`:'';
  const dt=ts=>ts?new Date(ts*1000).toLocaleDateString('zh-CN',{year:'numeric',month:'2-digit',day:'2-digit'}):'未提供';
  const recordedDate=value=>typeof value==='string'&&/^\d{4}-\d{2}-\d{2}$/.test(value)?value.replaceAll('-','/'):null;
  const dateTime=ts=>new Date(ts*1000).toLocaleString('zh-CN',{year:'numeric',month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',hour12:false});
  function quotaFailure(a) {
    const code=a?.error_code;
    if(code===403)return {title:quotaStatus(a),detail:'服务拒绝访问；确认权限恢复后再试',action:'retry-query',label:'恢复查询'};
    if(code==='query_policy_unavailable')return {title:'查询保护暂不可用',detail:'检查目录权限后，点击恢复查询',action:'retry-query',label:'恢复查询'};
    if(code==='reauth_required'||code===401)return {title:'登录需要恢复',detail:'重新登录后更新额度',action:'reauth',label:'重新登录'};
    if(code==='tls_certificate')return {title:'服务器证书校验失败',detail:'请检查系统时间和网络',action:'refresh-one',label:'重试'};
    if(a?.quota_failures!=null)return {title:'等待更新',detail:'等待下一次查询',action:'refresh-one',label:'重试'};
    if(code==='schema')return {title:'额度数据格式无法识别',detail:a.retry_at>now()?`下次查询：${dateTime(a.retry_at)}`:'请重新查询额度'};
    if(code===429&&a.retry_at>now())return {title:'请求过频，已暂停',detail:`下次查询：${dateTime(a.retry_at)}`};
    if(code===-32603||code==='-32603')return {title:'查询暂未完成',detail:'查询服务暂时不可用',action:'refresh-one',label:'重试'};
    if(code===-32601||code==='-32601')return {title:'暂不支持额度查询',detail:'请检查桌面端版本'};
    if(code==='missing_snapshot')return {title:'登录快照缺失',detail:'重新登录以恢复凭据',action:'reauth',label:'重新登录'};
    return {title:'—',detail:'',action:'refresh-one',label:'刷新'};
  }
  function bars(a,retry=false) {
    const windows=displayWindows(a);
    if (!windows.length) {
      const state=quotaFailure(a);
      return `<div class="quota-failure quota-slot" role="group" aria-label="${esc(state.title)}">${icon('info')}<span class="quota-failure-copy"><strong>${esc(state.title)}</strong><small title="${esc(state.detail)}">${esc(state.detail)}</small></span>${retry&&state.action?`<button class="control control--large secondary" data-action="${state.action}" data-email="${esc(a.email)}" ${disabled()}>${esc(state.label)}</button>`:''}</div>`;
    }
    const status=quotaStatus(a);
    return `<div class="quota-bars quota-slot ${windows.length>1?'duo':''}" aria-label="账号额度" ${status?`title="${esc(status)}"`:''}>${windows.slice(0,2).map(w=>`<div class="${historicalWindow(w)?'quota-history':100-w.used<=10?'low':''}"><div class="quota-bar-head"><span class="quota-label">${esc(w.label)}剩余</span><span class="reset mono" data-reset="${w.resets_at}" data-reset-compact title="${esc(resetTitle(w.resets_at))}">${compactReset(w.resets_at)}</span><b class="mono">${remaining(w)}%</b></div><div class="track"><span style="width:${remaining(w)}%"></span></div></div>`).join('')}</div>`;
  }
  const identity=accountIdentity;
  function accountCard(a, detail=false, note='') {
    const top=detail
      ? `<div class="current-identity detail-profile">${identity(a,note)}${tool('refresh','refresh-one','刷新此账号额度',`data-email="${esc(a.email)}" ${disabled()}`)}</div>`
      : `<button class="current-identity" data-action="detail" data-email="${esc(a.email)}">${identity(a,note)}${icon('chevron')}</button>`;
    return `<section class="card current-card${detail?' detail-overview':''}" data-motion-surface="account-context" data-motion-identity="${esc(a?.email||'')}">${top}${bars(a,detail&&!a.archived)}</section>`;
  }
  function header() {
    return `<header class="header"><div class="brand pywebview-drag-region">${brandMark()}ChatGPTnx${config.demo?'<span class="demo-tag">演示</span>':''}</div>${tool('phone','remote','远程连接')}${tool('chart','usage-all','用量总览与分账号')}${tool('settings','settings','设置')}</header>`;
  }
  function relayButton(a=relay()) {
    if (!data.accounts.length) return '';
    // A pure CLI or Orca user never opens the desktop app. Replacing this
    // button with "启动 ChatGPT" would hide the only way to hand over the baton,
    // so the switch itself never depends on the desktop running.
    const exhausted=data.accounts.filter(item=>item.email!==data.current);
    const waiting=exhausted.length>0&&exhausted.every(item=>displayWindows(item).some(w=>w.used>=100));
    if (!a) return `<button class="relay" data-action="refresh" ${disabled()}><span><strong class="relay-label">${icon('baton')}等待可用接力账号</strong><small>${waiting?'等待额度恢复 · 点击刷新':'点击刷新账号额度'}</small></span>${icon('refresh')}</button>`;
    return `<button class="relay" data-action="relay" ${busy()||data.login||data.adding?'disabled':''} aria-label="下一棒，切换到${esc(name(a))}"><span><strong class="relay-label">${icon('baton')}下一棒 · ${esc(name(a))}</strong><small>${esc(plan(a.plan))} · ${displayWindows(a).map(w=>`${esc(w.label)} 剩 ${remaining(w)}%`).join('　')}</small></span><span class="relay-arrow">${icon('arrow')}</span></button>`;
  }
  function accountRow(a) {
    return `<button class="row" data-action="detail" data-email="${esc(a.email)}">${avatar(a)}<span class="meta"><strong class="account-name" title="${esc(name(a))}">${esc(name(a))}</strong><small>${esc(plan(a.plan))}</small></span>${quotaColumns(a)}</button>`;
  }
  function footer() {
    const refreshing=quotaRefreshOperation()||quotaRefreshRequested()||backgroundRefreshKey;
    return `<footer data-action-rail class="footer slim">${actionButton({content:icon('refresh',refreshing?'spinner':'')+`<span>${age(data.updated)}</span>`,action:'refresh',label:'刷新全部额度',className:'refresh-status',attrs:disabled()})}${actionButton({content:icon('plus')+'添加账号',action:'add',className:'add',attrs:disabled()})}</footer>`;
  }
  const quotaValue=(a,minutes)=>remainingFor(a,minutes) ?? -1;
  const resetValue=(a,minutes)=>displayWindows(a).find(w=>duration(w)===minutes)?.resets_at ?? Number.MAX_SAFE_INTEGER;
  const quotaOverviewContent=()=>window.NXViews.accounts(viewContext());
  function resumeKey(){
    const {id,phase}=data.resume;
    const active=['switching','resuming','queued','waiting_account'].includes(phase);
    return (active?'resume-progress:':'resume:')+id;
  }
  function resumeNotice() {
    const r=data.resume;if(!r||(r.delegated&&!r.done&&!r.failed&&!r.blocked&&!r.waiting))return '';
    const active=['switching','resuming'].includes(r.phase),waiting=r.phase==='waiting_account';
    if(r.phase==='queued'||(waiting&&((!ui.page&&data.accounts.length&&!data.adding&&!relay())||data.auto_relay_email||data.relay_email||data.operation||data.background_refreshing||!data.settings.auto_relay)))return '';
    const text=waiting?'暂无可用接力账号':active?`任务接续中 ${r.done}/${r.total}`:r.blocked?`未发送 ${r.blocked}/${r.total}`:r.failed?`任务接续失败 ${r.failed}/${r.total}`:`任务接续完成 ${r.done}/${r.total}`;
    return statusBar({text,tone:waiting?'neutral':active?'progress':r.failed||r.blocked?'error':'success',symbol:waiting?'clock':'',action:'resume-details',className:'resume-notice'});
  }
  function notice() {
    const entry=(key,bar)=>({key,bar});
    if(data.login?.phase==='downloading')return entry('codex:'+data.login.id,statusBar({
      text:progressText(data.login_progress?.message,'正在下载官方登录组件…'),
      action:data.login.kind,attrs:`data-email="${esc(data.login.email||'')}"`,tone:'progress'
    }));
    if(data.login)return entry('login:'+data.login.id,statusBar({text:progressText(data.login_progress?.message,'等待登录'),action:data.login.kind,symbol:'user',attrs:`data-email="${esc(data.login.email||'')}"`}));
    if(data.reauth)return entry('reauth:'+(data.reauth.id??data.reauth.email),statusBar({text:progressText(data.login_progress?.message,'等待重新登录'),action:'reauth',symbol:'user',attrs:`data-email="${esc(data.reauth.email)}"`}));
    if(data.adding)return entry('adding',statusBar({text:'正在添加账号，返回完成',action:'add',symbol:'user'}));
    if(data.operation&&data.operation.kind!=='refresh')return entry('operation:'+data.operation.id,statusBar({text:progressText(data.operation.phase,'操作进行中'),tone:'progress'}));
    if(data.monitor_health?.state==='degraded')return entry('monitor',statusBar({text:'任务监控暂不可用 · 正在延迟重试',tone:'warning'}));
    const resume=resumeNotice();if(resume)return entry(resumeKey(),resume);
    if(data.last_error){
      const error=data.last_error, isCodex=data.codex_download_result?.id===error.id;
      return entry('error:'+(error.id||error.error_code||'operation'),statusBar({
        text:isCodex?codexFailure(error):failure(error),tone:'error',action:isCodex?error.kind:undefined,
        attrs:isCodex?`data-email="${esc(error.email||'')}"`:''
      }));
    }
    if(data.relay_wait&&!(ui.page==='detail'&&ui.email===data.relay_wait.email)){
      const waiting=data.accounts.find(a=>a.email===data.relay_wait.email);
      if(waiting)return entry('wait:'+(data.relay_wait.id??waiting.email),statusBar({text:`${name(waiting)} · 等待额度恢复后接力`,action:'detail',symbol:'clock',attrs:`data-email="${esc(waiting.email)}"`}));
    }
    const c=current();
    const candidates=ui.page==='detail'?data.accounts.filter(a=>a.email===ui.email):[c,...data.accounts];
    const failed=candidates.find(a=>quotaFailureKeys.has(a?.email)&&!dismissed.has(quotaFailureKeys.get(a.email)));
    if(failed){
      const text=[failed===c||ui.page==='detail'?'':name(failed),'额度更新连续失败',quotaStatus(failed)].filter(Boolean).join(' · ');
      return entry(quotaFailureKeys.get(failed.email),statusBar({text,tone:'warning'}));
    }
    if(!data.settings.auto_relay&&valid(c)&&c.windows.some(w=>w.used>=100))
      return entry('quota:'+c.email,statusBar({text:'额度已耗尽 · 自动接力未开启',action:'settings',symbol:'info'}));
    if(data.update?.available&&!['downloading','installing'].includes(data.update.status)&&ui.page!=='update')
      return entry('update:'+data.update.version,statusBar({text:`发现 ${data.update.version} 更新 · 点击查看`,action:'open-update',symbol:'download'}));
    return '';
  }
  const resumeContent=()=>window.NXViews.resume(viewContext());
  async function api(method,...args) {
    if (config.demo) return window.NXDemo.call(method,...args);
    const bridge=window.pywebview?.api;
    if (typeof bridge?.[method]!=='function') throw new Error('本地接口尚未就绪或版本不匹配');
    return bridge[method](...args);
  }
  function setSize(view) {
    const size=config.sizes[view] || config.sizes.home;
    if (config.demo) {
      const requested=Number(new URLSearchParams(window.NX_PREVIEW_QUERY??location.search).get('width'));
      const width=[300,312,327].includes(requested)?requested:size[0];
      app.style.width=Math.min(width, Math.max(280, window.innerWidth))+'px';
      app.style.height=Math.min(size[1], Math.max(96, window.innerHeight))+'px';
    } else api('resize_panel',view).catch(()=>{});
  }
  function notify(message,{tone='neutral',duration=5000,key='message:'+(++sequence),className=''}={}) {
    clearTimeout(notificationTimer);
    notification={key,text:String(message||'操作未完成'),tone,className};
    paintNotifications();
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
        if(!result?.ok)throw result;
      }
      feedback.finish(token,{text:label,duration});
    }catch(error){feedback.finish(token,{text:failure(error,'复制失败'),tone:'error'});}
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
  function pageHead(title,actions='',backAction='back') {
    return `<header class="sheet-head">${tool('back',backAction,'返回')}<h2 id="sheet-title" tabindex="-1">${esc(title)}</h2>${actions}${config.demo?'<span class="demo-tag">演示</span>':''}</header>`;
  }
  function sheetHistory() {
    const saved={page:ui.page,email:ui.email,scope:ui.scope,usagePlatform:ui.usagePlatform,
      scroll:captureScroll(sheet),focus:focusKey(document.activeElement)};
    if(ui.page==='quota-overview'){
      saved.quotaPlatform=ui.quotaPlatform;
      saved.quotaOffset=sheet.querySelector('.quota-platform-rail')?.scrollLeft||0;
    }
    if(['settings','detail','data-transfer','account-transfer'].includes(ui.page)){
      saved.disclosures=[...ui.disclosures];
      saved.collectionPages={...ui.collectionPages};
    }
    if(ui.page==='settings')saved.settingsScrollFloor=ui.settingsScrollFloor;
    if(ui.page==='connection-relay')saved.connectionForm=ui.connectionForm;
    if(credentialPages.has(ui.page))saved.vaultOpen=ui.vaultExpanded.has(ui.email);
    if(ui.page==='detail'){
      saved.resetOpen=ui.resetExpanded.has(ui.email);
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
  let addDraft=null, addPending=null, providerPending=false;
  function clearCredentialForms() {
    addDraft=null;addPending=null;
    sheet.querySelector('.add-fields')?.replaceChildren();
    sheet.querySelector('.add-original')?.remove();
    const providerCredential=$('#provider-credential');if(providerCredential)providerCredential.value='';
    ui.providerConfirm=null;
    const error=$('#credential-error');if(error)error.textContent='';
    ui.vaultEditor=null;
    clearBinding();
  }
  function clearBinding() {
    const binding=ui.binding;
    ui.binding=null;
    if(binding?.pending)api('mfa_cancel',{email:binding.email,token:binding.pending.token}).catch(()=>{});
  }
  function syncPanelFocusGuard(focused=document.activeElement) {
    if(statementDialog&&!statementDialog.input.isConnected){
      browserDialogs.delete(statementDialog.token);
      statementDialog=null;
    }
    const details=sheet.querySelector('#vault-details');
    const sheetVisible=panelVisible&&!sheet.hidden;
    const addOpen=sheetVisible&&ui.page==='add';
    const expanded=sheetVisible&&!!details&&!details.closest('[hidden]');
    const remote=sheetVisible&&(ui.page==='remote'||Object.hasOwn(NXConnection.titles,ui.page));
    const modal=panelVisible&&panelConfirm.open||sheetVisible&&(['confirm','remove','reauth','data-export','data-import','account-transfer',
      'account-fill','credential-import','credential-fill','uninstall','authenticator-import'].includes(ui.page)||
      (ui.page==='detail'&&ui.disclosures.has('meta:'+ui.email))||!!(sheet.querySelector('#provider-bind-form')||ui.providerConfirm||ui.binding||ui.resumeClearConfirm||resetConfirmation)||
      Boolean(sheet.contains(focused)&&focused?.matches(panelEditorSelector)&&!focused.closest('[hidden]')));
    const flags=[addOpen,expanded,remote,modal,panelVisible&&browserDialogs.size>0];
    if(flags.every((value,index)=>value===focusFlags[index]))return;
    const newlyExpanded=expanded&&!focusFlags[1];
    focusFlags=flags;
    const revision=++focusGuardRevision;
    if(newlyExpanded)poll(true);
    if(!config.demo){
      return api('set_panel_focus_guard',addOpen,expanded,revision,remote,modal,flags[4]).then(result=>{
        if(result?.ok===false)throw result;
      }).catch(error=>{
        if(focusGuardRevision===revision)focusFlags=[];
        throw error;
      });
    }
  }
  const publishPanelFocus=focused=>syncPanelFocusGuard(focused)?.catch(()=>{});
  app.addEventListener('focusin',event=>publishPanelFocus(event.target));
  function closeStatementDialog(){
    if(!statementDialog)return;
    browserDialogs.delete(statementDialog.token);
    statementDialog=null;
    publishPanelFocus();
  }

  async function browserDialog(open){
    const token=Symbol();
    browserDialogs.add(token);
    try{
      await syncPanelFocusGuard();
      return await open();
    }finally{
      browserDialogs.delete(token);
      publishPanelFocus();
    }
  }

  async function confirmInPanel(text){
    if(panelConfirm.open)return false;
    $('#panel-confirm-text').textContent=text;
    panelConfirm.returnValue='';
    panelConfirm.showModal();
    publishPanelFocus();
    await new Promise(resolve=>panelConfirm.addEventListener('close',resolve,{once:true}));
    publishPanelFocus();
    return panelConfirm.returnValue==='confirm';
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
      const read=()=>api(method,{email:binding.email,...(image?{image}:{})});
      const result=await (method==='mfa_choose'?browserDialog(read):read());
      if(!navigation.current(ticket)||ui.binding!==binding){
        if(result?.token)await api('mfa_cancel',{email:binding.email,token:result.token});
        return;
      }
      if(result?.cancelled)return;
      if(!result?.ok){binding.error=failure(result,'二维码读取失败');return;}
      binding.pending=result;
    }catch(error){binding.error=failure(error,'二维码读取失败');}
    finally{
      binding.busy=false;
      if(ui.binding===binding){
        disclose(()=>renderSheet());
        if(config.demo&&method==='mfa_clipboard'&&binding.error&&!image)
          sheet.querySelector('[data-action="binding-read"]')?.focus({preventScroll:true});
      }
    }
  }
  let codexCheck=0;
  async function preflightCodex(page, ticket){
    const check=++codexCheck;
    try{
      const result=await api('codex_capability');
      if(!navigation.current(ticket)||ui.page!==page||check!==codexCheck)return;
      ui.codexCapability=['available','missing'].includes(result?.state)?result.state:'unknown';
      ui.codexPrompt=ui.codexCapability==='missing'?page:null;
    }catch{
      if(!navigation.current(ticket)||ui.page!==page||check!==codexCheck)return;
      ui.codexCapability='unknown';
    }
    renderSheet();
  }
  function show(page, target=null, push=true, saved=null, expand='') {
    if(window.NXDataTransfer?.busy(ui.page))return;
    if(panelConfirm.open)panelConfirm.close();
    const previous=push&&ui.page?sheetHistory():null;
    resetConfirmation=null;ui.resumeClearConfirm=false;
    clearCredentialForms();
    if(!credentialPages.has(page))ui.vaultExpanded.clear();
    const aliases={automation:null,notifications:'notifications','relay-accounts':'relay',hotkeys:'hotkeys',archives:'archives','resume-message':'message','resume-clear':'resume-history'};
    const initial=page;
    ui.codexPrompt=null;
    ui.codexCapability=config.demo?'available':'unknown';
    resetLoginBrowser();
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
    if(page==='reauth'){
      ui.vaultExpanded.clear();
      if(saved?.vaultOpen!==false)ui.vaultExpanded.add(target);
    }
    if(page==='resume'){ui.resumeExpanded.clear();ui.resumeCollapsed.clear();}
    if(Object.hasOwn(aliases,initial)&&aliases[initial])selectSettingDisclosure(aliases[initial]);
    if(initial==='edit')ui.disclosures.add('meta:'+target);
    feedback.clear();clearNotification();
    if (!ui.page) {previousFocus=document.activeElement;previousFocusKey=focusKey(previousFocus);}
    if (previous) ui.history.push(previous);
    navigation.invalidate();ui.recording=null;
    ui.page=page;ui.email=target;
    if(page==='add'){
      ui.addPlatform=window.NXViews.addPlatforms.includes(expand)&&!data.adding&&data.login?.kind!=='add'?expand:'codex';
      ui.addPlatformOpen=false;
      ui.providerRegion='cn';
    }
    if(page==='quota-overview'){
      ui.quotaPlatform=saved?.quotaPlatform||'all';
      ui.quotaSortOpen=false;
    }
    if(page==='usage'&&ui.scope!=='all')void loadProviderSavings(ui.scope);
    ui.connectionForm=saved?.connectionForm||(Object.hasOwn(NXConnection.titles,page)?{page}:null);
    home.inert=true;sheet.hidden=false;
    setSize('workspace');renderSheet(false);
    if(saved?.quotaOffset)sheet.querySelector('.quota-platform-rail').scrollLeft=saved.quotaOffset;
    if(saved){restoreScroll(sheet,saved.scroll);restoreFocus(sheet,saved.focus);}
    if(!saved?.focus||!sheet.contains(document.activeElement)) $('#sheet-title')?.focus({preventScroll:true});
    window.NXMotion?.paint(sheet);
    if(ui.page==='remote')window.NXRemote.enter(remoteContext());
    if(loginPage())void preflightCodex(page,navigation.ticket());
    if(['add','quota-overview'].includes(page)&&!ui.accountSources)void poll(true);
    if(page==='update'&&!config.demo)void api('observe_update').then(()=>poll(true)).catch(()=>{});
    const form=ui.connectionForm;
    if(form&&!form.loaded)void NXConnection.load(form,api,()=>{
      if(ui.connectionForm!==form)return;
      renderSheet();
      if(document.activeElement===$('#sheet-title'))restoreFocus(sheet,saved?.focus);
    });
  }
  function closeSheet(animate=true) {
    if(window.NXDataTransfer?.busy(ui.page))return;
    if(panelConfirm.open)panelConfirm.close();
    ui.codexPrompt=null;
    ui.codexCapability=config.demo?'available':'unknown';
    resetLoginBrowser();
    clearCredentialForms();
    ui.vaultReveal=null;
    window.NXDataTransfer?.leave(ui.page,null,{api});
    if(ui.page==='remote')window.NXRemote.leave(api);
    if(ui.page&&animate)window.NXMotion?.begin(sheet, -1,null,{from:ui.page,to:'home'});
    else window.NXMotion?.stop();
    resetConfirmation=null;ui.resumeClearConfirm=false;
    feedback.clear();clearNotification();navigation.invalidate();ui.recording=null;
    ui.vaultExpanded.clear();ui.vaultDraft='';ui.page=null;ui.email=null;ui.connectionForm=null;ui.history=[];sheet.hidden=true;home.inert=false;
    publishPanelFocus();
    setSize('home');renderHome();
    restoreFocus(home,previousFocusKey);
    if(!home.contains(document.activeElement))home.querySelector('button')?.focus({preventScroll:true});
  }
  let confirmingConnectionBack=false;
  async function back() {
    if(window.NXDataTransfer?.busy(ui.page)||ui.connectionForm?.saving||confirmingConnectionBack)return;
    const form=ui.connectionForm;
    if(NXConnection.dirty(form)){
      confirmingConnectionBack=true;
      try{
        if(!await confirmInPanel('放弃未保存的连接设置？')||ui.connectionForm!==form)return;
      }finally{confirmingConnectionBack=false;}
    }
    const saved=ui.history.pop();if(!saved){closeSheet();return;}
    ui.scope=saved.scope;ui.usagePlatform=saved.usagePlatform||'all';show(saved.page,saved.email,false,saved);
  }
  const loginBrowserModes=['空白浏览器','默认浏览器'];
  function loginHero(symbol,title,subtitle,identity=''){
    return `<div class="login-hero"><div class="confirm-mark">${icon(symbol)}</div>
      <div class="login-hero-copy"><h3 class="confirm-title">${esc(title)}</h3>
        ${subtitle||identity?`<p class="note"${identity?` title="${esc(identity)}"`:''}>${identity?`<span>${esc(identity)}</span>`:''}
          ${subtitle?`<span>${esc(subtitle)}</span>`:''}</p>`:''}</div></div>`;
  }
  function loginMaterial({symbol,title,meta,id,expanded,toggle,collapsed='展开',attrs='',pasteDisabled=null,details}){
    const identity=`<span class="avatar">${icon(symbol)}</span>
      <span class="confirm-account-copy"><span class="identity-title"><strong title="${esc(title)}">${esc(title)}</strong></span>
        <span class="confirm-account-quota"><span class="unavailable">${esc(meta)}</span></span></span>`;
    return `<section class="login-material surface-card" aria-label="账号资料">
      <div class="confirm-account interaction-row">
        ${pasteDisabled!==null?`<button class="login-material-identity control--embedded" data-action="add-paste"
          aria-label="从剪贴板导入账号资料" ${pasteDisabled?'disabled':''}>${identity}</button>`
          :`<span class="login-material-identity">${identity}</span>`}
        <button class="confirm-account-more login-material-toggle control--embedded" data-action="${toggle}"
          aria-expanded="${expanded}" aria-controls="${id}" ${attrs}>${expanded?'收起':collapsed} ${icon('chevron')}</button>
      </div>
      <div class="login-material-fields" id="${id}" ${expanded?'':'hidden'}>${details}</div></section>`;
  }
  function resetLoginBrowser(){
    ui.useExistingBrowser=false;
    ui.loginBrowserMenuOpen=false;
    ui.codexBrowserChosen=false;
  }
  function openLoginButton(action, attrs='', off=false){
    off=off||ui.codexCapability==='unknown';
    const selected=Number(ui.useExistingBrowser),expanded=ui.loginBrowserMenuOpen&&!off;
    const disabled=off?' disabled':'';
    const missing=ui.codexPrompt===ui.page;
    const checking=ui.codexCapability==='unknown';
    const main=actionButton({content:checking?'检测中…':missing?'退出后登录':'打开登录窗口',action,size:'large',className:'login-browser-start',
      tone:'primary',confirmation:true,label:checking?'正在确认登录组件':missing?'备份并退出当前账号后登录':`打开登录窗口（${loginBrowserModes[selected]}）`,attrs:attrs+disabled});
    return `<div class="login-browser-split">
      ${main}
      <button type="button" class="control control--large primary login-browser-trigger" data-action="login-browser-menu"
        aria-label="选择登录浏览器" aria-haspopup="menu" aria-expanded="${expanded}" aria-controls="login-browser-menu"${disabled}>
        <svg aria-hidden="true" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="m4.5 6.5 3.5 3.5 3.5-3.5"/></svg>
      </button>
      <div class="login-browser-menu floating-surface${missing?' login-browser-menu--download':''}" id="login-browser-menu" role="menu" aria-label="登录浏览器"${expanded?'':' inert'}>
        ${loginBrowserModes.map((mode,index)=>`<button type="button" role="menuitemradio" tabindex="-1"
          aria-checked="${index===selected}" data-action="login-browser-select" data-value="${index}"><span>${mode}${missing?'（需下载组件）':''}</span>${icon('check')}</button>`).join('')}
      </div>
    </div>`;
  }
  function showLoginBrowserMenu(index=Number(ui.useExistingBrowser)){
    ui.loginBrowserMenuOpen=true;
    renderSheet();
    sheet.querySelector(`.login-browser-menu [data-value="${index}"]`)?.focus({preventScroll:true});
  }
  function closeLoginBrowserMenu(restore=false){
    ui.loginBrowserMenuOpen=false;
    renderSheet();
    if(restore)sheet.querySelector('.login-browser-trigger')?.focus({preventScroll:true});
  }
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
    return `<div class="detail-reset detail-item control-container" data-disclosure="reset:${esc(a.email)}"><button class="detail-line detail-action reset-summary control-header surface-flat" data-action="toggle-reset-credits" data-email="${esc(a.email)}" aria-expanded="${expanded}" aria-controls="reset-credit-details"><span>重置 · Credits</span><span class="right"><strong>${count===null?'暂不可用':`${count} 次`}${creditValue(a)&&creditValue(a)!=='—'?` · ${esc(creditValue(a))}`:''}</strong>${icon('chevron')}</span></button>${expanded?`<div id="reset-credit-details" class="reset-credit-details" role="region" aria-label="重置次数详情">${content}</div>`:''}</div>`;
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
    return {data,ui,config,api,browserDialog,refresh:()=>poll(true),esc,icon,tool,name,plan,now,duration,reset,compactReset,quotaValue,resetValue,
      remaining,resetTitle,segmented,actionButton,selectionButton,switchButton,disabled,scopeUsage,math,metricsRow,countMarkup,short,durText,statuses,
      link,settingsGroup,systemSettings,autoRelaySetting,taskContinuationSetting,
      notificationSettings,quotaSummary,accountChoice,statusBar,statusRegion,hotkeyLabel,dt,resumeContent,
      accountCard,accountRow,header,footer,relayButton,current,relay,age,creditValue,brandMark,avatar,accountIdentity};
  }
  function remoteContext(){return {api,active:()=>ui.page==='remote'&&panelVisible,render:()=>renderSheet(),
    copy:(node,value)=>copyValue(node,value,{duration:1500}),
    notify:(message,options)=>notify(message,options)};}
  let composingField=null, deferredSheet=false;
  let usageOffset=0;
  function bindPlatformRail(rail,offset=rail?.scrollLeft){
    if(!rail)return;
    rail.scrollLeft=offset;
    const sync=()=>{
      rail.toggleAttribute('data-fade-left',rail.scrollLeft>0);
      rail.toggleAttribute('data-fade-right',rail.scrollLeft+rail.clientWidth<rail.scrollWidth-.5);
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
    const inlinePasteError=ui.page==='add'&&addDraft?.expanded&&addDraft.problem&&addDraft.original;
    const loginPose=preserve&&!inlinePasteError&&sheet.dataset.page===ui.page&&['add','reauth'].includes(ui.page)
      ?window.NXLocalMotion?.beforeLogin(sheet):null;
    const position=preserve?captureScroll(sheet):null;
    const key=preserve?focusKey(document.activeElement):null;
    const a=data.accounts.find(a=>a.email===ui.email), attr=`data-email="${esc(a?.email||'')}"`;
    let backAction='back',title='',body='',foot='',cls='',headActions='',footClass='';
    switch(ui.page){
      case 'usage': {
        const overview=ui.scope==='all', detail=ui.history.at(-1)?.page==='usage';
        title=overview?'用量总览':detail?'账号详情':'个人用量';
        cls='usage-body usage-report '+(overview?'all-usage':detail?'personal-usage usage-account-report':'personal-usage');
        body=usageContent();foot='';break;
      }
      case 'quota-overview': {
        const overview=quotaOverviewContent();
        title='额度总览';headActions=overview.rail+tool('plus','add','添加账号',disabled());
        body=overview.body;cls='quota-overview-body';break;
      }
      case 'detail': {
        if(!a){closeSheet();return;}
        title='账号详情';
        // One glyph in the top-right: the account's own import and export page.
        headActions=tool('exportTray','account-transfer-open','导入与导出',attr);const isCurrent=a.email===data.current;
        const expiryDate=recordedDate(a.membership_expiry);
        const expiryNote=expiryDate?`${expiryDate} 到期`:'';
        const waiting=data.relay_wait?.email===a.email,picked=data.settings.relay_pick===a.email;
        const exhausted=displayWindows(a).some(w=>w.used>=100);
        const free=plan(a.plan)==='Free';
        const pickLabel=free&&!waiting&&!picked?'Free 不参与接力':waiting?'取消等待':picked?'取消下一棒':exhausted?'恢复后接力':'设为下一棒';
        const pickIcon=waiting||picked?'close':exhausted?'clock':'baton';
        const actionArea=isCurrent?
          `<div class="detail-actions is-current"><button class="control control--large primary current-status" data-action="home" aria-label="当前使用，返回首页">${icon('check')}当前使用</button></div>`:
          `<div class="detail-actions"><button class="control control--large primary" data-action="pick" ${attr} ${!waiting&&!picked&&(free||busy()||data.login||data.adding||data.reauth)?'disabled':''} aria-pressed="${waiting||picked}" ${exhausted&&!waiting&&!free?'title="额度恢复后自动接力"':''}>${icon(pickIcon)}${pickLabel}</button><button class="control control--large secondary" data-action="switch" ${attr} ${busy()||data.login||data.adding?'disabled':''}>切换到此账号 ${icon('arrow')}</button></div>`;
        const archive=isCurrent?`<button class="danger-row surface-flat unavailable" disabled title="切换到其他账号后可归档">${icon('archive')}归档账号</button>`:`<button class="danger-row surface-flat" data-action="remove" ${attr}>${icon('archive')}归档账号</button>`;
        body=`${accountCard(a,true,isCurrent?'正在使用':'')}${actionArea}<div class="detail-compact"><button class="link-row detail-item detail-usage surface-flat" data-action="usage-account" ${attr}>${icon('chart')}<span>个人用量</span>${icon('chevron')}</button>${window.NXEditors.account(viewContext(),a)}${resetCredits(a)}${window.NXVault.row(viewContext(),a)}<div class="detail-archive">${archive}</div></div><div class="detail-expiry-note">${esc(expiryNote)}</div>`;
        cls=`detail-body ${isCurrent?'is-current':''} has-credits${ui.resetExpanded.has(a.email)?' reset-expanded':''}${ui.vaultExpanded.has(a.email)?' vault-expanded':''}`;break;}
      case 'confirm': {
        const quota=quotaSummary(a);
        // The window is restarted only when it is already open; a pure CLI or
        // Orca user gets a silent credential swap, so never promise a restart.
        const desktopOpen=data.chatgpt_running!==false;
        const scope=desktopOpen?'将重启 ChatGPT 桌面端。':'桌面端未运行；只替换账号凭据，不打开 ChatGPT。';
        title=ui.switchKind==='relay'?'账号接力':'切换账号';body=`<div class="confirm-mark">${icon('baton')}</div><h3 class="confirm-title">${ui.switchKind==='relay'?'下一棒，交给':'切换到'}<br>${esc(name(a))}</h3><p class="note">${esc(scope)}</p><button class="confirm-account surface-card" data-action="detail" ${attr} aria-label="查看 ${esc(name(a))} 的账号详情">${avatar(a)}<span class="confirm-account-copy"><span class="identity-title"><strong title="${esc(name(a))}">${esc(name(a))}</strong><span class="badge">${esc(plan(a?.plan))}</span></span><span class="confirm-account-quota">${quota}</span></span><span class="confirm-account-more">详情 ${icon('chevron')}</span></button>${data.operation?statusRegion(statusBar({text:progressText(data.operation.phase,'操作进行中'),tone:'progress',className:'operation-notice'})):''}`;
        foot=`<button class="control control--large secondary" data-action="back" ${data.switching?'disabled':''}>返回</button>${data.switch_recovery_needed?recoveryButton():`<button class="control control--large primary control--confirmation" data-action="execute-switch" ${attr} ${disabled()}>${ui.switchKind==='relay'?'开始接力':'确认切换'} ${icon('arrow')}</button>`}`;break;
      }
      case 'connection':
      case 'connection-private':
      case 'connection-relay':
        ({title,body,foot}=NXConnection.view(ui.page,ui.connectionForm));break;
      case 'remote':
        ({title,body,cls,headActions,backAction}=window.NXRemote.view());break;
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
      case 'add':
      case 'reauth': {
        footClass='login-footer';cls='login-body';
        const flow=data.login?.kind===ui.page?data.login:null;
        const progress=data.login_progress;
        const downloading=flow?.phase==='downloading';
        const selectedBrowser=loginBrowserModes[Number(ui.useExistingBrowser)];
        const importCredentials='<button class="control control--large secondary" data-action="import-credential-open">导入已有凭据</button>';
        const downloadResult=codexResult();
        const problem=downloadResult&&!downloadResult.cancelled?codexFailure(downloadResult):'';
        const checking=!flow&&!desktopLoginActive()&&ui.codexCapability==='unknown';
        const cardContent=!flow&&!desktopLoginActive()&&(ui.codexPrompt===ui.page||downloadResult)?`<div class="codex-download surface-card interaction-row" role="group" aria-label="Codex 登录组件">
          <span class="avatar" aria-hidden="true">${icon('download')}</span>
          <span class="codex-download-copy"><strong>${esc(problem||(ui.codexCapability==='available'?'登录组件已可用':'未检测到 Codex CLI'))}</strong><small>${esc(ui.codexBrowserChosen?`将用${selectedBrowser}登录`:downloadResult?.cancelled?'已取消下载':ui.codexCapability==='available'?'可重新打开登录窗口':'下载后无需退出当前账号')}</small></span>
          ${ui.codexPrompt===ui.page?`<button type="button" class="control secondary codex-download-action" data-action="download-codex" aria-label="${ui.codexBrowserChosen?`确认下载组件并用${selectedBrowser}登录`:'下载官方登录组件'}" ${disabled()}>${ui.codexBrowserChosen?'确认下载':'下载组件'}</button>`:''}
        </div>`:downloading?`<div class="codex-download surface-card interaction-row" role="group" aria-label="Codex 登录组件">
          <span class="avatar" aria-hidden="true">${icon('download')}</span>
          <span class="codex-download-copy"><strong>正在下载组件</strong><small aria-live="polite">${esc(progress?.message||'正在下载官方登录组件…')}</small></span>
          <button type="button" class="control secondary codex-download-action" data-action="cancel-codex-download" aria-label="取消下载官方登录组件" ${progress?.message==='正在取消下载…'?'disabled':''}>取消</button>
        </div>`:checking?`<div class="codex-download surface-card interaction-row" role="status">
          <span class="avatar" aria-hidden="true">${icon('download')}</span>
          <span class="codex-download-copy"><strong>${esc(problem||'正在确认登录组件')}</strong></span>
          ${checking?`<button type="button" class="control secondary" data-action="retry-codex-check">重新检测</button>`:''}
        </div>`:'';
        const codexCard=`<div data-codex-slot>${cardContent}</div>`;
        const downloadFooter=downloading&&ui.page==='add'?importCredentials:'';
        const flowStatus=flow&&!codexCardActive()?statusRegion(statusBar({
          text:progressText(progress?.message,'等待登录'),tone:data.operation?'progress':'neutral',className:'flow-status'
        })):'';
        const flowFooter=downloading?downloadFooter:(flow?`<button class="control control--large secondary" data-action="cancel-${flow.kind}" ${flow.phase==='starting'?'disabled':''}>取消登录</button><button class="control control--large primary" data-action="finish-${flow.kind}" ${busy()||progress?.status!=='retry'?'disabled':''}>重试验证</button>`:'');
        if(ui.page==='reauth'){
          if(!a){closeSheet();return;}
          title='重新登录';const pending=data.reauth?.email===a.email,started=pending&&data.reauth.phase!=='ready';
          const manage=!flow&&(a.email===data.current||controlOperation?.method!=='reauth_start');
          const entry=window.NXVault.find(data,a.email);
          const expanded=ui.vaultExpanded.has(a.email);
          const identity=a.alias||a.email;
          body=loginHero('refresh',title,'仅更新此账号',identity)+codexCard+loginMaterial({
            symbol:'shield',title:identity,meta:entry?.has_password||entry?.has_secret?'登录资料已保存':'未保存登录资料',
            id:'reauth-fields',expanded,toggle:'toggle-vault',attrs:attr,
            details:expanded?window.NXVault.credentialDetails(viewContext(),a,manage,true):''
          })+(flowStatus||statusRegion(!codexCardActive()&&(started||data.operation)?statusBar({text:progressText(data.operation?.phase??progress?.message,'等待登录'),tone:data.operation?'progress':'neutral',className:'flow-status'}):''));
          if(pending&&!started&&!flow)backAction='cancel-reauth';
          foot=flow?flowFooter:(started?`<button class="control control--large secondary" data-action="cancel-reauth">取消并恢复</button><button class="control control--large primary" data-action="finish-reauth" ${disabled()}>重试验证</button>`:openLoginButton('start-reauth',attr,busy()));break;
        }
        title='添加账号';
        if(ui.addPlatform!=='codex'){
          cls='account-platform-body';
          headActions=window.NXViews.accountPlatformPicker(viewContext(),!!providerPending);
          body=window.NXViews.providerBinding(viewContext());
          foot=`<button type="button" class="control control--large secondary" data-action="back">返回</button><button type="submit" class="control control--large primary" form="provider-bind-form" ${providerPending?'disabled':''}>绑定</button>`;
          break;
        }
        const button=(action,label,tone='secondary',off=false)=>actionButton({
          action,content:label,tone,confirmation:action==='start-add',className:tone==='secondary'?'secondary':'',size:'large',attrs:busy()||addPending||off?'disabled':''});
        const draft=addDraft??={fields:{email:data.add_state?.target||ui.email||'',password:'',material:''},problem:''};
        if(draft.completed){
          title='添加账号';
          body=`<div class="confirm-mark">${icon('check')}</div><h3 class="confirm-title">${draft.updated?'账号已更新':'账号已添加'}</h3><p class="note">${esc(draft.completed)}</p>`;
          const same=data.current?.toLowerCase()===draft.completed.toLowerCase();
          foot=button('finish-add-view','完成',data.current?'primary':'secondary')+
            (same?'':button('switch-added','切换到此账号',data.current?'secondary':'primary'));
          break;
        }
        const locked=!!(flow||data.adding||ui.email||addPending||busy());
        const ready=data.add_login_status==='ready';
        const messages={existing:'这个账号已经在清单里',unchanged:'仍是原账号'};
        const legacyProgress=progressText(data.operation?.phase??progress?.message,messages[data.add_login_status]||(ready?'正在验证账号':'等待桌面端登录'));
        const message=data.adding?legacyProgress:draft.problem||draft.message||'等待打开登录窗口';
        const email=ui.email||flow?.email||data.add_state?.target||'';
        const entry=window.NXVault.find(data,email);
        const expanded=draft.expanded??!!entry;
        const savingForm=expanded&&!entry&&!data.adding;
        const inlineProblem=expanded&&!entry&&draft.problem&&draft.original;
        headActions=window.NXViews.accountPlatformPicker(viewContext(),locked||checking||downloading||!!inlineProblem);
        body=loginHero('plus','添加新账号','')+codexCard+loginMaterial({
          symbol:'copy',title:email||'从剪贴板导入',
          meta:email?draft.savedNotice||'已存登录资料':'邮箱、密码和 2FA 密钥',
          id:'add-fields',expanded,toggle:'toggle-add-fields',collapsed:entry?'展开':locked?'查看':'填写',
          pasteDisabled:!!(flow||data.adding||busy()||addPending),
          details:entry?window.NXVault.credentialDetails(viewContext(),entry,false,true):window.NXVault.addForm(draft,esc,locked)
        })+`
          ${flowStatus||(!codexCardActive()&&(data.adding||(draft.problem&&!inlineProblem)||draft.message)?statusRegion(statusBar({text:message,className:'flow-status',
            tone:draft.problem?'error':data.operation?'progress':ready||ui.email&&!data.adding?'success':'neutral',
            symbol:draft.problem?'info':ready||ui.email&&!data.adding?'check':'clock'})):'')}`;
        foot=flow?flowFooter:(data.adding?button('cancel-add','取消并恢复')+button('finish-add','重试验证','primary',!ready)
          :button('import-credential-open','导入已有凭据')+(savingForm&&!cardContent
            ?button('add-save','保存资料','primary')
            :openLoginButton('start-add','',busy()||!!addPending)));
        break;
      }
      case 'scenarios':
        title='演示场景';body=`<div class="menu-list">${[['default','正常 · 含 1 个失败账号'],['detail-dense','详情含双额度与 Credits'],['banked-partial','重置次数有部分详情'],['banked-unknown','重置次数未提供'],['resume-progress','任务接续中'],['resume-waiting','等待可用接力账号'],['resume-failed','任务接续失败'],['reauth','账号需要重新登录'],['chatgpt-off','ChatGPT 桌面端未运行'],['complete','所有账号用量可读'],['usage-empty','所有用量均未提供'],['stale','额度缓存过期'],['expired','窗口已到重置时间'],['fail-switch','下一次接力失败'],['many','14 个账号'],['empty','空账号清单'],['member-none','会员日期未提供']].map(([key,label])=>`<button class="control control--large secondary" data-action="scenario" data-value="${key}">${label}</button>`).join('')}</div>`;break;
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
    const markup=pageHead(title,headActions,backAction)+`<div class="sheet-body ${bodyClass}">${body}</div>`+(foot?`<footer data-action-rail class="sheet-foot ${footClass}">${foot}</footer>`:'');
    // Keep shared identity nodes alive across routes. New routes reset input
    // nodes and scroll; passive state refreshes preserve both.
    const outgoing = ui.page==='remote' && sheet.querySelector('.remote-qr-overlay[data-active="true"]');
    const content = outgoing && [...outgoing.childNodes];
    patchHTML(sheet,markup,{preserveFields:preserve});
    if (outgoing?.isConnected && outgoing.dataset.active==='false')
      window.NXRemote.fadeOut(outgoing,content);

    if(window.NXDataTransfer?.busy(ui.page)||ui.connectionForm?.saving)sheet.querySelector('.sheet-head [data-action="back"]').disabled=true;
    if(!preserve){const body=sheet.querySelector('.sheet-body');if(body)body.scrollTop=0;}
    if(preserve)for(const saved of oldFields){const node=document.getElementById(saved.id);if(node&&sheet.contains(node)){if(node!==saved.node)node.replaceWith(saved.node);const live=saved.node;live.value=saved.value;if(saved.invalid)live.setAttribute('aria-invalid',saved.invalid);if(saved.focused){live.focus({preventScroll:true});try{live.setSelectionRange(saved.start,saved.end);}catch{}}}}
    if(ui.page==='add'&&addDraft)for(const [field,value] of Object.entries(addDraft.fields)){
      const input=sheet.querySelector('#add-'+field);
      if(input&&input.value!==value)input.value=value;
    }
    for(const [id,text] of oldErrors){const node=sheet.querySelector('#'+id);if(node)node.textContent=text;}
    paintNotifications();restoreScroll(sheet,position);restoreFocus(sheet,key);feedback.paint();
    publishPanelFocus();
    bindPlatformRail(sheet.querySelector('.usage-platform-rail'),usageOffset);
    bindPlatformRail(sheet.querySelector('.quota-platform-rail'));
    if(preserve)window.NXMotion?.paint(sheet);
    window.NXUsageMotion?.afterPatch(sheet,rangePose);
    window.NXLocalMotion?.afterLogin(sheet,loginPose);
  }
  const inlineWrites=new Map();
  async function saveInline(source,{id,key,method,args,value,commit,clear,errorId='form-error'}) {
    if(inlineWrites.has(key))return;
    const ticket=navigation.ticket(),revision=ui.fieldRevisions.get(key)||0;
    const error=$('#'+errorId);if(error)error.textContent='';
    const write={};inlineWrites.set(key,write);const token=feedback.begin(source,'正在保存…');
    try {
      const result=await api(method,...args);
      if(!result||result.ok!==true)throw result;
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
      if(navigation.current(ticket))formError(failure(error,'保存失败'),errorId);
    } finally {if(inlineWrites.get(key)===write)inlineWrites.delete(key);}
  }
  async function saveAccountField(source,email,field) {
    const id=field==='alias'?'alias':'manual-date',node=$('#'+id);
    if(!node)return;
    const value=field==='alias'?node.value.trim():node.value;
    if(field==='alias'&&([...value].length>config.limits.alias||/\p{C}/u.test(value))){fieldError('#'+id,`昵称最多 ${config.limits.alias} 个可显示字符`);return;}
    if(field==='subscription_date'&&!node.validity.valid){fieldError('#'+id,'请输入有效的到期日期');return;}
    await saveInline(source,{id,key:email+':'+id,method:'update_account_meta',args:[email,{[field]:value|| (field==='alias'?'':null)}],value,
      commit:result=>{const a=data.accounts.find(a=>a.email===email);if(a){if(field==='alias')a.alias=result.meta.alias;else {a.manual_subscription_date=result.meta.subscription_date;a.membership_expiry=result.meta.membership_expiry;}}},
      clear:()=>{const draft=ui.metaDrafts.get(email);if(draft){delete draft[field];if(!Object.keys(draft).length)ui.metaDrafts.delete(email);}}});
  }
  const actionLabels={
    retry_query:'正在恢复查询…',
    launch_chatgpt:'正在打开 ChatGPT…',refresh:'正在刷新…',refresh_one:'正在刷新…',
    check_update:'正在检查…',download_update:'正在准备下载…',cancel_update_download:'正在取消下载…',install_update:'正在重启…',
    set_preferences:'正在保存…',set_account_meta:'正在保存…',set_auto_relay_account:'正在保存…',
    set_relay_pick:'正在设置…',cancel_relay_pick:'正在取消…',consume_reset:'正在重置…',set_account_hotkey:'正在保存…',adopt_current:'正在保存…',
    add_start:'正在打开登录窗口',add_finish:'正在验证…',add_cancel:'正在恢复…',
    reauth_start:'正在打开登录窗口',reauth_finish:'正在验证…',reauth_cancel:'正在恢复…',
    switch:'正在切换…',relay:'正在接力…',recover_switch:'正在恢复账号…',remove:'正在归档…',restore:'正在恢复…',
    clear_resume_history:'正在清理…',open_resume_task:'正在定位…',retry_resume_task:'正在排队…',copy_text:'正在复制…'
  };
  const actionResults={launch_chatgpt:'已请求打开',set_preferences:'已保存',set_auto_relay_account:'已保存',set_relay_pick:'已设置',cancel_relay_pick:'已取消',copy_text:'已复制'};
  const refreshReasons=new Map(Object.entries({
    network:'网络连接或代理不可用', timeout:'网络连接或代理不可用',
    missing_snapshot:'未找到本地凭据快照，请放回原程序目录',
    credential_unreadable:'无法读取本地凭据快照，请检查当前 Windows 用户',
    reauth_required:'登录已过期，请重新登录', tls_certificate:'网络证书校验失败',
    forbidden:'服务拒绝访问，请检查网络或账号权限', rate_limited:'请求过于频繁，请稍后重试',
    query_policy_unavailable:'无法读取查询状态，请检查程序目录权限',
    service_unavailable:'额度服务暂不可用，请稍后重试'
  }));
  const isRefresh=method=>['refresh','refresh_one','retry_query'].includes(method);
  function notifyRefreshResult(result) {
    if(result.quota_waiting)return;
    const code=result.failure_reason??result.error_code??result.code??result.error;
    const reason=refreshReasons.get(String(code))??refreshReasons.get(({401:'reauth_required',403:'forbidden',407:'network',429:'rate_limited'})[code])
      ?? (result.ok?'':failure(result,''));
    const partial=result.ok&&result.failed>0;
    const text=partial?`成功 ${result.updated??result.completed-result.failed} 个，失败 ${result.failed} 个 · ${reason||'额度查询失败'}`
      : result.ok?'账号状态已刷新':reason&&reason!=='刷新失败'?`刷新失败：${reason}`:'刷新失败';
    notify(text,{key:result.id?'result:'+result.id:undefined,
      tone:partial?'warning':result.ok?'success':'error',duration:5000,className:partial||!result.ok?'refresh-result':''});
  }
  async function actionFrom(source,method,...args) {
    if(acting)return null;
    const ticket=navigation.ticket();
    const switchingAccount=method==='switch'||method==='relay';
    if(['set_preferences','set_account_meta'].includes(method)){const error=$('#form-error');if(error)error.textContent='';}
    acting=true;
    const dockAction=new Set(['refresh','refresh_one','retry_query','launch_chatgpt','adopt_current','add_start','add_finish','add_cancel','reauth_start','reauth_finish','reauth_cancel','switch','relay','consume_reset','remove','restore','open_resume_task']);
    const usesDock=dockAction.has(method),operation={key:'request:'+(++sequence),method,text:data.login&&method.endsWith('_cancel')?'正在取消…':actionLabels[method]||'处理中…',ticket};
    if(usesDock)controlOperation=operation;
    const token=usesDock?null:feedback.begin(source,actionLabels[method]||'处理中…');render();
    try {
      const result=await api(method,...args);
      if(result?.ok===false)throw result;
      if(usesDock&&result?.operation_id){
        operation.id=result.operation_id;
        if(dismissed.has(operation.key))dismiss('operation:'+operation.id);
        if(isRefresh(method))refreshId=result.operation_id;
      }
      await poll(true);
      if(isRefresh(method)&&!result?.operation_id&&result?.ok)notifyRefreshResult(result);
      feedback.finish(token,{text:actionResults[method]||''});
      return result;
    } catch(error) {
      if(switchingAccount&&error?.code==='bridge_result_unknown'&&error.requestId){
        const receipt=await api('get_request_status',error.requestId).catch(()=>null);
        if(receipt?.ok&&receipt.operation_id){
          await poll(true);
          return receipt;
        }
      }
      if(switchingAccount||error?.code==='bridge_result_unknown'){
        await poll(true);
        if(!data.switching&&data.operation?.kind!=='switch')clearSwitchProgress();
      }
      feedback.finish(token);
      if(navigation.current(ticket)) {
        if($('#form-error')&&['set_account_meta','set_preferences'].includes(method))formError(failure(error,'保存失败'));
        else if(switchingAccount&&error?.operation_id){
          dismiss('error:'+error.operation_id);
          presentSwitchResult(error.operation_id,failure(error,'账号切换失败'),'warning');
        }else if(isRefresh(method))notifyRefreshResult(error??{ok:false});
        else if(!error?.id||!['add','reauth'].includes(error.kind))notifyFailure(error);
      }
      return null;
    } finally {
      if(switchingAccount&&switchInProgress&&!data.switching&&data.operation?.kind!=='switch')clearSwitchProgress();
      if(controlOperation===operation)controlOperation=null;
      acting=false;render();
    }
  }
  const action=(method,...args)=>actionFrom(null,method,...args);
  let panelRendered=false;
  async function performPoll() {
    try{
      const settingsTicket=preferences.readTicket();
      const accountPage=['add','quota-overview'].includes(ui.page);
      const preload=accountPage||!ui.agentUsage||(!ui.page&&ui.days===30&&ui.agentUsage.pending);
      const value=await api('get_data',Boolean(preload));if(!value||!Array.isArray(value.accounts))throw new Error('状态格式不正确');
      let extraChanged=false;
      if(value.agent_usage){
        if(accountPage||!ui.page){
          const report=value.agent_usage;
          const sources={available:report.available,rows:report.rows,pending:report.pending};
          if(accountPage)extraChanged=JSON.stringify(sources)!==JSON.stringify(ui.accountSources);
          ui.accountSources=sources;
        }
        if(ui.days===30&&!ui.page){ui.agentUsage=value.agent_usage;ui.agentUsageDays=30;}
        delete value.agent_usage;
      }
      const previousAddStatus=data.add_login_status,revealAdd=workflowResume,recovered=!!bridgeError;
      const prev=JSON.stringify(data);data={...value,settings:{...defaults,...value.settings}};preferences.reconcile(data,settingsTicket);connected=true;bridgeError='';workflowResume=false;
      if(ui.page==='add'&&(data.adding||data.login?.kind==='add')){
        ui.addPlatform='codex';ui.addPlatformOpen=false;
      }
      if(data.login?.kind===ui.page&&data.login.phase==='waiting'){
        if(ui.codexCapability!=='available')codexCheck++;
        ui.codexCapability='available';
        ui.codexPrompt=null;
      }
      backgroundRefreshKey=data.background_refreshing||(!quotaRefreshOperation()&&data.accounts.some(a=>a.quota_pending))
        ?backgroundRefreshKey??'background-refresh:'+(++sequence):null;
      quotaFailureKeys=new Map(data.accounts.filter(a=>!a.archived&&a.quota_failures>=3)
        .map(a=>[a.email,quotaFailureKeys.get(a.email)??'quota-failure:'+(++sequence)]));
      // Background polls also populate recent_results. Claim only observed or submitted refreshes.
      if(data.operation?.kind==='refresh'&&!data.operation.background)refreshId=data.operation.id;
      const result=refreshId&&[data.last_result,...(data.recent_results||[])].find(r=>r?.id===refreshId);
      if(result&&data.operation?.id!==refreshId){
        refreshId=null;
        if(!result.ok)dismiss('error:'+result.id);
        notifyRefreshResult(result);
      }
      applyAppearance(data.settings.appearance);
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
      if(!panelRendered && app.childElementCount){panelRendered=true;window.dispatchEvent(new Event('nx-panel-rendered'));}
      if(navigation.current(ticket)&&data.adding&&(revealAdd||data.add_login_status==='ready'&&previousAddStatus!=='ready')&&ui.page!=='add')show('add');
      if(revealAdd&&data.login&&ui.page!==data.login.kind)show(data.login.kind,data.login.email);
      if(revealAdd&&data.reauth&&ui.page!=='reauth')show('reauth',data.reauth.email);
      if(data.login_result?.id&&data.login_result.id!==lastLoginResult){
        lastLoginResult=data.login_result.id;
        if(data.login_result.kind==='add'){
          if(ui.page!=='add')show('add');
          addDraft.updated=data.login_result.updated;
          addDraft.completed=data.login_result.email;
          renderSheet();
        }else if(ui.page==='add'&&addDraft&&data.login_result.kind==='adding'&&!data.adding){addDraft.completed=data.login_result.email||data.current||'账号已保存';renderSheet();}
        else if(ui.page==='reauth')closeSheet();
        notify(data.login_result.quota_ok?'登录完成':'额度待更新',{tone:data.login_result.quota_ok?'success':'warning'});
      }
      const terminal=ui.submitted&&((data.recent_results||[]).find(r=>r.id===ui.submitted)||(data.last_result?.id===ui.submitted?data.last_result:null));
      if(terminal){
        const done=terminal;ui.submitted=null;
        if(switchInProgress)clearSwitchProgress();
        if(done.ok && data.current===done.target){
          if(navigation.current(ui.submittedEpoch))closeSheet();
          presentSwitchResult(done.id,'账号已切换','success');
        }
        else if(!done.ok){
          dismiss('error:'+done.id);
          presentSwitchResult(done.id,failure(data.last_error?.id===done.id?data.last_error:done,'账号切换失败'),'warning');
        }
      }
      const resetDone=resetSubmission&&((data.recent_results||[]).find(r=>r.id===resetSubmission)||(data.last_result?.id===resetSubmission?data.last_result:null));
      if(resetDone){resetSubmission=null;if(resetDone.ok)notify('重置完成',{tone:'success'});}
    }catch(e){
      if(!bridgeError)bridgeId++;
      bridgeError=failure(e,'本地连接中断');
      renderHome();
      if(ui.page)paintNotifications();
    }
    finally{schedulePoll();}
  }
  const agentUsageReads=new Map();
  async function loadAgentUsage(ticket=navigation.ticket(),period=ui.days,force=false,platform='all') {
    try {
      let request=force?null:agentUsageReads.get(period);
      if(!request){
        request=api('read_agent_usage',period,platform,force&&['antigravity','dsh','zcode'].includes(platform)&&ui.scope.startsWith('agent:')?ui.scope.slice(6):null,force,false);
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
      if(force&&navigation.current(ticket))notifyFailure(error,'用量读取失败');
    }
  }
  async function loadUsage(animate=false) {
    const ticket=navigation.ticket(),period=ui.days;
    if(!ui.agentRefreshing)void loadAgentUsage(ticket,period);
    try {
      const result=await api('read_usage_all',period);
      if(navigation.current(ticket)&&ui.page==='usage'&&period===ui.days){ui.usage=result;ui.usageRevision=Number(data.usage_revision||0);renderSheet(true,animate);}
    } catch(error){if(navigation.current(ticket))notifyFailure(error,'用量读取失败');}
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
    else if(['all','codex'].includes(platform)){try{await api(scope==='all'?'get_usage_all':'get_usage',...(scope==='all'?[false]:[scope,false]));}catch(error){if(navigation.current(ticket))notifyFailure(error);}}
  }
  async function loadProviderSavings(account) {
    const ticket=navigation.ticket();
    try{
      const result=await api('provider_savings',{account});
      if(navigation.current(ticket)&&ui.page==='usage'&&ui.scope===account){
        ui.providerSavings={account,result};renderSheet(true);
      }
    }catch{/* Older bridges may have no billing data. */}
  }
  async function providerAction(method,...args) {
    if(providerPending)return false;
    providerPending=true;
    try{
      const result=await api(method,...args);
      if(!result?.ok){
        notifyFailure(result,'账号操作失败');return false;
      }
      return result;
    }catch{notify('账号操作失败',{tone:'error'});return false;}
    finally{providerPending=false;}
  }
  app.addEventListener('submit',async event=>{
    const form=event.target;
    if(form.id!=='provider-bind-form')return;
    event.preventDefault();
    if(providerPending)return;
    const {account,credential}=form.elements;
    const binding={provider:ui.addPlatform,region:ui.addPlatform==='moonshot'?ui.providerRegion:'intl',
      account:account.value.trim(),credential:credential.value.trim()};
    credential.value='';
    const ticket=navigation.ticket();
    sheet.querySelector('[form="provider-bind-form"]').disabled=true;
    const bound=await providerAction('provider_bind',binding);
    if(bound){
      if(navigation.current(ticket)&&ui.addPlatform===binding.provider){
        account.value='';
        notify('账号已绑定',{tone:'success'});
      }
      await providerAction('provider_refresh',bound.id);
      await poll(true);
    }
    if(ui.page==='add'&&sheet.querySelector('#provider-bind-form'))renderSheet();
  });
  app.addEventListener('change',async event=>{
    if(!event.target.matches('[data-provider-statement]'))return;
    closeStatementDialog();
    const file=event.target.files[0],account=ui.scope,ticket=navigation.ticket();
    event.target.value='';
    if(!file)return;
    try{
      if(file.size>60*1024)throw Error();
      const statement=JSON.parse(await file.text());
      if(!Array.isArray(statement?.usage)||!navigation.current(ticket))throw Error();
      const result=await api('provider_savings',{...statement,account,save:true});
      if(!result?.ok)throw Error();
      if(navigation.current(ticket)){ui.providerSavings={account,result};renderSheet(true);}
    }catch{if(navigation.current(ticket))notify('无法导入账期，请检查 JSON 文件',{tone:'error'});}
  });
  app.addEventListener('click',async event=>{
    const input=event.target;
    if(config.demo||!input.matches('[data-provider-statement]'))return;
    event.preventDefault();
    if(statementDialog)return;
    const token=Symbol();
    statementDialog={input,token};
    browserDialogs.add(token);
    try{
      await syncPanelFocusGuard();
      if(statementDialog?.token===token&&input.isConnected)input.showPicker();
    }catch{
      if(statementDialog?.token===token)closeStatementDialog();
      notify('无法打开文件选择器',{tone:'error'});
    }
  });
  app.addEventListener('cancel',event=>{
    if(event.target.matches('[data-provider-statement]'))closeStatementDialog();
  },true);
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
    }catch(error){if(navigation.current(ticket))notifyFailure(error,'接续记录读取失败');}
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
    publishPanelFocus();
  }
  // Native toggle events are queued. Record clicks synchronously so a fast
  // save or refresh cannot rebuild an accordion using its previous state.
  app.addEventListener('toggle',event=>syncDisclosure(event.target),true);
  async function requestSwitch(target, kind='manual') {
    if(!target||target===data.current||busy()||data.login||data.adding)return;
    ui.switchKind=kind;
    show('confirm',target);
  }
  async function executeSwitch(target,source=null) {
    if(ui.page!=='confirm'&&ui.page!=='add')show('confirm',target);
    ui.submittedEpoch=navigation.ticket();
    const r=await actionFrom(source,ui.switchKind==='relay'?'relay':'switch',target);
    if(r?.already_current||r?.committed){
      clearSwitchProgress();
      if(navigation.current(ui.submittedEpoch))closeSheet();
      if(r.committed)presentSwitchResult(r.operation_id,'账号已切换','success');
      return;
    }
    if(r?.operation_id){ui.submitted=r.operation_id;await poll();}
  }
  function paintResumeClearControl() {
    for(const slot of sheet.querySelectorAll('.resume-inline-clear-slot'))
      patchHTML(slot,window.NXSettingsContent.resumeClearControl(viewContext()));
    feedback.paint();publishPanelFocus();
  }
  function cancelResumeClear() {
    if(!ui.resumeClearConfirm)return false;
    ui.resumeClearConfirm=false;paintResumeClearControl();return true;
  }
  app.addEventListener('pointerdown',event=>{
    app.removeAttribute('data-keyboard');
    if(ui.resumeClearConfirm&&!event.target.closest('[data-action="resume-clear"]'))cancelResumeClear();
  },true);
  app.addEventListener('focusout',event=>{
    publishPanelFocus(event.relatedTarget);
    if(ui.resumeClearConfirm&&event.target.closest('[data-action="resume-clear"]')&&!event.relatedTarget?.closest?.('[data-action="resume-clear"]'))cancelResumeClear();
  });
  document.addEventListener('pointerdown',event=>{
    if(ui.loginBrowserMenuOpen&&!event.target.closest('.login-browser-split'))closeLoginBrowserMenu();
  },true);

  app.addEventListener('click',async e=>{
    if(ui.page==='add'&&ui.addPlatformOpen&&!e.target.closest('.account-platform-switch')){
      ui.addPlatformOpen=false;renderSheet();
    }
    if(ui.page==='quota-overview'&&ui.quotaSortOpen&&!e.target.closest('.quota-sort')){
      ui.quotaSortOpen=false;renderSheet();
    }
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
    if(b.dataset.action==='import-credential-open'&&data.login?.phase==='downloading')
      void run(data.login.kind+'_cancel',true);
    if(window.NXDataTransfer?.handle(b,{...viewContext(),show,back,disclose,render:()=>renderSheet()}))return;
    if(ui.page==='remote'&&b.dataset.action.startsWith('remote-')){await window.NXRemote.handle(b,remoteContext(),sheet);return;}
    try { switch(b.dataset.action){
      case 'refresh-state':{const token=feedback.begin(b,'正在检测…');await poll(true);feedback.finish(token,{text:bridgeError?'':'已重新检测'});break;}
      case 'refresh':if(data.accounts.length)await run('refresh');else show('add');break;
      case 'refresh-one':await run('refresh_one',target);break;
      case 'retry-query':await run('retry_query',target);break;
      case 'dismiss-snapshot-notice':dismissedSnapshotNotice=true;renderHome();break;
      case 'diagnostics-export':{
        const token=feedback.begin(b,'正在导出…');
        try {
          let result=await api('export_diagnostics');
          while(result?.pending){
            await new Promise(resolve=>setTimeout(resolve,200));
            result=await api('export_diagnostics',true);
          }
          if(!result?.ok)throw result;
          feedback.finish(token,{text:result.copied?'路径已复制':result.opened?'已在文件夹显示':'体检报告已保存'});
        } catch {feedback.finish(token,{text:'体检报告导出失败',tone:'error'});}
        break;
      }
      case 'reauth':show('reauth',target);break;
      case 'hide':if(config.demo){app.style.opacity='.35';notify('演示：窗口已隐藏，点击任意位置恢复');app.onclick=()=>{app.style.opacity='1';app.onclick=null;};}else await api('hide');break;
      case 'dismiss-status':
        dismiss(activeStatusKey);
        if(controlOperation?.id&&activeStatusKey===controlOperation.key)dismiss('operation:'+controlOperation.id);
        paintNotifications();
        if(data.resume&&activeStatusKey==='resume:'+data.resume.id){
          try{await api('mark_resume_seen',data.resume.id);await poll(true);}
          catch(error){notifyFailure(error,'设置未保存');}
        }
        break;
      case 'dismiss-feedback':clearNotification();break;
      case 'feedback-details':{clearNotification();break;}
      case 'connection':
      case 'connection-private':
      case 'connection-relay':show(b.dataset.action);break;
      case 'connection-action':{
        const form=ui.connectionForm;
        await NXConnection.act(form,val,{api,copy:remoteContext().copy,
          render:()=>{if(ui.connectionForm===form)renderSheet();},
          saved:()=>{
            if(ui.connectionForm!==form)return;
            form.saving=false;
            void back();
            notify('连接设置已保存',{tone:'success'});
          }},b);
        break;
      }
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
        if(await confirmInPanel('请先核对原任务和排队消息。确认这条接续从未发送？确认将记入日志，之后仍需手动重试。'))
          await run('retry_resume_task',b.dataset.revision,val,true);
        break;
      case 'retry-resume-task':await run('retry_resume_task',b.dataset.revision,val);break;
      case 'home':closeSheet();break;
      case 'detail':{
        show('detail',target);
        const account=data.accounts.find(a=>a.email===target);
        if(!config.demo&&account&&(!valid(account)||now()-account.fetched_at>=60))void api('refresh_one',target,true).then(()=>poll(true)).catch(()=>{});
        break;
      }
      case 'login-browser-menu':
        if(ui.loginBrowserMenuOpen)closeLoginBrowserMenu(true);
        else showLoginBrowserMenu();
        break;
      case 'login-browser-select':
        ui.useExistingBrowser=val==='1';
        if(ui.codexPrompt===ui.page){
          ui.codexBrowserChosen=true;
          closeLoginBrowserMenu();
          sheet.querySelector('[data-action="download-codex"]')?.focus();
        }else closeLoginBrowserMenu(true);
        break;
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
          if(!result?.ok){binding.error=failure(result,'保存未完成');break;}
          await poll(true);
          if(ui.binding===binding)disclose(()=>{ui.binding=null;renderSheet();});
        }catch(error){binding.error=failure(error,'保存未完成');}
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
          if(!result?.ok){formError(failure(result,'密码保存失败'),'credential-error');break;}
          if(ui.vaultReveal?.email===editor.email)ui.vaultReveal.value=editor.password;
          await poll(true);
          if(ui.vaultEditor===editor){
            disclose(()=>{clearCredentialForms();renderSheet();});
            sheet.querySelector('[data-action="vault-edit"]')?.focus({preventScroll:true});
            $('#announcer').textContent='密码已保存';
          }
        }catch(error){
          if(ui.vaultEditor===editor)formError(failure(error,'密码保存失败'),'credential-error');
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
        if(!secret||secret.ok===false||!secret.value){notifyFailure(secret,'尚未保存密码');break;}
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
        if(result?.ok===false){notifyFailure(result,'导入失败');break;}
        ui.vaultDraft='';const input=$('#vault-import');if(input)input.value='';await poll(true);renderSheet();notify(`已导入 ${result?.added??0} 个账号${result?.skipped?`，第 ${result.lines.join('、')} 行格式需修改`:''}`);break;}
      case 'toggle-add-fields':addDraft.expanded=b.getAttribute('aria-expanded')!=='true';ui.vaultReveal=null;renderSheet();break;
      case 'add-save':
      case 'start-add':
      case 'add-paste':{
        if(addPending||!addDraft)break;
        const action=b.dataset.action, request={};
        ui.loginBrowserMenuOpen=false;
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
            if(!result?.ok&&!result?.existing){addDraft.expanded=true;addDraft.problem=failure(result,'导入失败');break;}
            ui.email=fields.email.trim();
            fields.password='';fields.material='';addDraft.expanded=true;ui.vaultReveal=null;
            addDraft.original='';addDraft.problem='';
            await poll(true);
            if(addPending!==request||!navigation.current(ticket))break;
            addDraft.savedNotice=result.existing?'使用已存资料':'登录资料已保存';
          }
          if(action==='start-add'){
            const result=await run('add_start',ui.email||null,ui.useExistingBrowser===true,false,ui.codexPrompt==='add');
            if(navigation.current(ticket)){
              if(result?.codex_missing){ui.codexCapability='missing';ui.codexPrompt='add';}
              else if(result?.accepted)ui.codexPrompt=null;
              if(result&&ui.page==='add'&&data.reauth?.email)show('reauth',data.reauth.email);
            }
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
      case 'relay':await requestSwitch(relay()?.email,'relay');break;
      case 'launch-chatgpt':await run('launch_chatgpt');break;
      case 'switch':await requestSwitch(target);break;
      case 'execute-switch':await executeSwitch(target,b);break;
      case 'recover-switch':
        if((await run('recover_switch'))?.ok&&navigation.current(ticket)){
          if(ui.page==='confirm')closeSheet();
          notify('账号已恢复',{tone:'success'});
        }
        break;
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
      case 'quota-platform':
        if(ui.quotaPlatform!==val){
          window.NXMotion?.settlePage();
          ui.quotaPlatform=val;renderSheet();
          sheet.querySelector('.quota-overview-list').scrollTop=0;
        }
        break;
      case 'manage-provider':show('add',null,true,null,val);break;
      case 'toggle-account-platform':
        ui.addPlatformOpen=!ui.addPlatformOpen;renderSheet();break;
      case 'account-platform':
        if(!ui.addPlatformOpen||providerPending||!window.NXViews.addPlatforms.includes(val))break;
        ui.addPlatformOpen=false;
        if(ui.addPlatform!==val){
          if(ui.addPlatform==='codex')ui.loginBrowserMenuOpen=false;
          ui.addPlatform=val;ui.providerRegion='cn';ui.providerConfirm=null;
          for(const id of ['provider-account','provider-credential']){const field=$('#'+id);if(field)field.value='';}
        }
        renderSheet();
        sheet.querySelector('[data-action="toggle-account-platform"]')?.focus({preventScroll:true});
        break;
      case 'provider-region':ui.providerRegion=val;renderSheet();break;
      case 'provider-refresh':if(await providerAction('provider_refresh',target))await poll(true);break;
      case 'provider-unbind':ui.providerConfirm=ui.providerConfirm===target?null:target;renderSheet();break;
      case 'provider-unbind-confirm':
        if(await providerAction('provider_unbind',target)){ui.providerConfirm=null;await poll(true);}
        break;
      case 'toggle-quota-sort':ui.quotaSortOpen=!ui.quotaSortOpen;renderSheet();break;
      case 'quota-metric':case 'quota-scope':
        if(!ui.quotaSortOpen)break;
        window.NXMotion?.settlePage();
        if(b.dataset.action==='quota-metric'){
          ui.quotaMetric=val;
          if(val==='time'&&ui.quotaScope==='relay')ui.quotaScope='five';
        }else{
          ui.quotaScope=val;
          if(val==='relay')ui.quotaMetric='quota';
        }
        ui.quotaSortOpen=false;renderSheet();
        sheet.querySelector('.quota-sort-trigger')?.focus({preventScroll:true});
        break;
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
        if(folderPickerPending)break;
        folderPickerPending=true;
        try{
          const picked=await api('choose_program_folder');
          if(picked?.ok&&picked.path){ui.locationTarget=picked.path;render();}
          else if(picked&&picked.ok===false)notifyFailure(picked,'文件夹选择失败');
        }finally{folderPickerPending=false;}
        break;}
      case 'location-keep':await run('keep_current_location');break;
      case 'location-install':{
        const target=ui.locationTarget||data.location?.recommended;
        const token=feedback.begin(b,'正在安装…');
        try{
          const result=await api('install_location',target);
          if(result?.ok===false)throw result;
          if(config.demo)await poll(true);
        }catch(error){notifyFailure(error,'安装失败');}
        finally{feedback.finish(token);}
        break;}
      case 'cancel-add':if(await run('add_cancel')&&navigation.current(ticket))closeSheet();break;
      case 'switch-added':ui.switchKind='manual';await executeSwitch(addDraft.completed,b);break;
      case 'finish-add-view':closeSheet();break;
      case 'finish-add':await run('add_finish');break;
      case 'start-reauth':{
        ui.loginBrowserMenuOpen=false;
        const result=await run('reauth_start',target,ui.useExistingBrowser===true,false,ui.codexPrompt==='reauth');
        if(navigation.current(ticket)){
          if(result?.codex_missing){ui.codexCapability='missing';ui.codexPrompt='reauth';}
          else if(result?.accepted)ui.codexPrompt=null;
          renderSheet();
        }
        break;}
      case 'retry-codex-check':void preflightCodex(ui.page,ticket);break;
      case 'download-codex':{
        const kind=ui.codexPrompt;
        if(kind!==ui.page||busy())break;
        await run(kind+'_start',ui.email||null,ui.useExistingBrowser===true,true);
        break;}
      case 'cancel-codex-download':{
        if(data.login?.phase==='downloading'){
          await run(data.login.kind+'_cancel',true);
        }
        break;}
      case 'cancel-reauth':if(await run('reauth_cancel')&&navigation.current(ticket))closeSheet();break;
      case 'finish-reauth':await run('reauth_finish');break;
      case 'archives':show('archives');await loadInline('archives');break;
      case 'restore':if(await run('restore',val)&&navigation.current(ticket)){const archives=await api('get_archives');if(navigation.current(ticket)){ui.archives=archives;renderSheet();}}break;
      case 'scenarios':show('scenarios');break;
      case 'scenario':window.NXDemo.scenario(val);ui.usage=null;closeSheet();await poll();break;
      case 'error':if(data.last_error?.id)await run('dismiss_error',data.last_error.id);else {clearNotification();render();}break;
    }} catch(error){if(navigation.current(ticket))notifyFailure(error);}
  });
  app.addEventListener('compositionstart',event=>{if(event.target.matches('.field'))composingField=event.target;});
  app.addEventListener('compositionend',()=>{composingField=null;if(deferredSheet){deferredSheet=false;renderSheet();}});
  if(config.demo||window.chrome?.webview)app.addEventListener('paste',event=>{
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
    if(e.key==='Tab'||e.key.startsWith('Arrow'))app.setAttribute('data-keyboard','');
    if(panelConfirm.open)return;
    const radio=e.target.closest?.('[role="radio"]');
    if(e.key==='Escape'&&ui.page==='add'&&ui.addPlatformOpen){
      e.preventDefault();
      ui.addPlatformOpen=false;renderSheet();
      sheet.querySelector('[data-action="toggle-account-platform"]')?.focus({preventScroll:true});
      return;
    }
    if(e.key==='Escape'&&ui.page==='quota-overview'&&ui.quotaSortOpen){
      e.preventDefault();
      ui.quotaSortOpen=false;renderSheet();
      sheet.querySelector('.quota-sort-trigger')?.focus({preventScroll:true});
      return;
    }
    const step={ArrowLeft:-1,ArrowUp:-1,ArrowRight:1,ArrowDown:1}[e.key];
    if(radio&&(step||e.key==='Home'||e.key==='End')){
      e.preventDefault();
      const radios=[...radio.closest('[role="radiogroup"]').querySelectorAll('[role="radio"]')];
      const next=radios[e.key==='Home'?0:e.key==='End'?radios.length-1:(radios.indexOf(radio)+step+radios.length)%radios.length];
      next.focus({preventScroll:true});next.click();
      return;
    }
    const browserTrigger=e.target.closest?.('.login-browser-trigger');
    if(browserTrigger&&['ArrowDown','ArrowUp'].includes(e.key)){
      e.preventDefault();
      showLoginBrowserMenu(Number(e.key==='ArrowUp'));
      return;
    }
    if(ui.loginBrowserMenuOpen){
      if(e.key==='Escape'){e.preventDefault();closeLoginBrowserMenu(true);return;}
      const item=e.target.closest?.('.login-browser-menu button');
      if(item&&['ArrowDown','ArrowUp','Home','End'].includes(e.key)){
        e.preventDefault();
        const index=e.key==='Home'?0:e.key==='End'?1:1-Number(item.dataset.value);
        item.parentElement.querySelector(`[data-value="${index}"]`)?.focus({preventScroll:true});
        return;
      }
      if(e.key==='Tab')closeLoginBrowserMenu(true);
    }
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
    if(e.key==='Tab'&&ui.page&&sheet.getAttribute('aria-modal')==='true'){const items=[...sheet.querySelectorAll('button:not(:disabled),input,textarea,summary,[tabindex="0"]')].filter(n=>n.offsetParent!==null&&!n.closest('[inert]'));if(!items.length)return;const first=items[0],last=items.at(-1);if(e.shiftKey&&(document.activeElement===first||document.activeElement.id==='sheet-title')){e.preventDefault();last.focus();}else if(!e.shiftKey&&document.activeElement===last){e.preventDefault();first.focus();}}
  });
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
  window.nxHidden=()=>{clearCredentialForms();resetLoginBrowser();ui.vaultReveal=null;ui.vaultDraft='';window.NXDataTransfer?.hidden(ui.page,{api});if(ui.page==='remote')window.NXRemote.leave(api);window.NXMotion?.stop();panelVisible=false;if(panelConfirm.open)panelConfirm.close();closeStatementDialog();publishPanelFocus();resetConfirmation=null;ui.resumeClearConfirm=false;clearTimeout(pollTimer);pollTimer=null;};
  window.addEventListener('pywebviewready',poll);
  window.addEventListener('resize',()=>{window.NXMotion?.stop();if(config.demo)setSize(ui.page?'workspace':'home');});
  setInterval(()=>{
    if(!panelVisible && !config.demo) return;
    refreshVerifierCountdown();
    if(ui.page==='remote')window.NXRemote.tick(remoteContext(),sheet);
    for(const el of app.querySelectorAll('[data-reset]')){
      const ts=Number(el.dataset.reset);el.textContent=el.hasAttribute('data-reset-compact')?compactReset(ts):reset(ts);
    }
    const sig=data.accounts.map(a=>`${a.email}:${valid(a)}:${displayWindows(a).map(historicalWindow)}`).join('|');
    if(sig!==freshSignature){freshSignature=sig;renderHome();if(['detail','quota-overview','usage'].includes(ui.page))renderSheet();}
  },1000);
  function schedulePoll(delay=null){
    clearTimeout(pollTimer);pollTimer=null;
    if(!panelVisible && !config.demo) return;
    const wait=delay ?? ((ui.vaultExpanded.size)?1000:(busy()||backgroundRefreshKey||ui.submitted||data.login||data.adding||data.reauth||['checking','downloading','installing'].includes(data.update?.status))?800:5000);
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
        if(page==='add'&&params.get('scenario')?.startsWith('add-complete')){
          addDraft.completed=data.accounts[1].email;renderSheet();
        }
        if(page==='settings'&&params.get('expand')==='resume-history'){ui.disclosures.add('resume-history');await loadInline('resume-history');}
        if(page==='archives')await loadInline('archives');
      },
      home:()=>closeSheet(),
      refresh:()=>poll(true),
      appearance:async value=>{window.NXDemo.appearance(value);applyAppearance(value);},
      material:value=>{if(['glass','solid'].includes(value))preferences.set('window_material',value);},
      info:()=>({page:ui.page||(home.classList.contains('is-onboarding')?'onboarding':'home'),width:app.clientWidth,height:app.clientHeight,version:config.version,update_state:data.update?.status||'idle',login_state:data.login?.kind||(data.adding?'adding':data.reauth?'reauth':'idle')})
    };
    window.NXPreviewReady=window.NXPreview.open(new URLSearchParams(window.NX_PREVIEW_QUERY??location.search));
  }
})();
