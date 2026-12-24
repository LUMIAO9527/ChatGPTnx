/* Settings and paginated task history expand in one flat settings panel. */
'use strict';
window.NXViews ??= {};
window.NXSettingsContent = (()=>{
  function disclosure(c,key,label,content,count='',{className='',summaryClass=''}={}) {
    const {ui,esc,icon}=c;
    return `<details class="settings-disclosure control-container ${className}" data-disclosure="${esc(key)}" ${ui.disclosures.has(key)?'open':''}><summary class="control-header ${summaryClass}" aria-expanded="${ui.disclosures.has(key)}"><span>${esc(label)}</span><span class="disclosure-meta">${esc(count)}</span>${icon('chevron')}</summary><div class="disclosure-body">${content}</div></details>`;
  }
  function collection(c,key,items,render) {
    return window.NXComponents.pagedList(c,key,items,render);
  }
  function relayNotice(c) {
    const text=c.data.terminal_relay?.notice;
    return text?`<p class="relay-terminal-notice" role="status">${c.esc(text)}</p>`:'';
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
    })}</div><p id="hotkey-instructions" class="inline-help" aria-live="polite">${ui.recording?'按组合键 · Backspace 清除 · Esc 取消':'点击快捷键修改'}</p>`;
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
    return '<p class="resume-scope-note">支持桌面端、Codex 终端与 Orca 对话</p>'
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
      +(window.NXDataTransfer?link('导入与导出','transfer-open'):''))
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
    <section class="support-card"><div class="support-copy"><h3>打赏作者</h3>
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
  const label={checking:'正在检查…',downloading:u.cancelling?'正在取消…':Number.isFinite(u.progress)?`下载中 ${u.progress}%`:'正在下载…',installing:'正在重启…',ready:'重启并更新',available:'下载更新'}[status]||(status==='error'?'重试':'检查更新');
  const disabled=working||status==='ready'&&blocked||action==='download-update'&&u.installable===false;
  const hasNotes=!!(u.available&&u.notes),notesOpen=hasNotes&&c.ui.disclosures.has('update-notes');
  const stateTitle={idle:'检查是否有新版本',checking:'正在检查更新…',current:'当前已是最新版本',available:'发现可用更新',downloading:'正在下载更新…',ready:'更新已准备好',installing:'正在重启并更新…',error:'更新未完成'}[status]||'检查是否有新版本';
  const updateError=status==='error'?window.NXNotifications.failure(u,
    u.failure_stage==='check'?'检查更新失败，请重试':u.failure_stage==='download'?'下载更新失败，请重试':'更新失败'):'';
  const description=status==='ready'&&blocked?'请完成登录、切号或任务接续后更新。':updateError|| (u.available?`版本 ${u.version}${u.installable===false?' · 内置更新仅适用于独立 EXE':status==='ready'?' · 已通过校验':''}`:'从 GitHub 获取最新正式版。');
  const versionLabel=`版本 ${u.version||''}`;
  const versionEntry=hasNotes?`<button id="update-notes-toggle" class="control control--large update-notes-toggle" data-action="toggle-update-notes" aria-controls="update-notes-body" aria-expanded="${notesOpen}" aria-label="${notesOpen?'收起':'查看'}${esc(versionLabel)}的更新说明">${esc(versionLabel)}${icon('chevron')}</button>`:esc(description);
  const contextMessage=hasNotes?(updateError||(status==='ready'&&blocked?'请完成登录、切号或任务接续后更新。':u.installable===false?'内置更新仅适用于独立 EXE':status==='ready'?'已通过校验':'')):'';
  return {title:'版本更新',cls:'update-body',
    body:`<section class="update-identity">${c.brandMark('update-mark')}<h3 class="update-brand">ChatGPTnx</h3><p class="update-version">当前版本 ${esc(data.version||window.NX_CONFIG.version)}</p>
      <button class="control control--large update-github" data-action="open-github" title="github.com/luirai/ChatGPTnx">${icon('github')}<span>GitHub 项目</span>${icon('external')}</button></section>
      <section class="update-state" aria-live="polite"><h3 class="update-message">${esc(stateTitle)}</h3>
      <div class="update-release" data-disclosure="update-notes"><div id="update-description" class="update-description">${versionEntry}</div>
      <div id="update-notes-body" class="update-notes-body" tabindex="0" role="region" aria-label="更新内容" ${notesOpen?'':'hidden'}>${esc(u.notes||'')}</div></div>
      <div class="update-tools" ${status==='downloading'||contextMessage?'':'hidden'}>
      <p id="update-context" class="update-context" aria-live="polite" ${contextMessage?'':'hidden'}>${esc(contextMessage||'')}</p>
      <progress class="update-progress" max="100" ${Number.isFinite(u.progress)?`value="${u.progress}"`:''} aria-label="更新下载进度" ${status==='downloading'?'':'hidden'}></progress></div></section>
      <p class="update-preserve">更新后保留账号与设置</p>`,
    foot:`${status==='downloading'&&!u.cancelling?'<button class="control control--large secondary update-cancel" data-action="cancel-update-download">取消下载</button>':''}
      <button id="update-primary" class="control control--large primary update-primary${action==='install-update'?' control--confirmation':''}" data-action="${action}" aria-busy="${working}" aria-describedby="update-description update-context" ${disabled?'disabled':''}>${icon(!working&&action==='download-update'?'download':'refresh',working?'spinner':'')}<span>${esc(label)}</span></button>`,
    footClass:'update-footer'};
};

window.NXConnection=(()=>{
  let draft;
  async function enter(api,lane,render){
    const d=draft={render,tab:lane==='tailscale'?'private':lane==='relay'?'cloud':'',revision:0,result:''};
    try{
      const [s,list]=await Promise.all(['status','interfaces'].map(a=>api('remote_connection',a)));
      Object.assign(d,{loaded:true,autoPath:s.auto_path!==false,privateDirect:!!s.private_direct,routes:s.routes||{},savedManual:!!s.private,rows:list.interfaces||[],url:s.relay_url||'',saved:s.relay_url,
        registration:s.registration,hasDefault:!!s.default_relay,custom:!!s.relay_url&&!s.using_default,manual:!!s.private,id:'',port:8767,host:'',cidr:'',...s.private});
    }catch{d.result='无法读取连接设置'}
    if(d===draft)render();
  }
  const button=(v,label,cls='secondary')=>`<button class="control ${cls}" data-action="connection-action" data-value="${v}">${label}</button>`;
  function back(){
    if(!draft.guide&&!draft.advanced){
      if(!draft.tab)return false;
      draft.tab='';draft.result='';draft.render();return true;
    }
    draft.guide=draft.advanced=false;
    draft.render();
    return true;
  }
  function view(esc,segmented,icon){
    const d=draft,title='连接设置';
    if(!d.loaded)return {title,body:esc(d.result||'正在读取连接设置…')};
    if(d.guide)return {title:'部署说明',body:`<section class="connection-page connection-guide">
      <article><b>1　安装中继</b>在 Linux（systemd）准备 Node 22、npm、curl、ss 和 runuser。在源码根目录执行，替换示例域名。
        <code>sudo sh tools/nx-relay/install.sh https://relay.example.com</code></article>
      <article><b>2　登记电脑</b>保存地址，将电脑登记信息合入 /opt/nx-relay/etc/hosts.json，保持 root:nx-relay、0640。
        <code>sudo systemctl kill --kill-whom=main --signal=HUP nx-relay</code></article>
      <article><b>3　配置入口</b>设置 DNS 和可信证书，按 nginx.example 配置 443 反代。确认本机 127.0.0.1:18767/healthz 返回 ok，仅开放 443。测试通过后扫码配对。</article>
    </section>`};
    const cloud=d.tab==='cloud';
    const field=(key,label,placeholder)=>`<input class="remote-field" data-connection="${key}" aria-label="${label}" maxlength="267" value="${esc(String(d[key]))}" placeholder="${placeholder}">`;
    if(d.advanced)return {title:'手动直连',body:`<section class="connection-page"><article>
      <label>端口${field('port','端口','8767')}</label>
      <label>公布地址${field('host','公布地址','默认使用所选 IP')}</label>
      <label>允许的远端 CIDR${field('cidr','远端 CIDR','默认同网段，/32 需指定')}</label>
      HTTP 明文传输，仅限可信私网。</article></section>`,foot:button('advanced','完成','primary')};
    if(!d.tab){
      const row=(id,name,summary)=>`<button class="remote-config-link" data-action="connection-action" data-value="${id}">${name}<small>${summary}</small>${icon('chevron')}</button>`;
      return {title,body:`<section class="connection-page connection-overview">
        <h3>远程控制</h3><article><div class="connection-row"><div><strong>自动切换线路</strong><small>局域网优先，其次私网，最后云中继</small></div>
        <button class="switch" role="switch" aria-label="自动切换线路" aria-checked="${d.autoPath}" data-action="connection-action" data-value="auto-path" ${d.saving?'disabled':''}><i></i></button></div></article>
        ${d.result?'<small role="status">'+esc(d.result)+'</small>':''}
        <small class="connection-explain">云中继配对后，直连时中继断开也能操控。</small>
        <h3>配对线路</h3><article>
        ${row('cloud','云中继',d.routes.relay==='ready'?'已连接':d.saved?'检查连接':'未配置')}
        ${row('private','私网',d.savedManual?'自定义地址':d.autoPath&&d.privateDirect?'自动直连':d.routes.tailscale==='ready'?'已连接':'未配置')}
        <div class="connection-row"><strong>局域网</strong><small>${d.routes.wifi==='ready'?'可直连':'未就绪'}</small></div>
        </article>
      </section>`};
    }
    const toggle=(name,hint,on,yes,no)=>`<div class="connection-row"><div><strong>${name}</strong><small>${hint}</small></div>
      <button class="switch" role="switch" aria-label="${name}" aria-checked="${on}" data-action="connection-action" data-value="${on?no:yes}"><i></i></button></div>`;
    const choices=d.rows.map(r=>`<option value="${esc(r.id)}" ${d.id===r.id?'selected':''}>${esc(r.name+' · '+r.ip+'/'+r.network.split('/')[1])}</option>`).join('');
    const ready=d.routes.tailscale==='ready',wifi=d.routes.wifi==='ready';
    const content=cloud?`<article>
      ${toggle('自建中继',d.hasDefault?'关闭后保存可使用已登记的中继':'启用后填写 HTTPS 中继地址',d.custom,'custom','default')}
      ${d.custom?`<label>中继地址${field('url','中继地址','https://relay.example.com')}</label>`:''}</article>
      <article class="connection-row"><span>电脑登记信息</span>
        <button class="control secondary" aria-label="复制电脑登记信息" data-action="connection-action" data-value="copy">${icon('copy')}复制</button>
        ${button('guide','部署说明'+icon('chevron'),'connection-more')}</article>`:
      `<article>${toggle('自定义私网地址',d.manual?'HTTP 明文传输，仅限可信私网':'开启后选择私网网卡和允许的网段',d.manual,'manual','auto')}
        ${d.manual?`<label><span>手动直连 ${button('advanced','高级选项'+icon('chevron'),'connection-more')}</span>
          <select class="remote-field" aria-label="私网网卡" data-connection="id"><option value="">选择网卡与 IPv4 地址</option>${choices}</select></label>`:
          ''}</article>`;
    return {title:cloud?'云中继':'私网',body:`<section class="connection-page" ${d.saving?'inert':''}>
      ${content}
      ${(cloud?d.saved:d.savedManual)?button('reset',cloud?'清除中继地址':'关闭私网直连'):''}
      <div class="connection-note" data-ok="${!!d.ok}"><output aria-live="polite">${esc(d.result)}</output><button class="control connection-close" aria-label="关闭提示" data-action="connection-action" data-value="dismiss">${icon('close')}</button></div>
    </section>`,foot:cloud||d.manual?button('test','测试连接')+button('save','保存','primary'):''};
  }
  document.addEventListener('input',e=>{
    const key=e.target.dataset.connection;
    if(!key)return;
    if(key==='id'&&draft.id!==e.target.value){
      draft.host=draft.cidr='';
      for(const input of document.querySelectorAll('[data-connection=host],[data-connection=cidr]'))input.value='';
    }
    draft[key]=e.target.value;draft.revision++;
    draft.result=key==='url'&&draft.url&&!/^https:\/\/[a-z0-9.-]+(:\d{1,5})?\/?$/i.test(draft.url.trim())?'请输入完整 HTTPS 来源，不含路径':'';
    const output=document.querySelector('.connection-page output');
    if(output){
      output.parentElement.dataset.ok='false';
      output.textContent=draft.result;
    }
  });
  async function act(v,api,copy,node){
    const d=draft,cloud=d.tab==='cloud';
    if(d.saving)return;
    const rev=++d.revision;
    d.result='';d.ok=false;
    if(v==='dismiss')return d.render();
    if(v==='auto-path'){
      d.saving=true;d.render();
      try{
        const s=await api('remote_connection','auto-path',{enabled:!d.autoPath});
        if(s.error||typeof s.auto_path!=='boolean')throw Error();
        d.autoPath=s.auto_path;
      }catch{d.result='保存失败，请重试'}finally{d.saving=false}
      if(d===draft)d.render();
      return;
    }
    if(v==='copy'){
      if(d.registration&&d.url===d.saved)return copy(node,d.registration);
      d.result='请先保存自建中继地址';
    }else if(['cloud','private'].includes(v))d.tab=v;
    else if(['custom','default'].includes(v))d.custom=v==='custom';
    else if(['manual','auto'].includes(v))d.manual=v==='manual';
    else if(['advanced','guide'].includes(v))d[v]=!d[v];
    else{
      const reset=v==='reset',test=v==='test',manual=!cloud&&!reset&&d.manual;
      const relay_url=!reset&&d.custom?d.url.trim():'';
      if(!cloud&&!manual&&!reset)return;
      if(cloud&&!d.hasDefault&&!d.custom&&(test||!d.saved))d.result='请先开启自建中继并填写地址';
      else if(cloud&&!reset&&d.custom&&!relay_url)d.result='请输入 HTTPS 来源';
      else if(manual&&!d.rows.some(r=>r.id===d.id))d.result='请选择私网网卡';
      else{
        d.saving=!test;
        d.result=test?'正在测试…':'正在保存…';d.render();
        try{
          const payload=cloud?{relay_url,profile:!reset&&!relay_url&&d.hasDefault?"default":"custom"}:manual?{id:d.id,host:d.host,port:d.port,cidr:d.cidr}:{};
          const s=await api('remote_connection',(test?'test-':'configure-')+(cloud?'relay':'private'),payload);
          if(rev!==d.revision)return;
          d.ok=!s.error;
          d.result=s.error?window.NXNotifications.failure(s,'连接设置失败'):'已保存';
          if(test&&d.ok){
            d.result=cloud?'中继连接正常':'私网配置正常';
          }
          if(!test&&!s.error){
            d.routes=s.routes||d.routes;
            if(cloud)Object.assign(d,{custom:!!s.relay_url&&!s.using_default,url:s.relay_url,saved:s.relay_url,registration:s.registration});
            else {
              d.manual=d.savedManual=manual;
              if(!manual)Object.assign(d,{id:'',port:8767,host:'',cidr:'',result:'已关闭私网直连'});
            }
            if(cloud&&s.using_default)d.result='已使用本机登记的默认中继';
            if(cloud&&!s.relay_url)d.result='已清除中继地址';
          }
        }catch{if(rev===d.revision)d.result='连接设置暂不可用'}
        finally{if(!test)d.saving=false}
      }
    }
    if(d===draft)d.render();
  }
  return {enter,view,act,back};
})();
