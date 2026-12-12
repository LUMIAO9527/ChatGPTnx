/* ChatGPTnx mobile layer: soft-graphite chrome, a bottom notification capsule,
   one-tap pairing, and the account/quota/continuation sheet that talks to the
   paired-phone endpoints. It layers onto the Remote client and never forks it. */
'use strict';
(function () {
  const exported = window.NativeRemote;
  if (!exported || !exported.NativeApp) return;
  const App = exported.NativeApp;
  const $ = id => document.getElementById(id);
  const el = (tag, className, content) => {
    const value = document.createElement(tag);
    if (className) value.className = className;
    if (content !== undefined && content !== null) value.textContent = content;
    return value;
  };
  const button = (label, className, action) => {
    const value = el('button', className, label);
    value.type = 'button';
    if (action) value.addEventListener('click', action);
    return value;
  };
  const PLAN = {plus: 'Plus', pro: 'Pro', prolite: 'Pro', free: 'Free', go: 'Go',
                team: 'Team', business: 'Business', enterprise: 'Enterprise', edu: 'Edu'};
  const LANE = {tailscale: 'Tailscale', wifi: 'Wi-Fi'};
  const DEVICE_KEY = 'cgr.native.device.v1';
  const planLabel = plan => PLAN[plan] || (plan && plan !== '待查询' ? '其他' : '待查询');
  const reducedMotion = () => !!(globalThis.matchMedia && matchMedia('(prefers-reduced-motion: reduce)').matches);

  let panel = null;      // {app, root, status, error, busy, lastFetch, wasSwitching}
  let clock = 0;

  /* ---------- offline demonstration data --------------------------------- */
  const previewState = {
    currentId: 'p-work-1',
    switching: {active: false, phase: '', target: null},
    resume: {enabled: true, autoRelay: false},
    accounts: [
      {id: 'p-work-1', name: '工作 01', plan: 'plus', current: true,
       windows: [{label: '5h', durationMins: 300, remaining: 62, used: 38, resetsAt: 0},
                 {label: '周', durationMins: 10080, remaining: 88, used: 12, resetsAt: 0}]},
      {id: 'p-work-2', name: '工作 02', plan: 'plus', current: false,
       windows: [{label: '5h', durationMins: 300, remaining: 21, used: 79, resetsAt: 0},
                 {label: '周', durationMins: 10080, remaining: 34, used: 66, resetsAt: 0}]},
      {id: 'p-studio', name: '长任务', plan: 'prolite', current: false,
       windows: [{label: '周', durationMins: 10080, remaining: 64, used: 36, resetsAt: 0}]},
      {id: 'p-backup', name: '备用', plan: 'plus', current: false,
       windows: [{label: '5h', durationMins: 300, remaining: 44, used: 56, resetsAt: 0},
                 {label: '周', durationMins: 10080, remaining: 77, used: 23, resetsAt: 0}]}
    ]
  };
  function previewStatus() {
    const now = Date.now() / 1000;
    const accounts = previewState.accounts.map(account => ({
      ...account,
      current: account.id === previewState.currentId,
      windows: account.windows.map((window, index) => ({
        ...window, resetsAt: Math.round(now) + (index ? 2 * 86400 + 13200 : 3600 + 1200 * index)
      }))
    }));
    return {ok: true, readAt: Math.round(now), currentId: previewState.currentId, accounts,
            current: accounts.find(account => account.current) || null,
            switching: {...previewState.switching},
            resume: {...previewState.resume}};
  }

  /* ---------- small formatting helpers ---------------------------------- */
  function countdown(resetsAt) {
    const left = Math.max(0, Number(resetsAt || 0) - Date.now() / 1000);
    if (!left) return '即将重置';
    const days = Math.floor(left / 86400), hours = Math.floor(left % 86400 / 3600);
    const minutes = Math.floor(left % 3600 / 60), seconds = Math.floor(left % 60);
    if (days) return `${days} 天 ${hours} 小时后重置`;
    if (hours) return `${hours} 小时 ${minutes} 分后重置`;
    return `${minutes} 分 ${String(seconds).padStart(2, '0')} 秒后重置`;
  }
  function isPreview() {
    return !!(window.nativeRemoteApp && window.nativeRemoteApp.preview);
  }
  function lane(app) {
    const origin = location.origin;
    const route = (app.routes || []).find(item => item.origin === origin);
    const mode = route?.mode || (/:8767$/.test(origin) ? 'wifi' : 'tailscale');
    return {mode, label: LANE[mode] || '当前线路', origin};
  }
  // The phone shows the address it actually reached; the offline harness has none.
  function address() {
    return isPreview() ? 'preview.chatgptnx.invalid' : (location.host || '当前页面');
  }

  /* ---------- notification capsule -------------------------------------- */
  function measureDock() {
    const dock = document.querySelector('.m-composer-dock');
    const height = dock ? Math.round(dock.getBoundingClientRect().height) : 96;
    document.documentElement.style.setProperty('--nx-dock-height', Math.max(48, height) + 'px');
    const toast = $('nativeToast');
    const jump = $('nativeLatest');
    if (toast) toast.dataset.jump = jump && !jump.hidden ? 'true' : 'false';
  }

  /* ---------- pairing page ---------------------------------------------- */
  function parseLink(raw) {
    const value = String(raw || '').trim();
    if (!value) return {error: ''};
    if (/^https?:\/\//i.test(value)) {
      let url = null;
      try { url = new URL(value); } catch (_) { return {error: '这不是完整的配对链接，请重新复制电脑上的链接。'}; }
      if (url.origin !== location.origin && !isPreview())
        return {error: '请打开这台电脑生成的配对链接，再连接对应的电脑。'};
      const ticket = url.searchParams.get('pair') || '';
      if (!ticket || ticket.length > 512) return {error: '链接里没有配对码，请在电脑上重新生成。'};
      const mode = url.searchParams.get('mode') || 'tailscale';
      return {ticket, lane: LANE[mode] || LANE.tailscale, mode};
    }
    if (/^[A-Za-z0-9_-]{8,512}$/.test(value)) return {ticket: value, lane: LANE.tailscale, mode: 'tailscale'};
    return {error: '配对链接格式不正确，请粘贴电脑上显示的完整链接。'};
  }

  function enhancePair(app) {
    const form = $('nativePairForm');
    const input = $('nativePairLink');
    const submit = $('nativePairSubmit');
    if (!form || !input || !submit || form.dataset.nx) return;
    form.dataset.nx = 'true';
    const check = el('p', 'nx-pair-check');
    check.id = 'nxPairCheck';
    check.setAttribute('role', 'status');
    check.setAttribute('aria-live', 'polite');
    const actions = el('div', 'nx-pair-actions');
    const paste = button('粘贴链接', 'm-secondary', async () => {
      paste.disabled = true;
      try {
        if (!navigator.clipboard?.readText) throw new Error('unavailable');
        const text = String(await navigator.clipboard.readText() || '').trim();
        if (!text) throw new Error('empty');
        input.value = text;
        const parsed = validate();
        if (!parsed) return;
        check.textContent = '正在使用这条链接连接电脑…';
        check.dataset.tone = 'ok';
        await app.pair(text);
      } catch (error) {
        const empty = error && error.message === 'empty';
        check.textContent = empty ? '剪贴板里还没有链接，请先在电脑上复制。'
          : '无法读取剪贴板，请长按输入框手动粘贴。';
        check.dataset.tone = 'error';
        input.focus({preventScroll: true});
      } finally {
        paste.disabled = false;
      }
    });
    const validate = () => {
      const parsed = parseLink(input.value);
      if (parsed.error) {
        check.textContent = parsed.error;
        check.dataset.tone = 'error';
        input.setAttribute('aria-invalid', 'true');
        return null;
      }
      if (!input.value.trim()) {
        check.textContent = '';
        check.dataset.tone = '';
        input.removeAttribute('aria-invalid');
        return null;
      }
      check.textContent = `链接可用 · 通过 ${parsed.lane} 连接`;
      check.dataset.tone = 'ok';
      input.removeAttribute('aria-invalid');
      return parsed;
    };
    submit.parentElement.insertBefore(actions, submit);
    actions.append(paste, submit);
    actions.after(check);
    input.addEventListener('input', validate);
    input.addEventListener('paste', () => setTimeout(validate, 0));
    form.addEventListener('submit', event => {
      if (!validate()) {
        event.preventDefault();
        event.stopImmediatePropagation();
      }
    }, true);
  }

  /* ---------- account, quota and continuation sheet ---------------------- */
  function stopClock() {
    if (clock) clearInterval(clock);
    clock = 0;
  }
  function startClock() {
    stopClock();
    clock = setInterval(() => {
      const app = window.nativeRemoteApp;
      if (!app || app.panel !== 'sheet' || !panel) { stopClock(); return; }
      paintCountdowns();
      if (!panel.busy && !panel.saving && Date.now() - panel.lastFetch > (panel.status?.switching?.active ? 1500 : 30000)) refresh();
    }, 1000);
  }
  function paintCountdowns() {
    if (!panel) return;
    for (const node of panel.root.querySelectorAll('[data-nx-reset]')) {
      node.textContent = countdown(Number(node.dataset.nxReset));
    }
    const link = panel.root.querySelector('.nx-link');
    if (link) {
      link.firstChild.dataset.state = $('nativeConnectionDot')?.dataset.state || 'connecting';
      link.children[1].textContent = $('nativeConnectionLabel')?.textContent || '连接中';
    }
  }

  function quotaRow(entry) {
    const row = el('div', 'nx-quota-row');
    const remaining = entry.remaining == null ? NaN : Number(entry.remaining);
    if (Number.isFinite(remaining) && remaining <= 15) row.dataset.low = 'true';
    const head = el('div', 'nx-quota-head');
    head.append(el('em', '', entry.label || '额度'));
    const value = el('strong', '', `${Number.isFinite(remaining) ? Math.round(remaining) : '—'}%`);
    head.append(value);
    row.append(head);
    const track = el('div', 'nx-quota-track');
    const fill = el('span', 'nx-quota-fill');
    fill.style.width = `${Number.isFinite(remaining) ? Math.max(0, Math.min(100, remaining)) : 0}%`;
    track.append(fill);
    row.append(track);
    const reset = el('small', '', '');
    reset.dataset.nxReset = String(entry.resetsAt || 0);
    reset.textContent = countdown(entry.resetsAt);
    row.append(reset);
    return row;
  }

  function resumeCard(app, status) {
    const card = el('div', 'nx-status-card');
    const line = el('div', 'nx-resume-line');
    const copy = el('div', 'nx-resume-copy');
    copy.append(el('strong', '', status.resume.enabled ? '自动续跑已开启' : '自动续跑已暂停'));
    const activity = status.resume.activity;
    const detail = status.resume.enabled
      ? (activity && activity.state && activity.total
          ? `${activity.label || '进行中'} · ${activity.done || 0}/${activity.total}`
          : '切号后自动把未完成的任务接着发出去')
      : '已暂停：切号后不会自动发送';
    copy.append(el('small', '', detail));
    const toggle = button('', 'nx-switch');
    toggle.setAttribute('role', 'switch');
    toggle.setAttribute('aria-checked', String(status.resume.enabled));
    toggle.setAttribute('aria-label', '自动续跑');
    toggle.append(el('i'));
    toggle.addEventListener('click', async () => {
      const next = !status.resume.enabled;
      toggle.setAttribute('aria-checked', String(next));
      const owner = panel;
      if (!owner || owner.busy) {
        toggle.setAttribute('aria-checked', String(!next));
        return;
      }
      owner.saving = true;
      toggle.disabled = true;
      try {
        const result = await app.api('/v1/nx/resume/toggle', {method: 'POST', scoped: false, body: {enabled: next}});
        if (owner !== panel) return;
        if (!result?.ok || result.enabled !== next) throw new Error();
        status.resume.enabled = next;
        app.toast(next ? '已开启自动续跑' : '已暂停自动续跑');
        paint();
      } catch (_) {
        toggle.setAttribute('aria-checked', String(!next));
        app.toast('续跑状态未保存，请重试');
      } finally {
        owner.saving = false;
        toggle.disabled = false;
      }
    });
    line.append(copy, toggle);
    card.append(line);
    if (status.resume.autoRelay) {
      const note = el('small', 'nx-status-empty', '额度耗尽时按接力顺序自动换号');
      card.append(note);
    }
    return card;
  }

  function accountRows(app, status) {
    const list = el('div', 'nx-account-list');
    for (const account of status.accounts || []) {
      const row = button('', 'nx-account-row');
      row.disabled = account.current || !!status.switching?.active;
      row.setAttribute('aria-current', String(!!account.current));
      const copy = el('span', 'nx-account-copy');
      copy.append(el('strong', '', account.name));
      const windows = (account.windows || []).map(window => `${window.label} ${Math.round(Number(window.remaining))}%`).join(' · ');
      copy.append(el('small', '', `${planLabel(account.plan)}${windows ? ' · ' + windows : ''}`));
      row.append(copy);
      if (account.current) row.append(el('span', 'nx-account-current', '当前'));
      else {
        row.addEventListener('click', () => confirmSwitch(app, account));
        row.append(el('span', 'nx-account-current', '切换'));
      }
      list.append(row);
    }
    if (!list.childElementCount) list.append(el('p', 'nx-status-empty', '这台电脑还没有可切换的账号'));
    return list;
  }

  function paint() {
    if (!panel) return;
    const {app, root, status} = panel;
    const view = el('div', 'nx-view');
    if (!root.querySelector('.nx-view') && !reducedMotion()) view.style.animation = 'nx-fade-in 260ms cubic-bezier(.22,.78,.24,1)';
    if (!status) {
      view.append(el('p', 'm-sheet-description', panel.error || '正在读取电脑上的账号与额度…'));
      if (panel.error) {
        const actions = el('div', 'nx-confirm-actions');
        actions.append(button('重新读取', 'm-primary', () => refresh()));
        view.append(actions);
      }
      root.replaceChildren(view);
      return;
    }
    const connection = el('div', 'nx-link');
    const dot = el('span', 'm-dot');
    dot.dataset.state = $('nativeConnectionDot')?.dataset.state || 'connecting';
    const label = el('span', '', $('nativeConnectionLabel')?.textContent || '连接中');
    connection.append(dot, label, el('span', 'nx-route', lane(app).label));
    view.append(connection);
    const current = status.current;
    const card = el('div', 'nx-status-card');
    const head = el('div', 'nx-status-head');
    head.append(el('div', 'nx-status-avatar', String((current?.name || '·').trim().charAt(0))));
    const identity = el('div', 'nx-status-identity');
    identity.append(el('strong', '', current?.name || '未读取到当前账号'));
    identity.append(el('small', '', current?.current === false ? '电脑上的当前账号' : '电脑当前使用的账号'));
    head.append(identity);
    head.append(el('span', 'nx-status-pill', planLabel(current?.plan)));
    card.append(head);
    const quotas = el('div', 'nx-quota');
    for (const window of current?.windows || []) quotas.append(quotaRow(window));
    if (!quotas.childElementCount) quotas.append(el('p', 'nx-status-empty', '额度暂不可用，电脑上会在下次查询后更新。'));
    card.append(quotas);
    if (status.switching?.active) {
      const switching = el('div', 'nx-switching');
      switching.append(el('span', 'm-dot'));
      switching.append(el('span', '', `正在切换到 ${status.switching.target || '目标账号'}${status.switching.phase ? ' · ' + status.switching.phase : ''}`));
      card.append(switching);
    }
    view.append(card);

    view.append(el('p', 'm-sheet-group', '快捷切号'));
    view.append(accountRows(app, status));

    view.append(el('p', 'm-sheet-group', '任务接续'));
    view.append(resumeCard(app, status));
    root.replaceChildren(view);
  }

  async function refresh() {
    if (!panel || panel.busy) return;
    const owner = panel;
    panel.busy = true;
    const wasSwitching = !!panel.status?.switching?.active;
    try {
      const status = await panel.app.api('/v1/nx/status', {scoped: false});
      if (owner !== panel) return;
      panel.status = status;
      panel.error = '';
      panel.lastFetch = Date.now();
      paint();
      if (wasSwitching && !status.switching?.active) {
        panel.app.toast('账号已切换，正在重新连接');
        panel.app.connect();
      }
    } catch (error) {
      if (owner !== panel) return;
      const code = error?.code;
      if (code === 'pairing_required' || code === 'device_account_mismatch') panel.status = null;
      panel.lastFetch = Date.now();
      panel.error = code === 'pairing_required' || code === 'device_account_mismatch'
        ? '这台手机的配对已失效，请重新配对后再查看。'
        : '暂时无法读取电脑上的账号与额度。';
      if (!panel.status) paint();
      else panel.app.toast(panel.error);
    } finally {
      owner.busy = false;
    }
  }

  function confirmSwitch(app, account) {
    const currentName = panel?.status?.current?.name;
    panel = null;
    stopClock();
    const root = app.sheet('切换账号');
    const view = el('div', 'nx-view');
    const current = currentName || '当前账号';
    view.append(el('p', 'm-sheet-description',
      `从「${current}」切换到「${account.name}」时，电脑会先保存当前快照，ChatGPT 会短暂退出再登录；手机上会自动重新连接。`));
    const actions = el('div', 'nx-confirm-actions');
    const back = () => openAccountSheet(app);
    const backButton = button('取消', 'm-secondary', back);
    const confirm = button('确认切换', 'm-primary', async () => {
      confirm.disabled = true;
      backButton.disabled = true;
      view.replaceChildren();
      const busy = el('div', 'nx-switching');
      busy.append(el('span', 'm-dot'));
      busy.append(el('span', '', `正在切换到 ${account.name}…`));
      view.append(busy);
      try {
        const result = await app.api('/v1/nx/accounts/switch', {method: 'POST', scoped: false, body: {id: account.id}});
        if (!view.isConnected) return;
        if (!result?.ok || result.accepted === false) {
          showSwitchError(view, account, result?.error || '电脑没有接受这次切换。', app);
          return;
        }
        app.toast(`正在切换到 ${account.name}`);
        await openAccountSheet(app);
      } catch (error) {
        showSwitchError(view, account, error?.code === 'pairing_required'
          ? '这台手机的配对已失效，请重新配对。' : '切换未完成，请在电脑上确认后重试。', app);
      }
    });
    actions.append(backButton, confirm);
    view.append(actions);
    root.append(view);
  }

  function showSwitchError(view, account, message, app) {
    view.replaceChildren();
    view.append(el('p', 'm-sheet-description', message));
    const actions = el('div', 'nx-confirm-actions');
    actions.append(button('返回', 'm-secondary', () => openAccountSheet(app)));
    actions.append(button('重试', 'm-primary', () => confirmSwitch(app, account)));
    view.append(actions);
  }

  async function openAccountSheet(app) {
    const root = app.sheet('账号与额度');
    panel = {app, root, status: panel?.status || null, error: '', busy: false, lastFetch: 0,
             wasSwitching: false};
    paint();
    startClock();
    await refresh();
  }

  /* ---------- connection sheet ------------------------------------------ */
  function factRow(label, value) {
    const row = el('div', 'nx-conn-row');
    row.append(el('span', '', label));
    row.append(el('strong', '', value));
    return row;
  }
  function augmentConnection(app) {
    const body = $('nativeSheetBody');
    const title = $('nativeSheetTitle');
    if (!body || !title || title.textContent !== '电脑连接' || body.querySelector('.nx-conn')) return;
    const card = el('div', 'nx-status-card nx-conn');
    const info = lane(app);
    card.append(factRow('主机名', app.hostName()));
    card.append(factRow('当前线路', info.label));
    card.append(factRow('地址', address()));
    card.append(factRow('状态', app.connected ? '已连接' : '正在重连'));
    body.prepend(card);
    const actions = el('div', 'nx-confirm-actions');
    actions.append(button('账号与额度', 'm-secondary', () => openAccountSheet(app)));
    actions.append(button('解除配对', 'm-secondary nx-danger-row', () => confirmUnpair(app)));
    body.append(actions);
  }
  function confirmUnpair(app) {
    const root = app.sheet('解除配对？');
    root.append(el('p', 'm-sheet-description', '再次连接时需要电脑上生成的新配对链接。'));
    const actions = el('div', 'nx-confirm-actions');
    actions.append(button('取消', 'm-secondary', () => app.settingsSheet()));
    actions.append(button('解除配对', 'm-primary', () => {
      try { app.draftSave(); } catch (_) {}
      try { localStorage.removeItem(DEVICE_KEY); } catch (_) {}
      app.token = '';
      app.device = null;
      try { app.resetContext(); } catch (_) {}
      app.showPair();
    }));
    root.append(actions);
  }

  /* ---------- prototype patches ----------------------------------------- */
  const originalToast = App.prototype.toast;
  App.prototype.toast = function (message) {
    measureDock();
    return originalToast.call(this, message);
  };

  const originalConnection = App.prototype.connectionSheet;
  App.prototype.connectionSheet = function () {
    originalConnection.call(this);
    augmentConnection(this);
  };

  const originalSettings = App.prototype.settingsSheet;
  App.prototype.settingsSheet = function () {
    originalSettings.call(this);
    const body = $('nativeSheetBody');
    const title = $('nativeSheetTitle');
    if (!body || !title || title.textContent !== '设置' || body.querySelector('.nx-settings-account')) return;
    const row = button('', 'm-sheet-row m-settings-row nx-settings-account');
    const copy = el('span', '', '账号与额度');
    copy.append(el('small', '', '额度 · 切号 · 续跑'));
    row.append(copy);
    row.append(el('span', 'nx-account-current', '查看'));
    row.addEventListener('click', () => openAccountSheet(this));
    const first = body.querySelector('.m-settings-row');
    if (first) first.after(row); else body.prepend(row);
  };

  const originalClose = App.prototype.closePanel;
  App.prototype.closePanel = function () {
    stopClock();
    panel = null;
    return originalClose.apply(this, arguments);
  };

  const originalPair = App.prototype.showPair;
  App.prototype.showPair = function () {
    stopClock();
    panel = null;
    return originalPair.apply(this, arguments);
  };

  /* ---------- offline preview answers ----------------------------------- */
  if (exported.PreviewAPI) {
    const originalRequest = exported.PreviewAPI.prototype.request;
    exported.PreviewAPI.prototype.request = function (path, options = {}) {
      if (path === '/v1/nx/status') return Promise.resolve(previewStatus());
      if (path === '/v1/nx/accounts/switch') {
        const wanted = options.body?.id;
        const target = previewState.accounts.find(account => account.id === wanted);
        if (!target) return Promise.resolve({ok: false, error: '账号不存在，请刷新列表'});
        previewState.currentId = target.id;
        return Promise.resolve({ok: true, accepted: true, target: target.name,
                                switching: {active: false, phase: '', target: null}});
      }
      if (path === '/v1/nx/resume/toggle') {
        previewState.resume.enabled = options.body?.enabled === true;
        return Promise.resolve({ok: true, enabled: previewState.resume.enabled});
      }
      return originalRequest.call(this, path, options);
    };
  }

  /* ---------- install --------------------------------------------------- */
  function install(app) {
    if (app.__nxLayer) return;
    app.__nxLayer = true;
    enhancePair(app);
    const entry = button('', 'nx-entry', () => openAccountSheet(app));
    entry.setAttribute('aria-label', '账号与额度');
    entry.setAttribute('aria-haspopup', 'dialog');
    entry.innerHTML = '<svg width="23" height="23" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><circle cx="12" cy="8" r="3.5"/><path d="M4.5 20c.4-7.6 14.6-7.6 15 0"/></svg>';
    $('nativeMenu')?.after(entry);
    measureDock();
    window.addEventListener('resize', measureDock);
    window.visualViewport?.addEventListener('resize', measureDock);
    window.visualViewport?.addEventListener('scroll', measureDock, {passive: true});
    const chat = $('nativeChat');
    chat?.addEventListener('scroll', measureDock, {passive: true});
    document.documentElement.dataset.nxLayer = 'ready';
  }
  const start = () => {
    const app = window.nativeRemoteApp;
    if (app) return install(app);
    document.addEventListener('DOMContentLoaded', () => {
      const later = window.nativeRemoteApp;
      if (later) install(later);
    }, {once: true});
  };
  start();
})();