"""Exercise the mobile UI in installed Chrome with an isolated synthetic host."""
import json
import os
from pathlib import Path
import re

from playwright.sync_api import expect, sync_playwright

from ui_remote_mobile_hd import SOCKETS
from ui_remote_mobile_startup import ORIGIN, fixture


ROOT = Path(__file__).resolve().parents[1]
OUTPUT = Path(os.getenv('NX_SCREENSHOTS', ROOT / '_wip/mobile-v2-screenshots'))
STORAGE = 'chatgptnx.remote.shortcuts.v2'
QUALITY_STORAGE = 'nx-mobile-quality-preset'
LEGACY = {
    'version': 1,
    'items': [
        {'id': 'old-esc', 'kind': 'keys', 'label': 'Esc', 'keys': ['Escape']},
        {'id': 'old-text', 'kind': 'text', 'label': '继续检查', 'text': '继续检查'},
    ],
}
SESSION = {'route': 'wifi', 'csrf': 'fixture', 'write': True, 'hostName': '工作电脑',
           'capabilities': {'customKeys': True, 'extendedKeys': True, 'sustainedMouse': True, 'fileUpload': True, 'horizontalWheel': True}}
CURRENT = {'id': 'current', 'name': '工作账号', 'plan': 'Plus',
           'windows': [{'label': '5h', 'remaining': 78}, {'label': '周', 'remaining': 62}]}
NEXT = {'id': 'next', 'name': '研究账号', 'plan': 'Plus',
        'windows': [{'label': '5h', 'remaining': 96}, {'label': '周', 'remaining': 84}]}
CATALOG = {
    'type': 'list', 'supported': True, 'mediaSessions': True,
    'windows': [
        {'id': 'editor', 'kind': 'window', 'app': '项目笔记', 'label': '远程协作方案', 'control': True},
        {'id': 'browser', 'kind': 'window', 'app': '浏览器', 'label': '项目文档', 'control': True},
        {'id': 'terminal', 'kind': 'window', 'app': '终端', 'label': 'workspace', 'control': True},
        {'id': 'desktop', 'kind': 'display', 'label': '整个桌面 · 主屏', 'control': True},
    ],
    'status': {'revision': 1, 'accounts': [CURRENT, NEXT], 'current': CURRENT, 'nextId': NEXT['id'],
               'resume': {'enabled': False}, 'switching': {'active': False}},
}

# A deterministic text-heavy desktop image delivered through the media fixture.
WINDOW_ART = """
  if (!roi && kind === 'jpeg') {
    ctx.fillStyle = '#16171a'; ctx.fillRect(0,0,1920,1200);
    ctx.fillStyle = '#1c1e23'; ctx.fillRect(0,0,1920,92);
    ctx.fillStyle = '#111216'; ctx.fillRect(0,92,500,1108);
    ctx.fillStyle = '#272a31'; ctx.fillRect(28,229,440,70);
    ctx.font = '40px Segoe UI, sans-serif'; ctx.fillStyle = '#eef0f3';
    ctx.fillText('项目笔记',75,64); ctx.fillText('工作区',55,182);
    for (const [i,label] of ['计划','实施清单','会议记录','归档'].entries())
      ctx.fillText(label,55,277+i*77);
    ctx.font = 'bold 66px Segoe UI, sans-serif';
    ctx.fillText('远程协作方案',560,220);
    ctx.font = '40px Segoe UI, sans-serif'; ctx.fillStyle = '#abb3c0';
    for (const [i,label] of ['一、目标与范围','梳理跨设备协作场景，明确窗口控制与文件流转。',
      '二、交互要求','支持快捷键、画质选择和窗口切换。','三、验收记录',
      '验证输入、静帧和连续切换。'].entries())
      ctx.fillText(label,560,329+i*91);
    ctx.fillStyle = '#202229'; ctx.fillRect(560,1068,1300,76);
    ctx.fillStyle = '#abb3c0'; ctx.fillText('添加协作记录…', 594,1120);
  }
"""


