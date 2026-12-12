"""Offline item 63 regressions with the shipped desktop and mobile views."""
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session, demo_html
from build_mobile_harness import stage

OUT = ROOT / '_wip/item63-screenshots'


def desktop(browser, theme):
    page = browser.new_page(viewport={'width': 312, 'height': 458}, device_scale_factor=1.75,
                            reduced_motion='reduce', color_scheme=theme)
    page.set_default_timeout(5000)

    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))

    def show(route):
        page.goto('about:blank')
        page.set_content(demo_html(f'appearance={theme}&open={route}'))
        page.wait_for_selector('.sheet-head')
        page.wait_for_timeout(450)
        assert page.locator('.sheet-head').evaluate("e=>getComputedStyle(e).borderBottomWidth==='0px'")
        assert page.locator('.sheet-body').evaluate("e=>getComputedStyle(e).maskImage.includes('6px')")

    def snap(name):
        page.wait_for_timeout(360)
        page.screenshot(path=OUT / f'{theme}-{name}.png')

    def scroll(y):
        assert page.locator('.sheet-body').evaluate('''(e,y)=>{
          e.scrollTop=y; return e.scrollTop>0 && e.scrollWidth<=e.clientWidth;
        }''', y)

    show('settings')
    scroll(25)
    snap('settings-topfade')
    if theme == 'light':
        show('usage&scenario=archived-history')
        page.locator('[data-action=usage-period][data-value="7"]').click()
        page.wait_for_timeout(450)
        scroll(50)
        snap('usage-topfade')
        scroll(9999)
        archived = page.locator('.usage-account.archived')
        assert '末次累计' in archived.inner_text()
        saved = archived.locator('.usage-number').get_attribute('data-count-value')
        current = page.locator('.usage-total').get_attribute('data-count-value')
        assert int(saved) > int(current) > 0
        snap('usage-archived')
        archived.click()
        page.wait_for_selector('.usage-account-details')
        assert '末次累计 Tokens' in page.locator('.usage-headline').inner_text()
        assert page.locator('.usage-total').get_attribute('data-count-value') == saved
        assert page.locator('.agent-quota-window').count() == 2
        assert '历史趋势' in page.locator('.usage-chart-heading').inner_text()
        assert page.locator('.trend-bar:not(.missing)').count() > 0
        snap('usage-archived-detail')
    show('remote')
    page.locator('.sheet-head [data-action=remote-toggle]').click()
    page.wait_for_selector('.remote-desktop[data-state=paused]')
    assert page.locator('.remote-guide').count() == 0
    assert page.locator('[data-action=remote-toggle]').count() == 1
    if theme == 'light':
        snap('remote-paused')
    page.locator('[data-action=remote-toggle]').click()
    page.locator('[data-action=remote-picker]').click()
    page.locator('[data-action=remote-mode][data-value=tailscale]').click()
    page.wait_for_selector('.remote-qr-image')
    if theme == 'dark':
        snap('remote-active')
    page.locator('[data-action=remote-mode][data-value=wifi]').click()
    page.wait_for_selector('.remote-wifi-trust')
    page.locator('[data-action=remote-picker]').click()
    page.locator('[data-action=remote-revoke]').first.click()
    page.locator('[data-action=remote-confirm]').click()
    page.wait_for_function("document.querySelectorAll('.remote-device').length===1")
    assert not errors, errors
    page.close()


def mobile(browser, theme, harness):
    page = browser.new_page(viewport={'width': 390, 'height': 844}, device_scale_factor=1,
                            color_scheme=theme, is_mobile=True, has_touch=True)
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.goto((harness / 'native.html').as_uri() + '?preview=1')
    page.wait_for_selector('.nx-entry')
    page.evaluate("document.getElementById('nativePreview').hidden=true")
    page.wait_for_timeout(420)
    page.screenshot(path=OUT / f'web-mobile-{theme}-entry.png')
    page.locator('.nx-entry').tap()
    page.wait_for_selector('.nx-switch')
    page.wait_for_timeout(400)
    page.screenshot(path=OUT / f'web-mobile-{theme}.png')
    assert page.evaluate('''() => {
      const body=document.querySelector('#nativeSheetBody');
      return body.scrollWidth<=body.clientWidth && body.scrollHeight<=body.clientHeight+1 &&
        [...document.querySelectorAll('.nx-entry,.nx-switch,.nx-account-row')].every(el=>{
          const b=el.getBoundingClientRect();
          return b.width>=44 && b.height>=44 && b.x>=0 && b.right<=390 && b.bottom<=844;
        });
    }''')
    # Simulate delayed responses from a previous sheet and a refused toggle.
    page.evaluate('''() => {
        const app=window.nativeRemoteApp;
        app.api=async path=>({ok:false});
    }''')
    page.locator('.nx-switch').tap()
    assert page.locator('.nx-switch').get_attribute('aria-checked') == 'true'
    page.evaluate('''() => {
        const app=window.nativeRemoteApp;
        app.closePanel(false,false);
        app.api=()=>new Promise(resolve=>window.finishRead=resolve);
        document.querySelector('.nx-entry').click();
        app.closePanel(false,false);
        app.settingsSheet();
        window.finishRead({ok:true,accounts:[],resume:{enabled:false}});
    }''')
    page.wait_for_timeout(300)
    assert page.locator('#nativeSheetTitle').inner_text() == '设置'
    assert page.locator('.nx-switch').count() == 0
    assert not errors, errors
    page.close()


if __name__ == '__main__':
    OUT.mkdir(exist_ok=True, parents=True)
    harness = ROOT / '_wip/mobile-harness'
    stage(harness, ROOT / '_wip/build/resources')
    with browser_session(Path(sys.argv[1])) as browser:
        for appearance in ('dark', 'light'):
            mobile(browser, appearance, harness)
            desktop(browser, appearance)
            print(appearance, 'passed')
