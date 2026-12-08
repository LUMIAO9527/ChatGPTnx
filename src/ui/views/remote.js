'use strict';
window.NXRemote = (() => {
  const {esc, icon, tool, actionButton} = window.NXComponents;
  const labels = {
    starting:['连接中',''], paused:['已暂停',''], switching:['正在切换账号',''],
    desktop:['等待桌面连接','退出 ChatGPT 后从 NX 重新打开'], package:['组件缺失','重新安装 ChatGPTnx'],
    tailscale_disabled:['Tailscale 未启用','通过电脑的 Tailscale 公网链接连接'],
    tailscale_missing:['电脑未安装 Tailscale',''],
    tailscale_offline:['电脑的 Tailscale 未连接',''],
    funnel_unavailable:['Tailscale 公网入口不可用','检查电脑的 Tailscale Funnel 权限'],
    route_busy:['远程端口被占用','检查 Tailscale 的 10000 端口'],
    network:['等待远程地址','正在检查 Tailscale 公网入口'],
    wifi_unavailable:['Wi-Fi 未就绪','加入同一局域网或开启电脑热点'],
    wifi_error:['Wi-Fi 连接不可用','检查电脑的网络和本地监听端口'],
    relay_unconfigured:['中继未启用',''],
    relay_connecting:['正在连接中继',''],
    relay_error:['中继暂不可用','检查中继配置和服务器'],
    ready:['可配对','']
  };
  let state = {enabled:false, reason:'starting', devices:[], pair:null};
  let editing = null, removing = null, running = null, polling = false, generation = 0, animation = null;
  let error = '', mode = 'tailscale';
  const methods = [['relay','公网中继'],['tailscale','Tailscale'],['wifi','Wi-Fi']];

  function command(label, action, attrs='', options={}) {
    return actionButton({content:label, action:'remote-'+action, attrs, size:'small', ...options});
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
    return '<li class="remote-device" data-key="'+id+'"><div class="remote-device-copy">'+icon('phone')+copy+'</div><div class="remote-device-actions">'+buttons+'</div></li>';
  }
  function view({account, desktopRunning}) {
    const {enabled, devices, pair} = state;
    const routes = state.routes || {tailscale:state.reason,relay:'relay_unconfigured',wifi:'wifi_unavailable'};
    const desktop = ['desktop','starting','switching','package','paused'].includes(state.reason);
    const reason = desktop ? state.reason : routes[mode];
    const [label, hint] = labels[reason] || labels.starting;
    const available = !['starting','paused','switching','package'].includes(state.reason);
    const ready = reason === 'ready';
    const locked = !!running || reason === 'switching' ? 'disabled' : '';
    const pairing = !!pair && (pair.mode||'tailscale')===mode && ready;
    const toggle = enabled ? tool('pause','remote-toggle','暂停远程连接',locked) : '';
    const hotspot = mode==='wifi' ? tool('wifi','remote-open-hotspot','电脑移动热点',locked) : '';
    const cardAction = !enabled
      ? command('启用','toggle',locked,{tone:'primary'})
      : ready
        ? command(icon('qr')+(pairing?'收起':'配对'),pairing?'close':'pair',locked+' aria-expanded="'+pairing+'" aria-controls="remote-pair"',{tone:'primary', className:'remote-pair-action'})
        : reason==='desktop'&&!desktopRunning
          ? command('打开 ChatGPT','launch',locked,{tone:'primary'})
          : reason==='tailscale_disabled' ? command('启用 Tailscale','enable-tailscale',locked)
            : mode==='relay' && reason==='relay_unconfigured' ? command('启用中继','enable-relay',locked)
              : mode==='relay' && reason==='relay_error' ? command('导入配置','configure-relay',locked) : '';
    const caption = ready ? (mode==='wifi'?'同一局域网 · 用鸿蒙 App 扫码':(account?'当前账号 · '+account:'当前桌面')) : (
      reason==='desktop'&&!desktopRunning?'从 NX 打开 ChatGPT':hint);
    const image = pairing ? '<img class="remote-qr-image" src="'+esc(pair.qr)+'" alt="配对二维码">' : '';
    const pairTools = '<div class="remote-pair-tools"><div class="remote-duration">'
      +tool('refresh','remote-pair','刷新二维码',locked)+'<span data-remote-seconds>'+seconds()+'</span></div>'
      +command(icon('copy')+' 复制链接','copy',locked)+'</div>';
    const tabbar = '<div class="remote-routes" role="group" aria-label="连接方式">'+methods.map(([key,name])=>actionButton({content:esc(name),action:'remote-mode',size:'small',className:'remote-route',attrs:'data-mode="'+key+'" aria-pressed="'+(key===mode)+'" title="'+esc((labels[routes[key]]||labels.starting)[0])+'" '+locked})).join('')+'</div>';
    const card = '<section class="remote-card" aria-label="连接状态">'+tabbar+'<div class="remote-card-top">'
      +'<span class="remote-mark">'+icon('phone')+'</span><span class="remote-identity">'
      +'<strong><i class="remote-dot" data-ready="'+ready+'"></i>'+esc(label)+'</strong>'
      +(caption?'<small title="'+esc(caption)+'">'+esc(caption)+'</small>':'')
      +'</span>'+cardAction+'</div><div id="remote-pair" class="remote-expand" data-expanded="'+pairing+'">'
      +'<div class="remote-clip"'+(pairing?'':' inert aria-hidden="true"')+'><div class="remote-pair-content"><div class="remote-qr-slot">'+image+'</div>'+pairTools+'</div></div></div></section>';
    const list = '<section class="remote-devices" aria-label="已配对设备"><div class="section-head"><span>已配对设备</span><span>'+devices.length+' 台</span></div>'
      +(devices.length?'<ul>'+devices.map(device=>deviceRow(device,available&&!locked)).join('')+'</ul>':'<p class="remote-empty">暂无设备</p>')+'</section>';
    return {title:'远程连接', body:card+list+(error?'<p class="remote-error" role="alert">'+esc(error)+'</p>':''), cls:'remote-body',
      headActions:hotspot+toggle};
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
    const open = root.querySelector('.remote-expand')?.dataset.expanded === 'true';
    const anchor = root.querySelector(open?'.remote-qr-slot':'.remote-pair-action .icon');
    return anchor ? {open, box:anchor.getBoundingClientRect(), image:root.querySelector('.remote-qr-image')?.src} : null;
  }

  function after(root, previous) {
    if (!previous || matchMedia('(prefers-reduced-motion: reduce)').matches ||
        document.documentElement.dataset.motion==='off') return;
    const current = before(root);
    if (!current || current.open === previous.open || !(current.image || previous.image)) return;
    if (animation) animation.close();
    const ghost = document.createElement('img');
    ghost.className = 'remote-ghost';
    ghost.alt = '';
    ghost.src = current.image || previous.image;
    const shell = document.getElementById('app');
    const box = shell.getBoundingClientRect();
    const ratio = box.width / shell.offsetWidth || 1;
    const from = previous.box, to = current.box;
    ghost.style.left = (from.left-box.left)/ratio+'px';
    ghost.style.top = (from.top-box.top)/ratio+'px';
    ghost.style.width = from.width/ratio+'px';
    ghost.style.height = from.height/ratio+'px';
    if (current.open) root.classList.add('remote-qr-in-flight');
    shell.append(ghost);
    const flight = ghost.animate([
      {transform:'translate(0px,0px) scale(1,1)', opacity:1},
      {transform:'translate('+((to.left-from.left)/ratio)+'px,'+((to.top-from.top)/ratio)+'px) scale('+(to.width/from.width)+','+(to.height/from.height)+')',
       opacity:current.open?1:0}
    ], {duration:320,easing:'cubic-bezier(.2,0,.2,1)',fill:'both'});
    const token={close:()=>{flight.cancel();ghost.remove();root.classList.remove('remote-qr-in-flight');}};
    animation=token;
    flight.onfinish=()=>{if(animation===token){token.close();animation=null;}};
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
      if (JSON.stringify(state)!==JSON.stringify(result)) {state=result;ctx.render();}
    } catch {
      if (epoch===generation && ctx.active() && !error) {error='无法读取远程连接状态';ctx.render();}
    } finally {polling=false;}
  }

  function leave(api) {
    const epoch = ++generation, close = state.pair || running;
    state={...state,pair:null};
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
    if (action==='mode') {
      if (button.dataset.mode===mode) return;
      if (state.pair) {
        running=ctx.api('remote_connection','close');
        try { state=await running; } catch { state={...state,pair:null}; } finally {running=null;}
      }
      mode=button.dataset.mode;ctx.render();return;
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
    const payload = ({save:{deviceId:id,name},confirm:{deviceId:id},pair:{mode}})[action] ?? null;
    const epoch = ++generation;
    running = action==='launch' ? ctx.api('launch_chatgpt') : ctx.api('remote_connection',operation,payload);
    try {
      const result = await running;
      if (epoch!==generation || !ctx.active()) return;
      if (action!=='launch') {
        const {error:message,...next} = result;
        state=next;
        error=message||'';
      } else if (!result.ok) error=result.error||'无法打开 ChatGPT';
      if (!error) {editing=null;removing=null;}
    } catch {
      if (epoch===generation) error='操作未完成，请重试';
    } finally {
      running=null;
      if (epoch===generation && ctx.active()) ctx.render();
    }
  }

  return {view, before, after, tick, leave, handle};
})();
