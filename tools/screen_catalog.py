"""One inventory feeds the live explorer, screenshot capture and route-coverage tests.

Cases cover maintained routes and explicit decision/feedback states, not the
Cartesian product of all possible values. Native Windows surfaces are separate.
"""
from urllib.parse import urlencode

CASES = []
def add(group, key, label, *, route=None, scenario=None, steps=None, note='', **params):
    query={}
    if route:query['open']=route
    if scenario:query['scenario']=scenario
    query.update(params)
    CASES.append(dict(id=key,group=group,label=label,route=route or 'home',query=urlencode(query),steps=steps or [],note=note))

def click(action, **extra):return {'click':f'[data-action="{action}"]',**extra}
def selector(value, **extra):return {'click':value,**extra}

G='01 · 首次使用与连接'
add(G,'first-location','首次引导 · 选择程序文件夹',scenario='first-location',note='首次启动先选程序文件夹；推荐 D:\\ChatGPTnx，点击位置卡片可更换。')
add(G,'first-location-single','首次引导 · 继续使用当前位置',scenario='first-location-single')
add(G,'first-run','首次引导 · 桌面未启动',scenario='first-run',note='全屏流程；不显示空账号列表。')
add(G,'first-waiting','首次引导 · 等待登录',scenario='first-waiting')
add(G,'first-account','首次引导 · 检测到账号',scenario='empty')
add(G,'first-saving','首次引导 · 保存中',scenario='first-saving')
add(G,'first-failed','首次引导 · 保存失败',scenario='first-failed',note='报错后不再显示“查看原因”，改为按实际错误（写盘/加密/凭据更新）给两步处理提示。')
add(G,'connection-error','首次引导 · 连接中断',scenario='connection-error',note='连接错误合并到首次引导；没有独立错误页，也不显示重复错误卡片。')

G='02 · 首页'
for key,label,sc in [('home','首页 · 常规',None),('home-single','首页 · 一个账号','single-account'),('home-three','首页 · 三个账号','three-accounts'),('home-four','首页 · 四个账号','four-accounts'),('home-many','首页 · 14 个账号','many'),('home-long-names','首页 · 长名称','long-names'),('home-error','首页 · 操作失败','error-home'),('home-stale','首页 · 缓存过期','stale'),('home-expired','首页 · 已到重置时间','expired'),('home-no-relay','首页 · 无可用接力账号','no-relay'),('home-desktop-off','首页 · 桌面未运行','chatgpt-off'),('home-exhausted','首页 · 已耗尽且自动接力关闭','week-exhausted-auto-off'),('home-refreshing','首页 · 正在刷新','refreshing'),('home-resuming','首页 · 接续进行中','resume-progress'),('home-waiting','首页 · 等待账号恢复','resume-waiting'),('home-failed','首页 · 接续失败','resume-failed')]:add(G,key,label,scenario=sc)

add('02 · 首页','remote-connection','远程连接 · 已配对设备',route='remote')
add('02 · 首页','remote-routes','远程连接 · 连接方式',route='remote',
    steps=[{'waitFor':'.remote-qr-image'}],note='线路用滑块选择，每项带 6px 实时状态圆点。')
add('02 · 首页','remote-private-auto','远程连接 · 私网未开启扫码',route='remote',
    steps=[selector('[data-action="remote-mode"][data-value="tailscale"]')])
add('02 · 首页','remote-pairing','远程连接 · 私网扫码配对',route='remote',private='manual',
    steps=[selector('[data-action="remote-mode"][data-value="tailscale"]')])
add('02 · 首页','remote-pairing-wifi','远程连接 · 局域网配对',route='remote',
    steps=[selector('[data-action="remote-mode"][data-value="wifi"]')],
    note='Wi-Fi 使用 HTTP 明文，仅限可信局域网。')
add('02 · 首页','remote-pairing-expired','远程连接 · 配对码过期',route='remote',private='manual',
    steps=[selector('[data-action="remote-mode"][data-value="tailscale"]'),
           {'simulate':'expire-pair'},{'waitFor':'.remote-qr-card[data-expired="true"]','wait':260}],
    note='归零后覆盖毛玻璃遮罩，点击即可刷新。')
add('02 · 首页','remote-device-rename','远程连接 · 重命名确认',route='remote',
    steps=[selector('[data-action="remote-rename"]')])
add('02 · 首页','remote-device-remove','远程连接 · 移除确认',route='remote',
    steps=[selector('[data-action="remote-revoke"]')])
add('02 · 首页','remote-paused','远程连接 · 已暂停',route='remote',
    steps=[selector('.sheet-head [data-action="remote-toggle"]')])

G='03 · 账号详情'
add('02 · 首页','home-update-available','首页 · 发现更新',scenario='update-available')
add('02 · 首页','home-update-dismissed','首页 · 收起更新提醒',scenario='update-available',steps=[click('dismiss-status')])
add('02 · 首页','home-connection-lost','首页 · 连接中断保留已有内容',steps=[{'simulate':'disconnect-service'}],note='保留已加载账号，只显示一处重新连接提示。')
for key,label,sc,params in [
 ('detail','详情 · 当前账号',None,{}),('detail-other','详情 · 其他账号',None,{'email':'backup@example.com'}),
 ('detail-pro','详情 · Pro 单额度窗口',None,{'email':'studio@example.com'}),
 ('detail-credits','详情 · Credits 余额','detail-dense',{}),('detail-credits-zero','详情 · Credits 为零','credits-zero',{}),
 ('detail-credits-unlimited','详情 · Credits 不限额','credits-unlimited',{}),('detail-credits-invalid','详情 · Credits 数据异常','credits-invalid',{}),('detail-credits-precise','详情 · Credits 精度','credits-precise',{}),
 ('detail-expanded','详情 · 重置次数展开',None,{'expand':'reset'}),('detail-zero-resets','详情 · 无可用重置次数','banked-zero',{'expand':'reset'}),('detail-unknown-resets','详情 · 重置次数未提供','banked-unknown',{'expand':'reset'}),('detail-partial-resets','详情 · 部分重置详情','banked-partial',{'expand':'reset'}),('detail-many-resets','详情 · 八条重置详情','banked-many',{'expand':'reset'}),
 ('detail-three-resets','详情 · 三条重置次数','banked-three',{'expand':'reset'}),('detail-five-resets','详情 · 五条重置次数','banked-five',{'expand':'reset'}),('detail-six-resets','详情 · 六条重置次数','banked-six',{'expand':'reset'}),
 ('detail-manual-date','详情 · 手工记录到期日','membership-manual',{}),('detail-no-date','详情 · 默认会员到期日','member-none',{}),
 ('detail-timeout','详情 · 查询超时','detail-timeout',{}),('detail-reauth','详情 · 需要重新登录','reauth',{'email':'remote@example.com'}),
 ('detail-missing','详情 · 登录快照缺失','detail-missing',{}),('detail-unsupported','详情 · 查询接口不支持','detail-schema',{})]:add(G,key,label,route='detail',scenario=sc,**params)
