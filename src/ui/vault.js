/* Account credentials and local authenticator views. */
'use strict';
window.NXVault = (() => {
  function find(data, email) {
    return (data.vault || []).find(entry =>
      entry && entry.email.toLowerCase() === String(email || '').toLowerCase()) || null;
  }

  function stateText(entry) {
    return entry && (entry.has_password || entry.has_secret) ? '已保存' : '未保存';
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
    return `<label class="vault-line credential-field" for="vault-password">
      <span class="vault-label">密码</span>
      <input class="field" id="vault-password" type="password"
        value="${c.esc(c.ui.vaultEditor.password)}" placeholder="账号当前密码"
        aria-describedby="credential-error" autocomplete="off" spellcheck="false">
    </label>`;
  }

  function credentialDetails(c, account, manage=true) {
    const {data, ui, esc, icon, actionButton} = c;
    const entry = find(data, account.email);
    const bindingActive = ui.binding?.email === account.email;
    const pending = bindingActive ? window.NXBinding.preview(ui.binding, data) : null;
    const verifier = pending ? {...pending, has_secret: true} : entry;
    const editorState = ui.vaultEditor?.email === account.email ? ui.vaultEditor : null;
    const editing = !!editorState;
    const revealing = ui.vaultReveal?.email === account.email;
    const tool = (action, symbol, label, attrs = '') => actionButton({
      action, content: icon(symbol), label, title: label, size: 'small',
      iconOnly: true, className: 'tool', attrs: `data-email="${esc(account.email)}" ${attrs}`
    });
    const copy = (field, attrs = '') => tool('vault-copy', 'copy',
      '复制' + {email: '邮箱', password: '密码', code: '验证码'}[field],
      `data-value="${field}" ${attrs}`);
    let password;
    if (editing) {
      password = editor(c);
    } else {
      const edit = !manage ? '' : entry?.has_password
        ? tool('vault-edit', 'edit', '更新本机密码记录')
        : actionButton({
            action: 'vault-edit', content: '录入', label: '保存账号密码到 NX',
            size: 'small', className: 'secondary', attrs: `data-email="${esc(account.email)}"`
          });
      const value = entry?.has_password
        ? `<div class="vault-value-slot${revealing ? ' is-revealed' : ''}">
            <button type="button" class="vault-value control--embedded mono" data-action="vault-reveal"
              data-email="${esc(account.email)}" aria-label="${revealing ? '隐藏密码' : '显示密码'}">
              <strong>${esc(revealing ? ui.vaultReveal.value : '••••••••')}</strong>
            </button></div>${edit}${copy('password')}`
        : `<strong>未保存</strong>${edit}`;
      password = `<div class="vault-line"><span class="vault-label">密码</span>${value}</div>`;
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
      : !manage ? '' : actionButton({
          action: bindingAction,
          content: bindingActive ? '收起' : '绑定', size: 'small', className: 'secondary',
          attrs: `data-email="${esc(account.email)}" ${bindingAttrs}`
        });
    const actions = editing ? `<div class="vault-inline-actions">${actionButton({
        action: 'vault-cancel', content: '取消', size: 'large', className: 'secondary',
        attrs: editorState.saving ? 'disabled' : ''
      })}${actionButton({
        action: 'vault-save', content: '保存', size: 'large', tone: 'primary',
        attrs: editorState.saving || !editorState.password ? 'disabled' : ''
      })}</div><span id="credential-error" class="field-feedback" role="alert"></span>` : '';
    const binding = bindingActive ? `<div id="account-binding-form" class="binding-inline">${window.NXBinding.content(c)}</div>` : '';
    return `<div id="vault-details" class="vault-details${editing ? ' credential-editor' : ''}"
        role="region" aria-label="密码与 2FA">
      <div class="vault-line"><span class="vault-label">邮箱</span>
        <strong class="mono" title="${esc(account.email)}">${esc(account.email)}</strong>${copy('email')}</div>
      ${password}
      <div class="vault-line vault-verifier" ${live ? `data-code-expires-at="${esc(verifier.code_expires_at)}"` : ''}><span class="vault-label">2FA</span>
        <strong class="mono vault-code${expiring ? ' danger' : ''}">${esc(codeText(verifier, live?.code || ''))}</strong>${authenticator}</div>
      ${actions}${binding}</div>`;
  }

  function row(c, account) {
    const {ui, data, esc, icon} = c;
    const expanded = ui.vaultExpanded.has(account.email);
    const entry = find(data, account.email);
    const body = expanded ? credentialDetails(c, account) : '';
    return `<div class="detail-vault detail-item control-container${expanded ? ' is-open' : ''}"
        data-disclosure="vault:${esc(account.email)}">
      <button class="detail-line detail-action vault-summary control-header" data-action="toggle-vault"
        data-email="${esc(account.email)}" aria-expanded="${expanded}" aria-controls="vault-details">
        <span>密码与 2FA</span><span class="right"><strong>${esc(stateText(entry))}</strong>${icon('chevron')}</span>
      </button>${body}</div>`;
  }

  function readDelivery(text) {
    const fields = {email:'', password:'', material:''};
    const lines = text.trim().split(/\r?\n/).filter(line => line.trim());
    let problem = '';
    if (lines.length === 1 && !/^(邮箱|账号|email)\s*[:：]/i.test(lines[0])) {
      const separator = lines[0].match(/-{4,}|\||\t+/)?.[0];
      const parts = separator ? lines[0].split(separator) : [lines[0]];
      fields.email = parts[0].trim();
      if (parts.length <= 3) {
        fields.password = parts[1] ?? '';
        fields.material = (parts[2] ?? '').trim();
      } else problem = '分隔符有歧义，请核对密码和密钥。';
    } else {
      const labels = {邮箱:'email',账号:'email',email:'email',密码:'password',password:'password',
        '2fa':'material','2fa密钥':'material',密钥:'material',totp:'material'};
      const seen = new Set();
      for (const line of lines) {
        const match = line.match(/^\s*([^:：]+?)\s*[:：][ \t]?(.*)$/);
        const key = match && labels[match[1].replace(/\s/g,'').toLowerCase()];
        if (!key || seen.has(key)) { problem = '部分内容无法识别，请核对以下字段。'; continue; }
        fields[key] = key === 'password' ? match[2] : match[2].trim();
        seen.add(key);
      }
    }
    if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(fields.email)) {
      fields.email = '';
      problem = '请填写账号邮箱。';
    }
    if (!fields.password) problem ||= '请填写账号密码。';
    return {fields, problem, original:text};
  }

  function addForm(draft, esc, locked) {
    const inputs = [['email','邮箱','text','输入邮箱地址'],['password','密码','password','输入密码'],['material','2FA 密钥','password','选填']];
    return '<fieldset class="add-fields" aria-label="登录资料" '+(locked?'disabled':'')+'>'+inputs.map(([key,label,type,placeholder]) =>
      '<label><span>'+label+'</span><input placeholder="'+placeholder+'" class="field" id="add-'+key+'" type="'+type+'" autocomplete="off" spellcheck="false"></label>').join('') +
      (draft.problem && draft.original ? '<details><summary>查看粘贴原文</summary><pre>'+esc(draft.original)+'</pre></details>' : '')+'</fieldset>';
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
