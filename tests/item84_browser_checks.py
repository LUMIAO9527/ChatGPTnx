"""Exercise both home modes in the built, offline explorer."""
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session


def check(browser, explorer):
    page = browser.new_page(reduced_motion='reduce')
    page.set_default_timeout(6000)
    page.goto(explorer.as_uri())
    frame = page.frame_locator('#frame')
    mode = frame.locator('.mq-mode')
    mode.click()
    frame.locator('.mq-top').wait_for()
    page.reload()
    frame.locator('.mq-top').wait_for()
    assert frame.locator('.mq-list').evaluate('e=>e.scrollHeight===e.clientHeight')
    assert frame.locator('.mq-agent').count() == 4
    for selector, title in [
        ('.mq-top button:first-child', '账号详情'),
        *((f'.mq-agent:nth-child({i})', '个人用量') for i in range(1, 5)),
        ('.mq-chat .mq-head', '额度总览'),
        ('.mq-chat .mq-line', '账号详情'),
    ]:
        frame.locator(selector).first.click()
        frame.locator('#sheet').wait_for()
        assert frame.locator('#sheet-title').inner_text() == title
        page.keyboard.press('Escape')
        frame.locator('#sheet').wait_for(state='hidden')
    for selector in ['.mq-next', '.mq-chat [data-action=switch]']:
        expected = frame.locator('.mq-chat .mq-line strong').first.inner_text()
        frame.locator(selector).first.click()
        frame.locator('.mq-top .mq-head strong').filter(has_text=expected).wait_for()
    mode.click()
    frame.locator('#home .current-card').wait_for()
    page.close()


if __name__ == '__main__':
    with browser_session(sys.argv[1]) as browser:
        check(browser, Path(sys.argv[2]).resolve())