add(G,'detail-picked','详情 · 已指定为下一棒',route='detail',email='backup@example.com',steps=[click('pick')])
add(G,'detail-recovery','详情 · 额度为零时预约接力',route='detail',email='work-02@example.com',scenario='relay-exhausted')
add(G,'detail-recovery-waiting','详情 · 取消恢复后接力',route='detail',email='work-02@example.com',scenario='relay-waiting')

G='04 · 额度总览'
add(G,'quota-overview','额度总览 · 接力顺序',route='quota-overview')
add(G,'quota-platforms','额度总览 · 多平台额度',route='quota-overview',scenario='provider-accounts')
add(G,'quota-sort','额度总览 · 排序选项',route='quota-overview',steps=[click('toggle-quota-sort')])
for scope,label in [('five','5h'),('week','周')]:
 add(G,'quota-'+scope,'额度总览 · '+label+'额度排序',route='quota-overview',steps=[click('toggle-quota-sort'),selector(f'[data-action="quota-scope"][data-value="{scope}"]')])
 add(G,'quota-time-'+scope,'额度总览 · '+label+'重置时间排序',route='quota-overview',steps=[click('toggle-quota-sort'),selector('[data-action="quota-metric"][data-value="time"]'),click('toggle-quota-sort'),selector(f'[data-action="quota-scope"][data-value="{scope}"]')])
for key,label,sc in [('quota-many','额度总览 · 长名单','many'),('quota-plans','额度总览 · 多种会员类型','plan-types'),('quota-empty','额度总览 · 空名单','empty')]:add(G,key,label,route='quota-overview',scenario=sc)

G='05 · 个人用量'
for days in (7,30,180,'all'):add(G,'usage-'+str(days),'个人用量 · '+('全部时间' if days=='all' else f'{days} 天'),route='usage',days=days)
for key,label,sc in [('usage-empty','个人用量 · 数据未提供','usage-empty'),('usage-zero','个人用量 · 真实零值','usage-zero'),('usage-complete','个人用量 · 完整覆盖','complete'),('usage-refreshing','个人用量 · 正在更新','usage-refreshing')]:add(G,key,label,route='usage',scenario=sc)
for key,label,email in [('usage-account','分账号用量 · 正常','work-01@example.com'),('usage-account-failed','分账号用量 · 查询失败','remote@example.com')]:add(G,key,label,route='usage',email=email)
add(G,'usage-tooltip','个人用量 · 图表悬停提示',route='usage',steps=[{'hover':'.trend-bar:not(.missing)'}])

add(G,'usage-loading','个人用量 · 读取中',route='usage',scenario='usage-loading')
add(G,'usage-duplicate','个人用量 · 重复身份去重',route='usage',scenario='usage-duplicate')
add(G,'usage-identity-changed','个人用量 · 身份变化',route='usage',scenario='usage-identity-changed')

G='06 · 设置与参与账号'
add(G,'settings','设置 · 三个一级分组',route='settings')
add(G,'settings-connection','设置 · 连接设置',route='connection')
add(G,'settings-connection-relay','连接设置 · 云中继',route='connection-relay')
add(G,'settings-relay-deployment','云中继 · 展开部署说明',route='connection-relay',
    steps=[selector('[data-value="disclosure"]')])
add(G,'settings-private-auto','私网 · 自动直连',route='connection-private')
add(G,'settings-private-manual','私网 · 手动扫码直连',route='connection-private',private='manual')
add(G,'settings-private-advanced','私网 · 高级选项',route='connection-private',private='manual',
    steps=[selector('[data-value="disclosure"]')])
add(G,'query-forbidden','权限拒绝 · 暂停查询',scenario='query-forbidden')
add(G,'query-cooling','请求过频 · 等待冷却',scenario='query-cooling')
add(G,'monitor-degraded','任务监控 · 延迟重试',scenario='monitor-degraded')
add(G,'purchase-account','联系与支持 · 账号服务与自愿打赏',route='purchase')
add(G,'support-author-qr','打赏作者 · 放大收款码',route='support-qr')
add(G,'version-update','版本更新 · 检查与下载',route='update')
add(G,'settings-automation','接力与接续 · 默认',route='automation')
add(G,'automation-on','接力与接续 · 已开启',route='automation',scenario='automation-on')
add(G,'automation-off','接力与接续 · 全关闭',route='automation',scenario='automation-off')
add(G,'automation-terminal','自动接力 · 通用终端与可选目录',route='automation',steps=[selector('[data-disclosure="relay"] > summary')])
add(G,'automation-terminal-avoided','自动接力 · 外部工具自行选号已避让',route='automation',scenario='terminal-avoided',steps=[selector('[data-disclosure="relay"] > summary')])
add(G,'settings-notifications','通知 · 默认',route='notifications')
add(G,'notifications-threshold','通知 · 低额度阈值',route='notifications',scenario='notify-low')
for key,label,sc in [('relay-accounts','参与账号 · 名称与会员等级',None),('relay-accounts-some','参与账号 · 部分参与','excluded-some'),('relay-accounts-none','参与账号 · 全部排除','excluded-all'),('relay-accounts-many','参与账号 · 长名单','many'),('relay-accounts-long','参与账号 · 长名称','long-names'),('relay-accounts-plans','参与账号 · 各会员类型','plan-types'),('relay-accounts-empty','参与账号 · 空名单','empty')]:add(G,key,label,route='relay-accounts',scenario=sc)
add(G,'resume-message','接续消息 · 编辑',route='resume-message')
add(G,'resume-message-validation','接续消息 · 无效输入反馈',route='resume-message',steps=[{'fill':'#resume-message','value':''},click('save-resume-message')])
add(G,'resume-message-saved','接续消息 · 原位保存',route='resume-message',steps=[{'fill':'#resume-message','value':'继续检查剩余内容'},click('save-resume-message')])
add(G,'scenarios','演示专用 · 场景选择',route='scenarios',note='此页只存在于演示；不编入真实产品入口。')

