'use strict';
window.NXRemote = (() => {
  const {esc, icon, tool, actionButton, segmented} = window.NXComponents;
  const desktopLabels = {
    connecting:['正在读取设备',''],
    switching:['正在切换账号',''],
    package:['远程组件缺失','重新安装 ChatGPTnx。']
  };
  const routeLabels = {
    relay_empty:['配置中继地址','使用自己的 HTTPS 服务连接手机和电脑。'],
    relay_idle:['正在连接中继',''],
    relay_connecting:['正在连接中继',''],
    relay_offline:['电脑与中继已断开','请检查网络和服务状态。'],
    relay_denied:['中继未接受此电脑','请核对服务器登记信息。'],
    relay_certificate:['无法验证中继证书','请检查中继地址与证书。'],
    relay_identity:['请重新保存中继地址','本地登记凭据不可用。'],
    tailscale_disabled:['Tailscale 未启用','手机和电脑需加入同一私网。'],
    tailscale_missing:['电脑未安装 Tailscale',''],
    tailscale_offline:['Tailscale 私网未就绪','确认两端已加入同一私网，且 10000 端口空闲。'],
    route_busy:['远程端口被占用','请关闭 10000 端口的其他服务或公网访问。'],
    network:['正在连接 Tailscale',''],
    wifi_unavailable:['局域网未就绪','手机与电脑需在同一局域网。'],
    wifi_busy:['端口 8767 已被占用','请关闭占用该端口的程序再重试。'],
    wifi_error:['无法连接局域网','请检查网络和防火墙后重试。']
  };
  const laneNames = {relay:'云中继', tailscale:'Tailscale', wifi:'Wi-Fi'};
  let state = {enabled:false, reason:'starting', devices:[], pair:null};
  let expiredPair = null, pendingImage = null;
  let editing = null, removing = null, running = null, polling = false, generation = 0;
  let error = '', mode = 'tailscale', waitingForRoute = false;
  let freshDevice = '', freshTimer = 0;
  let configuring=false, viewingDevices=false;
  const methods = Object.entries(laneNames);
  const routeActions = {tailscale_disabled:['启用','enable-tailscale']};

  function command(label, action, attrs='', options={}) {
    return actionButton({content:label, action:'remote-'+action, attrs, size:'small', ...options});
  }
  function desktopStatus() {
    return state.desktop || (state.reason==='ready'?'connected':'connecting');
  }
  function canPair() {
    return state.pairingReady && state.routes?.[mode]==='ready';
  }
  function currentPair() {
    if (state.enabled && mode==='relay' && state.routes?.relay==='relay_idle' && expiredPair?.mode===mode)
      return expiredPair;
    if (!canPair()) return null;
    if (state.pair?.mode===mode) return state.pair;
    // Keep the expired code on screen until it is refreshed: the overlay is
    // the affordance, so the card must not disappear on its own.
    return expiredPair?.mode===mode ? expiredPair : null;
  }
  function enter(ctx) {
    state = {...state, desktop:'connecting', routes:{relay:'network',tailscale:'network',wifi:'network'},pair:null};
    mode = state.preferred_mode || mode;
    viewingDevices=configuring=false;
    waitingForRoute = true;
    return perform(ctx,'enter');
  }
  function remainingSeconds() {
    const pair = currentPair() || state.pair;
    if (!pair?.expiresAt) return 0;
    return Math.max(0, Math.ceil(pair.expiresAt - Date.now()/1000));
  }
  function secondsText(remaining) {
    const min=String(Math.floor(remaining/60)).padStart(2,'0');
    const sec=String(remaining%60).padStart(2,'0');
    return min+':'+sec;
  }
  // The site is shareable; query strings, credentials and the pairing ticket
  // in the fragment are not.
  function siteAddress(value) {
    if (!value) return '';
    try {
      const url = new URL(value);
      if (url.protocol !== 'http:' && url.protocol !== 'https:') return '';
      if (url.username || url.password) return '';
      url.search = '';
      url.hash = '';
      return url.href;
    } catch { return ''; }
  }
  // One dot state per route: green ready, amber checking, gray not ready.
  function routeDot(id) {
    const reason = state.routes?.[id];
    if (!state.enabled) return 'off';
    if (desktopStatus()==='connecting') return 'checking';
    if (reason==='ready') return 'ready';
    if (reason==='network'||reason==='relay_connecting'||reason==='relay_idle') return 'checking';
    return 'off';
  }
  function routeChoices(locked) {
    const options = methods.map(([id,label])=>[id,label,routeDot(id)]);
    const disabled = state.enabled ? locked : 'disabled';
    return segmented({label:'选择连接方式', action:'remote-mode', options,
      value: mode || 'tailscale', className:'remote-routes', attrs:`data-disabled="${!state.enabled}"`, disabled});
  }
  // Metadata is optional: a device without it keeps its single-line row.
  function deviceMeta(device) {
    const parts = [];
    if (device.retry) parts.push('<span class="remote-retry">保存失败，请再次移除</span>');
    if (device.lastActive) parts.push('最近活跃 ' + esc(device.lastActive));
    else if (device.lastSeen) parts.push('最近活跃 ' + esc(device.lastSeen));
    if (device.mode && laneNames[device.mode]) parts.push(esc(laneNames[device.mode]));
    return parts.length ? `<small>${parts.join(' · ')}</small>` : '';
  }
  function deviceRow(device, usable) {
    const id = esc(device.id), attr = 'data-device="'+id+'"';
    const stateName = editing === device.id ? 'rename' : removing === device.id ? 'remove' : 'idle';
    const buttons = editing === device.id
      ? tool('check','remote-save','保存设备名称',attr,'save-check')+tool('close','remote-cancel','取消')
      : removing === device.id
        ? command('取消','cancel')+command('移除','confirm',attr,{tone:'danger'})
        : tool('edit','remote-rename','重命名 '+device.name,attr+(usable?'':' disabled'))
          +tool('trash','remote-revoke','移除 '+device.name,attr+(usable?'':' disabled'));
    const copy = editing === device.id
      ? '<input class="field" id="remote-name" maxlength="100" aria-label="设备名称" value="'+esc(device.name)+'">'
      : '<span class="remote-identity"><strong title="'+esc(device.name)+'">'+esc(device.name)+'</strong>'
        +deviceMeta(device)+'</span>';
    const fresh = freshDevice && freshDevice === device.id ? ' data-new="true"' : '';
    return '<li class="remote-device" data-key="'+id+'"'+fresh+'><div class="remote-device-copy"><span class="remote-device-icon">'
      +icon('phone')+'</span>'+copy+'</div><div class="remote-device-actions" data-motion-identity="remote-actions:'
      +id+':'+stateName+'">'+buttons+'</div></li>';
  }
  function access() {
    const g = state.sharing;
    if (!g) return '';
    const summary = esc(g.name)+' 正在'+(g.control?'操控':'查看')+' '+esc(g.window);
    return `<section class="remote-sharing-bar" data-sharing="true">
      <i class="remote-sharing-pulse"></i><span class="remote-sharing-text" title="${summary}">${summary}</span>
      <button type="button" class="remote-sharing-stop" data-action="remote-stop">停止</button></section>`;
  }

  function view() {
    const {enabled, devices} = state;
    const locked = running || desktopStatus()==='switching' ? 'disabled' : '';
    const count = devices.length ? devices.length+' 台' : '暂无';
    const headActions = `<button type="button" class="remote-power" data-action="remote-toggle"
      data-enabled="${enabled}" aria-pressed="${enabled}" aria-label="${enabled?'暂停':'恢复'}远程连接"
      title="点击${enabled?'暂停':'恢复'}远程服务" ${locked}>
      <i class="remote-power-dot" aria-hidden="true"></i>${enabled?'已开启':'已暂停'}</button>`;
    const alert = error ? '<p class="remote-error" role="alert">'+esc(error)+'</p>' : '';
    const base = {headActions, cls:'remote-body'};
    if (viewingDevices) {
      const rows = devices.map(device=>deviceRow(device,state.deviceManagementReady&&!locked)).join('');
      return {...base, title:'已配对设备', backAction:'remote-devices-close',
        body:access()+alert+`<div class="remote-devices-view">
          <div class="remote-devices-head"><strong>已配对设备</strong><span>${count}</span></div>
          <ul class="remote-device-list">${rows||'<li class="remote-device remote-empty">暂无设备</li>'}</ul>
          ${command(icon('qr')+'返回扫码配对','devices-close','',{tone:'primary',className:'remote-back'})}
        </div>`};
    }
    const dock = `<button type="button" class="remote-dock" data-action="remote-devices-open" data-new="${!!freshDevice}">
      <span class="remote-dock-icon">${icon('phone')}</span><span class="remote-dock-label">已配对设备</span>
      <span class="remote-dock-meta">${count}</span>${icon('chevron','remote-dock-chevron')}</button>`;
    return {...base, title:'远程连接', body:access()+routeChoices(locked)+pairingPanel(locked,alert)+dock};
  }

  function panel(symbol,title,content,actions='') {
    return `<div class="remote-stage"><div class="remote-glass-panel">
      <span class="remote-state-icon" data-tone="${symbol==='warning'?'warn':''}">${icon(symbol)}</span>
      <h3>${esc(title)}</h3>${content}
      ${actions?'<div class="remote-actions-row">'+actions+'</div>':''}
    </div></div>`;
  }

  function pairingPanel(locked,alert) {
    const primary = {tone:'primary'};
    const desktop = desktopStatus();
    if (['connecting','switching','package'].includes(desktop)) {
      const [title,hint] = desktopLabels[desktop];
      return panel('desktop',title,esc(hint)+alert);
    }
    if (!state.enabled) return panel('pause','远程连接已暂停','<p>恢复后，手机可重新连接这台电脑。</p>'+alert,
      command('恢复远程连接','toggle',locked,primary));
    const pending = state.pending?.[0];
    if (pending) {
      const attr = 'data-device="'+esc(pending.id)+'" '+locked;
      const pin = String(pending.id).replace(/^(\d{3})(\d{3})$/,'$1 $2');
      return panel('shield',state.alert?'多次请求，请核对确认码':'核对手机确认码',
        `<strong class="remote-pin-code">${esc(pin)}</strong>
        <span class="remote-pin-source"><i class="segment-dot" data-state="ready"></i>${esc(laneNames[mode])} · ${esc(pending.ua)}</span>
        <p>允许后，手机可查看并操控电脑上的窗口和整个屏幕。</p>`+alert,
        command('拒绝','deny',attr)+command('允许连接','allow',attr,primary));
    }
    const relay = mode==='relay';
    if (relay && (configuring || !state.relay_url)) {
      return panel('globe','配置中继地址',
        `<p>请使用可信的 HTTPS 服务。<br>更改地址后需重新登记电脑。</p>
        <input id="relay-url" class="remote-field" type="url" maxlength="265" aria-label="中继地址"
          placeholder="https://relay.example.com" value="${esc(state.relay_url||'')}">`+alert,
        (state.relay_url?command('取消','cancel-config',locked):'')+command('保存地址','configure-relay',locked,primary));
    }
    const pair = currentPair();
    const reason = state.routes?.[mode];
    if (pair || state.issuing || (relay && reason==='relay_connecting') || (locked && reason==='ready'))
      return scan(pair,locked,alert);
    const [title,hint] = reason==='ready' ? [canPair()?'生成配对码':'配对服务暂不可用','']
      : routeLabels[reason] || (relay?routeLabels.relay_offline:['正在检查线路','']);
    let actions;
    if (relay) {
      actions = (state.registration?command('复制登记信息','registration',locked):'')
        +command('重新连接','pair',locked,primary);
    } else if (canPair()) actions = command('生成二维码','pair',locked,primary);
    else actions = (routeActions[reason]?command(...routeActions[reason],locked):'')+command('重新检测','check',locked,primary);
    return panel('warning',title,'<p>'+esc(hint)+'</p>'+alert+(relay?command('修改地址','config',locked):''),actions);
  }

  function scan(pair,locked,alert) {
    const qr = pair?.qr || pendingImage;
    const left = remainingSeconds();
    const expired = !!pair && (pair.paired || left<=0);
    const failed = !!pair && !qr;
    const warn = !!pair && !expired && left<=30;
    const address = siteAddress(pair?.url);
    const hint = {relay:'自托管加密中继',wifi:'HTTP 明文 · 仅限可信局域网',tailscale:'需加入同一 Tailscale 私网'}[mode];
    let overlay = '';
    if (!pair) overlay = `<div class="remote-qr-overlay remote-issuing" role="status">${mode==='relay'?'正在连接中继…':'正在生成二维码…'}</div>`;
    else if (expired || failed) overlay = `<div class="remote-qr-overlay" role="status">
      <strong>${expired?(pair.paired?'已配对':'配对码已过期'):'二维码生成失败'}</strong>
      ${failed?'<small>请刷新后重新扫码</small>':''}
      <button type="button" class="remote-qr-overlay-btn" data-action="remote-pair" ${locked}>
        ${icon('refresh')}${failed?'重新生成':'刷新二维码'}</button></div>`;
    return `<div class="remote-stage"><div class="remote-qr-wrap">
      <div class="remote-qr-card" data-expired="${expired}" data-issuing="${!pair}">
        <div class="remote-qr-slot">${qr?`<img class="remote-qr-image" alt="配对二维码" src="${esc(qr)}">`:''}</div>
        ${overlay}
      </div>
      <div class="remote-qr-meta">
        <span class="remote-qr-hint" data-tone="${mode==='wifi'?'warn':''}">${hint}</span>
        <span class="remote-qr-timer" data-warn="${warn}">
          <span data-remote-seconds aria-label="配对码有效时间"${!pair||failed?' hidden':''}>${secondsText(left)}</span>
          <button type="button" class="remote-refresh-btn" data-action="remote-pair" aria-label="刷新二维码" ${pair?locked:'disabled'}>${icon('refresh')}</button>
        </span>
      </div></div>${alert}</div>
      <div class="remote-bar">
        <button type="button" class="remote-address" data-action="remote-copy" data-key="${expired?'expired':address||'empty'}"
          aria-label="${address?'复制网址 '+esc(address):'复制网址'}"${address?` title="${esc(address)}"`:''} ${address&&!overlay?locked:'disabled'}${address?'':' data-empty'}>
          <span class="remote-address-text">${esc(address)}</span>
          <span class="remote-address-copy" aria-hidden="true">${icon('copy')}</span>
        </button>
        ${mode==='relay'?`<button type="button" class="remote-gear-btn" data-action="remote-config" title="中继设置" aria-label="中继设置" ${locked}>${icon('settings')}</button>`:''}
      </div>`;
  }

  function newlyPaired(previous, next) {
    if (!previous.pair || next.pair) return null;
    const known = new Set(previous.devices.map(device=>device.id));
    return next.devices.find(device=>!known.has(device.id)) || null;
  }

  function setState(next, ctx) {
    const fresh = newlyPaired(state, next);
    const previousPair = state.pair;
    // A relay ticket is published asynchronously after the slot is bound.
    // Obscure the invalid image in place until the new data URL arrives.
    pendingImage = mode==='relay' && next.enabled && next.issuing && !next.pair
      ? previousPair?.qr || pendingImage : null;
    if (next.pair || !next.enabled) expiredPair = null;
    else if (state.pair?.expiresAt && state.pair.expiresAt<=Date.now()/1000) expiredPair = state.pair;
    state = next;
    if (!next.deviceManagementReady || !next.devices.some(d=>d.id===editing||d.id===removing)) {
      editing=removing=null;
    }
    if (!fresh) return;
    expiredPair = {...previousPair,expiresAt:0,paired:true};
    freshDevice = fresh.id;
    editing = removing = null;
    if (ctx) ctx.notify('已配对：' + fresh.name, {tone:'success'});
    clearTimeout(freshTimer);
    freshTimer = setTimeout(()=>{
      freshDevice = '';
      if (ctx?.active()) ctx.render();
    }, 2000);
  }

  let pollTimer;
  function checkIssuance(ctx) {
    clearTimeout(pollTimer);
    if (ctx.active() && mode==='relay' && state.issuing && !state.pair && !error)
      pollTimer=setTimeout(()=>tick(ctx, document.getElementById('sheet')),150);
  }

  async function tick(ctx, root) {
    const counter = root?.querySelector('[data-remote-seconds]');
    if (counter) {
      const pair = currentPair();
      const left = remainingSeconds();
      counter.textContent = secondsText(left);
      const card = root.querySelector('.remote-qr-card');
      const expired = Boolean(pair) && left<=0;
      const warn = Boolean(pair) && !expired && left<=30;
      if (card && card.dataset.expired!==String(expired)) ctx.render();
      const timer = root.querySelector('.remote-qr-timer');
      if (timer) timer.dataset.warn = String(warn);
    }
    if (running || polling || configuring || document.activeElement?.id==='relay-url') return;
    const epoch = generation;
    polling = true;
    try {
      const result = await ctx.api('remote_connection','status');
      if (epoch !== generation || !ctx.active()) return;
      const recovered = error==='无法读取远程连接状态';
      if (recovered) error='';
      // A background tunnel can recover after losing its pairing ticket.
      // Only issue once on that transition, never while a bind is in flight.
      if (mode==='relay' && ['relay_offline','relay_connecting','relay_idle'].includes(state.routes?.relay)
          && result.routes?.relay==='ready' && !result.issuing && !result.pair && !error)
        waitingForRoute=true;
      if (recovered || JSON.stringify(state)!==JSON.stringify(result)) {setState(result, ctx);ctx.render();}
      if (waitingForRoute && canPair() && !state.issuing && !currentPair()) {
        await perform(ctx,'pair',{mode});
      }
    } catch {
      if (epoch===generation && ctx.active() && !error) {error='无法读取远程连接状态';ctx.render();}
    } finally {polling=false;checkIssuance(ctx);}
  }

  function leave(api) {
    viewingDevices=configuring=false;
    clearTimeout(pollTimer);
    ++generation;
    const close = state.pair || running || mode==='relay';
    state={...state,pair:null};
    waitingForRoute=false;
    pendingImage=null;
    expiredPair=null;
    editing=removing=null;
    error='';
    freshDevice = '';
    clearTimeout(freshTimer);
    document.querySelector('.remote-qr-image')?.remove();
    if (close) {
      running = Promise.resolve(running).catch(()=>{}).then(()=>api('remote_connection','close')).catch(()=>{});
      const closing = running;
      closing.then(()=>{ if (running===closing) running=null; });
    }
  }

  async function handle(button, ctx, root) {
    const action = button.dataset.action.slice(7), id = button.dataset.device;
    if (running) return;
    error = '';
    if (action==='devices-open' || action==='devices-close') {
      viewingDevices=action==='devices-open';
      configuring=false;
      editing=removing=null;
      ctx.render();
      root.querySelector(viewingDevices?'.remote-back':'.remote-dock')?.focus();
      return;
    }
    if (action==='allow'||action==='deny') return perform(ctx,action,{id});
    if(action==='config'||action==='cancel-config'){
      configuring=action==='config';waitingForRoute=false;ctx.render();return;
    }
    if(action==='registration')return ctx.copy(button,state.registration);
    if(action==='configure-relay'){
      const relay_url=root.querySelector('#relay-url').value.trim();
      configuring=false;expiredPair=null;waitingForRoute=false;
      return perform(ctx,action,{relay_url});
    }
    if (action==='toggle') {
      configuring=false;
      expiredPair=null;
      if (!state.enabled) return enter(ctx);
      waitingForRoute=false;
      return perform(ctx,'toggle');
    }
    if (action==='mode') {
      const nextMode = button.dataset.value;
      if (!state.enabled || !methods.some(([id])=>id===nextMode)) return;
      if (nextMode===mode && (state.pair?.mode===mode || !canPair())) return;

      // Commit the selected lane and its card together when the bridge replies.
      // Until then the previous lane stays labelled correctly and inert.
      if (!configuring && currentPair() && (state.routes[nextMode]==='ready' ||
          (nextMode==='relay' && state.relay_url))) {
        return perform(ctx,'pair',{mode:nextMode});
      }
      configuring=false;mode=nextMode;
      expiredPair=null;
      waitingForRoute=mode!=='relay'&&!canPair();
      if (canPair() || (mode==='relay' && state.relay_url)) return perform(ctx,'pair',{mode});
      return perform(ctx,'clear',{mode});
    }
    if (action==='pair') {
      expiredPair=null;
      if (canPair()||mode==='relay') return perform(ctx,'pair',{mode});
      return;
    }
    if (action==='check' || action==='enable-tailscale') {
      waitingForRoute=true;
      return perform(ctx,'recheck');
    }
    if (action==='copy') {
      const pair = currentPair();
      const address = siteAddress(pair?.url);
      if (pair?.expiresAt > Date.now()/1000 && address) await ctx.copy(button,address);
      return;
    }
    if (action==='rename' || action==='revoke' || action==='cancel') {
      editing = action==='rename'?id:null;
      removing = action==='revoke'?id:null;
      ctx.render();
      if (editing) {
        const field=root.querySelector('#remote-name');
        field?.focus();
        field?.select();
      } else if (removing) root.querySelector('[data-action="remote-confirm"]')?.focus();
      return;
    }
    const name = root.querySelector('#remote-name')?.value.trim();
    if (action==='save' && !name) {error='请输入设备名称';ctx.render();return;}
    const operation = action==='save'?'rename':action==='confirm'?'revoke':action;
    const payload = ({save:{deviceId:id,name},confirm:{deviceId:id}})[action] ?? null;
    await perform(ctx,operation,payload);
  }

  async function perform(ctx, action, payload=null, autoSelect=false) {
    const epoch = ++generation;
    const request = running
      ? running.then(()=>epoch===generation && ctx.active() ? ctx.api('remote_connection',action,payload) : null)
      : ctx.api('remote_connection',action,payload);
    running = request;
    let reconnectRelay = false;
    if (action==='pair') waitingForRoute=false;
    ctx.render();
    try {
      const result = await request;
      if (epoch!==generation || !ctx.active()) return;
      const {error:message,...next} = result;
      if(action==='pair' && payload?.mode!==mode){
        mode=payload.mode;
        expiredPair=null;
      }
      if(action==='enter'){
        mode=next.preferred_mode || (next.relay_url?'relay':methods.find(([id])=>next.routes?.[id]==='ready')?.[0]||'relay');
        waitingForRoute=mode!=='relay';
      }
      reconnectRelay=mode==='relay' && !!next.relay_url && !next.issuing && next.pair?.mode!=='relay' && (['enter','configure-relay'].includes(action) || (action==='deny'&&!next.pair));
      if(reconnectRelay && !message)next.routes={...next.routes,relay:'relay_connecting'};
      if(mode==='relay')waitingForRoute=false;
      setState(next, ctx);
      error=message||'';
      if (!error) {
        editing=removing=null;
        if (action==='revoke'||action==='rename')
          ctx.notify(action==='revoke'?'已解除设备配对':'设备名称已更新',{tone:'success'});
      }
    } catch {
      if (epoch===generation) error='操作未完成，请重试';
    } finally {
      if (running===request) running=null;
    }
    if (epoch!==generation || !ctx.active()) return;
    if (!error && reconnectRelay) return perform(ctx,'pair',{mode:'relay',automatic:action==='enter'});
    // Only initial setup may fall back. Keep an explicit route choice on errors.
    if (autoSelect && !error && !state.pair && mode==='tailscale' && state.routes?.wifi==='ready') {
      mode='wifi';
      waitingForRoute=true;
    }
    if (!error && waitingForRoute && canPair() && !state.issuing && !currentPair()) return perform(ctx,'pair',{mode,automatic:true},action==='enter'&&!state.preferred_mode);
    ctx.render();
    checkIssuance(ctx);
  }

  return {view, enter, tick, leave, handle};
})();
