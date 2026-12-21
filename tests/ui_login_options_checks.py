"""Exercise browser choice and clipboard layout using synthetic demo data."""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from playwright.sync_api import expect

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session  # noqa: E402
from build import panel  # noqa: E402

GOOD = '邮箱：user.demo.1a@example.com   G密码：Abc!#@12XY&zDemo   2FA：JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP'
BAD = '邮箱：demo@example.com\n备注：请手动核对'
ADD = 'open=add&case=add-confirm'
REAUTH = 'open=reauth&case=reauth-card&scenario=reauth-saved&email='
TRIGGER = '[data-action=login-browser-menu]'

GEOMETRY = """() => {
  const foot = document.querySelector('.sheet-foot');
  const body = document.querySelector('.sheet-body');
  const rail = foot.getBoundingClientRect();
  const panel = document.querySelector('#app').getBoundingClientRect();
  const raw = document.querySelector('.add-original pre')?.getBoundingClientRect();
  const viewport = body.getBoundingClientRect();
  const split = foot.querySelector('.login-browser-split');
  const trigger = foot.querySelector('.login-browser-trigger');
  const start = foot.querySelector('.login-browser-start');
  return {
    height: rail.height, bottom: panel.bottom - rail.bottom,
    singleRow: [...foot.children].every(node => {
      const r = node.getBoundingClientRect();
      return r.top === rail.top && r.bottom === rail.bottom;
    }),
    clear: viewport.bottom <= rail.top && getComputedStyle(foot).maskImage === 'none',
    raw: !raw || (raw.top >= viewport.top && raw.bottom <= viewport.bottom &&
      body.dataset.fadeBottom !== '1' && body.dataset.fadeTop !== '1'),
    split: split?.getBoundingClientRect().width ?? null,
    trigger: trigger?.getBoundingClientRect().width ?? null,
    joined: !start || (start.getBoundingClientRect().right === trigger.getBoundingClientRect().left
       && getComputedStyle(start).borderTopRightRadius === '0px'
       && getComputedStyle(trigger).borderTopLeftRadius === '0px'),
  };
}"""