G='07 · 任务接续'
for key,label,sc in [('resume-empty','接续记录 · 无记录',None),('resume-progress','接续记录 · 正在接续','resume-progress'),('resume-switching','接续记录 · 正在切号','resume-switching'),('resume-waiting','接续记录 · 等待账号','resume-waiting'),('resume-failed','接续记录 · 失败','resume-failed'),('resume-success','接续记录 · 成功','resume-success'),('resume-unknown','接续记录 · 结果未确认','resume-unknown'),('resume-bridge-unavailable','接续记录 · 桥接不可用','resume-bridge-unavailable'),('resume-native-missing','接续记录 · 原生按钮缺失','resume-native-missing'),('resume-no-window','接续记录 · 桌面未运行','resume-no-window'),('resume-ambiguous','接续记录 · 多窗口不明确','resume-ambiguous'),('resume-skipped','接续记录 · 已在运行而跳过','resume-skipped'),('resume-history','接续记录 · 时间分组','resume-history')]:add(G,key,label,route='resume',scenario=sc)
add(G,'resume-history-expanded','接续记录 · 历史展开',route='resume',scenario='resume-history',steps=[click('resume-toggle')])
add(G,'resume-collapsed','接续记录 · 折叠进行中',route='resume',scenario='resume-progress',steps=[click('resume-toggle')])
add(G,'resume-clear','清理已结束记录 · 确认',route='resume',scenario='resume-history',steps=[click('resume-clear')])
# Terminal continuation: one explanation inside the existing disclosure, and the
# same record rows show why a task was continued elsewhere or left alone.
add(G,'terminal-home-desktop-off','首页 · 无桌面端仍可交接',scenario='chatgpt-off',
    note='未运行 ChatGPT 桌面端时首页仍给出「下一棒」；纯 CLI 或 Orca 用户也能交接账号。')
add(G,'terminal-task-continuation','设置 · 任务接续说明',route='settings',
    steps=[selector('[data-disclosure="message"] > summary')],
    note='只在既有任务接续里加一句说明，没有新增一级卡片，也没有接续方式开关。')
add(G,'terminal-resume-records','任务接续记录 · 终端接续与避让',route='settings',
    scenario='resume-terminal-channels',expand='resume-history',
    note='已跳过的记录同样显示原因小字：外部工具接管、系统凭据占用或已在终端接续。')
add(G,'terminal-switch-confirm','切号确认 · 桌面端未运行',scenario='chatgpt-off',steps=[click('relay')],
    note='桌面端未运行时只替换凭据，不打开 ChatGPT，也不承诺重启。')

G='08 · 账号操作与确认'
for key,label,sc in [('add-confirm','添加账号 · 导入登录资料',None),('add-opening','添加账号 · 正在打开','adding-opening'),('add-waiting','添加账号 · 等待登录','adding-home'),('add-ready','添加账号 · 登录就绪','adding-ready'),('add-unchanged','添加账号 · 重试验证','adding-unchanged'),('add-existing','添加账号 · 已在清单','adding-existing'),('add-saving','添加账号 · 保存中','adding-saving'),('add-cancelling','添加账号 · 取消登录','adding-cancelling')]:add(G,key,label,route='add',scenario=sc)
add(G,'add-done','添加账号 · 完成',route='add',
    steps=[click('start-add',wait=1100),{'simulate':'login','wait':750},{'waitFor':'[data-action="finish-add-view"]'}])
add(G,'add-card','添加账号 · 账密 2FA 卡片',route='add',steps=[click('toggle-add-fields')],
    note='同一张账号资料卡展开邮箱、密码和 2FA 密钥；左右边缘与底部双按钮同宽。')
add(G,'add-platform-binding','添加账号 · DeepSeek 绑定',route='add',scenario='provider-accounts',
    steps=[selector('[data-action="toggle-account-platform"]'),selector('[data-action="account-platform"][data-value="deepseek"]')])
add(G,'add-platform-picker','添加账号 · 选择平台',route='add',steps=[click('toggle-account-platform')])
add(G,'add-waiting-credentials','添加账号 · 等待登录与复制资料',route='add',scenario='adding-credentials')
for key,label,sc in [('reauth','重新登录 · 更新确认','reauth'),('reauth-login','重新登录 · 等待验证','reauth-login'),('reauth-saving','重新登录 · 验证中','reauth-saving'),('reauth-cancelling','重新登录 · 取消登录','reauth-cancelling')]:add(G,key,label,route='reauth',scenario=sc,email='remote@example.com')
add(G,'add-complete','添加账号 · 已添加',route='add',scenario='add-complete')
add(G,'add-complete-no-current','添加账号 · 尚无当前账号',route='add',scenario='add-complete-no-current')
add(G,'reauth-card','重新登录 · 账密 2FA 卡片',route='reauth',scenario='reauth-saved',email='work-02@example.com',
    note='卡片默认显示该账号的邮箱、密码与实时 2FA 验证码，左右边缘与底部操作栏同宽。')
add(G,'reauth-card-open','重新登录 · 展开账密 2FA 卡片',route='reauth',scenario='reauth-saved',email='work-02@example.com',
    steps=[click('toggle-vault'),click('toggle-vault')])
add(G,'reauth-card-empty','重新登录 · 未录入账密 2FA',route='reauth',scenario='reauth',email='remote@example.com',
    note='密码与 2FA 两行提供补全入口。')
add(G,'switch-confirm','切换账号 · 确认',route='confirm')
add(G,'relay-confirm','账号接力 · 确认',route='confirm',kind='relay')
add(G,'switch-in-progress','切换账号 · 正在切换',route='confirm',scenario='switching')
add(G,'switch-error','切换账号 · 失败反馈',scenario='fail-switch',steps=[click('relay'),click('execute-switch',wait=1900)])
add(G,'edit','编辑账号 · 昵称',route='edit')
add(G,'edit-date','编辑账号 · 到期日期录入',route='edit',steps=[{'fill':'#manual-date','value':'2027-01-15'}])
add(G,'remove','归档账号 · 确认',route='remove',email='backup@example.com')
add(G,'archives-empty','归档账号 · 空名单',route='archives')
add(G,'archives','归档账号 · 待恢复',route='archives',scenario='archived')
add(G,'hotkeys','快捷键 · 列表',route='hotkeys')
add(G,'hotkeys-recording','快捷键 · 正在录制',route='hotkeys',steps=[click('record-hotkey')])
add(G,'hotkeys-conflict','快捷键 · 被占用',route='hotkeys',scenario='hotkey-conflict')
add(G,'hotkeys-empty','快捷键 · 无账号',route='hotkeys',scenario='empty')

