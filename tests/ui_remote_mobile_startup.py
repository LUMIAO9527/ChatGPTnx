"""Isolated startup regression with an installed Chrome (Playwright)."""
import base64
import hashlib
import os
import re
from pathlib import Path
from urllib.parse import urlsplit

from playwright.sync_api import sync_playwright, expect

UI = Path(__file__).resolve().parents[1] / 'src/ui'
BUILD = '0123456789ab'
HOST = 'A' * 22
SAVED = f'/h/{HOST}/{"B" * 22}/'
SCAN = f'/h/{HOST}/{"C" * 22}/'
ORIGIN = 'http://localhost:18769'
KEY = 'A' * 43


def sha(content):
    return base64.b64encode(hashlib.sha256(content).digest()).decode()


def fixture(browser, *, fault=None, init='', replies=None, dpr=2, mock_socket=True):
    context = browser.new_context(viewport={'width': 390, 'height': 844}, is_mobile=True,
                                  device_scale_factor=dpr, has_touch=True, color_scheme='dark')
    context.add_init_script(init)
    page = context.new_page()
    if mock_socket:
        page.route_web_socket(re.compile('/v2/control'), lambda socket: None)
    assets = {file.name: file.read_bytes().replace(b'__NXV__', BUILD.encode())
              for file in (UI / 'remote-mobile').iterdir() if file.suffix in ('.js', '.css', '.html')}
    assets['tokens.css'] = (UI / 'tokens.css').read_bytes()
    html = assets['index.html'].decode()
    for name in ('app.js', 'tokens.css', 'mobile.css'):
        integrity = sha(b'wrong') if fault == 'sri' and name == 'mobile.css' else sha(assets[name])
        html = html.replace(f'__SRI_{name}__', integrity).replace(f'"./{name}?', f'"/assets/{BUILD}/{name}?')
    script = re.search(r'<script id="nx-bootstrap">(.*?)</script>', html, re.S)[1].replace('\r\n', '\n')
    headers = {'Content-Security-Policy': f"default-src 'self'; script-src 'self' 'sha256-{sha(script.encode())}'; "
               "style-src 'self' 'unsafe-inline'; form-action 'self'"}
    calls = []
    replies = list(replies or [(200, {'route': 'wifi', 'csrf': 'fixture', 'write': False})])

    def serve(route):
        path = urlsplit(route.request.url).path
        if path.endswith('/v2/session'):
            calls.append(('session', path))
            status, body = replies.pop(0) if len(replies) > 1 else replies[0]
            route.fulfill(status=status, json=body, headers={'X-NX': '2'})
        elif path.endswith('/v2/pair'):
            calls.append(('pair', path))
            route.fulfill(status=403, json={'authorization': 'ended'}, headers={'X-NX': '2'})
        elif path.startswith('/assets/'):
            name = path.rsplit('/', 1)[1]
            if fault == 'conflict' and name == 'app.js':
                route.fulfill(status=409)
            elif fault == 'missing' and name == 'keyboard.js':
                route.fulfill(status=404)
            elif fault == 'timeout' and name == 'keyboard.js':
                return
            else:
                route.fulfill(body=assets[name], content_type='text/css' if name.endswith('.css') else 'text/javascript')
        else:
            route.fulfill(body=html, headers=headers, content_type='text/html; charset=utf-8')

    page.route(ORIGIN + '/**', serve)
    return context, page, calls


def main():
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(
            channel='chrome' if not os.environ.get('NX_BROWSER') else None,
            executable_path=os.environ.get('NX_BROWSER'),
        )
        context, page, calls = fixture(browser, init='''
            Intl.Segmenter=undefined;
            window.IntersectionObserver=window.ResizeObserver=window.VideoDecoder=window.EncodedVideoChunk=undefined;
        ''')
        page.goto(ORIGIN + '/#pair=fixture')
        expect(page.locator('#screen')).to_be_visible()
        expect(page.locator('#startup')).to_be_hidden()
        assert page.url == ORIGIN + '/'
        assert calls == [('session', '/v2/session')]
        context.close()

        for fault in ('conflict', 'missing', 'sri'):
            context, page, calls = fixture(browser, fault=fault)
            page.goto(ORIGIN + '/')
            expect(page.locator('#bootState')).to_have_text('资源更新中')
            expect(page.locator('#bootRetry')).to_be_enabled()
            expect(page.locator('#screen')).to_be_hidden()
            assert not calls
            with page.expect_navigation():
                page.locator('#bootRetry').click()
            expect(page.locator('#bootState')).to_have_text('资源更新中')
            context.close()

        for status in (403, 503):
            context, page, calls = fixture(browser, replies=[(status, {})], init=f"""
                window.VideoDecoder=window.EncodedVideoChunk=undefined;
                localStorage.setItem('nx-key:'+location.origin+'{SAVED}','{KEY}');
                localStorage.setItem('nx-last-slot','{SAVED}');
            """)
            page.goto(ORIGIN + SCAN + '#pair=fixture&k=' + KEY)
            expect(page.locator('#bootState')).to_have_text('等待电脑' if status == 503 else '网络中断')
            assert page.url == ORIGIN + SCAN + '#pair=fixture&k=' + KEY
            assert page.evaluate("(path)=>localStorage.getItem('nx-key:'+location.origin+path)", SAVED) == KEY
            assert calls and all(call == ('session', SAVED + 'v2/session') for call in calls)
            context.close()

        context, page, calls = fixture(browser, replies=[(403, {'authorization': 'ended'})])
        page.goto(ORIGIN + '/#pair=fixture')
        expect(page.locator('#bootState')).to_have_text('授权过期或撤销')
        expect(page.locator('#bootRetry')).to_be_enabled()
        assert calls == [('session', '/v2/session'), ('pair', '/v2/pair')]
        context.close()

        context, page, calls = fixture(browser, init='window.AbortController=undefined')
        page.goto(ORIGIN + '/')
        expect(page.locator('#bootState')).to_have_text('浏览器能力缺失')
        expect(page.locator('#bootRetry')).to_be_enabled()
        assert not calls
        context.close()

        context, page, calls = fixture(browser, fault='timeout')
        page.goto(ORIGIN + '/', wait_until='commit')
        expect(page.locator('#bootCode')).to_have_text(BUILD + ' / assets / timeout', timeout=6000)
        expect(page.locator('#bootRetry')).to_be_enabled()
        assert not calls
        context.close()
        browser.close()
    print('Chrome startup regression: 9/9')


if __name__ == '__main__':
    main()
