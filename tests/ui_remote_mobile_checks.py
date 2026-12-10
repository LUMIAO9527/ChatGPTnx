"""Regressions for the ChatGPTnx layer on the Remote mobile page.

The page under test is the offline harness built by tools/build_mobile_harness.py:
the real Remote client, the real overlay stylesheet and script, synthetic data
only. Everything runs in an installed Chromium; no phone, no pairing, no server.
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session
from build_mobile_harness import stage

WIDTH, HEIGHT = 390, 844

PALETTES = {
    'light': {'canvas': 'rgb(250, 250, 250)', 'panel': 'rgb(242, 242, 243)',
              'ink': 'rgb(27, 27, 31)', 'glass': 'rgba(255, 255, 255, .82)'},
    'dark': {'canvas': 'rgb(33, 34, 38)', 'panel': 'rgb(27, 28, 32)',
             'ink': 'rgb(247, 248, 250)', 'glass': 'rgba(51, 54, 63, .82)'}
}


def url(harness: Path, query: str) -> str:
    return (harness / 'native.html').resolve().as_uri() + '?' + query


def open_page(context, harness: Path, query: str):
    page = context.new_page()
    errors: list[str] = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.on('console', lambda message: errors.append('console: ' + message.text)
            if message.type == 'error' else None)
    page.goto(url(harness, query))
    page.wait_for_function('window.nativeRemoteApp && document.documentElement.dataset.nxLayer==="ready"',
                           timeout=8000)
    page.wait_for_timeout(350)
    return page, errors


def run(browser, harness: Path, output: Path | None) -> list[dict]:
    results: list[dict] = []

    def check(name, passed, details=''):
        results.append({'name': name, 'passed': bool(passed), 'details': details})

    for palette, tones in PALETTES.items():
        for reduced in ('no-preference', 'reduce'):
            context = browser.new_context(viewport={'width': WIDTH, 'height': HEIGHT},
                                          device_scale_factor=2, color_scheme=palette,
                                          reduced_motion=reduced, is_mobile=True,
                                          has_touch=True)
            page, errors = open_page(context, harness, 'preview=1')
            try:
                page.evaluate("document.getElementById('nativePreview').hidden = true")
                metrics = page.evaluate('''() => {
                  const css = node => getComputedStyle(node);
                  const toast = document.getElementById('nativeToast');
                  const dock = document.querySelector('.m-composer-dock');
                  const topbar = document.querySelector('.m-topbar');
                  const body = document.querySelector('.native-app');
                  const sheet = document.getElementById('nativeSheet');
                  return {
                    font: css(body).fontFamily,
                    canvas: css(document.querySelector('.m-screen')).backgroundColor,
                    panel: css(document.body).getPropertyValue('--m-panel').trim(),
                    ink: css(body).color,
                    glass: css(body).getPropertyValue('--m-glass').trim(),
                    toastRadius: css(toast).borderRadius,
                    toastMinHeight: css(toast).minHeight,
                    toastBlur: (css(toast).backdropFilter || css(toast).webkitBackdropFilter || ''),
                    toastPosition: css(toast).position,
                    toastBottom: parseFloat(css(toast).bottom),
                    dockHeight: dock.getBoundingClientRect().height,
                    topBlur: (css(topbar).backdropFilter || css(topbar).webkitBackdropFilter || ''),
                    dockBlur: (css(dock).backdropFilter || css(dock).webkitBackdropFilter || ''),
                    topFade: parseFloat(css(topbar, '::after').height),
                    bottomFade: parseFloat(css(dock, '::before').height),
                    composerRadius: css(document.querySelector('.m-composer')).borderTopLeftRadius,
                    sheetRadius: sheet ? css(sheet).borderTopLeftRadius : '',
                    press: css(document.querySelector('.m-icon-button')).transitionDuration
                  };
                }''')
                check(f'{palette}/{reduced}/fonts-shared', 'Inter' in metrics['font'], metrics['font'])
                check(f'{palette}/{reduced}/canvas-and-panel', metrics['canvas'] == tones['canvas'],
                      [metrics['canvas'], tones['canvas']])
                check(f'{palette}/{reduced}/ink-and-glass',
                      metrics['ink'] == tones['ink'] and metrics['glass'] == tones['glass'],
                      [metrics['ink'], metrics['glass']])
                check(f'{palette}/{reduced}/glass-bars',
                      'blur(20px)' in metrics['topBlur'] and 'blur(20px)' in metrics['dockBlur'],
                      [metrics['topBlur'], metrics['dockBlur']])
                check(f'{palette}/{reduced}/edge-fades', metrics['topFade'] >= 20 and metrics['bottomFade'] >= 30,
                      [metrics['topFade'], metrics['bottomFade']])
                check(f'{palette}/{reduced}/capsule-notification',
                      metrics['toastPosition'] == 'fixed' and metrics['toastRadius'] == '999px'
                      and float(metrics['toastMinHeight'].replace('px', '')) >= 44
                      and 'blur(20px)' in metrics['toastBlur']
                      and abs(metrics['toastBottom'] - (metrics['dockHeight'] + 8)) <= 1,
                      [metrics['toastRadius'], metrics['toastMinHeight'], metrics['toastBottom'],
                       metrics['dockHeight'], metrics['toastBlur']])
                check(f'{palette}/{reduced}/composer-capsule', metrics['composerRadius'] == '999px',
                      metrics['composerRadius'])
                if output is not None and reduced == 'no-preference':
                    page.evaluate("document.getElementById('nativeChat').scrollTop = 100000")
                    page.evaluate("window.nativeRemoteApp.toast('已复制配对链接')")
                    page.wait_for_timeout(260)
                    page.screenshot(path=str(output / f'mobile-chat-{palette}.png'))

                # The capsule avoids the jump-to-latest button by lifting above it.
                page.evaluate("document.getElementById('nativeChat').scrollTop = 0")
                page.wait_for_timeout(200)
                page.evaluate("""() => {
                  document.getElementById('nativeLatest').hidden = false;
                  window.nativeRemoteApp.toast('已复制');
                }""")
                shifted = page.evaluate('''() => {
                  const toast = document.getElementById('nativeToast');
                  const style = getComputedStyle(toast);
                  return {bottom: parseFloat(style.bottom), jump: toast.dataset.jump,
                          visible: !toast.hidden, text: toast.textContent};
                }''')
                check(f'{palette}/{reduced}/notification-above-jump',
                      shifted['jump'] == 'true' and shifted['bottom'] >= metrics['dockHeight'] + 56 - 1
                      and shifted['visible'] and shifted['text'] == '已复制', shifted)
                page.wait_for_timeout(3100)
                hidden = page.evaluate("document.getElementById('nativeToast').hidden")
                check(f'{palette}/{reduced}/notification-autohides', hidden is True, hidden)

                # A press shrinks the control to 98% unless motion is reduced.
                button = page.locator('#nativeMenu')
                box = button.bounding_box()
                page.mouse.move(box['x'] + box['width'] / 2, box['y'] + box['height'] / 2)
                page.mouse.down()
                page.wait_for_timeout(170)
                pressed = page.evaluate("getComputedStyle(document.getElementById('nativeMenu')).transform")
                page.mouse.up()
                if reduced == 'reduce':
                    check(f'{palette}/{reduced}/press-is-quiet', pressed in ('none', 'matrix(1, 0, 0, 1, 0, 0)'), pressed)
                else:
                    scale = None
                    if pressed.startswith('matrix('):
                        scale = float(pressed[7:-1].split(',')[0])
                    check(f'{palette}/{reduced}/press-scale-098',
                          scale is not None and abs(scale - 0.98) <= 0.02, pressed)
                check(f'{palette}/{reduced}/no-page-errors', not errors, errors)
                page.evaluate("window.nativeRemoteApp.closePanel(false, false)")

                # Account, quota, continuation and remote switching.
                page.evaluate("window.nativeRemoteApp.settingsSheet()")
                page.wait_for_timeout(260)
                page.evaluate("document.querySelector('.nx-settings-account').click()")
                page.wait_for_function("document.querySelector('.nx-status-card')", timeout=6000)
                page.wait_for_timeout(300)
                sheet = page.evaluate('''() => {
                  const card = document.querySelector('.nx-status-card');
                  const rows = [...document.querySelectorAll('.nx-quota-row')];
                  const title = document.getElementById('nativeSheetTitle');
                  return {
                    title: title.textContent,
                    radius: getComputedStyle(document.getElementById('nativeSheet')).borderTopLeftRadius,
                    name: card?.querySelector('.nx-status-identity strong')?.textContent,
                    plan: card?.querySelector('.nx-status-pill')?.textContent,
                    quota: rows.map(row => [row.querySelector('em').textContent,
                                            row.querySelector('strong').textContent,
                                            row.querySelector('small').textContent,
                                            row.querySelector('.nx-quota-fill').style.width]),
                    tabular: getComputedStyle(rows[0].querySelector('strong')).fontVariantNumeric,
                    resume: document.querySelector('.nx-switch')?.getAttribute('aria-checked'),
                    accounts: [...document.querySelectorAll('.nx-account-row')].map(row => [
                      row.querySelector('strong').textContent, row.disabled])
                  };
                }''')
                check(f'{palette}/{reduced}/quota-sheet',
                      sheet['title'] == '账号与额度' and sheet['radius'] == '26px'
                      and sheet['name'] == '工作 01' and sheet['plan'] == 'Plus'
                      and len(sheet['quota']) == 2 and sheet['quota'][0][0] == '5h'
                      and sheet['quota'][0][1] == '62%' and '%' not in sheet['quota'][0][2]
                      and sheet['quota'][0][3] == '62%' and sheet['tabular'] == 'tabular-nums'
                      and sheet['resume'] == 'true' and len(sheet['accounts']) == 4
                      and sheet['accounts'][0][1] is True and sheet['accounts'][1][1] is False,
                      sheet)
                if output is not None and reduced == 'no-preference':
                    page.screenshot(path=str(output / f'mobile-account-sheet-{palette}.png'))

                page.evaluate("document.querySelectorAll('.nx-account-row')[1].click()")
                page.wait_for_function("document.getElementById('nativeSheetTitle').textContent==='切换账号'",
                                       timeout=5000)
                confirm = page.evaluate('''() => ({
                  text: document.querySelector('.nx-view .m-sheet-description')?.textContent || '',
                  buttons: [...document.querySelectorAll('.nx-confirm-actions button')].map(b => b.textContent)
                })''')
                check(f'{palette}/{reduced}/switch-confirmation',
                      '工作 02' in confirm['text'] and confirm['buttons'] == ['取消', '确认切换'], confirm)
                if output is not None and reduced == 'no-preference':
                    page.screenshot(path=str(output / f'mobile-switch-confirm-{palette}.png'))

                page.evaluate("[...document.querySelectorAll('.nx-confirm-actions button')].find(b=>b.textContent==='取消').click()")
                page.wait_for_function("document.getElementById('nativeSheetTitle').textContent==='账号与额度'",
                                       timeout=5000)
                page.wait_for_timeout(260)
                before = page.evaluate("document.querySelector('.nx-switch').getAttribute('aria-checked')")
                page.evaluate("document.querySelector('.nx-switch').click()")
                page.wait_for_timeout(260)
                after = page.evaluate("document.querySelector('.nx-switch').getAttribute('aria-checked')")
                toast = page.evaluate("document.getElementById('nativeToast').textContent")
                check(f'{palette}/{reduced}/resume-toggle',
                      before == 'true' and after == 'false' and toast in ('已暂停自动续跑', '已开启自动续跑'),
                      [before, after, toast])

                # Confirming a switch leaves the phone on the new account.
                page.evaluate("document.querySelectorAll('.nx-account-row')[1].click()")
                page.wait_for_function("document.getElementById('nativeSheetTitle').textContent==='切换账号'")
                page.evaluate("[...document.querySelectorAll('.nx-confirm-actions button')].find(b=>b.textContent==='确认切换').click()")
                page.wait_for_function("document.querySelector('.nx-status-identity strong')?.textContent==='工作 02'",
                                       timeout=6000)
                check(f'{palette}/{reduced}/switch-applies', True)
                page.evaluate("window.nativeRemoteApp.closePanel()")
                page.wait_for_timeout(260)

                # Connection sheet: host, lane, address, reconnect and unpair.
                page.evaluate("window.nativeRemoteApp.connectionSheet()")
                page.wait_for_timeout(260)
                connection = page.evaluate('''() => {
                  const rows = [...document.querySelectorAll('.nx-conn-row')].map(row => [
                    row.querySelector('span').textContent, row.querySelector('strong').textContent]);
                  const actions = [...document.querySelectorAll('.nx-confirm-actions button')].map(b => b.textContent);
                  const reconnect = [...document.querySelectorAll('#nativeSheetBody button')]
                    .some(b => b.textContent.includes('重新连接'));
                  return {rows, actions, reconnect};
                }''')
                lanes = dict(connection['rows'])
                check(f'{palette}/{reduced}/connection-sheet',
                      lanes.get('主机名') == '示例电脑' and lanes.get('当前线路') == 'Tailscale'
                      and lanes.get('地址') == 'preview.chatgptnx.invalid'
                      and connection['actions'] == ['账号与额度', '解除配对'] and connection['reconnect'],
                      connection)
                page.evaluate("[...document.querySelectorAll('.nx-confirm-actions button')].find(b=>b.textContent==='解除配对').click()")
                page.wait_for_function("document.getElementById('nativeSheetTitle').textContent==='解除配对？'",
                                       timeout=5000)
                check(f'{palette}/{reduced}/unpair-confirmation', True)
                page.evaluate("window.nativeRemoteApp.closePanel()")

                # Pairing page: one-tap paste plus format validation.
                page.goto(url(harness, 'preview=1&scene=pair'))
                page.wait_for_function("document.documentElement.dataset.nxLayer==='ready'", timeout=8000)
                page.wait_for_timeout(250)
                page.fill('#nativePairLink', '这不是链接')
                page.dispatch_event('#nativePairLink', 'input')
                invalid = page.evaluate('''() => {
                  const input = document.getElementById('nativePairLink');
                  const check = document.getElementById('nxPairCheck');
                  return {tone: check.dataset.tone, text: check.textContent,
                          invalid: input.getAttribute('aria-invalid'),
                          paste: !!document.querySelector('.nx-pair-actions .m-secondary')};
                }''')
                check(f'{palette}/{reduced}/pair-format-warning',
                      invalid['tone'] == 'error' and invalid['invalid'] == 'true'
                      and '格式' in invalid['text'] and invalid['paste'], invalid)
                page.fill('#nativePairLink', 'https://preview.chatgptnx.invalid/?pair=abcdefgh12345678')
                page.dispatch_event('#nativePairLink', 'input')
                valid = page.evaluate('''() => {
                  const check = document.getElementById('nxPairCheck');
                  return {tone: check.dataset.tone, text: check.textContent,
                          invalid: document.getElementById('nativePairLink').getAttribute('aria-invalid')};
                }''')
                check(f'{palette}/{reduced}/pair-format-accepted',
                      valid['tone'] == 'ok' and 'Tailscale' in valid['text'] and valid['invalid'] is None, valid)
                if output is not None and reduced == 'no-preference' and palette == 'light':
                    page.screenshot(path=str(output / 'mobile-pair-page-light.png'))
            finally:
                context.close()
    return results


def screenshots_only(browser, harness: Path, output: Path) -> None:
    """Wide-screen evidence at 768px for the same surfaces."""
    for palette in PALETTES:
        context = browser.new_context(viewport={'width': 768, 'height': 900}, device_scale_factor=2,
                                      color_scheme=palette, reduced_motion='no-preference')
        page, errors = open_page(context, harness, 'preview=1')
        try:
            page.evaluate("document.getElementById('nativePreview').hidden = true")
            page.wait_for_timeout(300)
            page.screenshot(path=str(output / f'mobile-chat-wide-{palette}.png'))
        finally:
            context.close()


def main(browser_path: Path, harness: Path, shots: Path | None, output: Path) -> int:
    if not (harness / 'native.html').is_file():
        stage(harness, Path(ROOT / '_wip/build/resources'))
    results: list[dict] = []
    with browser_session(browser_path) as browser:
        results = run(browser, harness, shots)
        if shots is not None:
            shots.mkdir(parents=True, exist_ok=True)
            screenshots_only(browser, harness, shots)
    failed = [row for row in results if not row['passed']]
    print('Mobile layer:', len(results) - len(failed), '/', len(results))
    for row in failed:
        print(row['name'], row['details'])
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(results, ensure_ascii=False, indent=2), encoding='utf-8')
    return int(bool(failed))


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--browser', required=True, type=Path)
    parser.add_argument('--harness', type=Path, default=ROOT / '_wip/mobile-harness')
    parser.add_argument('--shots', type=Path)
    parser.add_argument('--output', type=Path, default=ROOT / 'docs/validation/ui-remote-mobile-tests.json')
    arguments = parser.parse_args()
    raise SystemExit(main(arguments.browser.resolve(), arguments.harness.resolve(),
                          arguments.shots.resolve() if arguments.shots else None,
                          arguments.output.resolve()))