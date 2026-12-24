/* Account credentials and local authenticator views. */
'use strict';
window.NXVault = (() => {
  function find(data, email) {
    return (data.vault || []).find(entry =>
      entry && entry.email.toLowerCase() === String(email || '').toLowerCase()) || null;
  }

  function stateText(entry) {
    if (!entry) return '未保存';
    const password = !!entry.has_password, secret = !!entry.has_secret;
    if (password && secret) return '已保存';
    return password || secret ? '待补全' : '未保存';
  }

  function secondsLeft(expiresAt, now) {
    const seconds = Math.ceil(Number(expiresAt) - now);
    return seconds > 0 && seconds <= 30 ? seconds : 0;
  }

  function codeWindow(entry, now = Date.now() / 1000) {
    const remain = secondsLeft(entry?.code_expires_at, now);
    const code = entry?.code;
    return remain && typeof code === 'string' && /^[0-9]{6}$/.test(code) ? {code, remain} : null;
  }

  function updateCountdown(root) {
    const row = root.querySelector('.vault-verifier[data-code-expires-at]');
    if (!row) return true;
    const remain = secondsLeft(row.dataset.codeExpiresAt, Date.now() / 1000);
    const label = row.querySelector('.vault-remain');
    const code = row.querySelector('.vault-code');
    if (!remain) {
      row.removeAttribute('data-code-expires-at');
      code.textContent = '······';
      code.classList.remove('danger');
      label.remove();
      row.querySelector('[data-code-copy]').disabled = true;
      return false;
    }
    label.textContent = remain + 's';
    label.classList.toggle('danger', remain <= 5);
    code.classList.toggle('danger', remain <= 5);
    return true;
  }

  function codeText(entry, code = codeWindow(entry)?.code) {
    if (!entry?.has_secret) return '未绑定';
    return code ? code.slice(0, 3) + ' ' + code.slice(3) : '······';
  }

  function summary(c, email) {
    return {text: stateText(find(c.data, email)), tone: ''};
  }

  function editor(c) {
    return `<label class="form-row vault-line credential-field" for="vault-password">
      <span class="vault-label">密码</span>
      <input class="field field--inline field--regular" id="vault-password" type="password"
        value="${c.esc(c.ui.vaultEditor.password)}" placeholder="账号当前密码"
        aria-describedby="credential-error" autocomplete="off" spellcheck="false">
    </label>`;
  }

  function credentialDetails(c, account, manage=true, joined=false) {
    const {data, ui, esc, icon, actionButton} = c;
    const entry = find(data, account.email);
    const bindingActive = manage && ui.binding?.email === account.email;
    const pending = bindingActive ? window.NXBinding.preview(ui.binding, data) : null;
    const verifier = pending ? {...pending, has_secret: true} : entry;
    const editorState = manage && ui.vaultEditor?.email === account.email ? ui.vaultEditor : null;
    const editing = !!editorState;
    const revealing = ui.vaultReveal?.email === account.email;
    const tool = (action, symbol, label, attrs = '') => actionButton({
      action, content: icon(symbol), label, title: label, size: 'small',
      iconOnly: true, className: 'tool', attrs: `data-email="${esc(account.email)}" ${attrs}`
    });
    const copy = (field, attrs = '') => tool('vault-copy', 'copy',
      '复制' + {email: '邮箱', password: '密码', code: '验证码'}[field],
      `data-value="${field}" ${attrs}`);
    const pendingMark = (action, label, attrs = '') => actionButton({
      action, content: '待补全', label, size: 'small', className: 'secondary vault-pending', attrs
    });
    let password;
    if (editing) {
      password = editor(c);
    } else {
      const edit = !manage ? '' : entry?.has_password
        ? tool('vault-edit', 'edit', '更新本机密码记录')
        : pendingMark('vault-edit', '录入密码，补全登录资料', `data-email="${esc(account.email)}"`);
      const value = entry?.has_password
        ? `<div class="vault-value-slot${revealing ? ' is-revealed' : ''}">
            <button type="button" class="vault-value control--embedded mono" data-action="vault-reveal"
              data-email="${esc(account.email)}" aria-label="${revealing ? '隐藏密码' : '显示密码'}">
              <strong>${esc(revealing ? ui.vaultReveal.value : '••••••••')}</strong>
            </button></div>${edit}${copy('password')}`
        : manage ? edit : '<strong>未保存</strong>';
      password = `<div class="form-row vault-line"><span class="vault-label">密码</span>${value}</div>`;
    }
    const live = codeWindow(verifier);
    const expiring = live && live.remain <= 5;
    const remaining = live
      ? `<small class="vault-remain${expiring ? ' danger' : ''}">${live.remain}s</small>` : '';
    const codeAttrs = live ? 'data-code-copy' : 'data-code-copy disabled';
    const bindingAction = bindingActive ? 'binding-cancel' : 'vault-import-authenticator';
    const bindingAttrs = `aria-expanded="${bindingActive}" aria-controls="account-binding-form"
        ${bindingActive && ui.binding.busy ? 'disabled' : ''}`;
    const replacement = manage && entry?.has_secret
      ? tool(bindingAction, bindingActive ? 'close' : 'edit',
          bindingActive ? '收起验证器绑定' : '重新绑定 2FA', bindingAttrs)
      : '';
    const authenticator = verifier?.has_secret
      ? remaining + replacement + (pending ? tool('binding-copy', 'copy', '复制验证码', codeAttrs) : copy('code', codeAttrs))
      : !manage ? '' : pendingMark(bindingAction, bindingActive ? '收起验证器绑定' : '绑定验证器，补全 2FA',
          `data-email="${esc(account.email)}" ${bindingAttrs}`);
    const codeCell = verifier?.has_secret
      ? `<strong class="mono vault-code${expiring ? ' danger' : ''}">${esc(codeText(verifier, live?.code || ''))}</strong>`
      : manage ? '' : '<strong class="mono vault-code">未绑定</strong>';
    const actions = editing ? `<div class="vault-inline-actions">${actionButton({
        action: 'vault-cancel', content: '取消', size: 'large', className: 'secondary',
        attrs: editorState.saving ? 'disabled' : ''
      })}${actionButton({
        action: 'vault-save', content: '保存', size: 'large', tone: 'primary',
        attrs: editorState.saving || !editorState.password ? 'disabled' : ''
      })}</div><span id="credential-error" class="field-feedback" role="alert"></span>` : '';
    const binding = bindingActive ? `<div id="account-binding-form" class="binding-inline">${window.NXBinding.content(c)}</div>` : '';
    return `<div id="vault-details" class="vault-details${joined ? ' form-list--joined' : ''}${editing ? ' credential-editor' : ''}"
        role="region" aria-label="密码与 2FA">
      <div class="form-row vault-line"><span class="vault-label">邮箱</span>
        <strong class="mono" title="${esc(account.email)}">${esc(account.email)}</strong>${copy('email')}</div>
      ${password}
      <div class="form-row vault-line vault-verifier" ${live ? `data-code-expires-at="${esc(verifier.code_expires_at)}"` : ''}><span class="vault-label">2FA</span>
        ${codeCell}${authenticator}</div>
      ${actions}${binding}</div>`;
  }

  function row(c, account, manage=true) {
    const {ui, data, esc, icon} = c;
    const expanded = ui.vaultExpanded.has(account.email);
    const entry = find(data, account.email);
    const body = expanded ? credentialDetails(c, account, manage) : '';
    const state = stateText(entry);
    return `<div class="detail-vault detail-item control-container${expanded ? ' is-open' : ''}"
        data-disclosure="vault:${esc(account.email)}">
      <button class="detail-line detail-action vault-summary control-header surface-flat" data-action="toggle-vault"
        data-email="${esc(account.email)}" aria-expanded="${expanded}" aria-controls="vault-details">
        <span>密码与 2FA</span><span class="right"><strong${state === '待补全' ? ' class="vault-pending-text"' : ''}>${esc(state)}</strong>${icon('chevron')}</span>
      </button>${body}</div>`;
  }

  function readDelivery(text) {
    const fields = {email:'', password:'', material:''};
    const source = text.trim();
    const labels = {邮箱:'email',账号:'email',email:'email',g密码:'password',密码:'password',
      password:'password',pwd:'password','2fa':'material','2fa密钥':'material',密钥:'material',
      totp:'material',secret:'material'};
    const markers = [...source.matchAll(/(?:^|\s+)(邮箱|账号|email|g[ \t]*密码|密码|password|pwd|2fa(?:[ \t]*密钥)?|密钥|totp|secret)[ \t]*[:：]/gi)];
    let problem = '';
    if (markers[0]?.index === 0) {
      const seen = new Set();
      for (const [index, marker] of markers.entries()) {
        const key = labels[marker[1].replace(/[ \t]/g,'').toLowerCase()];
        if (seen.has(key)) { problem = '资料格式无法识别'; continue; }
        const value = source.slice(marker.index + marker[0].length, markers[index + 1]?.index).trim();
        const [first, ...extra] = value.split(/\r\n?|\n/);
        if (extra.some(line => line.trim())) problem = '资料格式无法识别';
        fields[key] = first.trim();
        seen.add(key);
      }
    } else if (!/[\r\n]/.test(source)) {
      const separator = source.match(/-{4,}|\||\t+/)?.[0];
      const parts = separator ? source.split(separator) : [source];
      fields.email = parts[0].trim();
      if (parts.length <= 3) {
        fields.password = parts[1] ?? '';
        fields.material = (parts[2] ?? '').trim();
      } else problem = '密码与密钥的分隔符不明确';
    }
    if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(fields.email)) {
      fields.email = '';
      problem = '邮箱无效';
    }
    if (!fields.password) problem ||= '缺少密码';
    return {fields, problem, original:text};
  }

  function addForm(draft, esc, locked) {
    const inputs = [['email','邮箱','text','输入邮箱地址'],['password','密码','password','输入密码'],['material','2FA 密钥','password','填入链接或配对密钥']];
    return '<fieldset class="add-fields" aria-label="登录资料" '+(locked?'disabled':'')+'>'+inputs.map(([key,label,type,placeholder]) =>
      '<label class="form-row"><span>'+label+'</span><input placeholder="'+placeholder+'" class="field field--inline field--regular" id="add-'+key+'" type="'+type+'" autocomplete="off" spellcheck="false"></label>').join('') + '</fieldset>' +
      (draft.problem && draft.original ? '<div class="add-original"><p role="status">'+esc(draft.problem)+
        '</p><pre class="field" tabindex="0" aria-label="粘贴原文">\n'+esc(draft.original)+'</pre></div>' : '');
  }
  function imports(c) {
    const batch = `<div class="vault-import"><textarea class="field" id="vault-import" rows="3"
        spellcheck="false" aria-label="账号密码" placeholder="邮箱----密码">${c.esc(c.ui.vaultDraft || '')}</textarea>
      <p class="credential-hint">每行一个账号</p>${c.actionButton({
        action: 'vault-import', content: '导入', size: 'large', tone: 'primary',
        attrs: (c.ui.vaultDraft || '').trim() ? '' : 'disabled'
      })}</div>`;
    return window.NXSettingsContent.disclosure(c, 'credential-import', '导入账号密码', batch);
  }

  return {find, stateText, codeText, codeWindow, updateCountdown, summary, row, credentialDetails, editor, imports, readDelivery, addForm};
})();