def setup(browser, theme, width=390, height=844, migration=False, resume_enabled=False,
          reduced_motion='reduce'):
    init = SOCKETS.replace("[1920, 1080]", "[1920, 1200]").replace("  const image = await", WINDOW_ART + "  const image = await")
    if migration:
        init += f"localStorage.setItem('chatgptnx.remote.shortcuts.v1',{json.dumps(json.dumps(LEGACY))});"
    context, page, _ = fixture(browser, init=init, replies=[(200, SESSION)], mock_socket=False)
    page.set_viewport_size({'width': width, 'height': height})
    page.emulate_media(color_scheme=theme, reduced_motion=reduced_motion)
    page.set_default_timeout(5000)
    errors = []
    page.on('pageerror', lambda err: errors.append(str(err)))
    page.goto(ORIGIN + '/')
    page.wait_for_function('() => !!window.ctl')
    catalog = {**CATALOG, 'status': {**CATALOG['status'], 'resume': {'enabled': resume_enabled}}}
    page.evaluate('deliver', catalog)
    page.route('**/v2/status', lambda route: route.fulfill(
        json=catalog['status'], headers={'X-NX': '2'}))
    expect(page.locator('#routeBadge')).to_have_text('局域网')
    expect(page.locator('select')).to_have_count(0)
    return context, page, errors


def stage(page, viewonly=False):
    page.locator('#pick').tap()
    page.locator('#choices [data-target=editor]').tap()
    page.wait_for_function('() => !!window.hello')
    page.evaluate('async () => feed(await records({id:1}))')
    page.wait_for_function("() => commands.some(m=>m.type==='acquire')")
    if viewonly:
        page.evaluate("""() => deliver({
            ...commands.find(m=>m.type==='acquire'), type:'focus', error:'focus_lost'
        })""")
        expect(page.locator('#retryFocus')).to_be_visible()
        return
    page.evaluate("""() => deliver({
        ...commands.find(m=>m.type==='acquire'), type:'acquired', state:'CONTROLLING',
        revision:1, leaseId:'fixture',inputAck:'lease-v1'
    })""")
    expect(page.locator('#keyboard')).to_be_enabled()


