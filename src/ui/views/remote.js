'use strict';
window.NXRemote = (() => {
  const {esc, icon, tool, actionButton, segmented} = window.NXComponents;
  const desktopLabels = {
    paused:['远程连接已暂停',''],
    connecting:['正在读取设备',''],
    connected:['手机扫码连接','允许后可切号、修改接续设置和操控窗口。'],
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
  const laneNames = {
    relay:['云中继','自托管'],
    tailscale:['Tailscale','私网'],
    wifi:['Wi-Fi','局域网']
  };
  let state = {enabled:false, reason:'starting', devices:[], pair:null};
  let expiredPair = null, pendingImage = null;
  let editing = null, removing = null, running = null, polling = false, generation = 0;
  let error = '', mode = 'tailscale', waitingForRoute = false;
  let freshDevice = '', freshTimer = 0;
  let configuring=false;
  const methods = [['relay','云中继'],['tailscale','Tailscale'],['wifi','Wi-Fi']];
  const routeActions = {tailscale_disabled:['启用','enable-tailscale']};

  function command(label, action, attrs='', options={}) {
    return actionButton({content:label, action:'remote-'+action, attrs, size:'small', ...options});
  }
  function labelled(label, action, attrs='', options={}) {
    return actionButton({content:label, action:'remote-'+action, attrs, ...options});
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
    configuring=false;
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
  function seconds() { return secondsText(remainingSeconds()); }
  // One dot state per route: green ready, amber checking, gray not ready.
  function routeDot(id) {
    const reason = state.routes?.[id];
    if (desktopStatus()==='connecting') return 'checking';
    if (!state.enabled) return 'off';
    if (reason==='ready') return 'ready';
    if (reason==='network'||reason==='relay_connecting'||reason==='relay_idle') return 'checking';
    return 'off';
  }
  function routeChoices(locked) {
    const options = methods.map(([id,label])=>[id,label,routeDot(id)]);
    const disabled = state.enabled ? locked : 'disabled';
    return segmented({label:'选择连接方式', action:'remote-mode', options,
      value: mode || 'tailscale', className:'remote-routes', disabled});
  }
  function laneBadge() {
    const [title, scope] = laneNames[mode] || ['配对',''];
    return `<span class="remote-qr-badge"><i class="segment-dot" data-state="${routeDot(mode)}" aria-hidden="true"></i>${esc(title)} · ${esc(scope)}</span>`;
  }
  // Metadata is optional: a device without it keeps its single-line row.
  function deviceMeta(device) {
    const parts = [];
    if (device.retry) parts.push('<span class="remote-retry">保存失败，请再次移除</span>');
    if (device.lastActive) parts.push('最近活跃 ' + esc(device.lastActive));
    else if (device.lastSeen) parts.push('最近活跃 ' + esc(device.lastSeen));
    if (device.mode && laneNames[device.mode]) parts.push(esc(laneNames[device.mode][0]));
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
  function apps() {
    const list = state.windowApps || [];
    if (!list.length) return '';
    return `<section class="remote-card remote-apps" aria-label="手机请求查看的应用">
      <div class="remote-copy"><strong>手机请求查看 ${list.length} 个未确认的应用</strong>
      <small>允许后手机才能查看并操控这些窗口；未确认的应用不会出现在手机上。</small></div>
      <ul class="remote-app-list">${list.map(row=>'<li><div class="remote-app-copy"><span>'
        +esc(row.label)+'</span><small title="'+esc(row.app)+'">'+esc(row.name||row.app)
        +'</small></div>'+command('允许','allow-app','data-app="'+esc(row.app)+'"',{tone:'primary'})
        +'</li>').join('')}</ul>
    </section>`;
  }

  function access() {
    const g=state.sharing;
    return g?`<section class="remote-card remote-access remote-sharing"><strong>${esc(g.name)} 正在${g.control?'操控':'查看'} ${esc(g.window)}</strong>
      ${command('立即停止','stop','',{tone:'danger'})}</section>`:'';
  }

  function confirmation(r,locked) {
    const attr='data-device="'+esc(r.id)+'" '+locked;
    return `<div class="remote-confirm">
      <span>${state.alert?'多次请求，请核对确认码':'核对手机确认码'}</span>
      <strong>${esc(r.id)}</strong>
      <span>${esc(laneNames[mode][0])} · ${esc(r.ua)}</span>
      <div>${command('允许连接','allow',attr,{tone:'primary'})}${command('拒绝','deny',attr)}</div>
    </div>`;
  }

  function view() {
    const {enabled, devices} = state;
    const desktop = desktopStatus();
    const [label, hint] = desktopLabels[desktop] || desktopLabels.connecting;
    const locked = running || desktop==='switching' ? 'disabled' : '';
    const desktopCard = `<section class="remote-card remote-session" id="remote-session" aria-label="桌面连接与配对">
      <div class="remote-desktop" data-state="${esc(desktop)}">
        <span class="remote-mark">${icon('desktop')}</span>
        <div class="remote-copy"><strong>${esc(label)}</strong>${hint?'<small>'+esc(hint)+'</small>':''}</div>
      </div>
      ${pairingPanel(locked)}
    </section>`;
    const count = devices.length ? '<span>'+devices.length+' 台</span>' : '';
    const list = `<section class="remote-devices" aria-labelledby="remote-devices-title">
      <div class="section-head"><h3 id="remote-devices-title">已配对设备</h3>${count}</div>
      <ul class="remote-card">${devices.length
        ? devices.map(device=>deviceRow(device,state.deviceManagementReady&&!locked)).join('')
        : '<li class="remote-device remote-empty"><span class="remote-device-icon">'+icon('phone')+'</span>暂无设备</li>'}
      </ul></section>`;
    const headActions = tool(enabled?'pause':'play','remote-toggle',
      enabled?'暂停远程连接':'恢复远程连接',locked);
    return {title:'远程连接', body:access()+apps()+desktopCard
      +(error?'<p class="remote-error" role="alert">'+esc(error)+'</p>':'')+list, cls:'remote-body', headActions};
  }

  function routeDetail(pair, locked) {
    if (desktopStatus()==='connecting' || !state.enabled)
      return '<p class="remote-route-note">'+(running?'正在检查线路…':'点击右上角恢复连接')+'</p>';
    const reason = state.routes?.[mode];
    if(pair && !configuring)return '';
    if(mode==='relay' && (configuring||reason!=='ready')){
      const failed=['relay_offline','relay_denied','relay_certificate','relay_identity','disconnected','error'].includes(reason);
      const [title,hint]=routeLabels[reason]||routeLabels.relay_offline;
      if(configuring||!state.relay_url)return `<div class="remote-route-detail remote-config">
        <strong>配置中继地址</strong>
        <input id="relay-url" class="field" type="url" maxlength="265" aria-label="中继地址" placeholder="https://relay.example.com" value="${esc(state.relay_url||'')}">
        <small>仅使用可信服务。更改地址后需重新登记电脑。</small>
        <div class="remote-route-actions">${state.relay_url?command('取消','cancel-config',locked):''}
        ${command('保存地址','configure-relay',locked,{tone:'primary'})}</div></div>`;
      if(!failed || (locked&&!error))return '<p class="remote-route-note">正在连接中继…</p>';
      return `<div class="remote-route-detail remote-config"><strong>${esc(title)}</strong>
        <small title="${esc(state.relay_url)}">${esc(state.relay_url)}</small>
        <small>${esc(hint)}</small>
        <div class="remote-route-actions">
        ${state.registration?command('复制登记信息','registration',locked):''}
        ${state.registration?command('重新连接','pair',locked,{tone:'primary'}):''}</div></div>`;
    }
    if (reason==='ready') {
      if (!canPair()) return '<p class="remote-route-note" role="status">'
        +(state.deviceManagementReady?'配对服务暂不可用':'正在连接配对服务…')+'</p>';
      if (locked || state.issuing) return '<p class="remote-route-note" role="status">正在生成二维码…</p>';
      return '<div class="remote-route-detail remote-retry">'+command('生成二维码','pair','',{className:'secondary'})+'</div>';
    }
    const [label, hint] = routeLabels[reason] || ['正在检查线路',''];
    const pending = routeActions[reason];
    return `<div class="remote-route-detail">
      <div class="remote-copy" role="status"><strong>${esc(label)}</strong>${hint?'<small>'+esc(hint)+'</small>':''}</div>
      <div class="remote-route-actions">${pending?command(...pending,locked,{className:'secondary'}):''}
      ${command('重新检测','check',locked,{className:'secondary'})}</div>
    </div>`;
  }

  function pairingPanel(locked) {
    const pair = configuring?null:currentPair();
    const placeholder = !configuring && !pair && pendingImage;
    const qr = pair?.qr || placeholder, pending=state.pending?.[0];
    const secondsLeft = remainingSeconds();
    const expired = Boolean(pair) && secondsLeft<=0;
    const warn = Boolean(pair) && !expired && secondsLeft<=30;
    const address = pair?.url ? new URL(pair.url).host : '';
    const localHint = mode==='wifi';
    const refreshLocked = pair ? locked : 'disabled';
    const copyLocked = pair && !expired ? locked : 'disabled';
    return `<div id="remote-picker" class="remote-picker-content">
      ${routeChoices(locked)}
      <div class="remote-stage">
        <div class="remote-route-status">${placeholder?'':routeDetail(pair,locked)}</div>
        <div id="remote-pair" class="remote-pair-content"${placeholder?' inert data-issuing':pair?'':' inert aria-hidden="true"'}>
          <div class="remote-qr-card" data-expired="${expired}" data-warn="${warn}">
            ${laneBadge()}
            <div class="remote-qr-slot">${pending?confirmation(pending,locked):qr?`<img class="remote-qr-image" alt="配对二维码" src="${esc(qr)}">`:'二维码生成失败，请复制链接或刷新'}</div>
            ${placeholder?'<span class="remote-issuing" role="status">正在连接中继…</span>':''}
            <div class="remote-qr-expired" data-action="remote-pair">
              <strong>${pair?.paired?'已配对':'配对码已过期'}</strong>
              ${actionButton({content:'点击刷新',action:'remote-pair',className:'remote-qr-refresh secondary'})}
            </div>
          </div>
          <div class="remote-address" title="${esc(address)}">${esc(address)}</div>
          <div class="remote-pair-tools">
            <div class="remote-duration" data-warn="${warn}">${tool('refresh','remote-pair','刷新二维码',refreshLocked)}
              <span data-remote-seconds aria-label="配对码有效时间">${seconds()}</span></div>
            ${labelled(icon('copy')+'复制链接','copy',copyLocked,{className:'secondary'})}
          </div>
        </div>
      </div>
      <div id="remote-trust" class="remote-route-note">${mode==='relay'?'<button type="button" data-action="remote-config">中继地址</button>':localHint?'HTTP 明文，仅限可信局域网。':'手机和电脑需加入同一 Tailscale 私网。'}</div>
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
      if (card && card.dataset.expired!==String(expired)) card.dataset.expired = String(expired);
      if (card && card.dataset.warn!==String(warn)) card.dataset.warn = String(warn);
      const duration = root.querySelector('.remote-duration');
      if (duration && duration.dataset.warn!==String(warn)) duration.dataset.warn = String(warn);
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
    document.querySelector('#remote-pair .remote-qr-image')?.remove();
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
    if (action==='allow'||action==='deny') return perform(ctx,action,{id});
    if (action==='allow-app') {
      const app = button.dataset.app;
      if (!app) return;
      return perform(ctx,'allow-app',{app});
    }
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
      if (pair?.expiresAt > Date.now()/1000) await ctx.copy(button,pair.url);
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