G='10 · 状态一致性与固定布局'
add(G,'first-launch-pending','首次引导 · 单一悬浮进度',scenario='first-launch-pending',steps=[click('launch-chatgpt')],note='原按钮只保留操作标签，进度仅由底部悬浮条显示。')
add(G,'first-launch-failed','首次引导 · 打开失败可关闭',scenario='first-launch-failed',steps=[click('launch-chatgpt',wait=850)])
add(G,'first-launch-done','首次引导 · 请求已提交',scenario='first-waiting',steps=[click('launch-chatgpt',wait=850)])
add(G,'first-recheck','首次引导 · 原按钮检测反馈',scenario='first-waiting',steps=[click('refresh-state')])
add(G,'detail-date-entry','详情 · 会员期限编辑',route='detail',scenario='member-none',steps=[selector('.account-editor summary')])
add(G,'detail-date-saved','详情 · 日期保存后收起',route='detail',scenario='member-none',steps=[selector('.account-editor summary'),{'fill':'#manual-date','value':'2027-01-15'},click('save-expiry'),selector('.account-editor summary')])
add(G,'edit-saving','账号编辑 · 原按钮保存中',route='edit',scenario='save-pending',steps=[{'fill':'#alias','value':'我的工作账号'},click('save-alias')])
add(G,'edit-save-failed','账号编辑 · 内联保存错误与草稿',route='edit',scenario='save-failed',steps=[{'fill':'#alias','value':'我的工作账号'},click('save-alias')])
add(G,'settings-saving','设置 · 即时切换且后台保存',route='settings',scenario='preference-pending',steps=[selector('[data-action="toggle"]')])
add(G,'settings-save-failed','设置 · 保存失败不假装成功',route='settings',scenario='preference-failed',steps=[selector('[data-action="toggle"]')])
add(G,'relay-account-saved','参与账号 · 即时改变参与状态',route='relay-accounts',steps=[click('auto-relay-account')])
add(G,'message-save-failed','接续消息 · 保存失败保留输入',route='resume-message',scenario='preference-failed',steps=[{'fill':'#resume-message','value':'继续检查剩余任务'},click('save-resume-message')])
add(G,'message-saving','接续消息 · 原按钮保存中',route='resume-message',scenario='preference-pending',steps=[click('save-resume-message')])

G='11 · 即时设置与原地展开'
add(G,'inline-relay','接力规则 · 参与账号展开',route='automation',steps=[selector('[data-disclosure="relay"] > summary')])
add(G,'inline-relay-many','接力规则 · 长名单分页',route='automation',scenario='many',steps=[selector('[data-disclosure="relay"] > summary'),selector('[data-action="collection-page"][data-key="relay"][data-value="next"]')])
add(G,'inline-message','接力规则 · 消息原地编辑',route='automation',steps=[selector('[data-disclosure="message"] > summary')])
add(G,'inline-message-failed','接力规则 · 消息保存失败桥接不可用',route='automation',scenario='preference-failed',steps=[selector('[data-disclosure="message"] > summary'),{'fill':'#resume-message','value':'继续核对剩余项目'},click('save-resume-message',wait=500)])
add(G,'inline-resume','一级设置 → 独立接续记录',route='settings',scenario='resume-history',steps=[click('resume-details')])
add(G,'inline-all','接力规则 · 展开消息并收起参与名单',route='automation',scenario='resume-history',steps=[selector('[data-disclosure="relay"] > summary'),selector('[data-disclosure="message"] > summary')])
add(G,'inline-hotkeys','设置 · 快捷键展开',route='settings',steps=[selector('[data-disclosure="hotkeys"] > summary')])
add(G,'inline-hotkeys-recording','设置 · 原地录制快捷键',route='settings',steps=[selector('[data-disclosure="hotkeys"] > summary'),click('record-hotkey')])
add(G,'inline-archives','设置 · 归档账号展开',route='settings',scenario='archived',steps=[selector('[data-disclosure="archives"] > summary')])
add(G,'inline-archives-empty','设置 · 归档空状态展开',route='settings',steps=[selector('[data-disclosure="archives"] > summary')])
add(G,'inline-collapse','接力规则 · 展开后收起',route='automation',steps=[selector('[data-disclosure="relay"] > summary'),selector('[data-disclosure="relay"] > summary')])
add(G,'resume-bridge-ambiguous','接续记录 · 桥接目标不明确',route='resume',scenario='resume-bridge-ambiguous')
add(G,'home-bridge-ambiguous','首页 · 桥接不可用',scenario='resume-bridge-ambiguous')

G='12 · 同页设置与单行编辑'
add(G,'root-notifications','系统 · 通知原地展开',route='settings',steps=[selector('[data-disclosure="notifications"] > summary')])
add(G,'root-relay','一级设置 · 参与账号简洁名单',route='settings',steps=[selector('[data-disclosure="relay"] > summary')])
add(G,'root-message','一级设置 · 单行消息与保存勾',route='settings',steps=[selector('[data-disclosure="message"] > summary')])
add(G,'root-message-saved','一级设置 · 消息保存原位反馈',route='settings',steps=[selector('[data-disclosure="message"] > summary'),{'fill':'#resume-message','value':'继续核对未完成部分'},click('save-resume-message')])
add(G,'root-relay-many','一级设置 · 参与账号分页',route='relay-accounts',scenario='many',steps=[selector('[data-action="collection-page"][data-key="relay"][data-value="next"]')])
add(G,'root-all-expanded','一级设置 · 连续切换仅保留最后一项',route='settings',scenario='resume-history',steps=[selector('[data-disclosure="notifications"] > summary'),selector('[data-disclosure="relay"] > summary'),selector('[data-disclosure="message"] > summary'),selector('[data-disclosure="hotkeys"] > summary'),selector('[data-disclosure="archives"] > summary')])
add(G,'detail-inline-alias','详情 · 昵称单行编辑',route='edit',steps=[{'fill':'#alias','value':'我的工作账号'}])
add(G,'detail-inline-expiry','详情 · 会员期限单行编辑',route='edit',steps=[{'fill':'#manual-date','value':'2027-01-15'}])
add(G,'detail-inline-saved','详情 · 昵称保存不跳页',route='edit',steps=[{'fill':'#alias','value':'我的工作账号'},click('save-alias')])
add(G,'detail-inline-error','详情 · 保存失败保留两个输入',route='edit',scenario='save-failed',steps=[{'fill':'#alias','value':'待保存昵称'},{'fill':'#manual-date','value':'2027-01-15'},click('save-alias')])
add(G,'detail-inline-both','详情 · 编辑草稿与重置次数',route='edit',steps=[click('toggle-reset-credits')])
add(G,'home-empty-centered','首页 · 其他账号空状态居中',scenario='single-account')

