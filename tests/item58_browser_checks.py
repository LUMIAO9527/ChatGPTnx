"""Verify the integrated usage overview in the generated offline explorer."""
import argparse
from datetime import datetime
from io import BytesIO
from pathlib import Path

from PIL import Image, ImageChops
from playwright.sync_api import expect, sync_playwright

ROOT = Path(__file__).resolve().parents[1]
PLATFORMS = ('codex', 'antigravity', 'dsh', 'claude')


def capture(panel, output=None):
    png = panel.screenshot(path=output, animations='disabled', scale='css')
    image = Image.open(BytesIO(png)).convert('RGB')
    assert image.size == (312, 458), image.size
    return image


def expect_one_screen(frame):
    body = frame.locator('.sheet-body.usage-account-fit')
    sizes = body.evaluate('(el) => ({content: el.scrollHeight, frame: el.clientHeight})')
    assert sizes['content'] <= sizes['frame'], sizes
    assert body.evaluate('(el) => [...el.children].filter(c => c.matches(".agent-quota,.usage-summary,.usage-account-details")).every(c => c.getBoundingClientRect().bottom <= el.getBoundingClientRect().bottom)')


def run(browser, baseline, output):
    output.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as playwright:
        chrome = playwright.chromium.launch(executable_path=browser, headless=True)
        for theme in ('dark', 'light'):
            context = chrome.new_context(viewport={'width': 1280, 'height': 900},
                                         color_scheme=theme, reduced_motion='reduce')
            context.route('**/*', lambda route: route.abort() if route.request.url.startswith('http') else route.continue_())
            page = context.new_page()
            errors = []
            page.on('pageerror', lambda error: errors.append(str(error)))
            page.clock.set_fixed_time(datetime(2026, 12, 12, 18, 0))
            page.goto(baseline.resolve().as_uri() + '#home')
            page.locator(f'[data-theme="{theme}"]').click()
            page.locator('#focus-panel').click()
            frame = page.frame_locator('#frame')
            panel = frame.locator('#app')
            expect(frame.locator('#home .current-card')).to_be_visible()
            previous_home = capture(panel)

            page.goto((ROOT / 'ChatGPTnx-v2.0.1.html').as_uri() + '#home')
            page.locator(f'[data-theme="{theme}"]').click()
            page.locator('#focus-panel').click()
            expect(frame.locator('html')).to_have_attribute('data-appearance', theme)
            expect(frame.locator('#home .current-card')).to_be_visible()
            assert ImageChops.difference(previous_home, capture(panel)).getbbox() is None, theme
            frame.locator('#home [data-action="usage-all"]').click()
            tabs = frame.locator('.usage-platforms button')
            expect(tabs).to_have_count(5)
            assert tabs.evaluate_all('(buttons) => buttons.map(b => b.dataset.value)') == ['all', *PLATFORMS]
            tiles = tabs.locator(':scope > span').evaluate_all(
                '(nodes) => nodes.map(n => {const r=n.getBoundingClientRect(); return [r.top,r.width,r.height]})')
            assert all(tile == [tiles[0][0], 36, 36] for tile in tiles), tiles
            expect(tabs.locator('svg')).to_have_count(5)
            header = frame.locator('.sheet-body > .usage-hero')
            height = header.evaluate('(card) => card.getBoundingClientRect().height')
            rows = frame.locator('.account-usage-row')
            assert set(rows.evaluate_all('(rows) => rows.map(r => r.dataset.platform)')) == set(PLATFORMS)
            assert rows.evaluate_all('(rows) => rows.every(r => r.querySelector(".avatar[data-agent-mark] svg"))')
            counts = rows.locator('.usage-number').evaluate_all('(rows) => rows.map(r => Number(r.dataset.countValue || -1))')
            assert counts == sorted(counts, reverse=True)
            expect(frame.locator('.usage-cost')).to_contain_text('订阅折合 $')
            expect(frame.locator('.usage-cost')).to_contain_text('按量估算 ¥')
            capture(panel, output / f'{theme}-overview-nx.png')
            trend = frame.locator('.trend .trend-bar:not(.missing)')
            nx_series = trend.evaluate_all('(bars) => bars.map(b => b.getAttribute("aria-label"))')
            series = set()
            for platform in PLATFORMS:
                tab = frame.locator(f'[data-action="usage-platform"][data-value="{platform}"]')
                tab.click()
                expect(tab).to_have_attribute('aria-pressed', 'true')
                assert header.evaluate('(card) => card.getBoundingClientRect().height') == height
                assert set(rows.evaluate_all('(rows) => rows.map(r => r.dataset.platform)')) == {platform}
                daily = trend.evaluate_all('(bars) => bars.map(b => b.getAttribute("aria-label"))')
                assert daily and daily != nx_series
                series.add(tuple(daily))
                if platform == 'antigravity' and theme == 'dark':
                    capture(panel, output / 'dark-overview-antigravity.png')
                rows.first.click()
                expect(frame.locator('#sheet-title')).to_have_text('账号详情')
                expect(frame.locator('.usage-breakdown .metric')).to_have_count(3)
                expect(frame.locator('.usage-models h3')).to_have_text('模型分布')
                expect(frame.locator('.agent-quota')).to_have_count(1 if platform in ('antigravity', 'codex') else 0)
                if platform == 'antigravity':
                    expect(frame.locator('.agent-quota-window')).to_have_count(4)
                    expect(frame.locator('.agent-quota-window.danger')).to_have_count(1)
                expect_one_screen(frame)
                if platform == 'antigravity' or theme == 'dark' and platform in ('dsh', 'claude'):
                    page.mouse.move(400, 480)
                    capture(panel, output / f'{theme}-detail-{platform}.png')
                frame.locator('#sheet .sheet-head [data-action="back"]').click()
                expect(tab).to_have_attribute('aria-pressed', 'true')
                assert header.evaluate('(card) => card.getBoundingClientRect().height') == height
            assert len(series) == len(PLATFORMS)
            frame.locator('[data-action="usage-platform"][data-value="antigravity"]').click()
            rows.first.click()
            frame.locator('html').evaluate("""() => {
                const original = NXDemo.call;
                NXDemo.call = async (method, ...args) => {
                    const result = await original(method, ...args);
                    if (method === 'read_agent_usage') {
                        const antigravity = result.rows.find(r => r.platform === 'antigravity');
                        for (const row of [antigravity, ...Object.values(result.stats.codex_accounts)]) {
                            const total = BigInt(row.tokens);
                            row.models = ['gemini-3.1-flash-lite', 'claude-sonnet-4-6', 'gemini-4-hydrogen-tiered-high',
                                          'gemini-4-neon-high', 'claude-opus-5-5'].map(name => ({
                                name, tokens: String(total / 5n)
                            }));
                            row.costs[0].unpriced_models = ['gemini-4-hydrogen-tiered-high'];
                        }
                    }
                    return result;
                };
            }""")
            for period in ('7', '180', 'all', '30'):
                frame.locator(f'[data-action="usage-period"][data-value="{period}"]').click()
                expect(frame.locator('.usage-model')).to_have_count(5)
                expect(frame.locator('.usage-unpriced')).to_have_text('含未定价')
                expect_one_screen(frame)
            frame.locator('#sheet .sheet-head [data-action="back"]').click()
            frame.locator('[data-action="usage-platform"][data-value="codex"]').click()
            rows.first.click()
            expect(frame.locator('.usage-model')).to_have_count(5)
            expect_one_screen(frame)
            frame.locator('#sheet .sheet-head [data-action="back"]').click()
            frame.locator('[data-action="usage-platform"][data-value="all"]').click()
            assert header.evaluate('(card) => card.getBoundingClientRect().height') == height
            assert not errors, errors
            print(f'{theme}: unchanged home pixels, five fixed-height tabs, and four account detail routes')
            context.close()
        chrome.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--browser', required=True)
    parser.add_argument('--baseline', type=Path, required=True)
    parser.add_argument('--output', type=Path, default=ROOT / '_wip' / 'item58-v2-screenshots')
    args = parser.parse_args()
    run(args.browser, args.baseline, args.output)
