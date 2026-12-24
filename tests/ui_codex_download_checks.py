"""Exercise the missing-Codex prompt, one-click download and browser choice."""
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

TRIGGER = '[data-action=login-browser-menu]'


def main(browser, output, screenshots):
    results = []

    def record(name, passed, details=None):
        results.append(dict(name=name, passed=bool(passed), details=details))

    def capture(page, name):
        if screenshots:
            page.mouse.move(0, 0)
            page.wait_for_function("""() => {
              const foot=document.querySelector('.sheet-foot');
              const menu=document.querySelector('.login-browser-menu:not([inert])');
              return !document.querySelector('.sheet-head button')?.__nxMotionOwned
                && !document.querySelector('.codex-download [data-action="download-codex"]')?.getAnimations().length
                && (!foot || getComputedStyle(foot).opacity === '1')
                && (!menu || getComputedStyle(menu).opacity === '1');
            }""")
            filename = f'{name}.png'
            page.screenshot(path=screenshots / filename, animations='disabled')

    html = panel(demo=True)

    def open_page(engine, palette, query):
        page = engine.new_page(viewport={'width': 312, 'height': 458}, color_scheme=palette)
        errors = []
        page.on('pageerror', lambda error: errors.append(str(error)))
        page.set_content(html.replace('location.search', json.dumps(f'?{query}&appearance={palette}')))
        page.wait_for_function('window.NX_CASE_READY || window.NX_CASE_ERROR', timeout=8000)
        assert not page.evaluate('window.NX_CASE_ERROR'), page.evaluate('window.NX_CASE_ERROR')
        page.evaluate("document.body.className='live'")
        return page, errors

    def close_page(page, errors, name):
        record(name + '/no-script-errors', not errors, errors)
        page.close()

    if screenshots:
        screenshots.mkdir(parents=True, exist_ok=True)
    with browser_session(browser) as engine:
        for palette in ('light', 'dark'):
            page, errors = open_page(engine, palette, 'open=add&scenario=codex-missing')
            page.locator('[data-action=start-add]').click()
            card = page.locator('.codex-download')
            expect(card).to_contain_text('下载后无需退出当前账号，即可打开登录窗口')
            expect(page.locator('.login-hero')).not_to_contain_text('仅添加此账号')
            expect(card.get_by_role('button')).to_have_count(1)
            expect(card.get_by_role('button')).to_have_text('下载官方登录组件')
            expect(page.locator('.sheet-foot [data-action=import-credential-open]')).to_be_visible()
            expect(page.locator('[data-action=start-add]')).to_have_text('退出后登录')
            geometry = page.evaluate("""() => {
              const foot=document.querySelector('.sheet-foot');
              const body=document.querySelector('.sheet-body');
              const rail=foot.getBoundingClientRect(), panel=document.querySelector('#app').getBoundingClientRect();
              return {
                height: rail.height, bottom: panel.bottom - rail.bottom,
                singleRow: [...foot.children].every(node => {
                  const r = node.getBoundingClientRect();
                  return r.top === rail.top && r.bottom === rail.bottom;
                }),
                clear: body.getBoundingClientRect().bottom <= rail.top,
              };
            }""")
            record(palette + '/codex-missing/one-clear-action-row',
                   geometry['height'] == 40 and geometry['bottom'] == 20
                   and geometry['singleRow'] and geometry['clear'], geometry)
            if screenshots:
                capture(page, f'codex-missing-{palette}')
            page.locator(TRIGGER).click()
            if screenshots:
                capture(page, f'codex-missing-menu-{palette}')
            record(palette + '/codex-missing/download-browser-menu-labels-fit',
                   page.get_by_role('menu', name='登录浏览器').evaluate("""menu=>{
                     const edge=menu.getBoundingClientRect();
                     return [...menu.querySelectorAll('button span')].every(label=>{
                       const text=document.createRange();
                       text.selectNodeContents(label);
                       const box=text.getBoundingClientRect();
                       return box.left>=edge.left && box.right<=edge.right;
                     });
                   }"""))
            expect(page.get_by_role('menuitemradio', name='默认浏览器（需下载组件）')).to_be_visible()
            if palette == 'light':
                edges = page.evaluate("""() => {
                  const card=document.querySelector('.codex-download');
                  const button=card.querySelector('.control');
                  const menu=document.querySelector('.login-browser-menu');
                  const a=getComputedStyle(card), b=getComputedStyle(button), m=getComputedStyle(menu);
                  return {
                    card: [a.outlineWidth, a.outlineColor],
                    button: [b.borderTopWidth, b.borderTopColor],
                    menu: [m.borderTopWidth, m.borderTopColor],
                  };
                }""")
                record('light/codex-missing/card-button-and-menu-edges',
                       edges['card'] == ['1px', 'rgba(23, 23, 23, 0.08)']
                       and edges['button'] == ['1px', 'rgba(23, 23, 23, 0.08)']
                       and edges['menu'] == ['1px', 'rgba(23, 23, 23, 0.08)'], edges)
            page.keyboard.press('Escape')
            page.locator('[data-action=start-add]').click()
            page.wait_for_function("NXDemo.state().add_state?.phase === 'login'")
            record(palette + '/codex-missing/split-starts-desktop-fallback',
                   page.evaluate("!NXDemo.state().login && !NXDemo.state().current"))
            close_page(page, errors, palette + '/codex-missing')

            page, errors = open_page(engine, palette, 'open=add&scenario=codex-missing')
            page.locator('[data-action=start-add]').click()
            page.locator(TRIGGER).click()
            selected = '默认浏览器' if palette == 'dark' else '空白浏览器'
            page.get_by_role('menuitemradio', name=selected + '（需下载组件）').click()
            confirm = page.locator('[data-action=download-codex]')
            expect(confirm).to_have_text('确认下载并用' + selected + '登录')
            if screenshots:
                capture(page, f'codex-download-confirm-{palette}')
            record(palette + '/codex-download/browser-pick-does-not-start-before-confirmation',
                   page.evaluate("NXDemo.state().codex_missing && !NXDemo.state().login && !NXDemo.state().adding"))
            confirm.click()
            page.wait_for_function("NXDemo.state().login?.phase === 'waiting'")
            record(palette + '/codex-download/keeps-current-account-and-browser',
                   page.evaluate("NXDemo.state().current === 'work-01@example.com'")
                   and page.evaluate('NXDemo.state().login_use_existing') == (palette == 'dark'))
            close_page(page, errors, palette + '/codex-download')

            page, errors = open_page(
                engine,
                palette,
                'open=reauth&scenario=codex-missing&email=work-02%40example.com',
            )
            page.locator('[data-action=start-reauth]').click()
            expect(page.locator('.codex-download')).to_be_visible()
            expect(page.locator('[data-action=start-reauth]')).to_have_text('退出后登录')
            if screenshots:
                capture(page, f'codex-missing-reauth-{palette}')
            record(palette + '/codex-missing-reauth/prompt-and-fallback-entry', True)
            close_page(page, errors, palette + '/codex-missing-reauth')

    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(results, ensure_ascii=False, indent=2), encoding='utf-8')
    passed = sum(row['passed'] for row in results)
    print(f'Codex download UI: {passed}/{len(results)}')
    for row in results:
        if not row['passed']:
            print(json.dumps(row, ensure_ascii=False))
    return int(passed != len(results))


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--browser', required=True, type=Path)
    parser.add_argument('--output', type=Path, default=ROOT / '_wip/evidence/ui-codex-download.json')
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    raise SystemExit(main(args.browser.resolve(), args.output.resolve(), args.screenshots))