def layout(page, theme):
    result = page.evaluate("""() => {
      const root = getComputedStyle(document.documentElement);
      const visible = [...document.querySelectorAll('button')].filter(el =>
        el.getClientRects().length && !el.closest('[inert]'));
      const tooSmall = visible.filter(el => {
        const {width,height} = el.getBoundingClientRect();
        return width < 44 || height < 44;
      }).map(el => el.id || el.textContent);
      return {width: document.documentElement.scrollWidth, viewport: innerWidth,
        tooSmall, appearance: root.colorScheme, canvas: root.getPropertyValue('--bg-canvas').trim()};
    }""")
    assert result['width'] == result['viewport'] and not result['tooSmall'], result
    assert result['appearance'] == theme, result
    assert result['canvas'].lower() == {'light': '#f8f8f9', 'dark': '#0e0f12'}[theme], result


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
    context, page, errors = setup(browser, theme, resume_enabled=True)
    stage(page)
    layout(page, theme)
    official = (ROOT / 'src/assets/nx-mark.svg').read_text(encoding='utf-8')
    brand = page.locator('#nx-brand')
    expect(brand).to_have_attribute('viewBox', '0 0 32 32')
    assert brand.locator('path').get_attribute('d') == official.split('<path d="', 1)[1].split('"', 1)[0]
    assert brand.locator('rect').evaluate('(rect) => getComputedStyle(rect).fill') == {
        'light': 'rgb(23, 23, 23)', 'dark': 'rgb(255, 255, 255)',
    }[theme]
    expect(page.locator('.watermark use')).to_have_attribute('href', '#nx-brand')
    expect(page.locator('#qualityPreset')).to_be_hidden()
    expect(page.locator('#qualityStatus')).to_be_hidden()
    expect(page.locator('#trackpad button:visible')).to_have_count(0)
    assert page.locator('.target-face').evaluate_all('(pills) => pills.every(p => p.offsetHeight === 36)')
    expect(page.locator('#bar button')).to_have_count(4)
    expect(page.locator('.dock-btn,#hubShell')).to_have_count(0)
    expect(page.locator('#quickBar')).to_be_visible()
    assert page.locator('#quickBar').bounding_box()['height'] == 46
    assert page.locator('.quick-cap').first.evaluate(
        "(chip) => [getComputedStyle(chip).fontSize,getComputedStyle(chip,'::before').height]") == ['12px', '30px']
    assert page.locator('#keys button', has_text='Esc').evaluate(
        "(chip) => chip.getBoundingClientRect().right <= chip.parentElement.getBoundingClientRect().right")
    frame, plane = (page.locator(selector).bounding_box() for selector in ('#stage', '#plane'))
    assert abs(frame['width'] / frame['height'] - 1.6) < .01, frame
    assert abs(frame['height'] - plane['height']) < 1, (frame, plane)
    assert page.get_by_role('separator').get_attribute('aria-valuenow') == '100'
    screenshot(page, '01-remote', theme)

    split = page.get_by_role('separator')
    split.focus()
    page.keyboard.press('ArrowUp')
    assert page.locator('#stage').bounding_box()['height'] < frame['height']
    page.keyboard.press('End')
    page.locator('#full').tap()
    expect(page.locator('#full')).to_have_attribute('aria-label', '退出全屏')
    expect(page.locator('.c-top')).to_be_hidden()
    page.locator('#full').tap()
    expect(page.locator('.c-top')).to_be_visible()

    page.locator('#pick').tap()
    expect(page.locator('#mainDisplay')).to_be_enabled()
    expect(page.locator('#choices [aria-current=true]')).to_have_attribute('data-target', 'editor')
    assert page.locator('#filmstripTray').evaluate('(el) => getComputedStyle(el).backdropFilter') == 'blur(28px)'
    assert page.locator('#mainDisplay').bounding_box()['height'] == 46
    expect(page.locator('#filmstripTray .sh-head')).to_have_count(0)
    screenshot(page, '03-window-sheet', theme)
    search = page.locator('#windowSearch')
    search.fill('浏览器')
    expect(page.locator('#choices .fs-card')).to_have_count(1)
    expect(page.locator('#choices .fs-card')).to_have_attribute('data-target', 'browser')
    search.fill('missing-title')
    expect(page.locator('#choices')).to_contain_text('没有匹配的窗口')
    handle = page.locator('#filmstripTray .sh-handle').bounding_box()
    x, y = handle['x'] + handle['width'] / 2, handle['y'] + handle['height'] / 2
    page.mouse.move(x, y)
    page.mouse.down()
    page.mouse.move(x, y + 58)
    page.mouse.up()
    expect(page.locator('#filmstripTray')).to_be_hidden()

    page.locator('#home').tap()
    expect(page.locator('#panel .q-pct')).to_have_text(['78%', '62%'])
    expect(page.locator('#panel .acct-tags')).to_contain_text('Plus')
    expect(page.locator('#link')).to_contain_text('局域网')
    screenshot(page, '04-account-sheet', theme)
    sent = []
    page.route('**/v2/accounts/switch', lambda route: (
        sent.append(route.request.post_data_json),
        route.fulfill(json={'ok': True}, headers={'X-NX': '2'})))
    page.get_by_role('button', name='切换下一棒').tap()
    expect(page.locator('.confirm-msg')).to_contain_text(NEXT['name'])
    page.locator('.btn-cfm-ok').tap()
    assert sent and sent[0]['id'] == 'next' and sent[0]['revision'] == 1
    page.locator('#accountSheet [data-close]').tap()
    expect(page.locator('#notice')).to_be_hidden()

    page.locator('#more').tap()
    expect(page.locator('#qualityPreset')).to_be_hidden()
    expect(page.locator('#settingsAccount')).to_have_text('工作账号 · Plus')
    expect(page.locator('#settingsQuota')).to_have_text('5h 剩 78% · 周剩 62%')
    theme_group = page.get_by_role('radiogroup', name='外观主题')
    expect(theme_group.get_by_role('radio', name='跟随系统', checked=True)).to_be_visible()
    expect(page.locator('#shortcutCount')).to_have_text('6 项')
    expect(page.locator('#settingsResume')).to_have_attribute('aria-checked', 'true')
    expect(page.locator('#overlaySheet .sh-head')).to_have_count(0)
    assert page.locator('#overlaySheet .settings-row').evaluate_all('(rows) => rows.every(r => r.offsetHeight === 46)')
    assert page.locator('#overlaySheet .sh-handle').evaluate(
        "(handle) => [getComputedStyle(handle,'::before').width,getComputedStyle(handle,'::before').height]") == ['40px', '4px']
    if theme == 'dark':
        screenshot(page, '05-settings-sheet', theme)
    other = 'dark' if theme == 'light' else 'light'
    choice = theme_group.get_by_role('radio', name='深色' if other == 'dark' else '浅色')
    choice.tap()
    expect(choice).to_have_attribute('aria-checked', 'true')
    expect(page.locator('html')).to_have_attribute('data-appearance', other)
    assert page.evaluate("localStorage.getItem('nx-mobile-appearance')") == other
    theme_group.get_by_role('radio', name='跟随系统').tap()
    expect(page.locator('html')).to_have_attribute('data-appearance', theme)
    page.get_by_role('button', name='切号，查看账号池').tap()
    expect(page.locator('#accountSheet')).to_be_visible()
    page.locator('#accountSheet [data-close]').tap()

    if theme == 'light':
        page.locator('#manageShortcuts').tap()
        page.get_by_role('button', name='Ctrl', exact=True).tap()
        page.get_by_role('button', name='Shift', exact=True).tap()
        page.locator('#combo').tap()
        page.locator('#comboKeys').get_by_role('option', name='P', exact=True).tap()
        expect(page.locator('#shortcutPreview')).to_have_text('Ctrl + Shift + P')
        screenshot(page, '06-shortcuts-sheet', theme)
        page.locator('#dismiss').tap()
        files(page)
        screenshot(page, '07-file-sheet', theme)
        page.locator('#cancelFiles').tap()
        expect(page.locator('.file-row')).to_have_count(0)
    assert not errors, errors
    context.close()

    context, page, errors = setup(browser, theme)
    stage(page, viewonly=True)
    expect(page.locator('#stageStatus')).to_have_text('窗口在后台 · 仅观看')
    expect(page.locator('#quickBar')).to_be_hidden()
    expect(page.locator('#retryFocus')).to_have_text('激活并接管')
    assert page.locator('#viewBar').bounding_box()['height'] == 46
    assert page.locator('#retryFocus span').bounding_box()['height'] == 32
    expect(page.locator('#notice')).to_be_hidden()
    screenshot(page, '02-viewonly', theme)
    page.locator('#retryFocus').tap()
    page.wait_for_function("() => commands.some(m=>m.type==='acquire'&&m.automatic===false)")
    assert not errors, errors
    context.close()


