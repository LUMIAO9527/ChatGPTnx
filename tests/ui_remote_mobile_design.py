"""Headless loopback checks for the phone remote workspace layout and themes."""
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from build_mobile_harness import fixture
from browser_session import browser_session


def rect(page, selector):
    box = page.locator(selector).bounding_box()
    assert box, selector
    return box


def layout(page):
    return page.evaluate("""()=>['#screen','#stage','canvas','#trackpad','#tools']
      .map(s=>{const r=document.querySelector(s).getBoundingClientRect();
        return [r.x,r.y,r.width,r.height]})""")


def visible_controls(page):
    return page.evaluate("""()=>[...document.querySelectorAll('#screen button,select,#trackpad')]
      .filter(e=>e.offsetWidth).map(e=>{const r=e.getBoundingClientRect();
        return [e.id||e.tagName,r.width,r.height]})""")


def run_theme(browser, theme, out):
    with fixture(True) as remote:
        page = browser.new_page(viewport=dict(width=390, height=844), color_scheme=theme,
                                has_touch=True)
        page.set_default_timeout(6000)
        errors = []
        page.on('pageerror', lambda error: errors.append(str(error)))
        try:
            page.goto(remote.url)
            page.wait_for_selector('#choices button')
            assert page.evaluate('document.documentElement.dataset.appearance') == theme
            assert not page.locator('#panel').is_visible()
            assert page.locator('#screen').is_visible()
            assert page.evaluate("document.querySelector('#work').offsetHeight") == 0
            assert page.locator('#choices button').count() == 5
            picker = rect(page, '#picker')
            assert picker['height'] <= 48 and picker['y'] <= 12, picker
            controls = visible_controls(page)
            assert all(width >= 44 and height >= 44 for _, width, height in controls), controls
            page.screenshot(path=str(out / f'initial-{theme}.png'))

            page.select_option('#windows', 'fixture')
            page.wait_for_selector('#keyboard:enabled')
            page.wait_for_selector('canvas')
            page.wait_for_timeout(200)
            stage, track, tools = (rect(page, selector) for selector in
                                   ('#stage', '#trackpad', '#tools'))
            picker = rect(page, '#picker')
            assert stage['y'] + stage['height'] <= track['y'] + .5, (stage, track)
            assert track['y'] + track['height'] <= tools['y'] + .5, (track, tools)
            assert tools['y'] + tools['height'] >= 844 - 16, tools
            assert stage['height'] / 844 >= .5, stage
            assert abs(stage['x'] - picker['x']) < 1 and abs(stage['width'] - picker['width']) < 1
            canvas = rect(page, 'canvas')
            assert abs(canvas['width'] - picker['width']) <= 2, (canvas, picker)
            assert track['height'] >= 96 and track['height'] <= 300, track
            bar = page.evaluate("""()=>Object.fromEntries(['pick','mode','keyboard','keys','full','end']
              .map(id=>{const e=document.getElementById(id);return [id,e.offsetWidth>0]}))""")
            assert bar == {'pick': False, 'mode': False, 'keyboard': True, 'keys': True,
                           'full': True, 'end': False}, bar
            assert page.locator('#mode').text_content() == '触控板'
            assert page.locator('#control').inner_text() == '停止'
            assert page.locator('#home').get_attribute('aria-label') == '打开控台'
            for name in ('keyboard', 'keys', 'full'):
                button = rect(page, '#' + name)
                assert button['width'] >= 44 and button['height'] >= 44, (name, button)
                assert page.locator(f'#{name} svg').count() == 1
            motion = page.evaluate("""()=>{const s=getComputedStyle(document.querySelector('#keyboard'));
              return [s.transitionProperty,s.transitionDuration]}""")
            assert 'transform' in motion[0] and any(float(v[:-1]) > 0
                                                    for v in motion[1].split(','))
            before = layout(page)
            page.click('#keys')
            page.wait_for_timeout(80)
            assert layout(page) == before, 'shortcut overlay shifted the workspace'
            page.click('#more')
            page.wait_for_selector('#notice:has-text("未提交")')
            assert layout(page) == before, 'notice shifted the workspace'
            assert page.eval_on_selector('#notice', 'e=>getComputedStyle(e).position') == 'absolute'
            page.wait_for_selector('#notice', state='hidden')
            assert layout(page) == before
            page.click('#keys')
            background = page.evaluate('getComputedStyle(document.body).backgroundColor')
            assert background == {'light': 'rgb(255, 255, 255)',
                                  'dark': 'rgb(29, 29, 29)'}[theme], background
            page.screenshot(path=str(out / f'active-{theme}.png'))

            page.click('#home')
            page.wait_for_selector('#panel article')
            assert not page.locator('#screen').is_visible()
            header = rect(page, 'header')
            assert header['height'] <= 60, header
            centers = page.evaluate("""()=>['view','link'].map(id=>{const r=document.getElementById(id)
              .getBoundingClientRect();return r.top+r.height/2})""")
            assert max(centers) - min(centers) < 6, centers
            assert page.locator('.stats strong').all_text_contents() == ['2', '1', '1', '1']
            page.screenshot(path=str(out / f'console-{theme}.png'))
            page.click('#view')
            page.wait_for_selector('#choices button')
            assert page.locator('#screen').is_visible()

            page.select_option('#windows', 'fixture')
            page.wait_for_selector('#keyboard:enabled')
            page.wait_for_timeout(150)
            page.click('#full')
            page.wait_for_selector('#screen:is(:fullscreen,.immersive)')
            page.wait_for_timeout(250)
            assert page.evaluate("document.querySelector('#trackpad').offsetHeight") == 0
            assert page.evaluate("document.querySelector('#picker').offsetHeight") == 0
            assert not page.locator('#link').is_visible()
            full = page.evaluate("""()=>['pick','mode','keyboard','keys','full','end']
              .map(id=>{const e=document.getElementById(id),r=e.getBoundingClientRect();
                return [id,e.offsetWidth>0,r.width,r.height]})""")
            assert all(shown and width >= 44 and height >= 44
                       for _, shown, width, height in full), full
            mode = page.locator('#mode').text_content()
            page.click('#mode')
            changed = page.locator('#mode').text_content()
            assert {mode, changed} == {'点按', '触控板'}, (mode, changed)
            page.click('#pick')
            page.wait_for_selector('#picker', state='visible')
            page.click('#pick')
            page.wait_for_timeout(100)
            assert page.evaluate("document.querySelector('#picker').offsetHeight") == 0
            page.screenshot(path=str(out / f'fullscreen-{theme}.png'))
            page.click('#full')
            page.wait_for_timeout(200)
            assert not page.evaluate("document.querySelector('#screen').matches(':fullscreen,.immersive')")
            assert page.evaluate("document.querySelector('#trackpad').offsetHeight") > 0

            page.set_viewport_size(dict(width=844, height=390))
            page.wait_for_timeout(150)
            stage, track, tools = (rect(page, selector) for selector in
                                   ('#stage', '#trackpad', '#tools'))
            assert stage['x'] + stage['width'] <= track['x'] + .5, (stage, track)
            assert track['y'] + track['height'] <= tools['y'] + .5, (track, tools)
            assert tools['y'] + tools['height'] >= 390 - 16, tools
            assert page.evaluate('document.documentElement.scrollWidth<=innerWidth')
            controls = visible_controls(page)
            assert all(width >= 44 and height >= 44 for _, width, height in controls), controls
            page.screenshot(path=str(out / f'landscape-{theme}.png'))

            page.set_viewport_size(dict(width=390, height=844))
            page.wait_for_timeout(100)
            page.click('#keyboard')
            page.wait_for_selector('textarea:focus', state='attached')
            assert page.evaluate("document.querySelector('#trackpad').offsetHeight") == 0
            assert page.evaluate("document.querySelector('#pad').offsetHeight") > 0
            page.evaluate('document.activeElement.blur()')
            page.wait_for_timeout(120)
            assert page.evaluate("document.querySelector('#trackpad').offsetHeight") > 0
            assert not errors, errors
        except Exception:
            print(errors, page.locator('body').inner_text()[:300])
            raise
        finally:
            page.close()


if __name__ == '__main__':
    out = Path(os.environ.get('NX_SCREENSHOTS', ROOT / '_wip/mobile-design'))
    out.mkdir(parents=True, exist_ok=True)
    with browser_session(Path(sys.argv[1])) as browser:
        for palette in ('light', 'dark'):
            run_theme(browser, palette, out)
            print(palette, 'design checks passed')