"""Production panel + native Bridge: one account's own import and export page.

Synthetic accounts, real encrypted snapshot writes and the real file dialogs
replaced by temporary paths. No desktop account is switched or messaged.
"""
import argparse
import asyncio
import json
import sys
import tempfile
from contextlib import ExitStack
from pathlib import Path
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / 'src'), str(ROOT / 'tools'), str(ROOT / 'tests')]
from build import panel, ui_source_digest
from nx.credential_import import read_files
from nx.credentials import read_credential_bytes, write_credential_bytes
from nx.core import Service
from nx.desktop import Bridge
from nx.storage import Paths
from test_backup import auth
from test_core import FakeQuery
from playwright.async_api import async_playwright

CURRENT = 'current@example.com'
OTHER = 'other@example.com'
EMPTY = 'plain@example.com'
PASSWORD = 'SyntheticPass2026'
SECRET = 'JBSWY3DPEHPK3PXP'
OTHER_SECRET = 'GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ'

ROW_SELECTOR = '.settings-list > .link-row.transfer-action'


async def equal_footer(page, selector):
    return await page.locator(selector).evaluate_all('''buttons => {
        const properties = ['paddingInlineStart', 'paddingInlineEnd', 'paddingBlockStart',
            'paddingBlockEnd', 'borderTopWidth', 'borderTopStyle', 'borderRadius', 'fontSize', 'lineHeight'];
        const metrics = button => {
            const {width, height} = button.getBoundingClientRect();
            const style = getComputedStyle(button);
            return [width, height, ...properties.map(key => style[key])];
        };
        if (buttons.length !== 2) return false;
        const [left, right] = buttons.map(button => button.getBoundingClientRect());
        const panel = document.querySelector('#app').getBoundingClientRect();
        return left.height === 40 && left.top === right.top
            && left.left - panel.left === 20 && panel.right - right.right === 20
            && panel.bottom - left.bottom === 20 && right.left - left.right === 8
            && buttons.every(button => button.clientWidth > 0 && button.scrollWidth <= button.clientWidth)
            && JSON.stringify(metrics(buttons[0])) === JSON.stringify(metrics(buttons[1]))
            && buttons[0].classList.contains('secondary') && buttons[1].classList.contains('primary');
    }''')


async def rows(page):
    return await page.locator(ROW_SELECTOR).evaluate_all('''rows => rows.map(row => ({
        action: row.dataset.action,
        label: row.querySelector('span').textContent.trim(),
        state: row.querySelector('.disclosure-meta')?.textContent.trim() || '',
        disabled: !!row.disabled,
        height: row.getBoundingClientRect().height,
        radius: getComputedStyle(row).borderTopLeftRadius,
    }))''')