G='13 · 无卡片用量与固定悬浮状态'
add(G,'usage-flat','个人用量 · 无背景卡片的统计层次',route='usage')
add(G,'usage-account-flat','分账号用量 · 相同的无卡片结构',route='usage',email='work-01@example.com')
add(G,'usage-floating-status','个人用量 · 底部悬浮接续进度',route='usage',steps=[{'simulate':'start-resume'}])
add(G,'home-floating-status','首页 · 悬浮进度覆盖第三个账号',steps=[{'simulate':'start-resume'}])
add(G,'home-floating-dismissed','首页 · 悬浮状态关闭后内容原位',scenario='resume-progress',steps=[click('dismiss-status')])
add(G,'home-floating-empty','首页 · 空列表中心与底部悬浮状态',scenario='single-account',steps=[{'simulate':'start-resume'}])
add(G,'settings-floating-status','设置 · 底部悬浮条与一级分组',route='settings',steps=[{'simulate':'start-resume'}])
add(G,'settings-notify-floating','设置 · 展开通知并显示悬浮条',route='settings',steps=[selector('[data-disclosure="notifications"] > summary'),{'simulate':'start-resume'}])
add(G,'detail-floating-status','详情 · 悬浮条距面板底边 12px',route='detail',steps=[{'simulate':'start-resume'}])
add(G,'detail-editor-floating','详情 · 内联编辑不改变悬浮位置',route='edit',steps=[{'fill':'#alias','value':'待保存昵称'},{'simulate':'start-resume'}])
add(G,'brand-onboarding','首次引导 · 统一 n× 标识',scenario='first-run')

G='14 · 统一行高与单面板'
add(G,'appearance-folded','设置 · 外观收起',route='settings')
add(G,'appearance-expanded','设置 · 外观选项展开',route='settings',steps=[selector('[data-disclosure="appearance"] > summary')])
add(G,'appearance-selected','设置 · 系统外观跟随',route='settings',steps=[selector('[data-disclosure="appearance"] > summary'),selector('[data-action="pref"][data-key="appearance"][data-value="system"]')])
add(G,'settings-header-hover','设置 · 收起条悬停',route='settings',steps=[{'hover':'[data-disclosure="notifications"] > summary'}])
add(G,'settings-expanded-hover','设置 · 展开条悬停轮廓',route='settings',steps=[selector('[data-disclosure="notifications"] > summary'),{'hover':'[data-disclosure="notifications"] > summary'}])
add(G,'hotkeys-many-expanded','快捷键 · 同高列表分页',route='hotkeys',scenario='many',steps=[selector('[data-action="collection-page"][data-key="hotkeys"][data-value="next"]')])
add(G,'resume-auto-blocked','接续记录 · 自动消息路径不可用',route='resume',scenario='resume-auto-blocked')
add(G,'home-auto-blocked','首页 · 自动接续异常提示',scenario='resume-auto-blocked')

add(G,'resume-transitioning','接续记录 · 等待切号完成',route='resume',scenario='resume-transitioning')
add(G,'home-transitioning','首页 · 等待切号完成',scenario='resume-transitioning')
add(G,'resume-auto-sending','接续记录 · 自动发送进行中',route='resume',scenario='resume-auto-sending')
add(G,'resume-auto-confirmed','接续记录 · 自动发送后已确认新回合',route='resume',scenario='resume-auto-sending',steps=[{'simulate':'complete-resume'}])

G='15 · 最终统一与交互恢复'
add(G,'settings-exclusive-notify-appearance','设置 · 外观展开后通知收起',route='settings',steps=[selector('[data-disclosure="notifications"] > summary'),selector('[data-disclosure="appearance"] > summary')])
add(G,'settings-exclusive-message-draft','设置 · 切换展开后保留消息草稿',route='settings',steps=[selector('[data-disclosure="message"] > summary'),{'fill':'#resume-message','value':'这条消息尚未保存'},selector('[data-disclosure="notifications"] > summary'),selector('[data-disclosure="message"] > summary')])
add(G,'settings-exclusive-hotkey','设置 · 收起快捷键时结束录制',route='hotkeys',steps=[click('record-hotkey'),selector('[data-disclosure="appearance"] > summary')])
add(G,'settings-exclusive-many','设置 · 长参与名单与固定浮条',route='relay-accounts',scenario='many',steps=[{'simulate':'start-resume'}])
add(G,'home-quota-axes','首页 · 右侧固定双额度列',scenario='plan-types')
add(G,'home-quota-long-floating','首页 · 长名称与第三行浮条',scenario='long-names',steps=[{'simulate':'start-resume'}])
add(G,'usage-flat-empty','个人用量 · 未提供今日值不显示横杠',route='usage',scenario='usage-empty')
add(G,'usage-flat-zero','个人用量 · 真实零值仍然显示',route='usage',scenario='usage-zero')
add(G,'detail-timeout-floating','详情 · 查询超时与固定悬浮条',route='detail',scenario='detail-timeout',steps=[{'simulate':'start-resume'}])
add(G,'detail-reauth-floating','详情 · 登录待恢复与固定悬浮条',route='detail',scenario='reauth',email='remote@example.com',steps=[{'simulate':'start-resume'}])
add(G,'detail-missing-floating','详情 · 快照缺失与固定悬浮条',route='detail',scenario='detail-missing',steps=[{'simulate':'start-resume'}])
add(G,'detail-unsupported-floating','详情 · 暂不支持查询与固定悬浮条',route='detail',scenario='detail-schema',steps=[{'simulate':'start-resume'}])
add(G,'detail-other-floating','详情 · 其他账号底部功能仍可到达',route='detail',email='backup@example.com',steps=[{'simulate':'start-resume'}])
add(G,'detail-editor-floating-dismissed','详情 · 关闭浮条后编辑位置不变',route='edit',steps=[{'fill':'#alias','value':'尚未保存的昵称'},{'simulate':'start-resume'},click('dismiss-status')])

G='16 · 版本更新与安装保护'
for key,label in [('checking','正在检查'),('current','已是最新'),('available','发现新版本'),('downloading','正在下载'),('ready','校验完成'),('error','网络错误与重试'),('blocked','登录中禁止安装'),('source','源码运行提示'),('notes','长更新说明')]:
    add(G,'version-update-'+key,'版本更新 · '+label,route='update',scenario='update-'+key,
        steps=[{'click':'#update-notes-toggle'}] if key=='notes' else None)