def narrow(browser):
    context, page, errors = setup(browser, 'light', width=320, height=568)
    stage(page)
    layout(page, 'light')
    screenshot(page, '08-narrow-320', 'light')
    for selector in ('#pick', '#home', '#more', '#shortcuts', '#files'):
        page.locator(selector).tap()
        layout(page, 'light')
        page.locator('[role=dialog]:visible [data-close]').tap()
    page.locator('#more').tap()
    assert page.locator('#theme').evaluate('''el => {
      const track = el.getBoundingClientRect(), row = el.parentElement;
      const last = el.lastElementChild.firstElementChild.getBoundingClientRect();
      return last.right <= track.right &&
        track.right <= row.getBoundingClientRect().right - parseFloat(getComputedStyle(row).paddingRight);
    }''')
    page.locator('#openQuality').tap()
    layout(page, 'light')
    page.locator('#qualitySheet [data-close]').tap()
    page.locator('#manageShortcuts').tap()
    picker = page.locator('#combo')
    for group, option, value in (('功能键', 'Home', 'Home'), ('字母数字', '7', '7'),
                                 ('方向键', '向左', 'ArrowLeft'), ('F1–F12', 'F6', 'F6')):
        picker.tap()
        options = page.get_by_role('listbox', name='主键')
        expect(options.get_by_role('option', selected=True)).to_have_count(1)
        layout(page, 'light')
        expect(page.locator('select')).to_have_count(0)
        options.get_by_role('group', name=group).get_by_role('option', name=option, exact=True).tap()
        expect(picker).to_have_attribute('aria-expanded', 'false')
        expect(page.locator('#shortcutPreview')).to_have_text(value)
    assert not errors, errors
    context.close()