async def main(browser, output, screenshots=None):
    checks, errors, calls = [], [], []
    with tempfile.TemporaryDirectory() as temporary, ExitStack() as cleanup:
        cleanup.enter_context(patch('nx.desktop.chatgpt_running', return_value=False))
        task = Path(temporary)
        root = task / 'nx'
        paths = Paths(root, task / 'desktop')
        service = Service(paths, query=FakeQuery(), runner=Mock())
        cleanup.callback(lambda: (service.stop.set(), [handler.close() for handler in list(service.log.handlers)]))

        def close_logs():
            service.stop.set()
            for handler in list(service.log.handlers):
                handler.close()
                service.log.removeHandler(handler)
        cleanup.callback(close_logs)

        service.accounts.write([CURRENT, OTHER, EMPTY])
        for email in (CURRENT, OTHER, EMPTY):
            write_credential_bytes(paths.snapshot(email), auth(email))
        write_credential_bytes(paths.auth, auth(CURRENT))
        service.vault.put(CURRENT, password=PASSWORD, secret=SECRET)

        exported = task / 'exported.json'
        saved_text = task / 'login.txt'
        host = Mock()
        host.choose_export_file.return_value = {'ok': True, 'path': str(exported)}
        bridge = Bridge(service, host)
        copied = []
        bridge.copy_text = lambda text: (copied.append(text), {'ok': True})[1]

        async with async_playwright() as p:
            engine = await p.chromium.launch(executable_path=str(browser), headless=True)

            async def load(appearance='light'):
                page = await engine.new_page(viewport={'width': 312, 'height': 458},
                                             reduced_motion='reduce', color_scheme=appearance)
                page.on('pageerror', lambda error: errors.append(str(error)))

                async def native(method, args):
                    calls.append(method)
                    return await asyncio.to_thread(getattr(bridge, method), *args)
                await page.expose_function('nativeCall', native)
                html = panel(demo=False).replace(
                    'window.NX_CONFIG=',
                    'window.pywebview={api:new Proxy({},{get:(_,method)=>(...args)=>window.nativeCall(method,args)})};window.NX_CONFIG=', 1)
                await page.set_content(html)
                await page.dispatch_event('body', 'pywebviewready')
                await page.wait_for_selector('#home .account-list .row')
                return page

            async def open_detail(page, email):
                await page.locator(f'#home [data-action="detail"][data-email="{email}"]').first.click()
                await page.wait_for_selector('.detail-body')
                return page

            async def open_transfer(page, email):
                await open_detail(page, email)
                await page.locator('.sheet-head [data-action="account-transfer-open"]').click()
                await page.wait_for_selector('.account-transfer-body')
                return page

            page = await load('light')
            await open_detail(page, OTHER)
            header = await page.locator('.sheet-head').evaluate('''head => {
                const title = head.querySelector('h2'), button = head.querySelector('[data-action="account-transfer-open"]');
                if (!button) return null;
                const a = title.getBoundingClientRect(), b = button.getBoundingClientRect(), h = head.getBoundingClientRect();
                const style = getComputedStyle(button);
                return {last: head.lastElementChild === button, label: button.getAttribute('aria-label'),
                    title: title.textContent, gap: b.left - a.right,
                    inside: b.right <= h.right && b.top >= h.top && b.bottom <= h.bottom,
                    height: b.height, width: b.width, color: style.color,
                    icon: getComputedStyle(button.querySelector('.icon')).stroke || '',
                    path: button.querySelector('path').getAttribute('d'),
                    titleFits: title.scrollWidth <= title.clientWidth + 1};
            }''')
            checks.append({'name': 'detail-header-has-one-icon-entry', 'ok': bool(header)
                           and header['label'] == '导入与导出' and header['last'] and header['title'] == '账号详情'
                           and header['titleFits'] and header['inside'] and header['gap'] > 4
                           and header['height'] >= 28 and header['width'] >= 28})
            checks.append({'name': 'detail-header-icon-is-the-shared-stroke-glyph',
                           'ok': bool(header) and bool(header['path']) and header['color'] not in ('', 'none')})
            await page.close()

            for appearance in ('light', 'dark'):
                page = await load(appearance)
                await open_transfer(page, CURRENT)
                geometry = await page.locator('.account-transfer-body').evaluate('''body => {
                    const card = body.querySelector('.account-target'), rows = [...body.querySelectorAll('.settings-list > .link-row')];
                    const groups = [...body.querySelectorAll('.settings-list')];
                    const target = card.getBoundingClientRect(), first = rows[0].getBoundingClientRect();
                    return {rows: rows.length, cardRadius: getComputedStyle(card).borderTopLeftRadius,
                        heights: [...new Set(rows.map(row => row.getBoundingClientRect().height))],
                        radius: [...new Set(rows.map(row => getComputedStyle(row).borderTopLeftRadius))],
                        groups: [...new Set(groups.map(group => getComputedStyle(group).backgroundColor))],
                        family: getComputedStyle(rows[0]).fontFamily === getComputedStyle(document.documentElement).fontFamily,
                        gap: first.top - target.bottom,
                        scrollX: body.scrollWidth <= body.clientWidth + 1,
                        email: body.querySelector('.account-target small').textContent.trim(),
                        name: body.querySelector('.account-target strong').textContent.trim()};
                }''')
                checks.append({'name': f'account-target-names-the-account-{appearance}',
                               'ok': geometry['email'] == CURRENT and geometry['name'] == 'current'})
                checks.append({'name': f'account-transfer-rows-match-the-shared-card-{appearance}',
                               'ok': geometry['rows'] == 5 and geometry['heights'] == [42]
                               and len(geometry['radius']) == 1 and geometry['radius'][0] == '15.75px'
                               and len(geometry['groups']) == 1 and geometry['family'] and geometry['scrollX']})
                if screenshots:
                    await page.locator('#app').screenshot(path=screenshots / f'account-transfer-{appearance}.png')
                export_row = page.locator(f'{ROW_SELECTOR}[data-action="account-transfer-credential"]')
                chooser_calls = host.choose_export_file.call_count
                await export_row.click()
                confirm = page.get_by_role('button', name='导出未加密 JSON')
                await confirm.wait_for()
                checks.append({'name': f'{appearance}-export-warns-before-file-dialog',
                               'ok': '未加密的登录令牌' in await page.locator('.transfer-help').inner_text()
                               and host.choose_export_file.call_count == chooser_calls})
                if screenshots:
                    await page.locator('#app').screenshot(path=screenshots / f'account-export-confirm-{appearance}.png')
                await page.get_by_role('button', name='取消', exact=True).click()
                checks.append({'name': f'{appearance}-cancel-does-not-export',
                               'ok': await export_row.is_visible()
                               and host.choose_export_file.call_count == chooser_calls})
                if appearance == 'light':
                    await page.locator(f'{ROW_SELECTOR}[data-action="account-transfer-copy"]').click()
                    await page.wait_for_selector('.account-notice')
                    checks.append({'name': 'copy-login-writes-the-standard-line',
                                   'ok': copied == [f'{CURRENT}----{PASSWORD}----{SECRET}']
                                   and '已复制账密与 2FA' in await page.locator('.account-notice').inner_text()})
                    host.choose_export_file.return_value = {'ok': True, 'path': str(saved_text)}
                    await page.locator(f'{ROW_SELECTOR}[data-action="account-transfer-save"]').click()
                    await page.wait_for_function(
                        "document.querySelector('.account-notice')?.textContent.includes('已保存')")
                    checks.append({'name': 'save-login-writes-the-same-line',
                                   'ok': saved_text.read_text(encoding='utf-8').strip()
                                   == f'{CURRENT}----{PASSWORD}----{SECRET}'})
                    host.choose_export_file.return_value = {'ok': True, 'path': str(exported)}
                    await page.locator(f'{ROW_SELECTOR}[data-action="account-transfer-credential"]').click()
                    await confirm.click()
                    await page.wait_for_function(
                        "document.querySelector('.account-notice')?.textContent.includes('已保存')")
                    document = json.loads(exported.read_text(encoding='utf-8'))
                    restored, issues = read_files([exported])
                    checks.append({'name': 'exported-json-is-the-standard-reimportable-file',
                                   'ok': not issues and [item.email for item in restored] == [CURRENT]
                                   and document['auth_mode'] == 'chatgpt'})
                    checks.append({'name': 'exported-json-never-carries-the-vault-password',
                                   'ok': PASSWORD not in exported.read_text(encoding='utf-8')})
                await page.close()

            for appearance in ('light', 'dark'):
                service.vault.forget(EMPTY)
                page = await load(appearance)
                await open_transfer(page, EMPTY)
                state = await rows(page)
                checks.append({'name': f'rows-without-material-are-disabled-and-labelled-{appearance}',
                               'ok': [row['disabled'] for row in state] == [False, True, True, False, False]
                               and [row['state'] for row in state][1:3] == ['未录入', '未录入']})
                if screenshots:
                    await page.locator('#app').screenshot(path=screenshots / f'account-transfer-empty-{appearance}.png')
                if appearance == 'light':
                    await page.locator(f'{ROW_SELECTOR}[data-action="account-fill-open"]').click()
                    await page.wait_for_selector('#account-fill-text')
                    checks.append({'name': 'fill-page-keeps-the-40px-equal-footer',
                                   'ok': await equal_footer(page, '.transfer-footer > .control')})
                    checks.append({'name': 'fill-page-input-is-one-card-sized-to-the-panel',
                                    'ok': await page.locator('.credential-fill-draft').evaluate('''card => {
                                      const field = card.querySelector('#account-fill-text');
                                      const body = card.closest('.sheet-body');
                                      const box = card.getBoundingClientRect();
                                      const inner = field.getBoundingClientRect();
                                      const bodyBox = body.getBoundingClientRect();
                                      const cards = [...body.querySelectorAll('.transfer-card')];
                                      return cards.length === 2 && cards[1] === card
                                        && [...card.children].filter(node => !node.hidden && node.getBoundingClientRect().height > 0).length === 1
                                        && Math.abs(inner.height - box.height) < 1
                                        && inner.height > bodyBox.height * 0.6;
                                    }''')})
                    checks.append({'name': 'fill-page-uses-the-shared-type-and-radius',
                                   'ok': await page.locator('#sheet').evaluate('''sheet => {
                                     const family = getComputedStyle(document.documentElement).fontFamily;
                                     const field = sheet.querySelector('#account-fill-text');
                                     const card = sheet.querySelector('.credential-fill-draft');
                                     const target = sheet.querySelector('.account-target');
                                     return [field, card, target, ...sheet.querySelectorAll('.sheet-foot > .control')]
                                       .every(node => getComputedStyle(node).fontFamily === family)
                                       && parseFloat(getComputedStyle(card).borderTopLeftRadius) === 16
                                       && getComputedStyle(field).fontSize === '11px';
                                   }''')})
                    checks.append({'name': 'save-is-disabled-until-a-line-is-pasted',
                                   'ok': await page.locator('[data-action="account-fill-save"]').is_disabled()})
                    await page.locator('#account-fill-text').fill(f'{EMPTY}----{PASSWORD}----{SECRET}')
                    checks.append({'name': 'pasting-a-line-enables-save',
                                   'ok': not await page.locator('[data-action="account-fill-save"]').is_disabled()})
                    await page.locator('[data-action="account-fill-save"]').click()
                    await page.wait_for_function(
                        "document.querySelector('.credential-status h3')?.textContent === '已保存'")
                    saved = service.vault.get(EMPTY)
                    checks.append({'name': 'save-writes-password-and-2fa-through-the-vault',
                                   'ok': (saved.password, saved.secret) == (PASSWORD, SECRET)})
                    await page.locator('[data-action="account-fill-finish"]').click()
                    await page.wait_for_selector('.account-transfer-body')
                    enabled = [row['disabled'] for row in await rows(page)]
                    checks.append({'name': 'transfer-page-reflects-the-saved-material',
                                   'ok': enabled == [False] * 5})
                await page.close()

            for appearance in ('light', 'dark'):
                page = await load(appearance)
                await open_detail(page, CURRENT)
                if screenshots:
                    await page.locator('#app').screenshot(path=screenshots / f'detail-{appearance}.png')
                await page.locator('.sheet-head [data-action="account-transfer-open"]').click()
                await page.wait_for_selector('#account-fill-text, .account-transfer-body')
                await page.locator(f'{ROW_SELECTOR}[data-action="account-fill-open"]').click()
                await page.wait_for_selector('#account-fill-text')
                if screenshots:
                    await page.locator('#app').screenshot(path=screenshots / f'account-fill-{appearance}.png')
                if appearance == 'light':
                    await page.locator('#account-fill-text').fill(f'{OTHER}----{PASSWORD}----{SECRET}')
                    await page.locator('[data-action="account-fill-save"]').click()
                    await page.wait_for_function(
                        "document.querySelector('#account-fill-error')?.textContent.includes('邮箱与当前账号不一致')")
                    checks.append({'name': 'a-different-email-is-blocked-on-the-account-page',
                                   'ok': service.vault.get(OTHER) is None
                                   and (service.vault.get(CURRENT).password, service.vault.get(CURRENT).secret)
                                   == (PASSWORD, SECRET)})
                    await page.locator('#account-fill-text').fill(OTHER_SECRET)
                    await page.locator('[data-action="account-fill-save"]').click()
                    await page.wait_for_function(
                        "document.querySelector('.credential-status h3')?.textContent === '已保存'")
                    checks.append({'name': 'a-bare-seed-updates-only-the-2fa-key',
                                   'ok': (service.vault.get(CURRENT).password,
                                          service.vault.get(CURRENT).secret) == (PASSWORD, OTHER_SECRET)})
                await page.close()

            page = await load('light')
            await open_transfer(page, CURRENT)
            refreshed = task / 'refreshed.json'
            refreshed.write_bytes(auth(CURRENT, 'second-workspace'))
            other_file = task / 'other.json'
            other_file.write_bytes(auth(OTHER, 'foreign-workspace'))
            host.choose_credential_files.return_value = {'ok': True, 'paths': [str(other_file)]}
            await page.locator(f'{ROW_SELECTOR}[data-action="account-transfer-import"]').click()
            await page.wait_for_function(
                "document.querySelector('.account-notice')?.textContent.includes('所选凭据与当前账号不一致')")
            before = read_credential_bytes(paths.snapshot(CURRENT))
            checks.append({'name': 'a-foreign-credential-never-overwrites-this-account',
                           'ok': json.loads(before)['tokens']['account_id'] == 'test-workspace'})
            host.choose_credential_files.return_value = {'ok': True, 'paths': [str(refreshed)]}
            await page.locator(f'{ROW_SELECTOR}[data-action="account-transfer-import"]').click()
            await page.wait_for_function(
                "document.querySelector('.account-notice')?.textContent.includes('登录凭据已更新')")
            after = json.loads(read_credential_bytes(paths.snapshot(CURRENT)))
            checks.append({'name': 'a-matching-credential-replaces-the-snapshot',
                           'ok': after['tokens']['account_id'] == 'second-workspace'
                           and service.accounts.all() == [CURRENT, OTHER, EMPTY]})
            checks.append({'name': 'transfers-never-touch-the-desktop-auth-file',
                           'ok': read_credential_bytes(paths.auth) == auth(CURRENT)})
            await page.close()
            await engine.close()

    for check in checks:
        if not check['ok']:
            errors.append(check['name'])
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps({'digest': ui_source_digest(), 'checks': checks, 'errors': errors},
                                 ensure_ascii=False, indent=2), encoding='utf-8')
    failed = [check for check in checks if not check['ok']]
    print(json.dumps({'checks': len(checks), 'failed': failed, 'errors': errors}, ensure_ascii=False))
    return bool(failed or errors)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--browser', required=True, type=Path)
    parser.add_argument('--output', required=True, type=Path)
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    raise SystemExit(asyncio.run(main(args.browser, args.output, args.screenshots)))
