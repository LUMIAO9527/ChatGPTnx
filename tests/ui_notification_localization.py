"""Exercise visible desktop and phone notices using isolated fixture responses."""
import argparse
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session, demo_html
from build_mobile_harness import fixture

CASES = [
    ('busy', '操作进行中', 'neutral'),
    ('refresh_in_progress', '正在刷新', 'neutral'),
    ('timeout', '请求超时', 'error'),
    ('network', '网络异常', 'error'),
    ('locked', '暂时锁定', 'error'),
    ('unknown_internal_code', '操作失败', 'error'),
    ('读取失败：Access denied (os error 5)', '操作失败', 'error'),
]


def desktop(browser, theme, screenshots):
    page = browser.new_page(viewport={'width': 380, 'height': 650}, color_scheme=theme)
    try:
        page.set_content(demo_html('appearance=' + theme))
        page.evaluate("""() => {
            const real = NXDemo.call;
            NXDemo.call = (name, ...args) => {
                if (name !== 'refresh') return real(name, ...args);
                if (window.injected === 'timeout') return Promise.reject(new Error(window.injected));
                return Promise.resolve(window.injected === 'network'
                    ? {ok:false,message:window.injected}
                    : {ok:false,error:window.injected});
            };
        }""")
        for code, expected, tone in CASES:
            page.evaluate('(code) => window.injected = code', code)
            page.locator('.footer [data-action=refresh]').click()
            page.wait_for_function('text => document.querySelector(".status-dock .status-text")?.textContent === text', arg=expected)
            toast = page.locator('.status-dock .status-bar:visible')
            assert tone in toast.get_attribute('class').split(), (code, toast.get_attribute('class'))
            assert toast.locator('.status-text').inner_text() == expected
            if code in ('refresh_in_progress', 'timeout'):
                page.locator('#app').screenshot(path=str(screenshots / f'desktop-{theme}-{code}.png'), animations='disabled')
            page.locator('.status-dock .status-dismiss:visible').click()
        page.evaluate("""() => {
            const real = NXDemo.call;
            NXDemo.call = async (name, ...args) => {
                const value = await real(name, ...args);
                return name === 'get_data' ? {...value,last_error:{id:'fixture',message:'locked'}} : value;
            };
        }""")
        page.evaluate('NXPreview.refresh()')
        assert page.locator('.status-dock .status-text:visible').inner_text() == '暂时锁定'
        return len(CASES) + 1
    finally:
        page.close()


def mobile(browser, theme, screenshots):
    with fixture(True) as remote:
        page = browser.new_page(viewport={'width': 390, 'height': 844}, color_scheme=theme, has_touch=True)
        try:
            injected = ''
            def fail(route):
                route.fulfill(status=200, headers={'X-NX':'2'}, json={'ok':False,'error':injected})
            page.route('**/v2/resume/toggle', fail)
            page.on('dialog', lambda dialog: dialog.accept())
            page.goto(remote.url)
            page.wait_for_selector('#permission:visible', timeout=10000)
            page.locator('#home').click()
            for injected, expected, _ in CASES:
                page.locator('[role=switch][aria-label=自动接续]:visible').first.click()
                page.wait_for_function('text => document.querySelector("#notice").textContent === text', arg=expected)
                if injected == 'network':
                    page.screenshot(path=str(screenshots / f'mobile-{theme}-network.png'), animations='disabled')
            return len(CASES)
        finally:
            page.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--browser', type=Path, required=True)
    parser.add_argument('--screenshots', type=Path, required=True)
    args = parser.parse_args()
    args.screenshots.mkdir(parents=True, exist_ok=True)
    total = 0
    with browser_session(args.browser) as chrome:
        for theme in ('light', 'dark'):
            total += desktop(chrome, theme, args.screenshots)
            total += mobile(chrome, theme, args.screenshots)
    print(f'{total} Chrome notification checks passed')