# Exact expected final destination; checked for every screenshot, not inferred from its name.
from urllib.parse import parse_qs
for case in CASES:
    query=parse_qs(case['query']);scenario=query.get('scenario',[''])[0]
    expected=case['route']
    if case['id'] in {'first-location','first-location-single','first-run','first-waiting','first-account','first-saving','first-failed','first-launch-pending','first-launch-failed','first-launch-done','first-recheck','brand-onboarding','connection-error'}:expected='onboarding'
    overrides={'detail-date-entry':'detail','detail-date-saved':'detail','resume-clear':'resume-clear','switch-error':'confirm','terminal-switch-confirm':'confirm','resume-message-saved':'settings','inline-resume':'resume'}
    expected={'automation':'settings','notifications':'settings','relay-accounts':'settings','hotkeys':'settings','archives':'settings','resume-message':'settings','edit':'detail'}.get(expected,expected)
    case['expected']=overrides.get(case['id'],expected)
    if scenario in {'first-saving','switching','refreshing','usage-refreshing','usage-loading','adding-opening','adding-saving','adding-cancelling','reauth-saving','reauth-cancelling'}:
        case['note']='此场景固定在处理中，供检查禁用态和进度；完整流程可从对应的初始页操作。'


# Inline history is the maintained settings route, including large-history fixtures.
_history_cases = {'settings': {'id': 'settings',
              'group': '06 · 设置与参与账号',
              'label': '设置 · 接续记录原地展开',
              'route': 'settings',
              'query': 'open=settings&scenario=resume-history',
              'steps': [],
              'note': '',
              'expected': 'settings'},
 'resume-empty': {'id': 'resume-empty',
                  'group': '07 · 任务接续',
                  'label': '接续记录 · 无记录',
                  'route': 'resume',
                  'query': 'open=resume',
                  'steps': [],
                  'note': '设置内直接展开记录，点击任务名可打开任务。',
                  'expected': 'settings'},
 'resume-progress': {'id': 'resume-progress',
                     'group': '07 · 任务接续',
                     'label': '接续记录 · 正在接续',
                     'route': 'resume',
                     'query': 'open=resume&scenario=resume-progress',
                     'steps': [],
                     'note': '设置内直接展开记录，点击任务名可打开任务。',
                     'expected': 'settings'},
 'resume-switching': {'id': 'resume-switching',
                      'group': '07 · 任务接续',
                      'label': '接续记录 · 正在切号',
                      'route': 'resume',
                      'query': 'open=resume&scenario=resume-switching',
                      'steps': [],
                      'note': '设置内直接展开记录，点击任务名可打开任务。',
                      'expected': 'settings'},
 'resume-waiting': {'id': 'resume-waiting',
                    'group': '07 · 任务接续',
                    'label': '接续记录 · 等待账号',
                    'route': 'resume',
                    'query': 'open=resume&scenario=resume-waiting',
                    'steps': [],
                    'note': '设置内直接展开记录，点击任务名可打开任务。',
                    'expected': 'settings'},
 'resume-failed': {'id': 'resume-failed',
                   'group': '07 · 任务接续',
                   'label': '接续记录 · 失败',
                   'route': 'resume',
                   'query': 'open=resume&scenario=resume-failed',
                   'steps': [],
                   'note': '设置内直接展开记录，点击任务名可打开任务。',
                   'expected': 'settings'},
 'resume-success': {'id': 'resume-success',
                    'group': '07 · 任务接续',
                    'label': '接续记录 · 成功',
                    'route': 'resume',
                    'query': 'open=resume&scenario=resume-success',
                    'steps': [],
                    'note': '设置内直接展开记录，点击任务名可打开任务。',
                    'expected': 'settings'},
 'resume-unknown': {'id': 'resume-unknown',
                    'group': '07 · 任务接续',
                    'label': '接续记录 · 结果未确认',
                    'route': 'resume',
                    'query': 'open=resume&scenario=resume-unknown',
                    'steps': [],
                    'note': '设置内直接展开记录，点击任务名可打开任务。',
                    'expected': 'settings'},
 'resume-bridge-unavailable': {'id': 'resume-bridge-unavailable',
                               'group': '07 · 任务接续',
                               'label': '接续记录 · 桥接不可用',
                               'route': 'resume',
                               'query': 'open=resume&scenario=resume-bridge-unavailable',
                               'steps': [],
                               'note': '设置内直接展开记录，点击任务名可打开任务。',
                               'expected': 'settings'},
 'resume-native-missing': {'id': 'resume-native-missing',
                           'group': '07 · 任务接续',
                           'label': '接续记录 · 原生按钮缺失',
                           'route': 'resume',
                           'query': 'open=resume&scenario=resume-native-missing',
                           'steps': [],
                           'note': '设置内直接展开记录，点击任务名可打开任务。',
                           'expected': 'settings'},
 'resume-no-window': {'id': 'resume-no-window',
                      'group': '07 · 任务接续',
                      'label': '接续记录 · 桌面未运行',
                      'route': 'resume',
                      'query': 'open=resume&scenario=resume-no-window',
                      'steps': [],
                      'note': '设置内直接展开记录，点击任务名可打开任务。',
                      'expected': 'settings'},
 'resume-ambiguous': {'id': 'resume-ambiguous',
                      'group': '07 · 任务接续',
                      'label': '接续记录 · 多窗口不明确',
                      'route': 'resume',
                      'query': 'open=resume&scenario=resume-ambiguous',
                      'steps': [],
                      'note': '设置内直接展开记录，点击任务名可打开任务。',
                      'expected': 'settings'},
 'resume-skipped': {'id': 'resume-skipped',
                    'group': '07 · 任务接续',
                    'label': '接续记录 · 已在运行而跳过',
                    'route': 'resume',
                    'query': 'open=resume&scenario=resume-skipped',
                    'steps': [],
                    'note': '设置内直接展开记录，点击任务名可打开任务。',
                    'expected': 'settings'},
 'resume-history': {'id': 'resume-history',
                    'group': '07 · 任务接续',
                    'label': '设置 · 接续记录分页',
                    'route': 'settings',
                    'query': 'open=settings&scenario=resume-history&expand=resume-history',
                    'steps': [],
                    'note': '设置内直接展开记录，每页最多 5 条。',
                    'expected': 'settings'},
 'resume-history-many': {'id': 'resume-history-many',
                         'group': '07 · 任务接续',
                         'label': '设置 · 57 条接续记录',
                         'route': 'settings',
                         'query': 'open=settings&scenario=resume-history-many&expand=resume-history',
                         'steps': [],
                         'note': '每页 5 条；长任务名称省略；跨两位数页码保持按钮位置。',
                         'expected': 'settings'},
 'resume-history-expanded': {'id': 'resume-history-expanded',
                             'group': '07 · 任务接续',
                             'label': '设置 · 接续记录展开',
                             'route': 'settings',
                             'query': 'open=settings&scenario=resume-history&expand=resume-history',
                             'steps': [],
                             'note': '设置内直接展开记录，每页最多 5 条。',
                             'expected': 'settings'},
 'resume-collapsed': {'id': 'resume-collapsed',
                      'group': '07 · 任务接续',
                      'label': '设置 · 接续记录收起',
                      'route': 'settings',
                      'query': 'open=settings&scenario=resume-progress',
                      'steps': [],
                      'note': '设置内直接展开记录，点击任务名可打开任务。',
                      'expected': 'settings'},
 'resume-clear': {'id': 'resume-clear',
                  'group': '07 · 任务接续',
                  'label': '设置 · 清理记录原地确认',
                  'route': 'settings',
                  'query': 'open=settings&scenario=resume-history&expand=resume-history',
                  'steps': [{'click': '[data-action="resume-clear"]'}],
                  'note': '点击清理图标后，原按钮变为确认；再次点击才清理，按 Esc 或点击别处取消。',
                  'expected': 'settings'},
 'inline-resume': {'id': 'inline-resume',
                   'group': '11 · 即时设置与原地展开',
                   'label': '设置 · 接续记录原地收起',
                   'route': 'settings',
                   'query': 'open=settings&scenario=resume-history&expand=resume-history',
                   'steps': [{'click': '[data-disclosure="resume-history"] > summary'}],
                   'note': '',
                   'expected': 'settings'},
 'resume-bridge-ambiguous': {'id': 'resume-bridge-ambiguous',
                             'group': '11 · 即时设置与原地展开',
                             'label': '接续记录 · 桥接目标不明确',
                             'route': 'resume',
                             'query': 'open=resume&scenario=resume-bridge-ambiguous',
                             'steps': [],
                             'note': '设置内直接展开记录，点击任务名可打开任务。',
                             'expected': 'settings'},
 'resume-auto-blocked': {'id': 'resume-auto-blocked',
                         'group': '14 · 统一行高与单面板',
                         'label': '接续记录 · 自动消息路径不可用',
                         'route': 'resume',
                         'query': 'open=resume&scenario=resume-auto-blocked',
                         'steps': [],
                         'note': '设置内直接展开记录，点击任务名可打开任务。',
                         'expected': 'settings'},
 'resume-transitioning': {'id': 'resume-transitioning',
                          'group': '14 · 统一行高与单面板',
                          'label': '接续记录 · 等待切号完成',
                          'route': 'resume',
                          'query': 'open=resume&scenario=resume-transitioning',
                          'steps': [],
                          'note': '设置内直接展开记录，点击任务名可打开任务。',
                          'expected': 'settings'},
 'resume-auto-sending': {'id': 'resume-auto-sending',
                         'group': '14 · 统一行高与单面板',
                         'label': '接续记录 · 自动发送进行中',
                         'route': 'resume',
                         'query': 'open=resume&scenario=resume-auto-sending',
                         'steps': [],
                         'note': '设置内直接展开记录，点击任务名可打开任务。',
                         'expected': 'settings'},
 'resume-auto-confirmed': {'id': 'resume-auto-confirmed',
                           'group': '14 · 统一行高与单面板',
                           'label': '接续记录 · 自动发送后已确认新回合',
                           'route': 'resume',
                           'query': 'open=resume&scenario=resume-auto-sending',
                           'steps': [{'simulate': 'complete-resume'}],
                           'note': '设置内直接展开记录，点击任务名可打开任务。',
                           'expected': 'settings'}}
