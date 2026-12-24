"""Exercise the mobile UI in installed Chrome with an isolated synthetic host."""
import json
import os
from pathlib import Path

from playwright.sync_api import expect, sync_playwright

from ui_remote_mobile_hd import SOCKETS
from ui_remote_mobile_startup import ORIGIN, fixture


OUTPUT = Path(__file__).resolve().parents[1] / '_wip/phase4-ui-screenshots'
STORAGE = 'chatgptnx.remote.shortcuts.v2'
LEGACY = {
    'version': 1,
    'items': [
        {'id': 'old-esc', 'kind': 'keys', 'label': 'Esc', 'keys': ['Escape']},
        {'id': 'old-text', 'kind': 'text', 'label': '继续检查', 'text': '继续检查'},
    ],
}
SESSION = {'route': 'wifi', 'csrf': 'fixture', 'write': True, 'hostName': '工作电脑',
           'capabilities': {'customKeys': True, 'extendedKeys': True, 'sustainedMouse': True, 'fileUpload': True}}
CURRENT = {'id': 'current', 'name': '工作账号', 'plan': 'Plus',
           'windows': [{'label': '5h', 'remaining': 78}, {'label': '周', 'remaining': 62}]}
CATALOG = {
    'type': 'list', 'supported': True, 'mediaSessions': True,
    'windows': [
        {'id': 'editor', 'kind': 'window', 'label': '项目笔记 · 远程协作方案', 'control': True},
        {'id': 'browser', 'kind': 'window', 'label': '浏览器 · 项目文档', 'control': True},
        {'id': 'terminal', 'kind': 'window', 'label': '终端 · workspace', 'control': True},
        {'id': 'desktop', 'kind': 'display', 'label': '整个桌面 · 主屏', 'control': True},
    ],
    'status': {'revision': 1, 'accounts': [CURRENT], 'current': CURRENT,
               'resume': {'enabled': False}, 'switching': {'active': False}},
}

# A deterministic text-heavy desktop image delivered through the media fixture.
WINDOW_ART = """
  if (!roi && kind === 'jpeg') {
    ctx.fillStyle = '#f4f7f6'; ctx.fillRect(0,0,1920,1080);
    ctx.fillStyle = '#dbe8e6'; ctx.fillRect(0,0,1920,104);
    ctx.fillStyle = '#e8eeed'; ctx.fillRect(0,104,415,976);
    ctx.fillStyle = '#b8d1c9'; ctx.fillRect(28,229,359,70);
    ctx.font = '40px Segoe UI, sans-serif'; ctx.fillStyle = '#24413b';
    ctx.fillText('项目笔记',75,64); ctx.fillText('工作区',55,182);
    for (const [i,label] of ['计划','实施清单','会议记录','归档'].entries())
      ctx.fillText(label,55,277+i*77);
    ctx.font = 'bold 66px Segoe UI, sans-serif';
    ctx.fillText('远程协作方案',506,278);
    ctx.font = '40px Segoe UI, sans-serif'; ctx.fillStyle = '#415953';
    for (const [i,label] of ['一、目标与范围','梳理跨设备协作场景，明确窗口控制与文件流转。',
      '二、交互要求','支持快捷键、画质选择和窗口切换。','三、验收记录',
      '验证输入、静帧和连续切换。'].entries())
      ctx.fillText(label,506,395+i*91);
  }
"""


def setup(browser, theme, width=390, height=844, migration=False):
    init = SOCKETS.replace("  const image = await", WINDOW_ART + "  const image = await")
    if migration:
        init += f"localStorage.setItem('chatgptnx.remote.shortcuts.v1',{json.dumps(json.dumps(LEGACY))});"
    context, page, _ = fixture(browser, init=init, replies=[(200, SESSION)], mock_socket=False)
    page.set_viewport_size({'width': width, 'height': height})
    page.emulate_media(color_scheme=theme, reduced_motion='reduce')
    page.set_default_timeout(5000)
    errors = []
    page.on('pageerror', lambda err: errors.append(str(err)))
    page.goto(ORIGIN + '/')
    page.wait_for_function('() => !!window.ctl')
    page.evaluate('deliver', CATALOG)
    expect(page.locator('#resumeCard')).to_be_visible()
    expect(page.locator('#primary')).to_contain_text('78%')
    return context, page, errors


def stage(page):
    page.locator('#choices [data-target=editor]').tap()
    page.wait_for_function('() => !!window.hello')
    page.evaluate('async () => feed(await records({id:1}))')
    page.wait_for_function("() => commands.some(m=>m.type==='acquire')")
    page.evaluate("""() => deliver({
        ...commands.find(m=>m.type==='acquire'), type:'acquired', state:'CONTROLLING',
        revision:1, leaseId:'fixture',inputAck:'lease-v1'
    })""")
    expect(page.locator('#keyboard')).to_be_enabled()
    page.locator('#shortcuts').tap()