def gestures(browser):
    context, page, errors = setup(browser, 'light')
    stage(page)
    pad = page.locator('#trackpad').bounding_box()
    x, y = pad['width'] / 2, pad['y'] + pad['height'] / 3
    cdp = context.new_cdp_session(page)

    def touch(kind, *points):
        cdp.send('Input.dispatchTouchEvent', {'type': 'touch' + kind, 'touchPoints': [
            {'x': u, 'y': v, 'id': i} for i, (u, v) in enumerate(points)]})

    page.touchscreen.tap(x, y)
    touch('Start', (x, y))
    touch('Move', (x + 28, y + 8))
    touch('End')
    points = ((x - 25, y), (x + 25, y))
    touch('Start', *points)
    touch('End')
    page.wait_for_function("() => commands.some(m=>m.type==='tap'&&m.value==='right')")
    for dx, dy, axis in ((0, 52, 'vertical'), (52, 0, 'horizontal')):
        touch('Start', *points)
        touch('Move', *((u + dx, v + dy) for u, v in points))
        touch('End')
        page.wait_for_function(
            "axis=>commands.some(m=>m.type==='wheel'&&(m.axis||'vertical')===axis)", arg=axis)
    assert page.evaluate("""() => commands.some(m=>m.type==='tap'&&m.value==='left') &&
      commands.some(m=>m.type==='move')""")
    stage_box = page.locator('#stage').bounding_box()
    split = page.locator('#split').bounding_box()
    dx, dy = split['x'] + split['width'] / 2, split['y'] + split['height'] / 2
    page.mouse.move(dx, dy)
    page.mouse.down()
    page.mouse.move(dx, dy - 55)
    page.mouse.up()
    assert page.locator('#stage').bounding_box()['height'] < stage_box['height'] - 25
    assert page.locator('#trackpad').bounding_box()['height'] > pad['height'] + 25
    assert not errors, errors
    context.close()