def main(browser, output, screenshots):
    results = []

    def record(name, check, details=None):
        results.append(dict(name=name, passed=bool(check), details=details))

    def capture(page, name, prefix='d'):
        if screenshots:
            page.mouse.move(0, 0)
            page.wait_for_function("""() => !document.querySelector('.sheet-head button')?.__nxMotionOwned
              && getComputedStyle(document.querySelector('.sheet-foot')).opacity === '1'
              && (document.querySelector('.login-browser-menu:not([inert])') === null ||
                getComputedStyle(document.querySelector('.login-browser-menu')).opacity === '1')""")
            page.screenshot(path=screenshots / f'{prefix}-{name}.png', animations='disabled')

    html = panel(demo=True)

    def open_page(engine, palette, query=ADD, fixture=None, width=312):
        page = engine.new_page(viewport={'width': width, 'height': 458}, color_scheme=palette)
        errors = []
        page.on('pageerror', lambda error: errors.append(str(error)))
        page.set_content(html.replace('location.search', json.dumps(f'?{query}&appearance={palette}')))
        page.wait_for_function('window.NX_CASE_READY || window.NX_CASE_ERROR', timeout=8000)
        assert not page.evaluate('window.NX_CASE_ERROR'), page.evaluate('window.NX_CASE_ERROR')
        page.evaluate("document.body.className='live'")
        if fixture is not None:
            page.evaluate("""fixture=>Object.defineProperty(navigator, 'clipboard', {
                value:{readText:async()=>fixture}})""", fixture)
            page.locator('[data-action=add-paste]').click()
            page.locator('.add-original pre' if fixture == BAD else '.vault-verifier').wait_for()
        return page, errors

    def close_page(page, errors, name):
        record(name + '/no-script-errors', not errors, errors)
        page.close()

    def layout(page, name, split=True):
        geometry = page.evaluate(GEOMETRY)
        record(name + '/one-clear-action-row', geometry['height'] == 40
               and geometry['bottom'] == 20 and geometry['singleRow']
               and geometry['clear'] and geometry['raw'] and geometry['joined'] and
               (32 <= geometry['trigger'] <= 34 if split else geometry['split'] is None),
               geometry)
        return geometry

    if screenshots:
        screenshots.mkdir(parents=True, exist_ok=True)
    with browser_session(browser) as engine:
        for palette in ('light', 'dark'):
            page, errors = open_page(engine, palette, fixture=GOOD)
            main_button = page.locator('[data-action=start-add]')
            trigger = page.locator(TRIGGER)
            menu = page.get_by_role('menu', name='登录浏览器')
            expect(main_button).to_have_accessible_name('打开登录窗口（空白浏览器）')
            expect(trigger).to_have_attribute('aria-expanded', 'false')
            record(palette + '/default-mode-and-no-toggle',
                   page.locator('.login-browser-toggle').count() == 0
                   and trigger.locator('svg').count() == 1)
            add_geometry = layout(page, palette + '/add-success')
            capture(page, f'add-{palette}', prefix='u')
            capture(page, f'add-success-{palette}')
            trigger.click()
            blank = menu.get_by_role('menuitemradio', name='空白浏览器')
            existing = menu.get_by_role('menuitemradio', name='默认浏览器')
            expect(blank).to_have_attribute('aria-checked', 'true')
            expect(existing).to_have_attribute('aria-checked', 'false')
            expect(blank).to_be_focused()
            record(palette + '/menu-anchors-above-right', menu.evaluate("""menu=>{
              const a=menu.getBoundingClientRect(), b=menu.parentElement.getBoundingClientRect();
              const item=menu.querySelector('button');
              const hit=document.elementFromPoint(a.right-12,a.top+16);
              return a.right===b.right && a.bottom<b.top && a.top>0 && item.contains(hit);
            }"""))
            capture(page, f'add-menu-{palette}')
            page.keyboard.press('Escape')
            expect(trigger).to_be_focused()
            expect(trigger).to_have_attribute('aria-expanded', 'false')
            trigger.focus()
            page.keyboard.press('ArrowDown')
            expect(blank).to_be_focused()
            page.keyboard.press('ArrowDown')
            expect(existing).to_be_focused()
            page.keyboard.press('ArrowUp')
            expect(blank).to_be_focused()
            page.keyboard.press('ArrowDown')
            page.keyboard.press('Enter')
            expect(main_button).to_have_accessible_name('打开登录窗口（默认浏览器）')
            expect(trigger).to_be_focused()
            trigger.click()
            expect(existing).to_have_attribute('aria-checked', 'true')
            page.locator('.sheet-head h2').click()
            expect(trigger).to_have_attribute('aria-expanded', 'false')
            trigger.focus()
            page.keyboard.press('ArrowUp')
            expect(existing).to_be_focused()
            page.keyboard.press('Shift+Tab')
            expect(trigger).to_have_attribute('aria-expanded', 'false')
            expect(main_button).to_be_focused()
            record(palette + '/keyboard-selection-escape-tab-and-outside-click', True)
            main_button.click()
            page.wait_for_function("NXDemo.state().login?.kind === 'add'")
            record(palette + '/add-selected-browser-forwarded',
                   page.evaluate('NXDemo.state().login_use_existing') is True)
            page.locator('[data-action=cancel-add]').click()
            page.wait_for_function('!NXDemo.state().login')
            expect(page.locator('#sheet')).to_be_hidden()
            record(palette + '/demo-cancel-clears-browser', page.evaluate('NXDemo.state().login_use_existing') is False)
            reopen_add = "NXPreview.open(new URLSearchParams('open=add'))"
            page.evaluate(reopen_add)
            expect(main_button).to_have_accessible_name('打开登录窗口（空白浏览器）')
            main_button.click()
            page.wait_for_function("NXDemo.state().login?.kind === 'add'")
            record(palette + '/reentered-add-launches-blank',
                   page.evaluate('NXDemo.state().login_use_existing') is False)
            close_page(page, errors, palette + '/add-success')

            page, errors = open_page(engine, palette, fixture=BAD)
            layout(page, palette + '/add-failed', split=False)
            raw = page.locator('.add-original pre')
            save = page.get_by_role('button', name='保存资料', exact=True)
            record(palette + '/failed-raw-and-plain-save',
                   raw.text_content() == BAD and raw.evaluate("n=>getComputedStyle(n).userSelect==='text'")
                   and page.locator('#add-email').input_value() == 'demo@example.com'
                   and page.locator('.add-original [role=status]').count() == 1
                   and page.locator('.flow-status').count() == 0
                   and save.locator('svg').count() == 0 and save.is_visible()
                   and page.locator(TRIGGER).count() == 0)
            capture(page, f'add-failed-{palette}')
            close_page(page, errors, palette + '/add-failed')

            for kind, number in (('current', '01'), ('other', '02')):
                email = f'work-{number}@example.com'
                name = f'{palette}/reauth-{kind}'
                page, errors = open_page(engine, palette, REAUTH + email.replace('@', '%40'))
                geometry = layout(page, name)
                record(name + '/full-width-shared-split', geometry['split'] > add_geometry['split']
                       and geometry['trigger'] == add_geometry['trigger']
                       and page.locator('.sheet-foot > *').count() == 1
                       and page.locator('.sheet-foot [data-action=back]').count() == 0)
                expect(page.locator('.login-hero h3')).to_have_text('重新登录')
                expect(page.locator('.login-material .vault-line')).to_have_count(3)
                expect(page.locator('.login-material .vault-remain')).to_be_visible()
                capture(page, f'reauth-{kind}-{palette}', prefix='u')
                page.locator(TRIGGER).click()
                page.get_by_role('menuitemradio', name='默认浏览器').click()
                button = page.locator('[data-action=start-reauth]')
                expect(button).to_have_accessible_name('打开登录窗口（默认浏览器）')
                page.locator('.sheet-head [data-action=back]').click()
                page.evaluate('query=>NXPreview.open(new URLSearchParams(query))', REAUTH + email)
                expect(button).to_have_accessible_name('打开登录窗口（空白浏览器）')
                record(name + '/back-resets-unsubmitted-choice', True)
                page.locator(TRIGGER).click()
                page.get_by_role('menuitemradio', name='默认浏览器').click()
                button.click()
                page.wait_for_function("NXDemo.state().login?.kind === 'reauth'")
                record(name + '/selected-browser-and-account-forwarded',
                       page.evaluate("""email=>NXDemo.state().login_use_existing &&
                           NXDemo.state().login.email===email""", email))
                close_page(page, errors, name)

            page, errors = open_page(engine, palette, 'open=reauth&scenario=reauth&email=remote%40example.com')
            name = palette + '/reauth-unsaved'
            layout(page, name)
            record(name + '/visible-completion-rows', page.evaluate("""() => {
                const card = document.querySelector('.login-material');
                const rows = [...card.querySelectorAll('.vault-line')];
                const body = document.querySelector('.sheet-body').getBoundingClientRect();
                return card.textContent.includes('未保存登录资料') && rows.length === 3
                    && rows.every(row => row.getBoundingClientRect().bottom <= body.bottom)
                    && !!card.querySelector('[data-action=vault-edit]')
                    && !!card.querySelector('[data-action=vault-import-authenticator]');
            }"""))
            if palette == 'light':
                capture(page, 'reauth-unsaved-light', prefix='u')
            close_page(page, errors, name)

            page, errors = open_page(engine, palette, width=300)
            paste = page.locator('[data-action=add-paste]')
            paste.click(trial=True)
            record(palette + '/narrow-clipboard-card-reachable', paste.evaluate(
                """button=>{
                  const r=button.getBoundingClientRect(), foot=document.querySelector('.sheet-foot');
                  const hit=document.elementFromPoint(r.left+r.width/2,r.top+r.height/2);
                  return button.contains(hit) && r.bottom<=foot.getBoundingClientRect().top
                    && document.querySelector('#app').scrollWidth<=innerWidth;
                }"""))
            rejected = page.evaluate("NXDemo.call('add_start','work-01@example.com',true)")
            record(palette + '/demo-rejects-current-account-add',
                   rejected == {'ok': False, 'error': '这是当前账号，请使用重新登录'}
                   and not page.evaluate('!!NXDemo.state().login'))
            page.locator(TRIGGER).click()
            page.get_by_role('menuitemradio', name='默认浏览器').click()
            page.locator('.sheet-head [data-action=back]').click()
            page.evaluate(reopen_add)
            expect(page.locator('[data-action=start-add]')).to_have_accessible_name('打开登录窗口（空白浏览器）')
            record(palette + '/back-resets-unsubmitted-choice', True)
            close_page(page, errors, palette + '/add-narrow')

    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(results, ensure_ascii=False, indent=2), encoding='utf-8')
    passed = sum(row['passed'] for row in results)
    print(f'Login options UI: {passed}/{len(results)}')
    for row in results:
        if not row['passed']:
            print(json.dumps(row, ensure_ascii=False))
    return int(passed != len(results))


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--browser', required=True, type=Path)
    parser.add_argument('--output', type=Path, default=ROOT / '_wip/evidence/ui-login-options.json')
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    raise SystemExit(main(args.browser.resolve(), args.output.resolve(), args.screenshots))
