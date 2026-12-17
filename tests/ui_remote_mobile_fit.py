"""Boundary checks for portrait-wide stage reservation and stable workspace layout."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import sys
import time

from PIL import Image

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
import build_mobile_harness as harness
from browser_session import browser_session


@contextmanager
def sized_fixture(width, height):
    original = harness.Image.new
    harness.Image.new = lambda mode, size, *a, **k: original(
        mode, (width, height) if size == (800, 520) else size, *a, **k)
    try:
        with harness.fixture(True) as remote:
            yield remote
    finally:
        harness.Image.new = original


def state(page):
    return page.evaluate("""()=>{
      const box=id=>{const e=document.getElementById(id).getBoundingClientRect();
        return {x:e.x,y:e.y,w:e.width,h:e.height}};
      const work=document.querySelector('#work');
      return {stage:box('stage'),plane:box('plane'),trackpad:box('trackpad'),work:box('work'),
        tools:box('bar'),fit:work.dataset.fit||'',stageVar:work.style.getPropertyValue('--stage-h'),
        gap:parseFloat(getComputedStyle(work).rowGap)||0,
        transform:document.getElementById('plane').style.transform};
    }""")


def expected_stage(s, image_w, image_h):
    work = s['work']
    return s['stage']['w'] * image_h / image_w, (work['h']-72)*.54


def near(a, b, tolerance=1.0):
    assert abs(a - b) <= tolerance, (a, b)


def complete_image(s):
    stage, plane = s['stage'], s['plane']
    assert plane['x'] >= stage['x'] - .75 and plane['y'] >= stage['y'] - .75, s
    assert plane['x'] + plane['w'] <= stage['x'] + stage['w'] + .75, s
    assert plane['y'] + plane['h'] <= stage['y'] + stage['h'] + .75, s
    assert plane['w'] > 0 and plane['h'] > 0, s


def touch_controls(page):
    return page.evaluate("""()=>[...document.querySelectorAll('.micro-anchor-hit,.dock-btn,#trackpad')]
      .filter(e=>e.offsetWidth).map(e=>{const r=e.getBoundingClientRect();
        return [e.id||e.tagName,r.width,r.height]})""")


def open_active(browser, remote, viewport=(390, 844), theme='light'):
    page = browser.new_page(viewport=dict(width=viewport[0], height=viewport[1]),
                            has_touch=True, is_mobile=True, color_scheme=theme)
    page.set_default_timeout(6000)
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.goto(remote.url)
    page.wait_for_selector('#choices button')
    page.click('#choices [data-target=fixture]')
    page.wait_for_selector('#keyboard:enabled')
    page.wait_for_selector('canvas')
    page.wait_for_timeout(250)
    return page, errors


def observe_work(page):
    page.evaluate("""()=>{window.fitWrites=[];
      new MutationObserver(ms=>{for(const m of ms)fitWrites.push(m.target.id+':'+m.attributeName)})
        .observe(document.querySelector('#work'),{attributes:true});
    }""")


def pinch_and_pan(page):
    cdp = page.context.new_cdp_session(page)
    box = page.locator('#trackpad').bounding_box()
    cx, cy = box['x'] + box['width'] / 2, box['y'] + box['height'] / 2

    def touch(kind, *points):
        cdp.send('Input.dispatchTouchEvent', dict(
            type='touch' + kind,
            touchPoints=[dict(x=x, y=y, id=i + 1) for i, (x, y) in enumerate(points)]))
        page.wait_for_timeout(100)

    touch('Start', (cx - 30, cy), (cx + 30, cy))
    touch('Move', (cx - 50, cy), (cx + 50, cy))
    touch('End')
    touch('Start', (cx - 20, cy), (cx + 20, cy))
    touch('Move', (cx, cy + 18), (cx + 40, cy + 18))
    touch('End')


def wide_formula(browser, out):
    with sized_fixture(960, 540) as remote:
        page, errors = open_active(browser, remote)
        try:
            s = state(page)
            fit, target = expected_stage(s, 960, 540)
            assert s['fit'] == '', s
            near(s['stage']['w'], 366)
            near(s['work']['h'], 798)
            near(fit, 205.875, .05)
            near(target, 392.04, .1)
            near(s['stage']['h'], 392.04, .75)
            near(s['trackpad']['h'], s['work']['h'] - 137 - s['stage']['h'], .75)
            near(s['trackpad']['h'], 268.96, 1.0)
            assert s['trackpad']['h'] >= 96
            near(s['plane']['w'], s['stage']['w'], .75)
            near(s['plane']['h'], fit, .75)
            complete_image(s)
            assert page.evaluate('document.documentElement.scrollWidth<=innerWidth')
            controls = touch_controls(page)
            assert all(w >= 44 and h >= 44 for _, w, h in controls), controls
            page.screenshot(path=str(out / 'wide-390x844-light.png'))

            observe_work(page)
            page.wait_for_timeout(400)
            assert page.evaluate('fitWrites') == [], page.evaluate('fitWrites')
            before = state(page)
            pinch_and_pan(page)
            after = state(page)
            for key in ('work', 'stage', 'trackpad'):
                for field in ('x', 'y', 'w', 'h'):
                    near(after[key][field], before[key][field], .5)
            assert after['transform'] != before['transform']
            assert page.evaluate('fitWrites') == [], page.evaluate('fitWrites')

            page.click('#keyboard')
            page.wait_for_selector('textarea:focus', state='attached')
            page.wait_for_timeout(120)
            typing = state(page)
            assert typing['trackpad']['h'] == 0, typing
            near(typing['stage']['h'], typing['work']['h']-136, 1.0)
            assert typing['fit'] == '' and typing['stageVar'] == s['stageVar'], typing
            assert page.evaluate("document.querySelector('#pad').offsetHeight") > 0
            page.evaluate('document.activeElement.blur()')
            page.click('#keyboard')
            page.wait_for_timeout(180)
            restored = state(page)
            near(restored['stage']['h'], s['stage']['h'], .75)
            near(restored['trackpad']['h'], s['trackpad']['h'], .75)
            assert page.evaluate('fitWrites') == [], page.evaluate('fitWrites')

            page.click('[aria-controls=overlaySheet]:visible')
            page.click('#full')
            page.wait_for_selector('#screen:is(:fullscreen,.immersive)')
            page.wait_for_timeout(250)
            assert page.evaluate("document.querySelector('#trackpad').offsetHeight") > 0
            page.click('[aria-controls=overlaySheet]:visible')
            page.click('#full')
            page.wait_for_timeout(200)
            restored = state(page)
            near(restored['stage']['h'], s['stage']['h'], .75)
            near(restored['trackpad']['h'], s['trackpad']['h'], .75)

            page.set_viewport_size(dict(width=844, height=390))
            page.wait_for_timeout(250)
            landscape = state(page)
            assert landscape['fit'] == '' and landscape['stageVar'] == '', landscape
            assert landscape['stage']['x'] + landscape['stage']['w'] <= landscape['trackpad']['x'] + .5
            page.set_viewport_size(dict(width=366, height=480))
            page.wait_for_timeout(250)
            short = state(page)
            assert short['fit'] == '' and short['stageVar'] == '', short
            assert short['work']['h'] < 440
            assert short['stage']['y'] + short['stage']['h'] <= short['trackpad']['y'] + .5
            assert short['trackpad']['y'] + short['trackpad']['h'] <= short['tools']['y'] + .5
            assert all(w >= 44 and h >= 44 for _, w, h in touch_controls(page))
            page.set_viewport_size(dict(width=320, height=568))
            page.wait_for_timeout(250)
            small = state(page)
            fit_small, target_small = expected_stage(small, 960, 540)
            assert small['fit'] == '', small
            near(small['stage']['h'], target_small, .75)
            near(small['stage']['h'], 243, 1.0)
            assert small['stage']['h'] >= fit_small and small['trackpad']['h'] >= 96
            assert page.evaluate('document.documentElement.scrollWidth<=innerWidth')
            assert all(w >= 44 and h >= 44 for _, w, h in touch_controls(page))
            page.screenshot(path=str(out / 'small-320x568-light.png'))
            assert not errors, errors
        finally:
            page.close()


def aspect_bounds(browser, out):
    cases = [((1024, 768), 274.5, 'fit-4x3-390x844.png'),
             ((2560, 1080), 154.40625, 'fit-ultrawide-390x844.png'),
             ((540, 960), None, 'fit-portrait-390x844.png')]
    for (width, height), plane_height, filename in cases:
        with sized_fixture(width, height) as remote:
            page, errors = open_active(browser, remote)
            try:
                s = state(page)
                fit = s['stage']['w'] * height / width
                if plane_height is None:
                    assert s['fit'] == '' and s['stageVar'] == '', s
                    complete_image(s)
                    assert s['stage']['h'] >= s['plane']['h']
                else:
                    assert s['fit'] == '', s
                    _, target = expected_stage(s, width, height)
                    near(s['stage']['h'], target, .75)
                    assert s['stage']['h'] <= s['work']['h'] * .65 + 1
                    assert s['stage']['h'] >= min(fit, s['work']['h'] * .65)
                    assert s['trackpad']['h'] >= 96
                    near(s['plane']['h'], plane_height, .75)
                    near(s['plane']['w'], s['stage']['w'], .75)
                    complete_image(s)
                assert page.evaluate('document.documentElement.scrollWidth<=innerWidth')
                page.screenshot(path=str(out / filename))
                assert not errors, errors
            finally:
                page.close()


def size_change_only(browser, out):
    def frames(self, ws, hello):
        overlay = hello.get('pointer') == 'overlay-v1'
        index = 0
        while True:
            index += 1
            size = (960, 540) if index <= 20 else (800, 520)
            image = Image.new('RGB', size, '#17191d')
            ws.send(harness.packet(image, dict(epoch='demo', frameId=index,
                                               size=image.size, overlay=overlay), 960))
            assert json.loads(ws.recv(timeout=3)) == {'ack': index}
            time.sleep(.08)

    original = harness.Demo.frames
    harness.Demo.frames = frames
    try:
        with harness.fixture(True) as remote:
            page, errors = open_active(browser, remote)
            try:
                initial = state(page)
                near(initial['stage']['h'], 392.04, .75)
                observe_work(page)
                page.wait_for_timeout(400)
                assert page.evaluate('fitWrites') == [], page.evaluate('fitWrites')
                for _ in range(80):
                    if state(page)['plane']['h'] > 230:
                        break
                    page.wait_for_timeout(60)
                else:
                    raise AssertionError('size change did not apply')
                page.wait_for_timeout(120)
                changed = state(page)
                near(changed['stage']['h'], 392.04, .75)
                near(changed['plane']['h'], 237.9, .75)
                complete_image(changed)
                writes = page.evaluate('fitWrites')
                assert writes == [], writes
                page.wait_for_timeout(350)
                assert page.evaluate('fitWrites') == writes, page.evaluate('fitWrites')
                page.screenshot(path=str(out / 'after-size-change-390x844.png'))
                assert not errors, errors
            finally:
                page.close()
    finally:
        harness.Demo.frames = original


def deferred_size_change(browser, out):
    sizes = {'value': (960, 540)}

    def frames(self, ws, hello):
        self.frame_sizes = sizes
        overlay = hello.get('pointer') == 'overlay-v1'
        index = 0
        while True:
            index += 1
            size = sizes['value']
            image = Image.new('RGB', size, '#17191d')
            ws.send(harness.packet(image, dict(epoch='demo', frameId=index,
                                               size=image.size, overlay=overlay), 960))
            assert json.loads(ws.recv(timeout=3)) == {'ack': index}
            time.sleep(.08)

    original = harness.Demo.frames
    harness.Demo.frames = frames
    try:
        with harness.fixture(True) as remote:
            page, errors = open_active(browser, remote)
            try:
                initial = state(page)
                near(initial['stage']['h'], 392.04, .75)
                observe_work(page)
                cdp = page.context.new_cdp_session(page)
                box = page.locator('#trackpad').bounding_box()
                cx, cy = box['x'] + box['width'] / 2, box['y'] + box['height'] / 2

                def touch(kind, *points):
                    cdp.send('Input.dispatchTouchEvent', dict(
                        type='touch' + kind,
                        touchPoints=[dict(x=x, y=y, id=i + 1)
                                     for i, (x, y) in enumerate(points)]))

                touch('Start', (cx - 30, cy), (cx + 30, cy))
                touch('Move', (cx - 50, cy), (cx + 50, cy))
                page.wait_for_timeout(120)
                sizes['value'] = (800, 520)
                page.wait_for_timeout(400)
                during = state(page)
                near(during['stage']['h'], 392.04, .75)
                near(during['trackpad']['h'], 268.96, .75)
                assert page.evaluate('fitWrites') == [], page.evaluate('fitWrites')
                touch('End')
                page.wait_for_timeout(280)
                after = state(page)
                near(after['stage']['h'], 392.04, .75)
                near(after['trackpad']['h'], after['work']['h'] - 137 - after['stage']['h'], .75)
                writes = page.evaluate('fitWrites')
                assert writes == [], writes
                assert after['plane']['h'] > initial['plane']['h']
                page.screenshot(path=str(out / 'deferred-size-change-390x844.png'))
                assert not errors, errors
            finally:
                page.close()
    finally:
        harness.Demo.frames = original


def small_landscape(browser, out):
    for width, height, name in ((568, 320, 'landscape-568x320'),
                                (480, 320, 'landscape-480x320')):
        with sized_fixture(960, 540) as remote:
            page = browser.new_page(viewport=dict(width=width, height=height),
                                    has_touch=True, is_mobile=True, color_scheme='light')
            page.set_default_timeout(6000)
            errors = []
            page.on('pageerror', lambda error: errors.append(str(error)))
            try:
                page.goto(remote.url)
                page.wait_for_selector('#choices button')
                page.click('#choices [data-target=fixture]')
                page.wait_for_selector('#keyboard:enabled')
                page.wait_for_timeout(250)
                s = state(page)
                assert s['fit'] == '' and s['stageVar'] == '', s
                assert s['stage']['x'] + s['stage']['w'] <= s['trackpad']['x'] + .5, s
                near(s['stage']['h'], page.locator('.pad-card').bounding_box()['height'], .75)
                assert s['stage']['h'] >= 200, s
                assert s['stage']['h'] > 134, s
                assert s['trackpad']['w'] >= 199, s
                complete_image(s)
                assert page.evaluate('document.documentElement.scrollWidth<=innerWidth')
                controls = touch_controls(page)
                assert all(w >= 44 and h >= 44 for _, w, h in controls), controls
                page.screenshot(path=str(out / f'{name}-light.png'))
                assert not errors, errors
            finally:
                page.close()


def portrait_keyboard_guard(browser, out):
    with sized_fixture(960, 540) as remote:
        page = browser.new_page(viewport=dict(width=568, height=700),
                                has_touch=True, is_mobile=True, color_scheme='light')
        page.set_default_timeout(6000)
        errors = []
        page.on('pageerror', lambda error: errors.append(str(error)))
        try:
            page.goto(remote.url)
            page.wait_for_selector('#choices button')
            page.click('#choices [data-target=fixture]')
            page.wait_for_selector('#keyboard:enabled')
            page.wait_for_timeout(250)
            portrait = state(page)
            assert portrait['fit'] == '', portrait
            assert portrait['stage']['y'] + portrait['stage']['h'] <= portrait['trackpad']['y'] + .5
            page.click('#keyboard')
            page.wait_for_selector('textarea:focus', state='attached')
            page.wait_for_timeout(100)
            page.set_viewport_size(dict(width=568, height=320))
            page.wait_for_timeout(250)
            assert page.evaluate('document.body.classList.contains("typing")')
            direction = page.evaluate(
                "getComputedStyle(document.querySelector('#work')).flexDirection")
            assert direction == 'row', direction
            assert page.locator('#kbdSheet').bounding_box()['height'] <= 320
            assert not page.is_visible('#trackpad')
            shrunk = state(page)
            assert shrunk['stage']['w'] < shrunk['work']['w']
            assert shrunk['stage']['h'] >= 200, shrunk
            page.screenshot(path=str(out / 'portrait-keyboard-shrunk-568x320.png'))
            page.evaluate('document.activeElement.blur()')
            page.wait_for_timeout(200)
            assert not page.evaluate('document.body.classList.contains("typing")')
            page.click('#keyboard')
            page.wait_for_timeout(150)
            relaxed = state(page)
            assert relaxed['trackpad']['h'] > 0, relaxed
            assert relaxed['stage']['x'] + relaxed['stage']['w'] <= relaxed['trackpad']['x'] + .5, relaxed
            page.set_viewport_size(dict(width=568, height=700))
            page.wait_for_timeout(300)
            restored = state(page)
            assert restored['fit'] == '', restored
            assert restored['stage']['y'] + restored['stage']['h'] <= restored['trackpad']['y'] + .5
            near(restored['stage']['h'], portrait['stage']['h'], 1.0)
            near(restored['trackpad']['h'], portrait['trackpad']['h'], 1.0)
            assert not errors, errors
        finally:
            page.close()


if __name__ == '__main__':
    out = Path(os.environ.get('NX_SCREENSHOTS', ROOT / '_wip/fit-design'))
    out.mkdir(parents=True, exist_ok=True)
    with browser_session(Path(sys.argv[1])) as browser:
        wide_formula(browser, out)
        print('wide 390x844 formula, gestures, typing, fullscreen and bounds passed')
        aspect_bounds(browser, out)
        print('aspect ratio bounds passed')
        size_change_only(browser, out)
        print('size-triggered update passed')
        deferred_size_change(browser, out)
        print('gesture-deferred size update passed')
        small_landscape(browser, out)
        print('small landscape split passed')
        portrait_keyboard_guard(browser, out)
        print('portrait keyboard guard passed')