def layout(page, theme):
    result = page.evaluate("""() => {
      const root = getComputedStyle(document.documentElement);
      const visible = [...document.querySelectorAll('button,select')]
        .filter(el => el.getClientRects().length && !el.closest('[inert]'));
      const tooSmall = visible.filter(el=>{
        const {width,height}=el.getBoundingClientRect();
        return width<44 || height<44;
      }).map(el=>el.id||el.textContent);
      const card = getComputedStyle(document.querySelector('#resumeCard'));
      const sheet = getComputedStyle(document.querySelector('#shortcutSheet'));
      const radius = node=>parseFloat(getComputedStyle(node).borderTopLeftRadius);
      return {
        width: document.documentElement.scrollWidth, viewport: innerWidth, tooSmall,
        appearance: root.colorScheme, theme: root.getPropertyValue('--bg-canvas').trim(),
        card: parseFloat(card.borderTopLeftRadius) - parseFloat(card.paddingLeft),
        innerCard: radius(document.querySelector('.hero-meta-row .win-icon')),
        sheet: parseFloat(sheet.borderTopLeftRadius) - parseFloat(sheet.paddingLeft),
        innerSheet: radius(document.querySelector('#addShortcut')),
      };
    }""")
    assert result['width'] == result['viewport'] and not result['tooSmall'], result
    assert result['appearance'] == theme, result
    assert result['theme'] == {'light': '#f2f5f5', 'dark': '#121a1b'}[theme], result
    assert result['card'] == result['innerCard'] and result['sheet'] == result['innerSheet'], result


def files(page):
    page.locator('#files').tap()
    page.locator('#fileInput').set_input_files([
        {'name': '协作记录与交付清单.pdf', 'mimeType': 'application/pdf', 'buffer': bytes(38_912)},
        {'name': '原始资料与项目讨论要点及其附录-2026-12-25.txt', 'mimeType': 'text/plain', 'buffer': bytes(136_192)},
    ])
    expect(page.locator('.file-row')).to_have_count(2)
    expect(page.locator('#fileStatus')).to_be_hidden()
    expect(page.locator('#sendFiles')).to_be_enabled()


def screenshot(page, name, theme):
    page.screenshot(path=OUTPUT / f'{name}-{theme}.png')


def visual(browser, theme):
    context, page, errors = setup(browser, theme)
    layout(page, theme)
    expect(page.locator('.brand-mark')).to_have_text('Nx')
    expect(page.locator('.qs-identity .qs-plan')).to_have_text('Plus')
    screenshot(page, '01-home', theme)
    stage(page)
    layout(page, theme)
    screenshot(page, '02-stage', theme)
    page.locator('#manageShortcuts').tap()
    expect(page.get_by_role('button', name='组合键', exact=True)).to_have_attribute('aria-pressed', 'true')
    page.get_by_role('button', name='Ctrl', exact=True).tap()
    page.get_by_role('button', name='Shift', exact=True).tap()
    page.locator('#combo').select_option('P')
    expect(page.locator('#shortcutPreview')).to_have_text('Ctrl + Shift + P')
    layout(page, theme)
    screenshot(page, '03-shortcuts-sheet', theme)
    page.locator('#dismiss').tap()
    files(page)
    layout(page, theme)
    page.locator('.file-row button').first.tap()
    expect(page.locator('.file-row')).to_have_count(1)
    page.locator('#cancelFiles').tap()
    expect(page.locator('.file-row')).to_have_count(0)
    assert not errors, errors
    context.close()

    context, page, errors = setup(browser, theme, width=320, height=568)
    layout(page, theme)
    stage(page)
    layout(page, theme)
    screenshot(page, '05-narrow-320', theme)
    page.locator('#manageShortcuts').tap()
    layout(page, theme)
    page.get_by_role('button', name='快捷短语', exact=True).tap()
    page.get_by_role('textbox', name='短语内容').fill('A' * 100)
    expect(page.locator('#shortcutPreview')).to_have_text('A' * 100)
    layout(page, theme)
    page.locator('#dismiss').tap()
    files(page)
    layout(page, theme)
    assert not errors, errors
    context.close()