CASES = [_history_cases.pop(case["id"], case) for case in CASES]
CASES.extend(_history_cases.values())

G='17 · 数据迁移与卸载'
for key,label,route,flow,scenario in [
 ('data-settings','数据入口 · 设置页','settings','',None),
 ('data-transfer','导入与导出 · 总览','data-transfer','',None),
 ('data-export','导出 · 资料与密码','data-export','',None),
 ('data-export-ready','导出 · 可以保存','data-export','export-ready',None),
 ('data-export-mismatch','导出 · 密码不一致','data-export','export-mismatch',None),
 ('data-export-long','导出 · 长名单','data-export','export-long','many'),
 ('data-export-empty','导出 · 无账号','data-export','','empty'),
 ('data-export-working','导出 · 正在加密','data-export','export-working',None),
 ('data-export-done','导出 · 完成','data-export','export-done',None),
 ('data-import','导入 · 选择文件','data-import','',None),
 ('data-import-unlock','导入 · 输入密码','data-import','import-unlock',None),
 ('data-import-wrong','导入 · 密码错误','data-import','import-wrong',None),
 ('data-import-invalid','导入 · 格式不支持','data-import','import-invalid',None),
 ('data-import-damaged','导入 · 文件不完整','data-import','import-damaged',None),
 ('data-import-review','导入 · 确认范围与重复项','data-import','import-review',None),
 ('data-import-working','导入 · 正在保存','data-import','import-working',None),
 ('data-import-done','导入 · 完成','data-import','import-done',None),
 ('data-uninstall','卸载 · 保留数据','uninstall','',None),
 ('data-uninstall-delete','卸载 · 删除数据','uninstall','uninstall-delete',None),
 ('data-uninstall-busy','卸载 · 等待当前操作','uninstall','uninstall-busy',None),
 ('data-uninstall-working','卸载 · 清理中','uninstall','uninstall-working',None),
 ('data-uninstall-done','卸载 · 完成','uninstall','uninstall-done',None),
]:
    add(G,key,label,route=route,scenario=scenario,flow=flow,
        note='数据管理交互预览。'+('导入演示文件密码：nx-demo-2026。' if route=='data-import' else ''))
    CASES[-1]['expected']=route
add(G,'data-first-import','首次使用 · 从备份导入',scenario='first-run',steps=[click('transfer-import')])
CASES[-1]['expected']='data-import'
for stage,label in [('reading','读取 JSON'),('review','识别结果'),('empty','没有可导入的凭据'),
                    ('error','无法读取文件'),('saving','正在导入'),('done','导入完成')]:
    steps=[click('import-credential-open')]
    if stage in {'saving','done'}:
        steps.append(click('import-credential-save'))
    add(G,'credential-'+stage,'导入已有凭据 · '+label,route='add',flow='credential-'+stage,steps=steps)
    CASES[-1]['expected']='credential-done' if stage=='done' else 'credential-import'

