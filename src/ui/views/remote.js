'use strict';
window.NXRemote = (() => {
  const {esc, icon, tool, actionButton, segmented} = window.NXComponents;
  const desktopLabels = {
    paused:['远程连接已暂停',''],
    connecting:['正在读取设备',''],
    connected:['允许手机配对','连接需在此确认，默认只读控台。'],
    switching:['正在切换账号',''],
    package:['远程组件缺失','重新安装 ChatGPTnx。']
  };
  const routeLabels = {
    tailscale_disabled:['Tailscale 未启用','手机和电脑需加入同一私网。'],
    tailscale_missing:['电脑未安装 Tailscale',''],
    tailscale_offline:['Tailscale 私网未就绪','确认两端已加入同一私网，且 10000 端口空闲。'],
    route_busy:['远程端口被占用','Tailscale 的 10000 端口正在使用。'],
    network:['正在连接 Tailscale',''],
    wifi_unavailable:['局域网未就绪','手机与电脑需在同一局域网。'],
    wifi_error:['局域网连接失败','需有私网 IPv4 和可用的 8767 端口，请检查防火墙及热点隔离。']
  };
  const laneNames = {
    tailscale:['Tailscale','私网'],
    wifi:['Wi-Fi','局域网']
  };
  let state = {enabled:false, reason:'starting', devices:[], pair:null};
  let expiredPair = null;
  let editing = null, removing = null, running = null, polling = false, generation = 0;
  let error = '', pickerOpen = false, mode = null, waitingForRoute = false;
  let visibleQr = null, qrExit = null, freshDevice = '', freshTimer = 0;
  const methods = [['tailscale','Tailscale'],['wifi','Wi-Fi']];
  const methodIcons = {tailscale:'network', wifi:'wifi'};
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
    if (!pickerOpen || !canPair()) return null;
    if (state.pair?.mode===mode) return state.pair;
    // Keep the expired code on screen until it is refreshed: the overlay is
    // the affordance, so the card must not disappear on its own.
    return expiredPair?.mode===mode ? expiredPair : null;
  }
  function resetPicker() {
    pickerOpen = false;
    mode = null;
    waitingForRoute = false;
    expiredPair = null;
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
    if (reason==='ready') return 'ready';
    if (reason==='network') return 'checking';
    return 'off';
  }
  function routeChoices(locked) {
    const options = methods.map(([id,label])=>[id,label,routeDot(id)]);
    const disabled = pickerOpen ? locked : 'disabled';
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
  function access() {
    const g=state.sharing;
    const online=state.devices.filter(d=>d.live);
    const options=rows=>rows.map(r=>'<option value="'+esc(r.id)+'">'+esc(r.label||r.name)+'</option>').join('');
    return (state.alert?'<p class="remote-error">出现多次配对请求，请核对手机确认码。</p>':'')
      +(state.pending||[]).map(r=>`<section class="remote-card remote-access">
        <strong>核对手机确认码 · ${esc(r.id)}</strong>
        <p class="remote-note">${esc(r.ip)} · ${esc(r.ua)}</p>
        <label><input type="checkbox"> 允许切号和修改接续设置</label>
        ${command('允许连接','allow','data-device="'+esc(r.id)+'"',{tone:'primary'})}
        ${command('拒绝','deny','data-device="'+esc(r.id)+'"')}</section>`).join('')
      +(g?`<section class="remote-card remote-access">${esc(g.name)} 正在${g.control?'操控':'查看'} ${esc(g.window)}
        ${command('立即停止','stop','',{tone:'danger'})}</section>`:'')
      +(online.length&&state.windows?.length?`<section class="remote-card remote-access">
        <strong>共享单个窗口 · 30 分钟</strong>
        <select id="share-device" aria-label="设备">${options(online)}</select>
        <select id="share-window" aria-label="窗口">${options(state.windows)}</select>
        <label><input id="share-control" type="checkbox"> 允许操控前台窗口（终端可执行命令）</label>
        <label><input id="share-enter" type="checkbox"> 允许「继续」自动回车</label>
        ${command('确认共享','share')}</section>`:'');
  }

  function view() {
    const {enabled, devices} = state;
    const desktop = desktopStatus();
    const paused = desktop==='paused';
    const [label, hint] = desktopLabels[desktop] || desktopLabels.connecting;
    const locked = running || desktop==='switching' ? 'disabled' : '';
    const desktopAction = paused ? command('启用','toggle',locked,{tone:'primary'}) : '';
    const hasPicker = enabled && !desktopAction && desktop!=='package';
    const pickerAction = hasPicker ? command(
      pickerOpen ? '收起' + icon('chevron','remote-up') : icon('qr') + '开始配对',
      'picker', locked+' aria-expanded="'+pickerOpen+'" aria-controls="remote-picker"',
      {tone:pickerOpen?'neutral':'primary',className:pickerOpen?'remote-start secondary':'remote-start'}
    ) : '';
    const desktopCard = `<section class="remote-card remote-session" aria-label="桌面连接与配对">
      <div class="remote-desktop" data-state="${esc(desktop)}">
        <span class="remote-mark">${icon('desktop')}</span>
        <div class="remote-copy"><strong>${esc(label)}</strong>${hint?'<small>'+esc(hint)+'</small>':''}</div>
        ${desktopAction || pickerAction}
      </div>
      ${hasPicker?pairingPanel(locked):''}
    </section>`;
    const count = devices.length ? '<span>'+devices.length+' 台</span>' : '';
    const list = `<section class="remote-devices" aria-labelledby="remote-devices-title">
      <div class="section-head"><h3 id="remote-devices-title">已配对设备</h3>${count}</div>
      <ul class="remote-card">${devices.length
        ? devices.map(device=>deviceRow(device,state.deviceManagementReady&&!locked)).join('')
        : '<li class="remote-device remote-empty"><span class="remote-device-icon">'+icon('phone')+'</span>暂无设备</li>'}
      </ul></section>`;
    const headActions = enabled && !paused
      ? tool('pause','remote-toggle','暂停远程连接',
        `${locked} data-state="${esc(desktop)}"`)
      : '';
    return {title:'远程连接', body:access()+desktopCard
      +(error?'<p class="remote-error" role="alert">'+esc(error)+'</p>':'')+list, cls:'remote-body', headActions};
  }

  function routeDetail(pair, locked) {
    if (!pickerOpen || !mode) return '';
    const reason = state.routes?.[mode];
    if (reason==='ready') {
      if (pair) return '';
      if (!canPair()) return '<p class="remote-route-note" role="status">'
        +(state.deviceManagementReady?'配对服务暂不可用':'正在连接配对服务…')+'</p>';
      if (locked) return '<p class="remote-route-note" role="status">正在生成二维码…</p>';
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
    const pair = currentPair();
    const qr = pair?.qr || visibleQr;
    const secondsLeft = remainingSeconds();
    const expired = Boolean(pair) && secondsLeft<=0;
    const warn = Boolean(pair) && !expired && secondsLeft<=30;
    const localHint = mode==='wifi' && state.routes?.wifi==='ready'
      ? '<span>手机与电脑需在同一局域网</span>' : '';
    const wifiOpen = Boolean(localHint);
    const wifiTrust = '<p class="remote-note">HTTP 明文，仅限可信网络。公用 Wi-Fi 可能拦截 8767 端口。遇到 HTTPS-Only 请改用 Tailscale 私网。</p>';
    const choicesLocked = pickerOpen ? locked : 'disabled';
    const refreshLocked = pair ? locked : 'disabled';
    const copyLocked = pair && !expired ? locked : 'disabled';
    const badge = pair || qr ? laneBadge() : '';
    return `<div id="remote-picker" class="remote-expand" data-expanded="${pickerOpen}">
      <div class="remote-clip"${pickerOpen?'':' inert aria-hidden="true"'}>
        <div class="remote-picker-content">
          <div class="remote-choice-head"><h3 id="remote-route-label">选择连接方式</h3>${localHint}</div>
          ${routeChoices(choicesLocked)}
          <div class="remote-route-status">${routeDetail(pair,locked)}</div>
          <div id="remote-trust" class="remote-expand" data-expanded="${wifiOpen}">
            <div class="remote-clip"${wifiOpen?'':' inert aria-hidden="true"'}>${wifiTrust}</div>
          </div>
          <div id="remote-pair" class="remote-expand" data-expanded="${Boolean(pair)}">
            <div class="remote-clip"${pair?'':' inert aria-hidden="true"'}>
              <div class="remote-pair-content">
                <div class="remote-qr-card" data-expired="${expired}" data-warn="${warn}">
                  ${badge}
                  <div class="remote-qr-slot">${qr?`<img class="remote-qr-image" alt="配对二维码" src="${esc(qr)}">`:''}</div>
                  <div class="remote-qr-expired" data-action="remote-pair">
                    <strong>配对码已过期</strong>
                    ${actionButton({content:'点击刷新',action:'remote-pair',className:'remote-qr-refresh secondary'})}
                  </div>
                </div>
                <div class="remote-pair-tools">
                  <div class="remote-duration" data-warn="${warn}">${tool('refresh','remote-pair','刷新二维码',refreshLocked)}
                    <span data-remote-seconds aria-label="配对码有效时间">${seconds()}</span></div>
                  ${labelled(icon('copy')+'复制链接','copy',copyLocked,{className:'secondary'})}
                </div>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>`;
  }

  function after(root) {
    const region = root.querySelector('#remote-pair');
    const slot = region?.querySelector('.remote-qr-slot');
    if (!slot) return;
    const pair = currentPair();
    const image = slot.querySelector('.remote-qr-image');
    if (pair) {
      qrExit = null;
      visibleQr = pair.qr;
    } else if (image && !qrExit) {
      // Keep the same image throughout the close, including passive renders.
      const transitions = region.getAnimations?.() || [];
      const exit = Promise.allSettled(transitions.map(animation=>animation.finished));
      qrExit = exit;
      void exit.then(()=>{
        if (qrExit!==exit) return;
        visibleQr = null;
        image.remove();
        qrExit = null;
      });
    }
  }

  function newlyPaired(previous, next) {
    if (!previous.pair || next.pair) return null;
    const known = new Set(previous.devices.map(device=>device.id));
    return next.devices.find(device=>!known.has(device.id)) || null;
  }

  function setState(next, ctx) {
    const fresh = newlyPaired(state, next);
    if (next.pair) expiredPair = null;
    else if (state.pair?.expiresAt && state.pair.expiresAt<=Date.now()/1000) expiredPair = state.pair;
    state = next;
    if (!next.deviceManagementReady || !next.devices.some(d=>d.id===editing||d.id===removing)) {
      editing=removing=null;
    }
    if (fresh || !state.enabled || desktopStatus()==='package') resetPicker();
    if (!fresh) return;
    // Pairing succeeded: collapse the panel, name the new device at the bottom,
    // and hold its row highlighted for two seconds.
    freshDevice = fresh.id;
    editing = removing = null;
    if (ctx) ctx.notify('已配对：' + fresh.name, {tone:'success'});
    clearTimeout(freshTimer);
    freshTimer = setTimeout(()=>{
      freshDevice = '';
      if (ctx?.active()) ctx.render();
    }, 2000);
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
    if (running || polling) return;
    const epoch = generation;
    polling = true;
    try {
      const result = await ctx.api('remote_connection','status');
      if (epoch !== generation || !ctx.active()) return;
      const recovered = error==='无法读取远程连接状态';
      if (recovered) error='';
      if (recovered || JSON.stringify(state)!==JSON.stringify(result)) {setState(result, ctx);ctx.render();}
      if (waitingForRoute && canPair()) {
        await perform(ctx,'pair',{mode});
      }
    } catch {
      if (epoch===generation && ctx.active() && !error) {error='无法读取远程连接状态';ctx.render();}
    } finally {polling=false;}
  }

  function leave(api) {
    const epoch = ++generation, close = state.pair || running;
    state={...state,pair:null};
    resetPicker();
    editing=removing=null;
    error='';
    visibleQr = null;
    qrExit = null;
    freshDevice = '';
    clearTimeout(freshTimer);
    document.querySelector('#remote-pair .remote-qr-image')?.remove();
    if(close) Promise.resolve(running).then(()=>{
      if(generation===epoch) return api('remote_connection','close');
    }).catch(()=>{});
  }

  async function handle(button, ctx, root) {
    const action = button.dataset.action.slice(7), id = button.dataset.device;
    if (running) return;
    error = '';
    if (action==='allow'||action==='deny') return perform(ctx,action,{id,write:button.closest('section').querySelector('input').checked});
    if (action==='share') return perform(ctx,action,{
      deviceId:root.querySelector('#share-device').value,windowId:root.querySelector('#share-window').value,
      control:root.querySelector('#share-control').checked,autoEnter:root.querySelector('#share-enter').checked});
    if (action==='picker') {
      if (pickerOpen && state.pair) return perform(ctx,'close');
      if (pickerOpen) resetPicker();
      else pickerOpen=true;
      ctx.render();
      return;
    }
    if (action==='mode') {
      const nextMode = button.dataset.value;
      if (!pickerOpen || !methods.some(([id])=>id===nextMode)) return;
      if (nextMode===mode && (state.pair?.mode===mode || !canPair())) return;
      mode=nextMode;
      expiredPair=null;
      waitingForRoute=!canPair();
      if (!waitingForRoute) return perform(ctx,'pair',{mode});
      if (state.pair) return perform(ctx,'clear');
      ctx.render();
      return;
    }
    if (action==='pair') {
      expiredPair=null;
      if (pickerOpen && canPair()) return perform(ctx,'pair',{mode});
      return;
    }
    if (action==='check') return perform(ctx,'recheck');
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

  async function perform(ctx, action, payload=null) {
    const epoch = ++generation;
    const operation = action==='clear'?'close':action;
    running = ctx.api('remote_connection',operation,payload);
    if (action==='pair') waitingForRoute=false;
    ctx.render();
    try {
      const result = await running;
      if (epoch!==generation || !ctx.active()) return;
      const {error:message,...next} = result;
      setState(next, ctx);
      error=message||'';
      if (action==='close' && !error) resetPicker();
      if (!error) {
        editing=removing=null;
        if (action==='revoke'||action==='rename')
          ctx.notify(action==='revoke'?'已解除设备配对':'设备名称已更新',{tone:'success'});
      }
    } catch {
      if (epoch===generation) error='操作未完成，请重试';
    } finally {
      running=null;
    }
    if (epoch!==generation || !ctx.active()) return;
    if (!error && waitingForRoute && canPair()) return perform(ctx,'pair',{mode});
    ctx.render();
  }

  return {view, after, tick, leave, handle};
})();