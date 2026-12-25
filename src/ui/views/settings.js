/* Settings and paginated task history expand in one flat settings panel. */
'use strict';
window.NXViews ??= {};
window.NXSettingsContent = (()=>{
  function disclosure(c,key,label,content,count='',{className='',summaryClass=''}={}) {
    const {ui,esc,icon}=c;
    return `<details class="settings-disclosure control-container ${className}" data-disclosure="${esc(key)}" ${ui.disclosures.has(key)?'open':''}><summary class="control-header row-standard ${summaryClass}" aria-expanded="${ui.disclosures.has(key)}"><span>${esc(label)}</span><span class="disclosure-meta">${esc(count)}</span>${icon('chevron')}</summary><div class="disclosure-body">${content}</div></details>`;
  }
  function collection(c,key,items,render) {
    return window.NXComponents.pagedList(c,key,items,render);
  }
  function relayNotice(c) {
    const text=c.data.terminal_relay?.notice;
    return text?`<p class="section-note relay-terminal-notice" role="status">${c.esc(text)}</p>`:'';
  }
  function relay(c) {
    const {data,esc,name,plan,icon}=c,excluded=new Set(data.settings.auto_relay_excluded||[]);
    return `<div class="relay-account-list">${collection(c,'relay',data.accounts,a=>`<div class="relay-account-row collection-row"><span class="relay-account-identity"><span class="relay-account-name" title="${esc(a.email)}">${esc(name(a))}</span><span class="badge">${esc(plan(a.plan))}</span></span>${c.selectionButton({label:name(a)+'参与自动接力',checked:!excluded.has(a.email),action:'auto-relay-account',email:a.email})}</div>`)}</div>`;
  }
  function hotkeys(c) {
    const {data,ui,esc,name,hotkeyLabel}=c;
    return `<div class="hotkey-list">${collection(c,'hotkeys',data.accounts,a=>{
      const h=(data.hotkeys||[]).find(x=>x.email===a.email)||{},recording=ui.recording===a.email;
      const conflict=!!h.shortcut&&h.registered===false&&!recording;
      const label=recording?'请按组合键':hotkeyLabel(h.shortcut);
      const hint=recording?'按组合键设置；Backspace 清除，Esc 取消':conflict?'快捷键已被占用，点击重新设置':'点击修改快捷键';
      return `<div class="hotkey-row collection-row"><strong class="collection-name" title="${esc(a.email)}">${esc(name(a))}</strong><button type="button" class="keycap control control--small control--field ${recording?'recording':conflict?'conflict':!h.shortcut?'unset':''}" data-action="record-hotkey" data-email="${esc(a.email)}" aria-label="${esc(name(a)+'，'+label+'，'+hint)}" aria-describedby="hotkey-instructions"${conflict?' title="快捷键已被占用"':''}>${esc(label)}</button></div>`;
    })}</div><p id="hotkey-instructions" class="section-note" aria-live="polite">${ui.recording?'按组合键 · Backspace 清除 · Esc 取消':'点击快捷键修改'}</p>`;
  }
  function earlyAnchor(c) {
    const {data,esc,name,plan,icon}=c,selected=new Set(data.settings.early_anchor_accounts||[]);
    const accounts=data.accounts.filter(a=>a.plan==='plus');
    return `<div class="toggle-line"><span>提前开始 5h 计时<span class="toggle-note">（消耗少许额度）</span></span>${c.switchButton({label:'提前开始 5h 计时（消耗少许额度）',checked:data.settings.early_anchor,key:'early_anchor'})}</div>`
      +`<div class="relay-account-list">${collection(c,'early-anchor',accounts,a=>`<div class="relay-account-row collection-row"><span class="relay-account-identity"><span class="relay-account-name" title="${esc(name(a))}">${esc(name(a))}</span><span class="badge">${esc(plan(a.plan))}</span></span>${c.selectionButton({label:name(a)+'接力预热',checked:selected.has(a.email),action:'early-anchor-account',email:a.email})}</div>`)}</div>`;
  }
  function archives(c) {
    const {ui,esc,dt}=c;
    if(ui.inlineLoading.archives==='loading')return '<div class="inline-empty" role="status">正在读取…</div>';
    if(ui.inlineLoading.archives==='error')return '<button class="control control--small collection-more" data-action="inline-reload" data-value="archives">读取未完成，点击重试</button>';
    return `<div class="archive-list">${collection(c,'archives',ui.archives||[],x=>`<div class="archive-row collection-row"><strong class="collection-name" title="${esc(x.email)} · ${dt(x.archived_at)}">${esc(x.email)}</strong><button class="control secondary small-action control--small" data-action="restore" data-value="${esc(x.key)}">恢复</button></div>`)}</div>`;
  }
  function message(c) {
    return '<p class="section-note resume-scope-note">支持桌面端、Codex 终端与 Orca 对话</p>'
      +window.NXEditors.row({id:'resume-message',label:'接续消息',value:String(c.ui.messageDraft??c.data.settings.resume_message).replace(/\r\n?|\n/g,' '),action:'save-resume-message',max:200,visibleLabel:true})
      +'<span id="form-error" class="field-feedback" role="alert"></span>';
  }

  const activeResumePhases=new Set(['switching','resuming','queued','waiting_account']);
  function resumeClearControl(c) {
    const {ui,icon,actionButton}=c;
    if(!(ui.resumeDetails||[]).some(s=>!activeResumePhases.has(s.phase)))return '';
    const confirming=ui.resumeClearConfirm||ui.resumeClearPending;
    return actionButton({content:confirming?'确认':icon('archive'),action:'resume-clear',size:'small',iconOnly:!confirming,
      tone:confirming?'danger':'neutral',confirmation:confirming,className:'resume-inline-clear',
      label:confirming?'确认清理已结束记录':'清理已结束记录',
      title:confirming?'':'清理已结束记录',
      attrs:`aria-busy="${!!ui.resumeClearPending}" ${ui.resumeClearPending?'disabled':''}`});
  }

  function resumeRecord(c,s,i,collection=false) {
    const {esc,actionButton}=c;
    const target=window.NXResumeDisplay.target(i),subagent=!!i.is_subagent;
    const suffix=/^[0-9a-f-]{36}$/i.test(i.thread_id||'')?i.thread_id.slice(-6):'';
    const rawTitle=i.title||(suffix?'历史任务 · '+suffix:'未命名任务');
    const title=subagent&&!rawTitle.startsWith('后台子任务：')?'后台子任务：'+rawTitle:rawTitle;
    const status=({done:'已接续',failed:'需查看',blocked:'未发送',delegated:'已交 Orca',queued:'等待中',sending:'发送中',sent:'已受理',skipped:'已跳过',acting:'接续中',waiting:'等待中'})[i.state]||'处理中';
    const reason=window.NXResumeDisplay.reason(i);
    const navigation=subagent?(target?'打开所属主任务'+(i.parent_title?'：'+i.parent_title:''):'所属主任务未确认，不能独立打开'):target?'打开原任务':'任务编号未确认';
    const stateClass=({done:'done',failed:'failed',blocked:'skipped',delegated:'skipped',queued:'waiting',sent:'active',sending:'active',skipped:'skipped',acting:'active',waiting:'waiting'})[i.state]||'pending';
    const date=new Date(s.updated_at*1000),today=date.toDateString()===new Date().toDateString();
    const time=(today?'今天 ':'')+date.toLocaleString('zh-CN',today?{hour:'2-digit',minute:'2-digit'}:{month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit'});
    const compactTime=time;
    const retry=!subagent&&i.retry_action==='retry'&&i.revision;
    const ack=!subagent&&i.can_ack&&i.revision;
    const result=retry||ack?actionButton({content:ack?'核对':'重试',action:ack?'ack-resume-task':'retry-resume-task',size:'small',tone:'danger',className:'resume-inline-retry',label:(ack?'核对未发送：':'重试接续：')+title,attrs:`data-revision="${esc(i.revision)}" data-value="${esc(i.thread_id)}"`}):esc(status);
    const detail=reason?`<small class="resume-inline-reason" title="${esc(reason)}">${esc(reason)}</small>`:'';
    const hint=[title,i.state==='failed'?'接续失败':status,reason,compactTime,navigation].filter(Boolean).join(' · ');
    return `<div class="resume-inline-row interaction-row${collection?' collection-row':''}${subagent?' is-subagent':''}"><button class="resume-inline-task control--embedded" ${target?`data-action="open-resume-task" data-value="${esc(target)}"`:'disabled'} aria-label="${esc(hint)}"${!target?` title="${subagent?'所属主任务未确认':'任务编号未确认'}"`:''}><i class="resume-inline-dot state-${stateClass}" aria-hidden="true"></i><span class="resume-inline-copy"><span class="resume-inline-title" title="${esc(title)}">${esc(title)}</span>${detail}</span><span class="resume-inline-time">${esc(compactTime)}</span></button><span class="resume-inline-result ${i.state==='failed'?'is-failed':''}">${result}</span></div>`;
  }

  function resumeHistory(c) {
    const {ui,esc,icon,name,data,actionButton}=c;
    if(ui.inlineLoading['resume-history']==='loading')return '<div class="inline-empty" role="status">正在读取…</div>';
    if(ui.inlineLoading['resume-history']==='error')return '<button class="control control--small collection-more" data-action="inline-reload" data-value="resume-history">读取未完成，点击重试</button>';
    const active=activeResumePhases;
    const sessions=[...(ui.resumeDetails||[])].sort((a,b)=>Number(active.has(b.phase))-Number(active.has(a.phase))||b.updated_at-a.updated_at);
    const records=sessions.flatMap(s=>s.items.map(i=>({s,i})));
    if(!records.length)return '<div class="inline-empty" role="status">暂无接续记录</div>';
    const pageSize=window.NXComponents.listPageSize,totalPages=Math.max(1,Math.ceil(records.length/pageSize));
    const page=Math.max(1,Math.min(totalPages,Number(ui.resumePage)||1));
    ui.resumePage=page;
    const rows=records.slice((page-1)*pageSize,page*pageSize).map(({s,i})=>resumeRecord(c,s,i)).join('');
    const pager=window.NXComponents.pagination({page,totalPages,action:'resume-page',label:'接续记录'})||'<span></span>';
    const clear=resumeClearControl(c);
    const tools=totalPages>1||clear?`<div class="resume-inline-tools">${pager}${clear?`<span class="resume-inline-clear-slot">${clear}</span>`:''}</div>`:'';
    return `<div class="resume-inline-list${totalPages>1?' has-pagination':''}" data-motion-pages="resume" data-page="${page}" data-page-count="${totalPages}"><div class="resume-page-content">${rows}</div></div>${tools}`;
  }

  return {disclosure,relay,relayNotice,hotkeys,archives,message,earlyAnchor,resumeHistory,resumeClearControl,resumeRecord};
})();
window.NXViews.settings = c => {
  const {data,ui,settingsGroup,systemSettings,autoRelaySetting,taskContinuationSetting,notificationSettings,segmented,link}=c;
  const x=window.NXSettingsContent,n=data.accounts.filter(a=>!(data.settings.auto_relay_excluded||[]).includes(a.email)).length;
  const options=[['system','系统'],['light','浅色'],['dark','深色']];
  const appearance=x.disclosure(c,'appearance','外观',segmented({label:'外观',action:'pref',key:'appearance',options,value:data.settings.appearance,className:'compact'})+segmented({label:'窗口材质',action:'pref',key:'window_material',options:[['glass','磨砂玻璃'],['solid','纯色']],value:data.settings.window_material||'glass',className:'compact'}),options.find(([v])=>v===data.settings.appearance)?.[1]||'系统');
  const body=settingsGroup('系统',systemSettings(data.settings)+appearance+link('连接设置','connection')+x.disclosure(c,'notifications','通知',notificationSettings(data.settings)))
    +settingsGroup('接力与接续',x.disclosure(c,'relay','自动接力',autoRelaySetting(data.settings)+x.relayNotice(c)+x.relay(c),data.settings.auto_relay?`${n} 个账号`:'未开启')
      +x.disclosure(c,'early-anchor','接力预热',x.earlyAnchor(c),data.settings.early_anchor?`${data.accounts.filter(a=>a.plan==='plus'&&(data.settings.early_anchor_accounts||[]).includes(a.email)).length} 个账号`:'未开启')
      +x.disclosure(c,'message','任务接续',taskContinuationSetting(data.settings)+x.message(c),data.settings.task_continuation?'已开启':'未开启')
      +x.disclosure(c,'resume-history','任务接续记录',x.resumeHistory(c),(()=>{const count=(ui.resumeDetails||[]).reduce((n,s)=>n+(s.items?.length||0),0);return count?`${count} 条`:''})()))
    +settingsGroup(window.NXDataTransfer?'账号与数据':'账号',x.disclosure(c,'hotkeys','账号快捷键',x.hotkeys(c),`${(data.hotkeys||[]).filter(h=>h.shortcut).length} 个`)
      +x.disclosure(c,'archives','已归档账号',x.archives(c),ui.archives?`${ui.archives.length} 个`:'')
      +(window.NXDataTransfer?link('导入与导出','transfer-open'):'')
      +link('导出脱敏体检报告','diagnostics-export',{symbol:'exportTray'}))
    +settingsGroup('关于',link('版本更新','open-update')
      +link('联系与支持','purchase-account')
      +(window.NXDataTransfer?link('卸载 ChatGPTnx','uninstall-open'):''));
  return {title:'设置',body:`<div class="settings-content" style="min-height:${ui.settingsScrollFloor||0}px">${body}</div>`,cls:'settings-body'};
};
window.NXViews.purchase = c => ({
  title:'联系与支持',cls:'purchase-body',
  body:`<section class="purchase-contact" aria-labelledby="purchase-contact-title">
      <h3 id="purchase-contact-title">咨询</h3>
      <p class="purchase-services">Plus 账号 · 接码服务 · 使用咨询</p>
      <div class="purchase-number"><label for="purchase-qq">QQ号：</label><input id="purchase-qq" class="purchase-qq" aria-label="QQ号" value="210037309" readonly spellcheck="false"></div>
      <p class="purchase-note">添加时请备注“ChatGPTnx”</p>
      <button class="control control--large primary purchase-copy" data-action="copy-purchase-qq" aria-label="复制 QQ 号">${c.icon('copy')}<span>复制 QQ 号</span></button>
    </section>
    <section class="support-card surface-card"><div class="support-copy"><h3>打赏作者</h3>
      <p>如果这个工具帮到了你，<br>欢迎随意打赏。</p>
      <p class="support-scan">支付宝 · 点击放大</p></div>
      <button class="support-code" data-action="support-qr" aria-label="放大支付宝收款码"><img src="${window.NX_SUPPORT_QR||''}" alt="支付宝收款二维码" width="528" height="528"></button>
    </section>`
});
window.NXViews.supportQr = () => ({
  title:'支付宝收款码',cls:'support-body support-zoom',
  body:`<img class="support-full-code" src="${window.NX_SUPPORT_QR||''}" alt="支付宝收款二维码" width="528" height="528"><p class="support-note">打开支付宝扫一扫</p>`
});
window.NXViews.update = c => {
  const {data,esc,icon}=c,u=data.update||{},status=u.status||'idle';
  const working=['checking','downloading','installing'].includes(status);
  const blocked=!!(data.adding||data.reauth||data.operation||['switching','resuming','queued'].includes(data.resume?.phase));
  const action=status==='ready'?'install-update':status==='available'||status==='error'&&u.failure_stage==='download'?'download-update':'check-update';
  const showPreserve=['available','downloading','ready','installing'].includes(status);
  const label={checking:'正在检查…',downloading:u.cancelling?'正在取消…':Number.isFinite(u.progress)?`下载中 ${u.progress}%`:'正在下载…',installing:'正在重启…',ready:'重启并更新',available:'下载更新'}[status]||(status==='error'?'重试':'检查更新');
  const disabled=working||status==='ready'&&blocked||action==='download-update'&&u.installable===false;
  const hasNotes=!!(u.available&&u.notes),notesOpen=hasNotes&&c.ui.disclosures.has('update-notes');
  const stateTitle={idle:'检查是否有新版本',checking:'正在检查更新…',current:'已是最新版本',available:'发现可用更新',downloading:'正在下载更新…',ready:'更新已准备好',installing:'正在重启并更新…',error:'更新未完成'}[status]||'检查是否有新版本';
  const updateError=status==='error'?window.NXNotifications.failure(u,
    u.failure_stage==='check'?'检查更新失败，请重试':u.failure_stage==='download'?'下载更新失败，请重试':'更新失败'):'';
  const description=status==='ready'&&blocked?'请完成登录、切号或任务接续后更新。':updateError|| (u.available?`版本 ${u.version}${u.installable===false?' · 内置更新仅适用于独立 EXE':status==='ready'?' · 已通过校验':''}`:'从 GitHub 获取最新正式版。');
  const versionLabel=`版本 ${u.version||''}`;
  const versionEntry=hasNotes?`<button id="update-notes-toggle" class="control control--large update-notes-toggle" data-action="toggle-update-notes" aria-controls="update-notes-body" aria-expanded="${notesOpen}" aria-label="${notesOpen?'收起':'查看'}${esc(versionLabel)}的更新说明">${esc(versionLabel)}${icon('chevron')}</button>`:esc(description);
  const contextMessage=hasNotes?(updateError||(status==='ready'&&blocked?'请完成登录、切号或任务接续后更新。':u.installable===false?'内置更新仅适用于独立 EXE':status==='ready'?'已通过校验':'')):'';
  const currentVersion=esc(data.version||window.NX_CONFIG.version);
  return {title:'版本更新',cls:'update-body',
    body:`<div class="update-main"><section class="update-identity">${c.brandMark('update-mark')}<h3 class="update-brand">ChatGPTnx</h3>
      <button class="control control--large update-github" data-action="open-github" title="github.com/luirai/ChatGPTnx" aria-label="打开 ChatGPTnx GitHub 项目，当前版本 v${currentVersion}">${icon('github')}<span>v${currentVersion}</span>${icon('external')}</button></section>
      <section class="update-state update-release${status==='current'?' is-current':''}" data-disclosure="update-notes" aria-live="polite">
      <div class="update-summary"><h3 class="update-message">${esc(stateTitle)}</h3>
      <div id="update-description" class="update-description" ${status==='current'?'hidden':''}>${versionEntry}</div></div>
      <div class="update-details" ${status==='current'?'hidden':''}>
      <div id="update-notes-body" class="update-notes-body" tabindex="0" role="region" aria-label="更新内容" ${notesOpen?'':'hidden'}>${esc(u.notes||'')}</div>
      <div class="update-tools" ${status==='downloading'||contextMessage?'':'hidden'}>
      <p id="update-context" class="update-context" aria-live="polite" ${contextMessage?'':'hidden'}>${esc(contextMessage||'')}</p>
      <progress class="update-progress" max="100" ${Number.isFinite(u.progress)?`value="${u.progress}"`:''} aria-label="更新下载进度" ${status==='downloading'?'':'hidden'}></progress></div></div></section></div>
      ${showPreserve?'<p class="update-preserve">更新后保留账号与设置</p>':''}`,
    foot:`${status==='downloading'&&!u.cancelling?'<button class="control control--large secondary update-cancel" data-action="cancel-update-download">取消下载</button>':''}
      <button id="update-primary" class="control control--large primary control--confirmation update-primary" data-action="${action}" aria-busy="${working}" aria-describedby="update-description update-context" ${disabled?'disabled':''}>${icon(!working&&action==='download-update'?'download':'refresh',working?'spinner':'')}<span>${esc(label)}</span></button>`,
    footClass:'update-footer'};
};

window.NXConnection=(()=>{
  const {esc,icon}=window.NXComponents;
  const titles={connection:'连接设置','connection-relay':'云中继','connection-private':'私网'};
  const button=(value,label,style='secondary',attrs='')=>`<button class="control ${style}" data-action="connection-action" data-value="${value}" ${attrs}>${label}</button>`;
  const field=(d,key,label,placeholder)=>`<input id="connection-${key}" class="field field--inline field--regular" data-connection="${key}" aria-label="${label}" maxlength="267" value="${esc(String(d[key]))}" placeholder="${placeholder}">`;
  const option=(group,value,checked,title,detail)=>`<label class="connection-choice surface-card">
    <input type="radio" name="${group}" value="${esc(value)}" data-connection="${group}" ${checked?'checked':''}>
    <span><strong>${esc(title)}</strong><small>${esc(detail)}</small></span></label>`;
  const privatePayload=d=>d.manual?{id:d.id,port:String(d.port),host:d.host.trim(),cidr:d.cidr.trim()}:{};
  const needsRemoteSubnet=d=>!d.cidr.trim()&&d.rows.some(r=>r.id===d.id&&r.network.endsWith('/32'));
  const relayPayload=d=>({relay_url:d.custom?d.url.trim():'',profile:!d.custom&&d.hasDefault?'default':'custom'});
  const fingerprint=d=>JSON.stringify(d.page==='connection-private'?privatePayload(d):relayPayload(d));
  function disclosure(d,id,label,content,note='') {
    return `<article class="connection-disclosure control-container">
      <button type="button" class="remote-config-link control-header" data-action="connection-action" data-value="disclosure" aria-expanded="${!!d.disclosureOpen}" aria-controls="${id}">
        <strong>${label}</strong>${note?`<small>${note}</small>`:''}${icon('chevron')}</button>
      <div id="${id}" class="connection-disclosure-body" ${d.disclosureOpen?'':'hidden'}>${content}</div>
    </article>`;
  }
  const deploymentSteps=`<ol class="relay-deployment">
    <li><strong class="section-heading">安装中继</strong><p class="section-note">在 Linux（systemd）准备 Node 22、npm、curl、ss 和 runuser。在源码根目录执行，替换示例域名。</p>
      <code>sudo sh tools/nx-relay/install.sh https://relay.example.com</code></li>
    <li><strong class="section-heading">登记电脑</strong><p class="section-note">保存中继地址，将电脑登记信息合入 /opt/nx-relay/etc/hosts.json，保持 root:nx-relay、0640。</p>
      <code>sudo systemctl kill --kill-whom=main --signal=HUP nx-relay</code></li>
    <li><strong class="section-heading">配置入口</strong><p class="section-note">设置 DNS 和可信证书，按 nginx.example 配置 443 反代，仅开放 443。在中继主机运行下列命令，返回 ok 后扫码配对。</p>
      <code>curl -fsS http://127.0.0.1:18767/healthz</code></li>
  </ol>`;

  async function load(d,api,render){
    try{
      const [status,adapters]=await Promise.all([
        api('remote_connection','status'),
        d.page==='connection-private'?api('remote_connection','interfaces'):null
      ]);
      if(typeof status.enabled!=='boolean'||adapters?.error)throw Error();
      const savedPrivate=status.private;
      Object.assign(d,{loaded:true,autoPath:status.auto_path!==false,routes:status.routes||{},
        manual:!!savedPrivate,savedManual:!!savedPrivate,rows:adapters?.interfaces||[],url:status.relay_url||'',savedUrl:status.relay_url||'',
        registration:status.registration,hasDefault:!!status.default_relay,custom:!!status.relay_url&&!status.using_default,
        id:savedPrivate?.id||'',port:savedPrivate?.port??8767,host:savedPrivate?.host||'',cidr:savedPrivate?.cidr||''});
      d.saved=fingerprint(d);
    }catch{d.result='无法读取连接设置';}
    render();
  }

  function view(page,d){
    const title=titles[page];
    if(!d?.loaded)return {title,body:`<p class="section-note" role="status">${esc(d?.result||'正在读取连接设置…')}</p>`};
    const feedback=`<output class="connection-note surface-card" data-ok="${!!d.ok}" aria-live="polite">${esc(d.result||'')}</output>`;
    if(page==='connection'){
      const row=(route,name,summary)=>`<div class="connection-lane"><button class="remote-config-link" data-action="${route}"><strong>${name}</strong><small>${summary}</small>${icon('chevron')}</button></div>`;
      return {title,body:`<section class="connection-page connection-overview">
        <section><h3 class="section-heading">远程控制</h3><article class="surface-card"><div class="connection-row"><div><strong>自动切换线路</strong><small>局域网优先，其次私网，最后云中继</small></div>
        <button class="switch" role="switch" aria-label="自动切换线路" aria-checked="${d.autoPath}" data-action="connection-action" data-value="auto-path" ${d.saving?'disabled':''}><i></i></button></div></article></section>
        <p class="section-note">云中继配对后，切换到直连可继续操控。</p>
        <section><h3 class="section-heading">配对线路</h3><article class="connection-lanes surface-card">
          ${row('connection-relay','云中继',d.routes.relay==='ready'?'已连接':d.savedUrl?'已配置':'未配置')}
          ${row('connection-private','私网',d.manual?'手动扫码监听':'自动直连')}
          <div class="connection-lane"><div class="connection-row"><strong>局域网</strong><small>${d.routes.wifi==='ready'?'可直连':'未就绪'}</small></div></div>
        </article></section>
        ${feedback}
      </section>`};
    }
    const attrs=d.saving?'disabled':'';
    const cloud=page==='connection-relay';
    const content=cloud?`<article class="surface-card">
      <div class="connection-row"><div><strong>自建中继</strong><small>${d.hasDefault?'可切换到本机登记的默认中继':'填写 HTTPS 中继地址'}</small></div>
        <button class="switch" role="switch" aria-label="自建中继" aria-checked="${d.custom}" data-action="connection-action" data-value="custom"><i></i></button></div>
      ${d.custom?`<label class="connection-field">中继地址${field(d,'url','中继地址','https://relay.example.com')}</label>`:''}
    </article>
    <article class="connection-row connection-registration surface-card"><strong>电脑登记信息</strong>
      ${button('copy',icon('copy')+'复制','secondary','aria-label="复制电脑登记信息"')}</article>
    ${disclosure(d,'relay-deployment-steps','部署说明',deploymentSteps)}
    ${d.savedUrl?button('reset','清除中继地址','connection-reset'):''}`:privateContent(d);
    return {title,body:`<section class="connection-page ${cloud?'':'private-settings'}" ${d.saving?'inert':''}>${content}</section>`,
      foot:`${feedback}${cloud||d.manual?button('test','测试连接','secondary',d.testing?'disabled':attrs):''}${button('save',d.saving?'正在保存…':'保存','primary',attrs)}`};
  }

  function privateContent(d){
    const detected=d.rows.find(r=>r.name.toLowerCase()==='tailscale')||d.rows.find(r=>r.id===d.id)||d.rows[0];
    const address=r=>`${r.ip}/${r.network.split('/')[1]}`;
    return `<article class="private-status surface-card"><div class="private-status-icon">${icon('desktop')}</div>
      <div><strong>${detected?'已检测到私网网卡':'未检测到私网网卡'}</strong>
      <small>${detected?esc(detected.name+' · '+address(detected)):'连接私网后重新打开此页。'}</small></div>
      <span class="private-status-mode">${d.savedManual!==d.manual?'已保存 · ':''}${d.savedManual?'手动监听':'自动直连'}</span></article>
    <fieldset class="private-choices"><legend class="section-heading">私网连接模式</legend>
      ${option('mode','auto',!d.manual,'自动直连',d.autoPath?'云中继配对后，自动切换到可用私网。':'在连接设置中开启自动切换线路后生效。')}
      ${option('mode','manual',d.manual,'手动扫码直连','在所选私网网卡上监听，通过二维码配对。')}
    </fieldset>
    ${d.manual?`<fieldset class="private-choices"><legend class="section-heading">私网网卡</legend>
      ${d.rows.map(r=>option('id',r.id,d.id===r.id,r.name,address(r))).join('')||'<p class="section-note">暂无可用网卡</p>'}
    </fieldset>
    ${disclosure(d,'private-advanced-fields','高级选项',`
      <label class="connection-field">端口${field(d,'port','端口','8767')}</label>
      <label class="connection-field">公布地址${field(d,'host','公布地址','默认使用所选 IP')}</label>
      <label class="connection-field">允许的远端 CIDR${field(d,'cidr','远端 CIDR','默认同网段，/32 需指定')}</label>`,
      needsRemoteSubnet(d)?'需指定远端 CIDR':'')}
    <p class="section-note private-warning surface-card">${icon('info')}<span>HTTP 明文传输，仅限可信私网。</span></p>`:''}`;
  }

  function edit(d,input,phase,root,render){
    const key=input.dataset.connection;
    if(!d?.loaded||d.saving||!key||(input.type==='radio')!==(phase==='change'))return;
    d.revision=(d.revision||0)+1;
    d.result='';d.ok=false;d.testing=false;
    if(key==='mode')d.manual=input.value==='manual';
    else if(key==='id'){
      if(input.value!==d.id){
        d.host=d.cidr='';
        for(const field of root.querySelectorAll('#connection-host,#connection-cidr'))field.value='';
      }
      d.id=input.value;
    }else d[key]=input.value;
    render();
  }

  async function act(d,value,{api,copy,render,saved},node){
    if(!d?.loaded||d.saving)return;
    if(value==='disclosure'){d.disclosureOpen=!d.disclosureOpen;render();return;}
    const rev=d.revision=(d.revision||0)+1;
    d.result='';d.ok=false;d.testing=false;
    if(value==='custom'){d.custom=!d.custom;render();return;}
    if(value==='copy'){
      if(d.registration&&d.url.trim()===d.savedUrl)return copy(node,d.registration);
      d.result='请先保存自建中继地址';render();return;
    }
    const cloud=d.page==='connection-relay',test=value==='test',autoPath=value==='auto-path';
    const reset=value==='reset';
    const payload=autoPath?{enabled:!d.autoPath}:cloud?(reset?{relay_url:'',profile:'custom'}:relayPayload(d)):privatePayload(d);
    if(!reset&&cloud&&d.custom&&!payload.relay_url)d.result='请输入 HTTPS 来源';
    else if(test&&cloud&&!d.custom&&!d.hasDefault)d.result='请先开启自建中继并填写地址';
    else if(!autoPath&&!cloud&&d.manual&&!d.rows.some(r=>r.id===d.id))d.result='请选择私网网卡';
    else if(!autoPath&&!cloud&&d.manual&&(!/^\d+$/.test(payload.port)||+payload.port<1||+payload.port>65535))
      d.result='端口须为 1–65535 的整数';
    else if(!autoPath&&!cloud&&d.manual&&needsRemoteSubnet(d)){
      d.disclosureOpen=true;
      d.result='所选网卡为 /32，请填写允许的远端 CIDR';
    }
    if(d.result){render();return;}
    d.saving=!test;d.testing=test;
    d.result=test?'正在测试…':'正在保存…';render();
    const action=autoPath?'auto-path':(test?'test-':'configure-')+(cloud?'relay':'private');
    try{
      const state=await api('remote_connection',action,payload);
      if(rev!==d.revision)return;
      if(state.error)d.result=state.error==='invalid_or_unavailable_private_route'||state.error==='private_route_unavailable'
        ?'请检查私网网卡、端口、公布地址与远端 CIDR'
        :window.NXNotifications.failure(state,'连接设置失败');
      else if(autoPath&&typeof state.auto_path==='boolean'){
        d.autoPath=state.auto_path;d.result='';
      }else if(test){
        d.ok=true;
        d.result=cloud?'中继连接正常':'私网配置正常';
      }else if(!autoPath&&typeof state.enabled==='boolean'){
        d.saved=fingerprint(d);
        saved();
        return;
      }else d.result='连接设置暂不可用';
    }catch{if(rev===d.revision)d.result='连接设置暂不可用';}
    finally{if(!test)d.saving=false;else if(rev===d.revision)d.testing=false;}
    render();
  }
  const dirty=d=>!!d?.loaded&&d.page!=='connection'&&d.saved!==fingerprint(d);
  return {titles,load,view,edit,act,dirty};
})();