def shortcuts_and_quality(browser):
    context, page, errors = setup(browser, 'light', migration=True)
    stage(page)
    assert page.evaluate('(key)=>JSON.parse(localStorage.getItem(key)).items.map(x=>x.value)', STORAGE) == ['Esc', '继续检查']
    page.locator('#more').tap()
    expect(page.locator('#shortcutCount')).to_have_text('2 项')
    page.locator('#openQuality').tap()
    for preset, label in (('smooth', '流畅'), ('auto', '自动'), ('hd', '清晰')):
        choice = page.get_by_role('radiogroup', name='画质').get_by_role('radio', name=label)
        choice.tap()
        expect(choice).to_have_attribute('aria-checked', 'true')
        expect(page.locator('#qualityLabel')).to_have_text(label)
        page.wait_for_function(
            "preset=>commands.filter(m=>m.type==='viewport').at(-1)?.viewport.preset===preset", arg=preset)
    page.locator('#assistPad').tap()
    page.get_by_role('button', name='返回设置').tap()
    expect(page.locator('#qualityLabel')).to_have_text('清晰')
    system = page.locator('#theme [data-value="system"]')
    system.focus()
    page.keyboard.press('ArrowLeft')
    expect(page.get_by_role('radio', name='深色', checked=True)).to_be_focused()
    expect(system).to_have_attribute('tabindex', '-1')
    page.locator('#overlaySheet [data-close]').tap()
    expect(page.locator('#anchorDrag')).to_be_visible()
    page.locator('#manageShortcuts').tap()
    for name in ('Ctrl', 'Shift'):
        page.get_by_role('button', name=name, exact=True).tap()
    picker = page.locator('#combo')
    options = page.get_by_role('listbox', name='主键')
    picker.press('Enter')
    expect(picker).to_have_attribute('aria-expanded', 'true')
    expect(options.get_by_role('option', name='Enter', selected=True)).to_be_focused()
    page.keyboard.press('ArrowDown')
    expect(options.get_by_role('option', name='Tab')).to_be_focused()
    page.keyboard.press('Escape')
    expect(picker).to_be_focused()
    expect(page.locator('#shortcutSheet')).to_be_visible()
    expect(page.locator('#shortcutPreview')).to_have_text('Ctrl + Shift + Enter')
    picker.press('ArrowDown')
    page.keyboard.press('End')
    expect(options.get_by_role('option', name='F12')).to_be_focused()
    page.keyboard.press('Space')
    expect(picker).to_be_focused()
    expect(page.locator('#shortcutPreview')).to_have_text('Ctrl + Shift + F12')
    picker.tap()
    expect(options.get_by_role('option', name='F12', selected=True)).to_be_focused()
    page.keyboard.press('Tab')
    expect(page.locator('#shortcutName')).to_be_focused()
    expect(options).to_be_hidden()
    picker.tap()
    options.get_by_role('option', name='P', exact=True).tap()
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
    expect(page.locator('html')).to_have_attribute('data-appearance', 'dark')
    expect(page.locator('select')).to_have_count(0)
    page.evaluate('deliver', CATALOG)
    stage(page)
    assert page.evaluate('hello.viewport.preset') == 'hd'
    page.get_by_role('separator').press('ArrowUp')
    page.wait_for_function("() => commands.some(m=>m.type==='viewport'&&m.viewport.preset==='hd')")
    page.locator('#more').tap()
    expect(page.locator('#qualityLabel')).to_have_text('清晰')
    page.locator('#openQuality').tap()
    quality = page.get_by_role('radiogroup', name='画质')
    expect(quality.get_by_role('radio', checked=True)).to_have_text('清晰')
    page.locator('#qualitySheet [data-close]').tap()
    expect(page.locator('#keys button').first).to_have_text('命令面板')
    page.locator('#manageShortcuts').tap()
    page.once('dialog', lambda dialog: dialog.accept())
    page.locator('#restore').tap()
    expect(page.locator('.row-title').first).to_have_text('Ctrl+C')

    page.evaluate("key=>localStorage.setItem(key,'corrupted')", QUALITY_STORAGE)
    page.reload()
    page.wait_for_function('() => !!window.ctl')
    page.evaluate('deliver', CATALOG)
    stage(page)
    assert page.evaluate('hello.viewport.preset') == 'auto'
    page.locator('#more').tap()
    expect(page.locator('#qualityLabel')).to_have_text('自动')
    page.locator('#openQuality').tap()
    expect(quality.get_by_role('radio', checked=True)).to_have_text('自动')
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


