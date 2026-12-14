"""Verify the single ChatGPT home in the offline explorer."""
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
    frame.locator('#home .current-card').wait_for()
    assert frame.locator('.header button').evaluate_all(
        'buttons=>buttons.map(b=>b.dataset.action)') == ['remote', 'usage-all', 'settings']
    assert frame.locator('#home .account-list').is_visible()
    assert frame.locator('#home .footer').is_visible()
    page.close()


if __name__ == '__main__':
    with browser_session(sys.argv[1]) as browser:
        check(browser, Path(sys.argv[2]).resolve())