def shortcuts_and_quality(browser):
    context, page, errors = setup(browser, 'light', migration=True)
    stage(page)
    assert page.evaluate('(key)=>JSON.parse(localStorage.getItem(key)).items.map(x=>x.value)', STORAGE) == ['Esc', '继续检查']
    for preset in ('hd', 'smooth', 'auto'):
        page.locator('#qualityPreset').select_option(preset)
        page.wait_for_function(
            "preset=>commands.filter(m=>m.type==='viewport').at(-1)?.viewport.preset===preset", arg=preset)
    page.locator('#manageShortcuts').tap()
    for name in ('Ctrl', 'Shift'):
        page.get_by_role('button', name=name, exact=True).tap()
    page.locator('#combo').select_option('P')
    page.locator('#saveShortcut').tap()
    page.get_by_role('button', name='编辑 Ctrl+Shift+P').tap()
    page.locator('#shortcutName').fill('命令面板')
    page.locator('#saveShortcut').tap()
    page.get_by_role('button', name='上移 命令面板').tap()
    expect(page.locator('.row-title').nth(1)).to_have_text('命令面板')
    page.get_by_role('button', name='测试 命令面板').tap()
    page.wait_for_function("() => commands.some(m=>m.type==='key'&&m.value==='Ctrl+Shift+P')")
    page.get_by_role('button', name='删除 Esc', exact=True).tap()
    expect(page.locator('.row-title')).to_have_count(2)
    page.reload()
    page.wait_for_function('() => !!window.ctl')
    page.evaluate('deliver', CATALOG)
    stage(page)
    expect(page.locator('#keys button').first).to_have_text('命令面板')
    page.locator('#manageShortcuts').tap()
    page.once('dialog', lambda dialog: dialog.accept())
    page.locator('#restore').tap()
    expect(page.locator('.row-title').first).to_have_text('Ctrl+C')
    assert not errors, errors
    context.close()


def shortcut_phrases(browser):
    context, page, errors = setup(browser, 'light')
    stage(page)
    page.locator('#manageShortcuts').tap()
    keys = page.get_by_role('button', name='组合键', exact=True)
    phrases = page.get_by_role('button', name='快捷短语', exact=True)
    content = page.get_by_role('textbox', name='短语内容')
    name = page.get_by_role('textbox', name='名称', exact=True)
    preview = page.locator('#shortcutPreview')
    expect(keys).to_have_attribute('aria-pressed', 'true')
    expect(content).to_be_hidden()
    phrases.tap()
    expect(phrases).to_have_attribute('aria-pressed', 'true')
    expect(page.locator('#shortcutModifiers')).to_be_hidden()
    expect(page.locator('#combo')).to_be_hidden()
    page.locator('#saveShortcut').tap()
    expect(page.locator('#shortcutStatus')).to_have_text('请输入有效的单行短语')
    original = '请检查本轮改动。'
    content.fill(original)
    expect(preview).to_have_text(original)
    keys.tap()
    expect(preview).to_have_text('Enter')
    phrases.tap()
    expect(preview).to_have_text(original)
    page.locator('#saveShortcut').tap()
    expect(page.locator('.row-title').last).to_have_text(original)
    page.get_by_role('button', name='上移 ' + original).tap()
    expect(page.locator('.row-title').nth(-2)).to_have_text(original)

    page.reload()
    page.wait_for_function('() => !!window.ctl')
    page.evaluate('deliver', CATALOG)
    stage(page)
    expect(page.locator('#keys button').nth(-2)).to_have_text(original)
    page.locator('#manageShortcuts').tap()
    page.get_by_role('button', name='编辑 ' + original).tap()
    expect(phrases).to_have_attribute('aria-pressed', 'true')
    expect(content).to_have_value(original)
    revised = '请复核最终截图。'
    label = '复核截图'
    content.fill(revised)
    name.fill(label)
    expect(preview).to_have_text(revised)
    page.locator('#saveShortcut').tap()
    expect(page.locator('.row-title').nth(-2)).to_have_text(label)
    page.locator('#dismiss').tap()
    page.locator('#keys').get_by_role('button', name=label, exact=True).tap()
    message = page.wait_for_function("() => commands.find(m => m.type === 'text')").json_value()
    assert (message['value'], message['leaseId'], message['windowId']) == (revised, 'fixture', 'editor')
    assert page.evaluate("commands.filter(m => m.type === 'text').length") == 1
    page.evaluate("m => deliver({type:'ack', seq:m.seq, leaseId:m.leaseId})", message)
    page.locator('#manageShortcuts').tap()
    page.get_by_role('button', name='删除 ' + label).tap()
    expect(page.locator('.row-title')).to_have_count(6)
    assert page.evaluate('(key)=>JSON.parse(localStorage.getItem(key)).items.every(x=>x.kind==="keys")', STORAGE)
    assert not errors, errors
    context.close()


def main():
    OUTPUT.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as engine:
        executable = os.getenv('NX_BROWSER')
        browser = engine.chromium.launch(channel=None if executable else 'chrome', executable_path=executable)
        for theme in ('light', 'dark'):
            visual(browser, theme)
        shortcuts_and_quality(browser)
        shortcut_phrases(browser)
        browser.close()
    print('Phase 4 Chrome: themes, narrow layouts, shortcut migration, phrase lifecycle and send, file staging, and three presets passed')


if __name__ == '__main__':
    main()