def motions(browser):
    context, page, errors = setup(browser, 'light', reduced_motion='no-preference')
    stage(page, viewonly=True)
    expect(page.locator('#viewBar')).to_be_visible()
    page.locator('#retryFocus').tap()
    acquire = page.wait_for_function("""() =>
      commands.find(m=>m.type==='acquire'&&m.automatic===false)""").json_value()
    capsules = page.evaluate("""claim=>{
      deliver({...claim,type:'acquired',state:'CONTROLLING',revision:1,
        leaseId:'fixture',inputAck:'lease-v1'});
      return ['#viewBar','#quickBar'].map(s=>{
        const el=document.querySelector(s);
        return [el.hidden,el.inert,el.getAnimations().map(a=>a.transitionProperty).sort()];
      });
    }""", acquire)
    assert capsules == [[False, True, ['opacity', 'transform']],
                        [False, False, ['opacity', 'transform']]], capsules
    expect(page.locator('#viewBar')).to_be_hidden()
    expect(page.locator('#keyboard')).to_be_enabled()
    # Keep control fresh while the real transitions settle between gestures.
    page.evaluate("""() => {
      let id=1, busy=false;
      window.motionFrames=setInterval(async ()=>{
        if(busy)return;
        busy=true;
        try{await feed(await records({id:++id}))}finally{busy=false}
      },500);
    }""")
    tokens = page.evaluate("""() => {
      const css=getComputedStyle(document.documentElement);
      return ['ease-spring','ease-standard','dur-press','dur-ui','dur-sheet','dur-ripple']
        .map(name=>css.getPropertyValue('--'+name).trim());
    }""")
    assert tokens == ['cubic-bezier(0.22, 1, 0.36, 1)', 'cubic-bezier(0.2, 0, 0, 1)',
                      '120ms', '220ms', '300ms', '180ms'], tokens
    more = page.locator('#more')
    hitbox = more.bounding_box()
    page.mouse.move(hitbox['x']+hitbox['width']/2, hitbox['y']+hitbox['height']/2)
    page.mouse.down()
    page.wait_for_function("""() => new DOMMatrixReadOnly(
      getComputedStyle(document.querySelector('#more .ico')).transform).a===.92""")
    assert more.bounding_box() == hitbox
    page.mouse.move(1, 1)
    page.mouse.up()
    page.wait_for_function("""() => getComputedStyle(document.querySelector('#more .ico')).transform==='none'""")

    page.evaluate("""() => {
      window.feedback=[];
      const animate=Element.prototype.animate;
      Element.prototype.animate=function(frames,options){
        feedback.push([this.id||this.className,options.duration,
          [...new Set(frames.flatMap(Object.keys))].sort()]);
        return animate.call(this,frames,options);
      };
    }""")
    quick = page.locator('#keys button').first
    quick.tap()
    key = page.wait_for_function("() => commands.find(m=>m.type==='key')").json_value()
    page.evaluate("m=>deliver({type:'ack',seq:m.seq,leaseId:m.leaseId})", key)

    for trigger, target in (('pick','filmstripTray'), ('home','accountSheet'),
                            ('more','overlaySheet'), ('shortcuts','shortcutSheet'),
                            ('files','fileSheet')):
        opening = page.evaluate("""([trigger,target])=>{
          document.getElementById(trigger).click();
          const sheet=document.getElementById(target),mask=document.querySelector('.sheet-backdrop');
          const transitions=el=>el.getAnimations().map(a=>[a.transitionProperty,a.effect.getTiming().duration]).sort();
          return [sheet.hidden,sheet.inert,mask.hidden,transitions(sheet),transitions(mask)];
        }""", [trigger, target])
        assert opening == [False, False, False, [['opacity', 300], ['transform', 300]],
                           [['opacity', 220]]], (target, opening)
        sheet = page.locator('#'+target)
        page.wait_for_function("id => !document.getElementById(id).getAnimations().length", arg=target)
        dismiss = sheet.locator('[data-close]')
        dismiss.tap()
        assert sheet.evaluate('e => e.inert || e.hidden')
        expect(sheet).to_be_hidden()
        expect(page.locator('.sheet-backdrop')).to_be_hidden()
        expect(page.locator('#'+trigger)).to_be_focused()

    page.locator('#more').tap()
    page.locator('#openQuality').tap()
    page.locator('#qualitySheet [data-back]').tap()
    page.wait_for_function("() => !document.querySelector('#overlaySheet').getAnimations().length")
    pending = page.evaluate("""() => {
      const sheet=document.querySelector('#overlaySheet');
      sheet.querySelector('[data-close]').click();
      const closing=[sheet.hidden,sheet.inert,sheet.getAnimations().length];
      document.querySelector('#more').click();
      return [closing,sheet.hidden,sheet.inert];
    }""")
    assert pending == [[False, True, 2], False, False], pending
    sheet = page.locator('#overlaySheet')
    page.wait_for_function("() => !document.querySelector('#overlaySheet').getAnimations().length")
    expect(sheet).to_be_visible()
    page.get_by_role('radio', name='深色').tap()
    expect(page.locator('html')).to_have_attribute('data-appearance', 'dark')
    page.get_by_role('radio', name='跟随系统').tap()
    page.keyboard.press('Escape')
    expect(sheet).to_be_hidden()

    page.locator('#pick').tap()
    sheet = page.locator('#filmstripTray')
    handle = sheet.locator('.sh-handle')
    page.wait_for_function("() => !document.querySelector('#filmstripTray').getAnimations().length")
    box = handle.bounding_box()
    x, y = box['x'] + box['width'] / 2, box['y'] + 10
    cdp = context.new_cdp_session(page)

    def touch(kind, x=None, y=None):
        points = [] if x is None else [dict(x=x, y=y, id=1)]
        cdp.send('Input.dispatchTouchEvent', dict(type='touch'+kind, touchPoints=points))

    for delta in (22, 64):
        touch('Start', x, y)
        touch('Move', x, y + delta)
        assert sheet.evaluate("""e => [e.hasAttribute('data-dragging'),
          new DOMMatrixReadOnly(getComputedStyle(e).transform).m42,e.getAnimations().length]""") == [True, delta, 0]
        touch('End')
        if delta < 42:
            page.wait_for_function("""() => {
              const e=document.querySelector('#filmstripTray');
              return !e.hidden&&!e.inert&&new DOMMatrixReadOnly(getComputedStyle(e).transform).m42===0;
            }""")
        else:
            expect(sheet).to_be_hidden()

    quick.click()
    page.wait_for_function("() => commands.filter(m=>m.type==='key').length===2")
    pad = page.locator('#trackpad').bounding_box()
    page.touchscreen.tap(pad['x']+pad['width']/2, pad['y']+pad['height']/3)
    feedback = page.evaluate("""() => [commands.some(m=>m.type==='key'),commands.some(m=>m.type==='tap'),
      feedback.filter(([id])=>id.includes('quick-cap')||id==='padRipple')]""")
    assert feedback == [
        True, True, [['quick-cap', 120, ['opacity']], ['quick-cap', 120, ['opacity']],
                     ['padRipple', 180, ['opacity','transform']]]
    ], feedback

    split = page.locator('#split').bounding_box()
    x, y = split['x']+split['width']/2, split['y']+split['height']/2
    frame = page.locator('#stage')
    before = frame.evaluate('e => e.offsetHeight')
    page.mouse.move(x, y)
    reports = page.evaluate("commands.filter(m=>m.type==='viewport').length")
    page.mouse.down()
    page.mouse.move(x, y-44)
    assert frame.evaluate('e => [e.offsetHeight,Math.round(e.getBoundingClientRect().height)]') == [before, before-44]
    expect(page.locator('#work')).to_have_class(re.compile(r'\bsplit-dragging\b'))
    frame_id = page.evaluate("commands.filter(m=>m.type==='painted').at(-1)?.ack")
    page.wait_for_function("ack=>commands.filter(m=>m.type==='painted').at(-1)?.ack!==ack", arg=frame_id)
    assert page.evaluate("commands.filter(m=>m.type==='viewport').length") == reports
    page.mouse.up()
    assert abs(frame.evaluate('e => e.offsetHeight')-(before-44)) <= 1
    assert not page.locator('.split-dragging').count()
    page.wait_for_function("n=>commands.filter(m=>m.type==='viewport').length===n+1", arg=reports)
    page.locator('#full').tap()
    expect(page.locator('#full')).to_have_attribute('aria-label', '退出全屏')
    page.locator('#full').tap()
    expect(page.locator('#full')).to_have_attribute('aria-label', '全屏')
    assert page.evaluate("""() => feedback.some(([id,ms,props]) =>
        id==='bar'&&ms===220&&String(props)==='opacity')""")

    page.emulate_media(reduced_motion='reduce')
    result = page.evaluate("""() => {
      feedback.length=0;
      document.querySelector('#more').click();
      const sheet=document.querySelector('#overlaySheet'), mask=document.querySelector('.sheet-backdrop');
      const opening=[sheet.hidden,sheet.getAnimations().length,mask.getAnimations().length];
      document.querySelector('#theme [data-value="dark"]').click();
      sheet.querySelector('[data-close]').click();
      return [opening,sheet.hidden,mask.hidden,feedback.length,
        getComputedStyle(document.querySelector('#more')).transitionProperty];
    }""")
    assert result == [[False, 0, 0], True, True, 0, 'none'], result
    assert not errors, errors
    context.close()


def main():
    OUTPUT.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as engine:
        executable = os.getenv('NX_BROWSER')
        browser = engine.chromium.launch(channel=None if executable else 'chrome', executable_path=executable)
        for theme in ('light', 'dark'):
            visual(browser, theme)
        narrow(browser)
        gestures(browser)
        shortcuts_and_quality(browser)
        shortcut_phrases(browser)
        motions(browser)
        browser.close()
    print('Chrome mobile workspace: layouts, sheets, control states, gestures, shortcuts, files, presets and motion contracts passed')


if __name__ == '__main__':
    main()
