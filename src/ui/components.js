/* Shared controls for the single Relay panel. */
'use strict';
window.NXComponents = (() => {
  const esc = v => String(v ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
  const paths = {
    phone:'M6 2h6a1.5 1.5 0 0 1 1.5 1.5v11A1.5 1.5 0 0 1 12 16H6a1.5 1.5 0 0 1-1.5-1.5v-11A1.5 1.5 0 0 1 6 2ZM8.5 13.5h1',
    desktop:'M3.5 3.5h11a1 1 0 0 1 1 1v6.5a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1V4.5a1 1 0 0 1 1-1ZM9 12v3m-3 0h6',
    qr:'M2.5 2.5h4v4h-4zM11.5 2.5h4v4h-4zM2.5 11.5h4v4h-4zM9 9h3v3H9v3.5M15.5 9v3M12 15.5h3.5V14',
    shield:'M9 2l6 2.5V9c0 3.5-2.5 6-6 7-3.5-1-6-3.5-6-7V4.5Z',
    warning:'M9 2L1.5 15h15ZM9 7v3M9 12.5h.01',
    globe:'M16 9A7 7 0 1 1 2 9a7 7 0 0 1 14 0ZM2.5 9h13M9 2c2 2 3 4.3 3 7s-1 5-3 7c-2-2-3-4.3-3-7s1-5 3-7Z',
    network:'M9 6v4M4 12v-2h10v2M7.5 3h3v3h-3ZM2.5 12h3v3h-3Zm10 0h3v3h-3Z',
    wifi:'M2.5 6a10 10 0 0 1 13 0M5 9a6 6 0 0 1 8 0M7.5 12a2.3 2.3 0 0 1 3 0M9 15h.01',
    pause:'M6 4v10M12 4v10', play:'M6 3.75 14 9 6 14.25Z',
    trash:'M3 5h12M6 5V3h6v2M5 5l.8 10h6.4L13 5M8 8v4M10 8v4',
    close:'M4 4l10 10M14 4L4 14', arrow:'M4 9h10M10 4l5 5-5 5', back:'M14 9H4M8 4L3 9l5 5',
    more:'M4 9h.01M9 9h.01M14 9h.01',
    plus:'M9 3v12M3 9h12', minus:'M4 9h10', chart:'M3 15V9M9 15V3M15 15V6', check:'M3 9l4 4 8-8', download:'M9 2v9M5 7l4 4 4-4M3 12v3h12v-3',
    sort:'M6 14V4m-3 3 3-3 3 3m3-3v10m-3-3 3 3 3-3',
    copy:'M6 6h9v9H6zM3 12V3h9',
    refresh:'M3.5 7a5.85 5.85 0 0 1 9.64-2.14L15 6.72M15 3v3.72h-3.72M14.5 11a5.85 5.85 0 0 1-9.64 2.14L3 11.28M3 15v-3.72h3.72',
    exportTray:'M9 11V2.5M5.5 6 9 2.5 12.5 6M2.5 10.5v3.75c0 .69.56 1.25 1.25 1.25h10.5c.69 0 1.25-.56 1.25-1.25V10.5',
    exchange:'M3 6h8M8 3l3 3-3 3M15 12H7M10 9l-3 3 3 3',
    chevron:'M7 4l5 5-5 5', baton:'M6 11l5-6a2 2 0 0 1 3 3l-5 6a2 2 0 0 1-3-3Z',
    archive:'M3 6h12v9H3zM2 3h14v3H2zM7 9h4', folder:'M2.5 6a2 2 0 0 1 2-2h3.2l1.6 2h6.2a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2h-11a2 2 0 0 1-2-2V6Z', user:'M12 5a3 3 0 1 1-6 0 3 3 0 0 1 6 0M3 16v-2a6 6 0 0 1 12 0v2',
    edit:'M11 3l4 4M3 15l4-1L15 6 12 3 3 12v3', info:'M9 8v5M9 5h.01M16 9A7 7 0 1 1 2 9a7 7 0 0 1 14 0',
    expand:'M3 7V3h4M11 3h4v4M15 11v4h-4M7 15H3v-4', stack:'M9 2l7 4-7 4-7-4 7-4M2 9l7 4 7-4M2 12l7 4 7-4',
    external:'M10 3h5v5M15 3L8 10M7 4H3v11h11v-4', clock:'M9 5v4l3 2M16 9A7 7 0 1 1 2 9a7 7 0 0 1 14 0',
    keyboard:'M2 5h14v9H2zM4 8h1M7 8h1M10 8h1M13 8h1M4 11h7M13 11h1',
    sliders:'M3 4h4m0-2v4m0-2h8M3 9h8m0-2v4m0-2h4M3 14h4m0-2v4m0-2h8',
    settings:'M8.31 2.03L9.69 2.03L10.60 3.74L11.59 4.15L13.44 3.59L14.41 4.56L13.85 6.41L14.26 7.40L15.97 8.31L15.97 9.69L14.26 10.60L13.85 11.59L14.41 13.44L13.44 14.41L11.59 13.85L10.60 14.26L9.69 15.97L8.31 15.97L7.40 14.26L6.41 13.85L4.56 14.41L3.59 13.44L4.15 11.59L3.74 10.60L2.03 9.69L2.03 8.31L3.74 7.40L4.15 6.41L3.59 4.56L4.56 3.59L6.41 4.15L7.40 3.74ZM11.25 9A2.25 2.25 0 1 1 6.75 9A2.25 2.25 0 0 1 11.25 9Z'
  };
  /* GitHub mark: Primer Octicons, Copyright (c) GitHub, Inc. MIT License.
     Permission is hereby granted, free of charge, to any person obtaining a copy
     of this software and associated documentation files (the "Software"), to deal
     in the Software without restriction, including without limitation the rights
     to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
     copies of the Software, and to permit persons to whom the Software is
     furnished to do so, subject to the following conditions:
     The above copyright notice and this permission notice shall be included in
     all copies or substantial portions of the Software.
     THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
     IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
     FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
     AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
     LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
     OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
     THE SOFTWARE. https://github.com/primer/octicons/blob/main/LICENSE */
  const githubMark='M6.766 11.328c-2.063-.25-3.516-1.734-3.516-3.656 0-.781.281-1.625.75-2.188-.203-.515-.172-1.609.063-2.062.625-.078 1.468.25 1.968.703.594-.187 1.219-.281 1.985-.281.765 0 1.39.094 1.953.265.484-.437 1.344-.765 1.969-.687.218.422.25 1.515.046 2.047.5.593.766 1.39.766 2.203 0 1.922-1.453 3.375-3.547 3.64.531.344.89 1.094.89 1.954v1.625c0 .468.391.734.86.547C13.781 14.359 16 11.53 16 8.03 16 3.61 12.406 0 7.984 0 3.563 0 0 3.61 0 8.031a7.88 7.88 0 0 0 5.172 7.422c.422.156.828-.125.828-.547v-1.25c-.219.094-.5.156-.75.156-1.031 0-1.64-.562-2.078-1.609-.172-.422-.36-.672-.719-.719-.187-.015-.25-.093-.25-.187 0-.188.313-.328.625-.328.453 0 .844.281 1.25.86.313.452.64.655 1.031.655s.641-.14 1-.5c.266-.265.47-.5.657-.656';
  /*! Lucide refresh-cw and loader-circle
ISC License

Copyright (c) 2026 Lucide Icons and Contributors

Permission to use, copy, modify, and/or distribute this software for any
purpose with or without fee is hereby granted, provided that the above
copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
  */
  const refreshIcon = '<path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/><path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16"/><path d="M8 16H3v5"/>';
  const loaderIcon = '<path d="M21 12a9 9 0 1 1-6.219-8.56"/>';
  const statusDot = '<circle cx="9" cy="9" r="5"/>';
  const statusDotHalo = '<circle class="icon-halo" cx="9" cy="9" r="8"/>';
  const statusPlay = 'M5.5 6.45A1.55 1.55 0 0 1 7.72 5.06L13.06 7.6A1.55 1.55 0 0 1 13.06 10.4L7.72 12.94A1.55 1.55 0 0 1 5.5 11.55Z';
  const statusIcons = {
    statusDot: ['icon--status-ok', statusDotHalo+statusDot],
    statusDotMuted: ['icon--status-muted', statusDot],
    statusTriangle: ['icon--status-danger',
      `<path class="icon-halo" d="${statusPlay}" transform="translate(9 9) scale(1.5) translate(-9 -9)"/><path d="${statusPlay}"/>`]
  };
  const icon = (n, c='') => Object.hasOwn(statusIcons,n)
    ? `<svg class="icon icon--status ${statusIcons[n][0]} ${c}" viewBox="0 0 18 18" aria-hidden="true">${statusIcons[n][1]}</svg>`
    : n==='refresh'||c==='spinner'
    ? `<svg class="icon ${c}" viewBox="0 0 24 24" aria-hidden="true" style="stroke-width:2">${c==='spinner'?loaderIcon:refreshIcon}</svg>`
    : n==='github'
    ? `<svg class="icon ${c}" viewBox="0 0 16 16" aria-hidden="true" style="fill:currentColor;stroke:none"><path d="${githubMark}"></path></svg>`
    : `<svg class="icon ${c}" viewBox="0 0 18 18" aria-hidden="true"><path d="${paths[n] || paths.info}"></path></svg>`;
  function actionButton({content='',action='',label='',title='',size='regular',tone='neutral',confirmation=false,iconOnly=false,className='',attrs=''}) {
    const classes=['control',size==='regular'?'':`control--${size}`,tone==='primary'?'primary':tone==='danger'?'control--danger':'',confirmation?'control--confirmation':'',iconOnly?'control--icon':'',className].filter(Boolean).join(' ');
    return `<button type="button" class="${classes}" data-action="${esc(action)}"${label?` aria-label="${esc(label)}"`:''}${title?` title="${esc(title)}"`:''} ${attrs}>${content}</button>`;
  }
  const listPageSize=window.NX_CONFIG.list_page_size;
  function settingsGroup(label,content) {
    return `<section class="settings-section"><h3 class="section-heading">${esc(label)}</h3><div class="settings-list">${content}</div></section>`;
  }
  function link(label,action,{className='',disabled=false,note='',symbol='chevron'}={}) {
    const trail=disabled?`<span class="disclosure-meta">${esc(note||'暂不可用')}</span>`:icon(symbol);
    return `<button type="button" class="link-row surface-card${className?' '+className:''}" data-action="${esc(action)}"${disabled?' disabled aria-disabled="true"':''}><span>${esc(label)}</span>${trail}</button>`;
  }
  function pagination({page,totalPages,key='',label='列表',action='collection-page'}) {
    if(totalPages<=1)return '';
    const attrs=`data-key="${esc(key)}"`;
    return `<div class="resume-inline-pager" tabindex="-1" aria-label="${esc(label)}分页" style="--resume-page-width:${String(totalPages).length*2+3}ch">${actionButton({content:icon('chevron'),action,size:'small',iconOnly:true,className:'resume-inline-page',label:'上一页',attrs:`${attrs} data-value="prev" ${page===1?'disabled':''}`})}<span class="resume-inline-page-count" role="status" aria-live="polite" aria-atomic="true">${page} / ${totalPages}</span>${actionButton({content:icon('chevron'),action,size:'small',iconOnly:true,className:'resume-inline-page',label:'下一页',attrs:`${attrs} data-value="next" ${page===totalPages?'disabled':''}`})}</div>`;
  }
  function pagedList(c,key,items,render,{label='列表',empty='暂无条目'}={}) {
    c.ui.collectionPages??={};
    const totalPages=Math.max(1,Math.ceil(items.length/listPageSize));
    const page=Math.max(1,Math.min(totalPages,Number(c.ui.collectionPages[key])||1));
    c.ui.collectionPages[key]=page;
    const rows=items.slice((page-1)*listPageSize,page*listPageSize).map(render).join('');
    const pager=pagination({page,totalPages,key,label});
    return `<div class="disclosure-list${pager?' has-pagination':''}" data-collection="${esc(key)}" data-item-count="${items.length}"><div class="disclosure-list-pages" data-motion-pages="collection:${esc(key)}" data-page="${page}" data-page-count="${totalPages}"><div class="resume-page-content">${rows||`<div class="inline-empty" role="status">${esc(empty)}</div>`}</div></div>${pager?`<div class="resume-inline-tools">${pager}</div>`:''}</div>`;
  }
  const tool=(i,action,label,attrs='',iconClass='',className='')=>actionButton({
    content:icon(i,iconClass), action,label,attrs,iconOnly:true,
    size:['refresh-one','usage-refresh'].includes(action)?'small':'regular',
    className:className?'tool '+className:'tool'
  });

  function selectionButton({label,checked,action,email,disabled=false}) {
    const mixed=checked==='mixed';
    return actionButton({content:icon(mixed?'minus':'check'),action,label,iconOnly:true,className:'control--check account-select',
      attrs:`role="checkbox" aria-checked="${mixed?"mixed":!!checked}" data-email="${esc(email)}" ${disabled?'disabled':''}`});
  }
  function switchButton({label,checked,key}) {
    return `<button type="button" class="switch" role="switch" aria-label="${esc(label)}" aria-checked="${!!checked}" data-action="toggle" data-key="${esc(key)}"><i aria-hidden="true"></i></button>`;
  }

  const system = [
    {key:'autostart', label:'开机自启'},
  ];
  const automation = [
    {key:'auto_relay', label:'自动接力'},
    {key:'task_continuation', label:'切号后自动接续任务'},
  ];
  const notifications = [
    {key:'notify_credential', label:'凭据失效提醒'},
    {key:'notify_low', label:'低额度提醒'},
    {key:'notify_reset_expiry', label:'重置次数到期提醒'},
  ];
  function segmented({label, action, options, value, key, className='', attrs='', disabled=''}) {
    const buttons=options.map(option=>{
      const [id,text,dot]=option;
      const dotMarkup=dot?`<i class="segment-dot" data-state="${esc(dot)}" aria-hidden="true"></i>`:'';
      return actionButton({content:dotMarkup+esc(text),action,className:String(value)===String(id)?'active':'',
        attrs:`data-value="${esc(id)}" ${key?`data-key="${esc(key)}"`:''} aria-pressed="${String(value)===String(id)}" ${disabled}`});
    }).join('');
    const index=Math.max(0,options.findIndex(option=>String(option[0])===String(value)));
    return `<div class="segmented ${className}" data-segment="${esc(key?'pref:'+key:action)}" role="group" aria-label="${esc(label)}" ${attrs} style="--segment-index:${index};--segment-count:${options.length}">${buttons}</div>`;
  }
  function settingRow(item, settings, standalone=false) {
    const {key, label, options, scope} = item;
    const surface = standalone?' surface-card':'';
    const copy = `<span>${esc(label)}${scope?`<span class="toggle-note">${esc(scope)}</span>`:''}</span>`;
    if (options) {
      const className = `setting-choice${surface}${key==='appearance'?' appearance-choice':''}`;
      return `<div class="${className}">${copy}${segmented({label, action:'pref', key, options, value:settings[key]??options[0][0], className:'compact'})}</div>`;
    }
    return `<div class="toggle-line${surface}">${copy}${switchButton({label,checked:settings[key],key})}</div>`;
  }
  const systemSettings = settings => system.map(item=>settingRow(item,settings,true)).join('');
  const autoRelaySetting = settings => settingRow(automation[0],settings);
  const taskContinuationSetting = settings => settingRow(automation[1],settings);
  function notificationSettings(settings) {
    return notifications.map(item=>settingRow(item,settings)).join('');
  }
  const planLabel = value => ({plus:'Plus',prolite:'Pro',pro:'Pro',free:'Free',go:'Go',team:'Team',business:'Business',enterprise:'Enterprise',edu:'Edu'}[String(value).trim().toLowerCase()] || (typeof value==='string'&&value!=='unknown'?'其他':'待查询'));
  const accountName = account => account?.alias || account?.email?.split('@')[0] || '未选择账号';
  // One glyph and one avatar recipe across all product surfaces.
  const brandMark = (className='') => `<span class="mark ${className}" role="img" aria-label="n×">${window.NX_BRAND_MARK||''}</span>`;
  const avatar = (account,className='') => `<span class="avatar ${className}" aria-hidden="true">${esc(Array.from(accountName(account))[0]||'·')}</span>`;
  function accountIdentity(account,extra='') {
    const label=accountName(account);
    return `<div class="identity">${avatar(account)}<div class="identity-copy"><span class="identity-title"><strong title="${esc(label)}">${esc(label)}</strong><span class="badge">${account?.archived?'已归档':esc(planLabel(account?.plan))}</span></span><small title="${esc(extra||account?.email||'')}">${esc(extra||account?.email||'')}</small></div></div>`;
  }
  // A missing balance is not zero. Keep legacy snapshots readable and never format objects/NaN.
  function creditValue(account) {
    if (!readableQuota(account)) return '暂不可用';
    const info=account.credit_info;
    if(info?.status==='unlimited')return '不限额';
    if(info?.status==='invalid')return '数据异常';
    const balance=info?.balance ?? account.credits;
    if(balance===null||balance===undefined||balance==='')return '未提供';
    if(!['string','number'].includes(typeof balance)||!/^\d+(?:\.\d+)?$/.test(String(balance).trim())||!Number.isFinite(Number(balance)))return '数据异常';
    return String(balance).trim();
  }
  // Every choice list uses the same hierarchy: name first; membership and quotas second.
  function accountChoice(account, currentEmail, {showCurrent=true}={}) {
    const label=accountName(account);
    return `${avatar(account)}<span class="account-choice-copy"><span class="account-title"><strong title="${esc(label)}">${esc(label)}</strong>${showCurrent&&account.email===currentEmail?'<span class="current-chip">当前</span>':''}</span><span class="account-secondary"><span class="account-plan">${esc(planLabel(account.plan))}</span><span class="choice-quotas">${quotaSummary(account)}</span></span></span>`;
  }
  const readableQuota = account => !['reauth_required',401,403].includes(account?.error_code) && (
    account?.ok === true || account?.quota_legacy === true ||
    ['network','timeout','cancelled','schema','response_too_large',429,408,'-32603',-32603,'query_policy_unavailable'].includes(account?.error_code) ||
    (Number.isInteger(account?.error_code) && account.error_code>=500 && account.error_code<=599));
  const displayWindows = account => readableQuota(account) && Array.isArray(account?.windows) &&
    account.windows.every(w => w && Number.isFinite(w.used) && w.used>=0 && w.used<=100 &&
      Number.isFinite(w.resets_at) && w.resets_at>0 && w.resets_at<253402300800) ? account.windows : [];
  function progressTrack(value, {className='',label=''}={}) {
    const percentage=Number.isFinite(value)?Math.min(100,Math.max(0,value)):null;
    const attributes=label?`role="progressbar" aria-label="${esc(label)}"${percentage===null?'':` aria-valuenow="${percentage}"`}`:'aria-hidden="true"';
    return `<div class="track${className?` ${esc(className)}`:''}" ${attributes}><span style="width:${percentage??(label?32:0)}%"></span></div>`;
  }
  const remaining = window => Math.round((100-window.used)*10)/10;
  const historicalWindow = w => w.resets_at<=Date.now()/1000;
  const quotaStatus = account => {
    if(account?.error_code===403)return '查询已暂停';
    const expired=displayWindows(account).some(historicalWindow);
    const stamp=account?.fetched_at;
    const last=(account?.quota_retained||expired)&&Number.isFinite(stamp)&&stamp>0
      ?`上次更新 ${new Date(stamp*1000).toLocaleTimeString('zh-CN',{hour:'2-digit',minute:'2-digit',hourCycle:'h23'})}`:'';
    return [account?.quota_legacy?'缓存额度':'',last].filter(Boolean).join(' · ');
  };
  const quotaPlaceholder = account => {
    if(account?.error_code===403)return '查询已暂停';
    if(['reauth_required','missing_snapshot',401].includes(account?.error_code))return '需要重新登录';
    return account?.quota_failures>0?'等待更新':'—';
  };
  const quotaSummary = account => {
    const windows=displayWindows(account);
    return windows.length ? windows.slice(0,2).map(w=>`<span class="${historicalWindow(w)?'muted':remaining(w)<=10?'danger':''}"><em>${esc(w.label)}</em><strong class="mono">${remaining(w)}%</strong></span>`).join('')
      : `<span class="unavailable">${esc(quotaPlaceholder(account))}</span>`;
  };
  function quotaColumns(account) {
    const windows=displayWindows(account);
    const cells=windows.map(w=>{
      return `<span class="roster-quota ${historicalWindow(w)?'muted':remaining(w)<=10?'danger':''}"><em>${esc(w.label)}</em><strong class="mono">${remaining(w)}%</strong></span>`;
    }).join('');
    const status=quotaStatus(account);
    return `<span class="roster-quotas" style="--quota-count:${Math.max(1,windows.length)}" aria-label="${esc(status||(windows.length?'剩余额度':quotaPlaceholder(account)))}" ${status?`title="${esc(status)}"`:''}>${cells||`<span class="unavailable">${esc(quotaPlaceholder(account))}</span>`}</span>`;
  }
  return {esc, icon, tool, link, settingsGroup, actionButton, pagination, pagedList, listPageSize, selectionButton, switchButton, segmented, systemSettings, autoRelaySetting, taskContinuationSetting,
          notificationSettings, progressTrack, quotaSummary, quotaColumns, remaining, displayWindows, historicalWindow, quotaStatus, quotaPlaceholder, readableQuota, planLabel, accountName, accountChoice, creditValue, brandMark, avatar, accountIdentity};
})();
