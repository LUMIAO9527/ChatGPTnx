(() => {
  const map = new Map();
  function phrases(text, ...codes) {
    for (const code of [text, ...codes]) map.set(code.toLowerCase(), text);
  }

  phrases('正在刷新', 'refresh_in_progress');
  phrases('操作进行中', 'busy', 'bridge_busy', 'operation_in_progress', 'maintenance_in_progress',
    'account_operation_busy', 'lock_busy', '账号正在使用，请稍后重试', '已在重新登录流程中',
    'credential store is busy; retry after the current operation finishes', 'update operation is busy');
  phrases('请求超时', 'timeout', 'timeouterror', 'timed_out', 'connection_timeout', '请求超时，正在重试…', '连接电脑超时，正在重试…');
  phrases('网络异常', 'network', 'networkerror', 'network_error', 'network_unavailable', 'offline',
    'connection_error', 'connect_failed', 'transport_error', 'failed to fetch', 'load failed',
    'networkerror when attempting to fetch resource.', 'network request failed');
  phrases('登录已失效', 'unauthorized', 'reauth_required', 'invalid_login', '请重新登录');
  phrases('重新扫码', '连接已失效，请重新扫码', '请重新扫码连接', '连接已失效或被拒绝，请重新扫码');
  phrases('权限不足', 'forbidden', 'permission_denied', 'access_denied', 'readonly', 'notallowederror');
  phrases('状态已变化', 'conflict', 'identity_changed', '状态已变化，请刷新');
  phrases('状态读取超时，请刷新', 'bridge_timeout');
  phrases('操作结果待确认，请刷新状态', 'bridge_result_unknown');
  phrases('请选择二维码图片，或按 Ctrl+V 粘贴', 'qr_clipboard_empty');
  phrases('无法读取剪贴板，请按 Ctrl+V 粘贴', 'qr_clipboard_denied');
  phrases('图片过大，请裁剪二维码后重试', 'qr_image_too_large');
  phrases('未识别到验证器二维码，请换一张清晰图片', 'qr_not_recognized');
  phrases('无法读取图片，请选择 PNG 或 JPEG', 'qr_invalid_image', 'qr_picker_failed');
  phrases('每次最多选择 50 张图片', 'qr_too_many');
  phrases('操作已取消', 'cancelled', 'canceled', 'aborterror');
  phrases('暂时锁定', 'locked', 'store_locked', 'vault_locked');
  phrases('账号不存在', 'account_not_found', '账号不在清单中');
  phrases('内容不存在', 'not_found');
  phrases('凭据格式有误', 'invalid_credential', 'invalid_snapshot');
  phrases('凭据读取失败', 'credential_unreadable');
  phrases('凭据未保存', 'missing_snapshot');
  phrases('账号信息有误', 'invalid_account');
  phrases('快捷键无效', 'invalid_shortcut');
  phrases('快捷键已占用', 'shortcut_in_use');
  phrases('账号已保存', 'already_saved');
  phrases('已达绑定上限', 'account_limit');
  phrases('本地连接中断', 'bridge_error', 'bridge_destroyed', 'bridge_unavailable',
    'bridge_not_ready', 'ui_unavailable', '本地接口尚未就绪或版本不匹配');
  phrases('电脑离线', '电脑暂时离线', '电脑暂时不可用，正在重连…');
  phrases('连接已断开', '已断开连接');
  phrases('操作待确认', '操作结果待核实', '操作结果待核实，请在电脑上确认');
  phrases('请求过多', 'rate_limited');
  phrases('内容过大', 'request_too_large', 'response_too_large');
  phrases('数据格式异常', 'schema');
  phrases('文件写入失败', 'state_write_failed', '文件写入被拒绝，请检查权限后重试');
  phrases('文件被占用', '保存失败，文件暂时被占用', '模拟：凭据文件被占用，仍保留原账号。');
  phrases('额度保存失败', '本次额度未能保存，重启后请重新刷新');
  phrases('备份密码错误', '密码不正确，请重新输入。');
  phrases('密码错误或备份损坏', '备份密码错误或文件已损坏',
    '密码不正确或备份文件已损坏，请检查后重试');
  phrases('密码不一致', '两次输入的密码不一致。');
  phrases('刷新失败', '刷新失败，请重试', '额度查询失败', '查询失败');
  phrases('部分刷新失败', '部分账号未能完成查询');
  phrases('验证未完成', '验证未完成，请重试');
  phrases('账号库不可用', 'store_unavailable', 'accounts_unavailable', 'vault_unavailable', 'vault');
  phrases('归档不可用', 'archive_unavailable', 'invalid_archive', 'unsafe_archive');
  phrases('归档失败', 'archive_move_failed', 'cannot_remove');
  phrases('保存失败', 'save_failed', 'encrypt_failed', 'order_failed');
  phrases('读取失败', 'read_failed', 'state_read_failed');
  phrases('导入失败', 'import_failed');
  phrases('路径不可用', 'unsafe_path', 'invalid_folder', 'invalid_filename');
  phrases('需要初始设置', 'setup_required');
  phrases('控制已暂停', 'remote_input_paused', 'remote_input_cleanup_incomplete');
  phrases('二维码不可用', 'qr_unavailable');
  phrases('切换失败', 'switch_rejected');
  phrases('账号切换未完成');
  phrases('切换未完成，请先恢复账号', 'recovery_needed', '上次账号切换未完成；已保留恢复记录，请先人工恢复');
  phrases('目标账号凭据不可用，请重新登录', 'invalid_target');
  phrases('桌面端仍有任务，稍后切换');
  phrases('状态已变化，切换已取消');
  phrases('桌面端未能重启，切换未完成');
  phrases('桌面端未能退出，切换未完成');
  phrases('接续设置失败', 'resume_readback_mismatch');
  phrases('剪贴板为空', '剪贴板里没有文字', '没有可复制的内容');
  phrases('文件选择失败', 'file_dialog_unavailable');
  phrases('未找到 Codex CLI', 'codex_missing');
  phrases('无法打开登录窗口', 'browser', 'browser_launch_failed', 'browser_open_failed',
    'open_login_browser_failed', 'login_window_failed');
  phrases('下载登录组件失败', 'codex_download');
  phrases('下载超时，请重试', 'codex_download_timeout');
  phrases('请检查网络后重试', 'codex_download_network');
  phrases('请检查磁盘空间和写入权限', 'codex_download_disk');
  phrases('组件校验失败，请重新下载', 'codex_download_verification');
  phrases('组件超过大小限制，请稍后重试', 'codex_download_size');
  phrases('暂无适用组件，请稍后重试', 'codex_download_release');
  phrases('已取消下载官方登录组件', 'codex_download_cancelled');
  phrases('无法打开桌面端登录', 'desktop_login', 'desktop_login_failed');
  phrases('登录目录不可用', 'isolated_root');
  phrases('登录地址无效', 'invalid_url');
  phrases('登录进程不可用', 'login_process');
  phrases('登录未完成', 'login_start', 'login_failed');
  phrases('重登其他账号', 'identity_mismatch', '登录的账号与目标账号不一致');
  phrases('需要重新配对', 'pair_expired', 'pair_invalid');
  phrases('请允许麦克风', 'not-allowed');
  phrases('语音服务不可用', 'service-not-allowed');
  phrases('未听到语音', 'no-speech');
  phrases('语音已取消', 'aborted');
  phrases('麦克风不可用', 'audio-capture');

  const informational = new Set(['正在刷新', '操作进行中', '操作已取消']);

  function failure(value, fallback = '操作失败') {
    const detail = typeof value === 'string' ? value :
      value?.error?.message ?? value?.error ?? value?.err ?? value?.message;
    for (const candidate of [value?.error_code, value?.code, value?.error?.code, detail, value?.name]) {
      if (typeof candidate !== 'string') continue;
      const key = candidate.trim().toLowerCase().replace(/^(?:typeerror|error):\s*/, '');
      if (map.has(key)) return map.get(key);
      if (/^invalid_[a-z0-9_]+$/.test(key)) return '输入有误';
    }
    // Untrusted messages may contain private paths or credentials. Log only
    // the fact that a diagnostic was suppressed, without copying its payload.
    if (detail) console.debug('[ChatGPTnx] Unmapped notification diagnostic');
    return fallback;
  }

  const progressLabels = new Set([
    '等待登录','等待桌面端登录','等待重新登录','正在验证账号','准备中','更新中',
    '正在刷新账号状态…','正在刷新用量…','正在刷新用量和额度…','正在更新个人用量',
    '保存当前快照 · 正在接力','正在恢复目标账号快照','正在保存账号快照',
    '正在处理…','读取用量…','自动读取会员信息','正在打开登录窗口','正在恢复…',
    '正在下载官方登录组件…','正在取消下载…'
  ]);

  function progress(value, fallback) {
    if (typeof value !== 'string' || !value) return fallback;
    if (progressLabels.has(value) || /^正在读取额度 \d+\/\d+$/.test(value)) return value;
    return failure(value,fallback);
  }

  globalThis.NXNotifications = Object.freeze({failure, progress,
    tone: text => informational.has(text) ? 'neutral' : 'error'});
})();