G='18 · 列表展开与分页'
add(G,'early-anchor-paged','接力预热 · 账号分页',route='settings',scenario='many',steps=[selector('[data-disclosure="early-anchor"] > summary')])
add(G,'archives-paged','归档账号 · 列表分页',route='archives',scenario='archives-many')
add(G,'reset-paged-next','重置次数 · 下一页',route='detail',scenario='banked-many',expand='reset',steps=[selector('[data-action="collection-page"][data-value="next"]')])
add(G,'export-paged-next','导出账号 · 下一页',route='data-export',scenario='many',flow='export-long',steps=[selector('[data-action="collection-page"][data-value="next"]')])
add(G,'import-paged','导入账号 · 列表分页',route='data-import',flow='import-long',steps=[selector('[data-disclosure="import-accounts"] > summary')])
add(G,'export-data-options','随附资料 · 三项完整显示',route='data-export',steps=[selector('[data-disclosure="export-data"] > summary')])
for item in CASES:
    if item['group']==G:item['expected']={'archives':'settings'}.get(item['route'],item['route'])

G='19 · 登录资料与验证器'
for key,label,route,steps,params in [
 ('vault-detail','详情 · 密码与 2FA','detail',[],{'expand':'vault'}),
 ('vault-detail-other','详情 · 备用账号 2FA','detail',[],{'expand':'vault','email':'backup@example.com'}),
 ('vault-detail-empty','详情 · 未录入资料','detail',[],{'expand':'vault','email':'studio@example.com'}),
 ('vault-detail-pending','详情 · 缺少密码时标记待补全','detail',[],{'expand':'vault','email':'backup@example.com'}),
 ('vault-password','详情 · 临时显示密码','detail',[click('vault-reveal')],{'expand':'vault'}),
 ('vault-edit','详情 · 录入密码','detail',[click('vault-edit')],{'expand':'vault','email':'studio@example.com'}),
 ('credential-import','导入 · 登录资料','data-transfer',[{'click':'[data-disclosure="credential-import"] > summary'}],{}),
]:
    add(G,key,label,route=route,steps=steps,**params)
    CASES[-1]['expected']=route

G='20 · 账号详情绑定验证器'
binding_start=[click('vault-import-authenticator')]
binding_read=[{'example':'new:studio@example.com'},click('binding-file')]
for key,label,steps in [
    ('binding-details','详情 · 读取验证器二维码',binding_start),
    ('binding-phone','详情 · 核对手机导出二维码',binding_start+[{'example':'phone:studio@example.com'},click('binding-file')]),
    ('binding-confirm','详情 · 核对验证码',binding_start+binding_read),
    ('binding-done','详情 · 验证器已保存',binding_start+binding_read+[click('binding-confirm')]),
]:
    add(G,key,label,route='detail',expand='vault',email='studio@example.com',steps=steps)
    CASES[-1]['expected']='detail'

G='21 · 批量导入手机验证器'
open_batch=[selector('[data-disclosure="authenticator-import"] > summary')]
read_batch=[{'example':'batch:phone'},click('authenticator-choose')]
for key,label,steps in [
    ('phone-authenticator','导入 · 选择二维码',open_batch),
    ('phone-authenticator-review','导入 · 核对账号',open_batch+read_batch),
    ('phone-authenticator-saved','导入 · 验证器已保存',open_batch+read_batch+[click('authenticator-save')]),
]:
    add(G,key,label,route='data-transfer',steps=steps)
    CASES[-1]['expected']='data-transfer'

G='22 · 凭据补全'
add(G,'credential-done-prompt','凭据导入完成 · 待补全提示',route='credential-done',flow='credential-done',
    note='完成卡片下只给一句轻提示；底部左“查看账号”、右“导入账密 2FA”。')
add(G,'credential-done-complete','凭据导入完成 · 资料完整',route='credential-done',flow='credential-done-complete',
    note='都已补全时只保留“查看账号”。')
add(G,'credential-fill','导入账密 2FA · 输入',route='credential-fill',flow='fill',
    note='圆角卡片即输入区，撑满中段；底部左“读取剪贴板”、右“匹配账号”。')
add(G,'credential-fill-review','导入账密 2FA · 匹配结果',route='credential-fill',flow='fill-review',
    steps=[click('credential-fill-preview',wait=320)],note='已有密码与 2FA 保留，未匹配的行单独列出。')
for item in CASES:
    if item['group']==G:item['expected']=item['route']

G='23 · 单账号导入与导出'
add(G,'account-transfer','账号详情 · 导入与导出',route='account-transfer',
    note='账号详情右上角图标进入当前账号的导入与导出，页面顶部标明目标账号。')
add(G,'account-transfer-empty','账号详情 · 未录入账密 2FA',route='account-transfer',email='studio@example.com',
    note='没有密码也没有 2FA 时，复制与保存置灰并标明未录入。')
add(G,'account-transfer-no-credential','账号详情 · 缺少登录凭据',route='account-transfer',scenario='account-no-credential',
    note='没有可导出的登录凭据时禁止导出 JSON。')
add(G,'account-transfer-notice','账号详情 · 已复制账密 2FA',route='account-transfer',flow='account-notice')
add(G,'account-transfer-import-mismatch','账号详情 · 凭据与账号不一致',route='account-transfer',flow='account-import-mismatch',
    steps=[click('account-transfer-import',wait=1400)],note='所选 JSON 的邮箱与当前账号不同，直接拒绝，不覆盖原凭据。')
add(G,'account-fill','导入账密 2FA · 单账号',route='account-fill',flow='account-fill-input',
    note='圆角卡片是输入区，底部左“读取剪贴板”、右“保存到账号”。')
add(G,'account-fill-sample','导入账密 2FA · 已粘贴',route='account-fill',flow='account-fill-sample')
add(G,'account-fill-mismatch','导入账密 2FA · 邮箱不一致',route='account-fill',flow='account-fill-error',
    note='粘贴的邮箱与当前账号不同时明确拦截。')
add(G,'account-fill-done','导入账密 2FA · 已保存',route='account-fill',flow='account-fill-done')
for item in CASES:
    if item['group']==G:item['expected']=item['route']

NATIVE_SURFACES = [
 {'surface':'托盘菜单与气泡通知','source':'src/nx/desktop.py / src/nx/trayicon.py','verification':'由 Windows 原生绘制，须在本机验收；不以 HTML 模型冒充真实截图。'},
 {'surface':'ChatGPT 登录、继续按钮和系统权限窗口','source':'src/switch_account.ps1 / src/continue_in_desktop.ps1','verification':'外部应用/系统窗口，不由本项目渲染。演示仅模拟外部事件，不操作真实桌面。'},
 {'surface':'热键冲突、自启和 WebView2/DPI','source':'src/nx/desktop.py','verification':'HTML 状态已覆盖；原生结果需 Windows 实测。'},
]

if __name__=='__main__':
    import json
    print(json.dumps({'cases':CASES,'native':NATIVE_SURFACES},ensure_ascii=False,indent=2))
