"""Single lightweight existing-browser switch on the restored flow pages.

Uses only synthetic demo fixtures: no real browser profiles, accounts, cookies,
history, login links or native pywebview APIs are touched.
"""
from __future__ import annotations
import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session, demo_html  # noqa: E402


def ready(page):
    page.wait_for_function('window.NX_CASE_READY && window.NXPreview', timeout=8000)
    page.wait_for_timeout(120)


def open_page(engine, query, *, palette='light', width=520):
    context = engine.new_context(viewport={'width': width, 'height': 700},
                                 color_scheme=palette, reduced_motion='reduce')
    page = context.new_page()
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.set_content(demo_html(f'{query}&appearance={palette}'))
    ready(page)
    return context, page, errors


BUTTON_GEOMETRY = '''selector=>{
  const node=document.querySelector(selector);
  if(!node)return null;
  const r=node.getBoundingClientRect(),panel=document.querySelector('#app').getBoundingClientRect();
  return {classes:node.className,text:node.textContent.trim(),height:r.height,width:r.width,
    right:panel.right-r.right,bottom:panel.bottom-r.bottom,
    arrow:!!node.querySelector('svg.icon'),action:node.dataset.action};
}'''


def main(browser, output):
    results = []

    def record(name, passed, extra=None, errors=None):
        results.append({'name': name, 'passed': bool(passed), 'extra': extra or {},
                        'errors': errors or []})

    with browser_session(browser) as engine:
        for palette in ('light', 'dark'):
            # Restored original add page plus the single lightweight switch.
            context, page, errors = open_page(engine, 'open=add&case=add-confirm', palette=palette)
            record('add/original-structure-and-copy-restored', page.evaluate('''()=>{
              const intro=document.querySelector('.add-intro');
              return intro?.querySelector('.confirm-title')?.textContent==='添加新账号'
                &&intro.querySelector('.note')?.textContent==='仅添加此账号。'
                &&!!intro.querySelector('.confirm-mark')
                &&!!document.querySelector('.add-material [data-action="add-paste"]')
                &&!!document.querySelector('.sheet-foot [data-action="import-credential-open"]')
                &&!document.querySelector('.login-options')
                &&!document.querySelector('[data-action="login-keep-current"]')
                &&!document.querySelector('[data-action="login-browser-mode"]')
                &&!document.querySelector('#login-browser')&&!document.querySelector('#login-profile');
            }'''), errors=errors)
            record('add/switch-default-off', page.evaluate('''()=>{
              const sw=document.querySelector('[data-action="login-existing-browser"]');
              return sw?.getAttribute('role')==='switch'&&sw.getAttribute('aria-label')==='使用已有浏览器'
                &&sw.getAttribute('aria-checked')==='false'
                &&sw.closest('.login-browser-toggle')?.textContent.includes('使用已有浏览器');
            }'''), errors=errors)
            add_button = page.evaluate('('+BUTTON_GEOMETRY+')("[data-action=start-add]")')
            page.locator('[data-action="login-existing-browser"]').click()
            page.wait_for_timeout(80)
            record('add/switch-on-updates-state', page.evaluate('''()=>({
              checked:document.querySelector('[data-action="login-existing-browser"]').getAttribute('aria-checked'),
              focus:document.activeElement?.getAttribute('data-action')||''})''') == {
                'checked': 'true', 'focus': 'login-existing-browser'}, errors=errors)
            page.locator('[data-action="start-add"]').click()
            page.wait_for_timeout(120)
            existing_flag = page.evaluate('window.NXDemo.state().login_use_existing')
            record('add/start-passes-existing-browser-choice', existing_flag is True,
                   {'use_existing': existing_flag}, errors)
            context.close()

            context, page, errors = open_page(engine, 'open=add&case=add-confirm', palette=palette)
            page.locator('[data-action="start-add"]').click()
            page.wait_for_timeout(120)
            default_flag = page.evaluate('window.NXDemo.state().login_use_existing')
            record('add/start-default-keeps-isolated', default_flag is False,
                   {'use_existing': default_flag}, errors)
            context.close()

            # Re-login non-current and current pages use the same switch and the
            # same right-arrow primary button geometry as the add page.
            for name, email in (('reauth-other', 'work-02%40example.com'),
                                ('reauth-current', 'work-01%40example.com')):
                context, page, errors = open_page(engine, palette=palette,
                    query=f'open=reauth&case=reauth-card&scenario=reauth-saved&email={email}')
                geometry = page.evaluate('('+BUTTON_GEOMETRY+')("[data-action=start-reauth]")')
                same = (geometry and add_button
                        and geometry['classes'] == add_button['classes']
                        and geometry['arrow'] and add_button['arrow']
                        and abs(geometry['height'] - add_button['height']) < 0.5
                        and abs(geometry['width'] - add_button['width']) < 0.5
                        and abs(geometry['right'] - add_button['right']) < 0.5
                        and abs(geometry['bottom'] - add_button['bottom']) < 0.5)
                switches = page.evaluate('''()=>[...document.querySelectorAll('[data-action="login-existing-browser"]')].length''')
                record(f'flow/{name}-uses-shared-login-button-and-single-switch',
                       bool(same) and switches == 1 and '打开登录窗口' in geometry['text']
                       and not page.evaluate('!!document.querySelector("[data-action=login-keep-current],#login-browser,#login-profile")'),
                       {'geometry': geometry, 'add': add_button, 'switches': switches}, errors)
                page.locator('[data-action="login-existing-browser"]').click()
                page.wait_for_timeout(80)
                page.locator('[data-action="start-reauth"]').click()
                page.wait_for_timeout(120)
                started = page.evaluate('''()=>({use_existing:window.NXDemo.state().login_use_existing,
                  kind:window.NXDemo.state().login?.kind,email:window.NXDemo.state().login?.email})''')
                record(f'flow/{name}-start-passes-existing-browser-choice',
                       started['use_existing'] is True and started['kind'] == 'reauth'
                       and started['email'] == ('work-02@example.com' if name == 'reauth-other' else 'work-01@example.com'),
                       started, errors)
                context.close()

            # Original clipboard card stays reachable at normal and narrow width.
            for width in (312, 300):
                context, page, errors = open_page(engine, 'open=add&case=add-confirm',
                                                  palette=palette, width=width)
                page.locator('[data-action="login-existing-browser"]').click()
                page.locator('[data-action="add-paste"]').scroll_into_view_if_needed()
                metrics = page.evaluate('''()=>{
                  const app=document.querySelector('#app'),body=document.querySelector('.sheet-body');
                  const button=document.querySelector('[data-action="add-paste"]');
                  const r=button.getBoundingClientRect(),card=document.querySelector('.add-material').getBoundingClientRect();
                  const foot=document.querySelector('.sheet-foot').getBoundingClientRect();
                  const top=document.elementFromPoint(r.left+r.width/2,r.top+r.height/2);
                  return {width:app.clientWidth,
                    reachable:!!top&&(top===button||button.contains(top)),
                    noFooterOverlap:r.bottom<=foot.top+0.5,
                    noOverflow:app.scrollWidth<=app.clientWidth+1&&body.scrollWidth<=body.clientWidth+1,
                    cardVisible:card.top>=0&&card.bottom<=innerHeight};
                }''')
                record(f'add/clipboard-import-reachable-{width}',
                       metrics['width'] == width and metrics['reachable'] and metrics['noFooterOverlap']
                       and metrics['noOverflow'] and metrics['cardVisible'], metrics, errors)
                context.close()

            # Keyboard activation keeps focus on the switch and toggles state.
            context, page, errors = open_page(engine, 'open=add&case=add-confirm', palette=palette)
            page.locator('[data-action="login-existing-browser"]').focus()
            page.keyboard.press('Space')
            page.wait_for_timeout(80)
            keyboard = page.evaluate('''()=>({
              checked:document.querySelector('[data-action="login-existing-browser"]').getAttribute('aria-checked'),
              focus:document.activeElement?.getAttribute('data-action')||''})''')
            record('keyboard/switch-activation-preserves-focus', keyboard == {
                'checked': 'true', 'focus': 'login-existing-browser'}, keyboard, errors)
            context.close()

            # Demo bridge parity: adding the current account is rejected and
            # cancel clears the per-login existing-browser choice.
            context, page, errors = open_page(engine, 'open=add&case=add-confirm', palette=palette)
            rejected = page.evaluate('''async()=>await window.NXDemo.call('add_start','work-01@example.com',true)''')
            record('demo/current-account-add-is-rejected',
                   rejected == {'ok': False, 'error': '这是当前账号，请使用重新登录'}
                   and not page.evaluate('!!window.NXDemo.state().login'),
                   rejected, errors)
            page.locator('[data-action="login-existing-browser"]').click()
            page.wait_for_timeout(80)
            page.locator('[data-action="start-add"]').click()
            page.wait_for_function('window.NXDemo.state().login !== null', timeout=3000)
            page.wait_for_timeout(80)
            started = page.evaluate('window.NXDemo.state().login_use_existing')
            page.locator('[data-action="cancel-add"]').click()
            page.wait_for_function('window.NXDemo.state().login === null', timeout=4000)
            cleared = page.evaluate('window.NXDemo.state().login_use_existing')
            record('demo/cancel-clears-existing-browser-choice',
                   started is True and cleared is False,
                   {'started': started, 'cleared': cleared}, errors)
            context.close()

    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(results, ensure_ascii=False, indent=2), encoding='utf-8')
    passed = sum(1 for row in results if row['passed'])
    print(f'Login options UI: {passed}/{len(results)}')
    for row in results:
        if not row['passed']:
            print(json.dumps(row, ensure_ascii=False))
    return int(passed != len(results))


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--browser', required=True, type=Path)
    parser.add_argument('--output', type=Path, default=ROOT / 'docs/validation/ui-login-options.json')
    args = parser.parse_args()
    raise SystemExit(main(args.browser.resolve(), args.output.resolve()))
