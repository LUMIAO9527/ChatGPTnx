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
              const card=document.querySelector('.codex-download');
              const material=document.querySelector('.login-material');
              const stable=node=>!node||getComputedStyle(node).opacity==='1';
              return !document.getAnimations().some(animation=>animation.playState==='running')
                && !document.querySelector('.sheet-head button')?.__nxMotionOwned
                && stable(card) && stable(material)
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
        page = engine.new_page(viewport={'width': 312, 'height': 458}, reduced_motion='reduce')
        page.set_default_timeout(8000)
        errors = []
        page.on('pageerror', lambda error: errors.append(str(error)))
        fixture = """<head><script>
          window.codexFixture={checks:0,starts:0};
          const account={email:'active@example.invalid',plan:'plus',windows:[],ok:true};
          window.pywebview={api:new Proxy({}, {get:(_,method)=>async()=>{
            if(method==='get_data')return {accounts:[account],current:account.email,settings:{}};
            if(method==='codex_capability'){
              codexFixture.checks++;
              return new Promise(resolve=>{codexFixture.resolve=resolve;});
            }
            if(method==='add_start')codexFixture.starts++;
            return {ok:true};
          }})};
        </script>"""
        page.set_content(panel(demo=False).replace('<head>', fixture, 1))
        page.evaluate('nxShown()')
        page.locator('#home [data-action=add]').click()
        page.wait_for_function('codexFixture.checks===1')
        expect(page.locator('[data-action=start-add]')).to_be_disabled()
        slot = page.locator('[data-codex-slot]')
        expect(slot).to_contain_text('正在确认登录组件')
        page.locator('[data-action=toggle-add-fields]').click()
        page.locator('#add-email').fill('draft@example.invalid')
        page.locator('#add-password').fill('example test value')
        page.evaluate("codexFixture.resolve({state:'missing',source:null})")
        expect(slot).to_contain_text('未检测到 Codex CLI')
        expect(page.locator('#add-email')).to_have_value('draft@example.invalid')
        expect(page.locator('#add-password')).to_have_value('example test value')
        expect(page.locator('[data-action=start-add]')).to_have_text('退出后登录')
        expect(page.locator('.status-dock .status-notification:visible')).to_have_count(0)
        record('production/preflight-preserves-draft-before-any-login-request',
               page.evaluate('codexFixture.starts===0'))
        close_page(page, errors, 'production/preflight')

        for palette in ('light', 'dark'):
            page, errors = open_page(engine, palette, 'open=add&scenario=codex-missing')
            card = page.locator('.codex-download')
            expect(card).to_contain_text('未检测到 Codex CLI')
            expect(card).to_contain_text('下载后无需退出当前账号')
            expect(card).not_to_contain_text('即可打开登录窗口')
            expect(page.locator('.login-hero')).not_to_contain_text('仅添加此账号')
            expect(card.get_by_role('button')).to_have_count(1)
            expect(card.get_by_role('button')).to_have_text('下载组件')
            expect(page.locator('.sheet-foot [data-action=import-credential-open]')).to_be_visible()
            expect(page.locator('[data-action=start-add]')).to_have_text('退出后登录')
            compact = page.evaluate("""() => {
              const card=document.querySelector('.codex-download');
              const material=document.querySelector('.login-material');
              const avatar=card.querySelector('.avatar');
              const copy=card.querySelector('.codex-download-copy');
              const title=copy.querySelector('strong');
              const subtitle=copy.querySelector('small');
              const button=card.querySelector('.codex-download-action');
              const rect=node=>node.getBoundingClientRect();
              const c=rect(card), m=rect(material), a=rect(avatar), b=rect(button);
              const t=rect(title), s=rect(subtitle), body=rect(document.querySelector('.sheet-body'));
              return {
                height:c.height, materialHeight:m.height,
                row: a.left>=c.left && a.right<=copy.getBoundingClientRect().left+0.5
                  && copy.getBoundingClientRect().right<=b.left+0.5
                  && b.right<=c.right && b.top>=c.top && b.bottom<=c.bottom,
                singleLine: t.height<=18 && s.height<=16
                  && title.scrollWidth<=title.clientWidth && subtitle.scrollWidth<=subtitle.clientWidth,
                compact: b.width < c.width*0.45,
                materialVisible: m.bottom<=body.bottom+0.5,
              };
            }""")
            record(palette + '/codex-missing/compact-card-matches-neighbor',
                   abs(compact['height'] - 64) < 0.5 and abs(compact['materialHeight'] - 64) < 0.5
                   and compact['row'] and compact['singleLine'] and compact['compact']
                   and compact['materialVisible'], compact)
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
            edges = page.evaluate("""() => {
              const card=document.querySelector('.codex-download');
              const button=card.querySelector('.control');
              const menu=document.querySelector('.login-browser-menu');
              const a=getComputedStyle(card), b=getComputedStyle(button), m=getComputedStyle(menu);
              return {
                card: a.boxShadow,
                button: [b.borderTopWidth, b.borderTopColor],
                menu: [m.borderTopWidth, m.borderTopColor, m.backdropFilter,
                       getComputedStyle(menu.closest('.sheet-foot')).willChange],
              };
            }""")
            record(palette + '/codex-missing/card-button-and-menu-edges',
                   edges['button'][0] == edges['menu'][0] == '1px'
                   and edges['button'][1] != 'rgba(0, 0, 0, 0)'
                   and edges['menu'][1] != edges['button'][1]
                   and edges['menu'][2] == 'blur(20px) saturate(1.6)'
                   and edges['menu'][3] == 'auto'
                   and edges['card'] == f"{edges['button'][1]} 0px 0px 0px 1px inset", edges)
            page.keyboard.press('Escape')
            page.locator('[data-action=start-add]').click()
            page.wait_for_function("NXDemo.state().add_state?.phase === 'login'")
            record(palette + '/codex-missing/split-starts-desktop-fallback',
                   page.evaluate("!NXDemo.state().login && !NXDemo.state().current"))
            close_page(page, errors, palette + '/codex-missing')

            page, errors = open_page(engine, palette, 'open=add&scenario=codex-missing')
            expect(page.locator('.codex-download')).to_be_visible()
            page.locator(TRIGGER).click()
            selected = '默认浏览器' if palette == 'dark' else '空白浏览器'
            page.get_by_role('menuitemradio', name=selected + '（需下载组件）').click()
            confirm = page.locator('[data-action=download-codex]')
            expect(confirm).to_have_text('确认下载')
            expect(page.locator('.codex-download-copy small')).to_have_text('将用' + selected + '登录')
            confirm_state = page.evaluate("""() => {
              const card=document.querySelector('.codex-download');
              const subtitle=card.querySelector('small');
              return {
                height:card.getBoundingClientRect().height,
                singleLine: subtitle.scrollWidth<=subtitle.clientWidth
                  && subtitle.getBoundingClientRect().height<=16,
              };
            }""")
            record(palette + '/codex-download/confirmation-keeps-card-height',
                   abs(confirm_state['height'] - 64) < 0.5 and confirm_state['singleLine'], confirm_state)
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
            expect(page.locator('.codex-download')).to_be_visible()
            expect(page.locator('.codex-download-copy strong')).to_have_text('未检测到 Codex CLI')
            expect(page.locator('[data-action=start-reauth]')).to_have_text('退出后登录')
            reauth_fit = page.evaluate("""() => {
              const card=document.querySelector('.codex-download').getBoundingClientRect();
              const material=document.querySelector('.login-material').getBoundingClientRect();
              const body=document.querySelector('.sheet-body').getBoundingClientRect();
              return {cardHeight:card.height, materialVisible:material.bottom<=body.bottom+0.5};
            }""")
            record(palette + '/codex-missing-reauth/compact-card-keeps-credentials-in-view',
                   abs(reauth_fit['cardHeight'] - 64) < 0.5 and reauth_fit['materialVisible'], reauth_fit)
            if screenshots:
                capture(page, f'codex-missing-reauth-{palette}')
            record(palette + '/codex-missing-reauth/prompt-and-fallback-entry', True)
            close_page(page, errors, palette + '/codex-missing-reauth')

            page, errors = open_page(engine, palette, 'open=add&scenario=codex-downloading')
            card = page.locator('.codex-download')
            expect(card).to_be_visible()
            expect(card.locator('strong')).to_have_text('正在下载组件')
            expect(card.locator('small')).to_have_text('正在下载官方登录组件…')
            expect(card.get_by_role('button')).to_have_text('取消')
            expect(page.locator('.sheet-foot [data-action=cancel-codex-download]')).to_have_count(0)
            expect(page.locator('.status-dock .status-notification:visible')).to_have_count(0)
            downloading_state = page.evaluate("""() => {
              const card=document.querySelector('.codex-download');
              const button=card.querySelector('.codex-download-action');
              const copy=card.querySelector('.codex-download-copy');
              return {
                height:card.getBoundingClientRect().height,
                singleLine: copy.querySelector('strong').scrollWidth<=copy.querySelector('strong').clientWidth
                  && copy.querySelector('small').scrollWidth<=copy.querySelector('small').clientWidth,
                compact: button.getBoundingClientRect().width < card.getBoundingClientRect().width*0.45,
              };
            }""")
            record(palette + '/codex-downloading/compact-progress-card',
                   abs(downloading_state['height'] - 64) < 0.5 and downloading_state['singleLine']
                   and downloading_state['compact'], downloading_state)
            if screenshots:
                capture(page, f'codex-downloading-{palette}')
            close_page(page, errors, palette + '/codex-downloading')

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
