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
    cards = frame.locator('.mq-card')
    platforms = cards.evaluate_all('es=>es.map(e=>e.dataset.platform)')
    assert platforms[:4] == ['codex', 'antigravity', 'dsh', 'zcode']
    assert len(platforms) == len(set(platforms)) == 8
    assert cards.evaluate_all("""es=>es.every(e=>e.querySelector('.mq-head svg')
        && e.scrollWidth===e.clientWidth && e.querySelector('button[data-email]'))""")
    assert frame.locator('.mq-chat').count() == 4
    assert frame.locator('[data-platform=antigravity] .mq-agent').count() == 2
    wallet = frame.locator('[data-platform=dsh]').inner_text()
    assert all(value in wallet for value in ('DeepSeek Harness', '清华', '¥12.80', '¥2.00'))
    assert 'MCP' in frame.locator('[data-platform=zcode]').inner_text()
    for selector, title in [
        ('.mq-top button:first-child', '账号详情'),
        *((f'.mq-agent >> nth={i}', '个人用量') for i in range(frame.locator('.mq-agent').count())),
        ('.mq-head [data-action=quota-overview]', '额度总览'),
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
        frame.locator('.mq-top .mq-line strong').filter(has_text=expected).wait_for()
    mode.click()
    frame.locator('#home .current-card').wait_for()
    page.close()


if __name__ == '__main__':
    with browser_session(sys.argv[1]) as browser:
        check(browser, Path(sys.argv[2]).resolve())
