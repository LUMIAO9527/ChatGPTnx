'use strict';
window.NXRemote = (() => {
  const {esc, icon, tool, actionButton} = window.NXComponents;
  const desktopLabels = {
    paused:['远程连接已暂停',''],
    closed:['ChatGPT 未打开',''],
    restart:['需重开 ChatGPT','退出 ChatGPT 后，在这里重新打开。'],
    connecting:['正在连接 ChatGPT',''],
    account:['等待桌面账号','请在 ChatGPT 中确认登录。'],
    connected:['ChatGPT 已连接',''],
    switching:['正在切换账号',''],
    package:['远程组件缺失','重新安装 ChatGPTnx。']
  };
  const routeLabels = {
    tailscale_disabled:['Tailscale 未启用','手机浏览器可通过 Funnel 访问。'],
    tailscale_missing:['电脑未安装 Tailscale',''],
    tailscale_offline:['Tailscale 未登录','请在电脑上连接 Tailscale。'],
    funnel_unavailable:['公网入口不可用','检查 Tailscale 的 Funnel 设置。'],
    route_busy:['远程端口被占用','Tailscale 的 10000 端口正在使用。'],
    network:['正在连接 Tailscale',''],
    wifi_unavailable:['局域网未就绪','手机与电脑需在同一局域网。'],
    wifi_error:['局域网连接失败','检查电脑的局域网连接。'],
    relay_unconfigured:['中继未启用','可通过手机浏览器跨网连接。'],
    relay_connecting:['正在连接中继',''],
    relay_error:['中继暂不可用','检查服务器连接或重新导入配置。']
  };
  let state = {enabled:false, reason:'starting', devices:[], pair:null};
  let editing = null, removing = null, running = null, polling = false, generation = 0, animation = null;
  let error = '', pickerOpen = false, mode = null, waitingForRoute = false;
  const methods = [['relay','公网中继','globe'],['tailscale','Tailscale','network'],['wifi','Wi-Fi','wifi']];
  const routeActions = {
    relay_unconfigured:['启用中继','enable-relay'],
    relay_error:['导入配置','configure-relay'],
    tailscale_disabled:['启用','enable-tailscale']
  };

  function command(label, action, attrs='', options={}) {
    return actionButton({content:label, action:'remote-'+action, attrs, size:'small', ...options});
  }
  function desktopStatus() {
    return state.desktop || (state.reason==='ready'?'connected':'connecting');
  }
  function canPair() {
    return desktopStatus()==='connected' && state.routes?.[mode]==='ready';
  }
  function resetPicker() {
    pickerOpen = false;
    mode = null;
    waitingForRoute = false;
  }
  function deviceRow(device, usable) {
    const id = esc(device.id), attr = 'data-device="'+id+'"';
    const buttons = editing === device.id
      ? tool('check','remote-save','保存设备名称',attr,'save-check')+tool('close','remote-cancel','取消')
      : removing === device.id
        ? command('取消','cancel')+command('移除','confirm',attr,{tone:'danger'})
        : tool('edit','remote-rename','重命名 '+device.name,attr+(usable?'':' disabled'))
          +tool('trash','remote-revoke','移除 '+device.name,attr+(usable?'':' disabled'));
    const copy = editing === device.id
      ? '<input class="field" id="remote-name" maxlength="100" aria-label="设备名称" value="'+esc(device.name)+'">'
      : '<span class="remote-identity"><strong title="'+esc(device.name)+'">'+esc(device.name)+'</strong></span>';
    return '<li class="remote-device" data-key="'+id+'"><div class="remote-device-copy"><span class="remote-device-icon">'
      +icon('phone')+'</span>'+copy+'</div><div class="remote-device-actions">'+buttons+'</div></li>';
  }
  function view() {
    const {enabled, devices} = state;
    const desktop = desktopStatus();
    const [label, hint] = desktopLabels[desktop] || desktopLabels.connecting;
    const locked = running || desktop==='switching' ? 'disabled' : '';
    const desktopAction = desktop==='paused' ? command('启用','toggle',locked,{tone:'primary'})
      : desktop==='closed' ? command('打开 ChatGPT','launch',locked,{tone:'primary'}) : '';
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
        ? devices.map(device=>deviceRow(device,desktop==='connected'&&!locked)).join('')
        : '<li class="remote-device remote-empty"><span class="remote-device-icon">'+icon('phone')+'</span>暂无设备</li>'}
      </ul></section>`;
    return {title:'远程连接', body:desktopCard
      +(error?'<p class="remote-error" role="alert">'+esc(error)+'</p>':'')+list, cls:'remote-body',
      headActions:enabled?tool('pause','remote-toggle','暂停远程连接',locked):''};
  }

  function routeDetail(pair, locked) {
    if (!pickerOpen || !mode) return '';
    const reason = state.routes?.[mode];
    if (reason==='ready') {
      if (pair) return '';
      if (!canPair()) return '<p class="remote-route-note" role="status">等待 ChatGPT 连接</p>';
      if (locked) return '<p class="remote-route-note" role="status">正在生成二维码…</p>';
      return '<div class="remote-route-detail remote-retry">'+command('生成二维码','pair','',{className:'secondary'})+'</div>';
    }
    const [label, hint] = routeLabels[reason] || ['正在检查线路',''];
    const pending = routeActions[reason];
    return `<div class="remote-route-detail">
      <div class="remote-copy" role="status"><strong>${esc(label)}</strong>${hint?'<small>'+esc(hint)+'</small>':''}</div>
      ${pending?command(...pending,locked,{className:'secondary'}):''}
    </div>`;
  }

  function pairingPanel(locked) {
    const pair = pickerOpen && canPair() && state.pair?.mode===mode ? state.pair : null;
    const localHint = mode==='wifi' && state.routes?.wifi==='ready'
      ? '<span>手机与电脑需在同一局域网。</span>' : '';
    const choicesLocked = pickerOpen ? locked : 'disabled';
    const pairLocked = pair ? locked : 'disabled';
    const choices = methods.map(([id,label,glyph])=>command(icon(glyph)+label,'mode',
      `data-value="${id}" aria-pressed="${mode===id}" ${choicesLocked}`,
      {size:'regular',className:'remote-route-choice'})).join('');
    return `<div id="remote-picker" class="remote-expand" data-expanded="${pickerOpen}">
      <div class="remote-clip"${pickerOpen?'':' inert aria-hidden="true"'}>
        <div class="remote-picker-content">
          <div class="remote-choice-head"><h3 id="remote-route-label">选择连接方式</h3>${localHint}</div>
          <div class="remote-routes" role="group" aria-labelledby="remote-route-label">${choices}</div>
          ${routeDetail(pair,locked)}
          <div id="remote-pair" class="remote-expand" data-expanded="${Boolean(pair)}">
            <div class="remote-clip"${pair?'':' inert aria-hidden="true"'}>
              <div class="remote-pair-content">
                <div class="remote-qr-slot">${pair?'<img class="remote-qr-image" src="'+esc(pair.qr)+'" alt="配对二维码">':''}</div>
                <div class="remote-pair-tools">
                  <div class="remote-duration">${tool('refresh','remote-pair','刷新二维码',pairLocked)}
                    <span data-remote-seconds aria-label="配对码有效时间">${seconds()}</span></div>
                  ${command(icon('copy')+'复制链接','copy',pairLocked,{className:'secondary'})}
                </div>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>`;
  }

  function seconds() {
    const remaining = Math.max(0, Math.ceil((state.pair?.expiresAt || 0)-Date.now()/1000));
    return secondsText(remaining);
  }
  function secondsText(remaining) {
    const min=String(Math.floor(remaining/60)).padStart(2,'0');
    const sec=String(remaining%60).padStart(2,'0');
    return min+':'+sec;
  }

  function before(root) {
    const route = root.querySelector('#remote-picker[data-expanded="true"] .remote-route-choice[aria-pressed="true"] .icon');
    const entry = root.querySelector('.remote-start');
    const image = root.querySelector('.remote-qr-image');
    return {
      anchor:(route || entry)?.getBoundingClientRect(),
      box:image?.parentElement.getBoundingClientRect(), image:image?.src
    };
  }

  function after(root, previous) {
    if (!previous || matchMedia('(prefers-reduced-motion: reduce)').matches ||
        document.documentElement.dataset.motion==='off') return;
    const current = before(root);
    const appeared = Boolean(current.image);
    if (appeared === Boolean(previous.image)) return;
    const from = appeared ? current.anchor : previous.box;
    const to = appeared ? current.box : current.anchor;
    if (!from?.width || !from.height || !to?.width || !to.height) return;
    if (animation) animation.close();
    const ghost = document.createElement('img');
    ghost.className = 'remote-ghost';
    ghost.alt = '';
    ghost.src = current.image || previous.image;
    const shell = document.getElementById('app');
    const box = shell.getBoundingClientRect();
    const ratio = box.width / shell.offsetWidth || 1;
    ghost.style.left = (from.left-box.left)/ratio+'px';
    ghost.style.top = (from.top-box.top)/ratio+'px';
    ghost.style.width = from.width/ratio+'px';
    ghost.style.height = from.height/ratio+'px';
    if (appeared) root.classList.add('remote-qr-in-flight');
    shell.append(ghost);
    const flight = ghost.animate([
      {transform:'translate(0px,0px) scale(1,1)', opacity:1},
      {transform:'translate('+((to.left-from.left)/ratio)+'px,'+((to.top-from.top)/ratio)+'px) scale('+(to.width/from.width)+','+(to.height/from.height)+')',
       opacity:appeared?1:0}
    ], {duration:320,easing:'cubic-bezier(.2,0,.2,1)',fill:'both'});
    const token={close:()=>{flight.cancel();ghost.remove();root.classList.remove('remote-qr-in-flight');}};
    animation=token;
    flight.onfinish=()=>{if(animation===token){token.close();animation=null;}};
  }

  function setState(next) {
    const paired = state.pair && !next.pair &&
      next.devices.some(device=>!state.devices.some(known=>known.id===device.id));
    state=next;
    if (paired || !state.enabled || ['closed','package'].includes(desktopStatus())) resetPicker();
  }

  async function tick(ctx, root) {
    const counter = root?.querySelector('[data-remote-seconds]');
    if (counter) counter.textContent=seconds();
    if (running || polling) return;
    const epoch = generation;
    polling = true;
    try {
      const result = await ctx.api('remote_connection','status');
      if (epoch !== generation || !ctx.active()) return;
      if (JSON.stringify(state)!==JSON.stringify(result)) {setState(result);ctx.render();}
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
    if(animation){animation.close();animation=null;}
    if(close) Promise.resolve(running).then(()=>{
      if(generation===epoch) return api('remote_connection','close');
    }).catch(()=>{});
  }

  async function handle(button, ctx, root) {
    const action = button.dataset.action.slice(7), id = button.dataset.device;
    if (running) return;
    error = '';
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
      waitingForRoute=!canPair();
      if (!waitingForRoute) return perform(ctx,'pair',{mode});
      if (state.pair) return perform(ctx,'clear');
      ctx.render();
      return;
    }
    if (action==='pair') {
      if (pickerOpen && canPair()) return perform(ctx,'pair',{mode});
      return;
    }
    if (action==='copy') {
      if (state.pair?.expiresAt > Date.now()/1000) await ctx.copy(button,state.pair.url);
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
    running = action==='launch' ? ctx.api('launch_chatgpt') : ctx.api('remote_connection',operation,payload);
    if (action==='pair') {
      waitingForRoute=false;
      ctx.render();
    }
    try {
      const result = await running;
      if (epoch!==generation || !ctx.active()) return;
      if (action!=='launch') {
        const {error:message,...next} = result;
        setState(next);
        error=message||'';
        if (action==='close' && !error) resetPicker();
      } else if (!result.ok) error=result.error||'无法打开 ChatGPT';
      else state={...state,desktop:'connecting'};
      if (!error) {editing=null;removing=null;}
    } catch {
      if (epoch===generation) error='操作未完成，请重试';
    } finally {
      running=null;
    }
    if (epoch!==generation || !ctx.active()) return;
    if (!error && waitingForRoute && canPair()) return perform(ctx,'pair',{mode});
    ctx.render();
  }

  return {view, before, after, tick, leave, handle};
})();
