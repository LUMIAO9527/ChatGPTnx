import assert from 'node:assert/strict';
import {test} from 'node:test';
import '../src/ui/remote-mobile/notifications.js';

const {failure,progress,tone}=globalThis.NXNotifications;
for(const [code,text] of [
  ['busy','操作进行中'],['refresh_in_progress','正在刷新'],['timeout','请求超时'],
  ['network','网络异常'],['unauthorized','登录已失效'],['forbidden','权限不足'],
  ['conflict','状态已变化'],['cancelled','操作已取消'],['locked','暂时锁定'],
  ['not_found','内容不存在'],['invalid_unknown_field','输入有误'],['unknown_failure','操作失败']
]){
  test(code,()=>{
    assert.equal(failure({error:code}),text);
    assert.equal(failure(new Error(code)),text);
  });
}

test('bridge and quota codes take precedence over diagnostics',()=>{
  assert.equal(failure(Object.assign(new Error('Internal IPC detail'),{code:'bridge_busy'})),'操作进行中');
  assert.equal(failure({error_code:'timeout',err:'Windows error 12002'}),'请求超时');
  assert.equal(failure({error:{code:'locked',message:'路径 D:/private'}}),'暂时锁定');
});

test('fetch failure text survives wrapper differences',()=>{
  for(const message of ['Failed to fetch','TypeError: Failed to fetch','Load failed'])
    assert.equal(failure(new Error(message)),'网络异常');
});

test('mixed-language diagnostics use the contextual fallback',()=>{
  assert.equal(failure('无法写入 D:/private/cache (os error 5)','保存失败'),'保存失败');
  assert.equal(failure('__proto__'),'操作失败');
  assert.equal(failure('constructor'),'操作失败');
});

test('contention and cancellation are informational',()=>{
  for(const code of ['busy','refresh_in_progress','cancelled'])assert.equal(tone(failure(code)),'neutral');
  assert.equal(tone(failure('timeout')),'error');
});

test('native switch messages retain the same approved wording on the web',()=>{
  for(const message of ['切换未完成，请先恢复账号','桌面端仍有任务，稍后切换',
    '桌面端未能重启，切换未完成','目标账号凭据不可用，请重新登录']){
    assert.equal(failure({message}),message);
  }
  assert.equal(failure({code:'lock_busy',error:'账号正在使用，请稍后重试'}),'操作进行中');
  assert.equal(failure({code:'switch_rejected'}),'切换失败');
});

test('codex and login window failures map to specific Chinese notices',()=>{
  for(const [code,text] of [
    ['codex_missing','未找到 Codex CLI'],
    ['browser','无法打开登录窗口'],
    ['browser_launch_failed','无法打开登录窗口'],
    ['browser_open_failed','无法打开登录窗口'],
    ['open_login_browser_failed','无法打开登录窗口'],
    ['login_window_failed','无法打开登录窗口'],
    ['isolated_root','登录目录不可用'],
    ['invalid_url','登录地址无效'],
    ['login_process','登录进程不可用'],
    ['login_start','登录未完成'],
    ['login_failed','登录未完成']
  ]){
    assert.equal(failure({error_code:code}),text);
    assert.equal(failure({error:code}),text);
    assert.equal(failure(new Error(code)),text);
    assert.notEqual(failure({error_code:code}),'操作失败');
    assert.ok(!failure({error_code:code}).toLowerCase().includes(code));
  }
  assert.equal(failure({ok:false,error:'未找到原生 codex.exe',error_code:'codex_missing'}),'未找到 Codex CLI');
});

test('codex download and desktop fallback failures use concise Chinese notices',()=>{
  for(const [code,text] of [
    ['codex_download','下载登录组件失败'],
    ['codex_download_cancelled','已取消下载官方登录组件'],
    ['desktop_login','无法打开桌面端登录'],
    ['desktop_login_failed','无法打开桌面端登录']
  ]){
    assert.equal(failure({error_code:code}),text);
    assert.equal(failure({error:code}),text);
    assert.equal(failure(new Error(code)),text);
    assert.notEqual(failure({error_code:code}),'操作失败');
  }
  assert.equal(failure({ok:false,error:'SHA-256 校验失败，请重试',error_code:'codex_download'}),'下载登录组件失败');
});

test('codex download progress messages stay verbatim',()=>{
  assert.equal(progress('正在下载官方登录组件…','等待登录'),'正在下载官方登录组件…');
  assert.equal(progress('正在取消下载…','等待登录'),'正在取消下载…');
});
