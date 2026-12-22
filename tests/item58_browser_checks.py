"""Verify the integrated usage overview in the generated offline explorer."""
import argparse
from datetime import datetime
from io import BytesIO
from pathlib import Path
import re

from PIL import Image, ImageChops
from playwright.sync_api import expect, sync_playwright

ROOT = Path(__file__).resolve().parents[1]
PLATFORMS = ('codex', 'antigravity', 'dsh', 'zcode', 'claude', 'opencode', 'copilot', 'gemini')


def capture(panel, output=None, style=None):
    png = panel.screenshot(path=output, animations='disabled', scale='css', style=style)
    image = Image.open(BytesIO(png)).convert('RGB')
    assert image.size == (312, 458), image.size
    return image


def quota_contrast(number):
    foreground = tuple(map(int, re.findall(r'\d+', number.evaluate('node => getComputedStyle(node).color'))))
    pixels = number.screenshot(
        animations='disabled', style='.agent-quota-window.low b { color: transparent !important; }',
    )

    def luminance(rgb):
        channels = [channel / 255 for channel in rgb]
        linear = [x / 12.92 if x <= .04045 else ((x + .055) / 1.055) ** 2.4 for x in channels]
        return sum(weight * x for weight, x in zip((.2126, .7152, .0722), linear))

    text = luminance(foreground)
    background = Image.open(BytesIO(pixels)).convert('RGB')
    luminances = [luminance(rgb) for _, rgb in background.getcolors(background.width * background.height)]
    return min((max(text, value) + .05) / (min(text, value) + .05) for value in luminances)


def expect_detail_layout(frame):
    body = frame.locator('.sheet-body.usage-account-report')
    layout = body.evaluate("""body => {
        const box = node => node.getBoundingClientRect();
        const sections = [...body.children].filter(n => n.matches(
            '.usage-context, .usage-filter, .usage-summary, .usage-breakdown, .usage-account-details'));
        const [head, , summary] = sections;
        const headline = summary.querySelector('.usage-headline');
        const costs = summary.querySelector('.usage-cost');
        const total = summary.querySelector('.usage-total');
        return {
            overflow: body.scrollWidth - body.clientWidth,
            gaps: sections.slice(1).map((section, i) => box(section).top - box(sections[i]).bottom),
            header: [box(head).x, box(head).y + body.scrollTop, box(head).width, box(head).height],
            plotHeight: box(summary.querySelector('.trend')).height,
            totalBelowLabel: box(total).top >= box(headline).bottom,
            costBelowTotal: !costs || box(costs).top >= box(total).bottom,
            quotaInside: !body.querySelector('.agent-quota') || !!head.querySelector('.agent-quota'),
            quotaGaps: [...head.querySelectorAll('.agent-quota-group')].map(group => {
                const windows = [...group.querySelectorAll('.agent-quota-window')];
                return [windows.map(window => {
                    const [text, track] = window.children;
                    return box(track).top - box(text).bottom;
                }), windows.length === 2 && box(windows[1]).top > box(windows[0]).top
                    ? box(windows[1]).top - box(windows[0]).bottom : null];
            })
        };
    }""")
    assert layout['overflow'] == 0, layout
    assert all(12 <= gap <= 14 for gap in layout['gaps']), layout
    assert 56 <= layout['plotHeight'] <= 68, layout
    assert layout['totalBelowLabel'] and layout['costBelowTotal'] and layout['quotaInside'], layout
    for track_gaps, window_gap in layout['quotaGaps']:
        assert all(gap >= 4 for gap in track_gaps), layout
        assert window_gap is None or 6 <= window_gap <= 8, layout
    return layout['header']


def overview_geometry(frame):
    return frame.locator('.all-usage').evaluate("""body => [
        '.usage-context', '.usage-filter', '.usage-summary', '.usage-total', '.usage-cost',
        '.usage-trend', '.trend', '.usage-accounts .section-title', '.account-usage-row'
    ].map(sel => {
        const rect = body.querySelector(sel).getBoundingClientRect();
        return [rect.x, rect.y + body.scrollTop, rect.width, rect.height];
    })""")


def expect_quiet_icons(icons):
    assert icons.evaluate_all("""nodes => nodes.length > 0 && nodes.every(node => {
        const style = getComputedStyle(node), mark = node.querySelector('svg')?.getBoundingClientRect();
        return style.backgroundColor === 'rgba(0, 0, 0, 0)' && style.opacity === '0.85' &&
               mark?.width === 20 && mark?.height === 20;
    })""")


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
            expect(frame.locator('html')).to_have_attribute('data-appearance', theme)
            previous_home = capture(panel)

            page.goto(next(ROOT.glob('ChatGPTnx-v*.html')).as_uri() + '#home')
            page.locator(f'[data-theme="{theme}"]').click()
            page.locator('#focus-panel').click()
            expect(frame.locator('html')).to_have_attribute('data-appearance', theme)
            expect(frame.locator('#home .current-card')).to_be_visible()
            # Compare home layout with the baseline quota color. The new quota
            # color is verified separately against the rendered detail surface.
            current_home = capture(panel, style=':root[data-appearance="dark"] .low { --quota-low: var(--danger) !important; }')
            diff = ImageChops.difference(previous_home, current_home)
            # Chrome can round antialiased glyph edges differently after navigation.
            difference = diff.point(lambda channel: 255 if channel > 4 else 0).getbbox()
            if difference:
                previous_home.save(output / f'{theme}-baseline-home.png')
                current_home.save(output / f'{theme}-current-home.png')
            assert difference is None, (theme, difference)
            frame.locator('#home [data-action="usage-all"]').click()
            tabs = frame.locator('.usage-platforms [data-action=usage-platform]')
            expect(tabs).to_have_count(9)
            assert tabs.evaluate_all('(buttons) => buttons.map(b => b.dataset.value)') == ['all', *PLATFORMS]
            tiles = tabs.evaluate_all(
                '(nodes) => nodes.map(n => {const r=n.getBoundingClientRect(); return [r.top,r.width,r.height]})')
            assert all(tile == [tiles[0][0], 28, 28] for tile in tiles), tiles
            expect(tabs.locator('svg')).to_have_count(9)
            expect(tabs.first.locator('rect')).to_have_css('display', 'none')
            header = frame.locator('.sheet-body > .usage-hero')
            header_alignment = header.evaluate("""card => {
                const [row, labels] = card.children;
                const [tabs, , refresh] = row.children;
                const [title, detail] = labels.children;
                const box = el => el.getBoundingClientRect();
                return [box(tabs).y === box(refresh).y, box(refresh).right === box(row).right,
                        box(title).bottom > box(detail).top, box(title).right < box(detail).left,
                        box(tabs).left === box(title).left, box(refresh).right === box(detail).right,
                        box(row).top - box(card).top, box(row).left - box(card).left,
                        box(card).right - box(row).right, box(labels).top - box(row).bottom,
                        box(card).bottom - box(labels).bottom, box(card).height];
            }""")
            assert header_alignment == [True, True, True, True, True, True, 12, 14, 14, 8, 12, 79], header_alignment
            expect(header.locator('.usage-scope-line strong')).to_have_css('font-size', '13px')
            expect(header.locator('.usage-scope-line small')).to_have_css('font-size', '11px')
            rows = frame.locator('.account-usage-row')
            assert set(rows.evaluate_all('(rows) => rows.map(r => r.dataset.platform)')) == set(PLATFORMS)
            assert rows.evaluate_all('(rows) => rows.every(r => r.querySelector(".avatar[data-agent-mark] svg"))')
            expect_quiet_icons(rows.locator('.agent-mark.avatar'))
            counts = rows.locator('.usage-number').evaluate_all('(rows) => rows.map(r => Number(r.dataset.countValue || -1))')
            assert counts == sorted(counts, reverse=True)
            expect(frame.locator('.usage-cost')).to_contain_text('API 折合 $')
            expect(frame.locator('.usage-cost')).to_contain_text('¥')
            geometry = overview_geometry(frame)
            capture(panel, output / f'{theme}-overview-nx.png')
            trend = frame.locator('.trend .trend-bar:not(.missing)')
            nx_series = trend.evaluate_all('(bars) => bars.map(b => b.getAttribute("aria-label"))')
            series = set()
            for platform in PLATFORMS:
                tab = frame.locator(f'[data-action="usage-platform"][data-value="{platform}"]')
                tab.click()
                expect(tab).to_have_attribute('aria-pressed', 'true')
                assert overview_geometry(frame) == geometry, platform
                assert tabs.evaluate_all("""nodes => nodes.every(node => {
                    const bg = getComputedStyle(node).backgroundColor;
                    return node.getAttribute('aria-pressed') === 'true' ?
                        bg.startsWith('rgba(') && bg !== 'rgba(0, 0, 0, 0)' :
                        bg === 'rgba(0, 0, 0, 0)';
                })""")
                assert set(rows.evaluate_all('(rows) => rows.map(r => r.dataset.platform)')) == {platform}
                daily = trend.evaluate_all('(bars) => bars.map(b => b.getAttribute("aria-label"))')
                assert daily and daily != nx_series
                series.add(tuple(daily))
                if platform == 'antigravity' and theme == 'dark':
                    capture(panel, output / 'dark-overview-antigravity.png')
                rows.first.click()
                expect(frame.locator('#sheet-title')).to_have_text('账号详情')
                expect_quiet_icons(frame.locator('.usage-platform-mark'))
                expect(frame.locator('.usage-breakdown .metric')).to_have_count(0 if platform == 'antigravity' else 3)
                if platform == 'antigravity':
                    expect(frame.locator('.usage-models')).to_have_count(0)
                else:
                    expect(frame.locator('.usage-models h3')).to_have_text('模型分布')
                expect(frame.locator('.agent-quota')).to_have_count(1 if platform in ('antigravity', 'codex', 'zcode') else 0)
                if platform == 'antigravity':
                    expect(frame.locator('.agent-quota-window')).to_have_count(4)
                    expect(frame.locator('.agent-quota-window.low')).to_have_count(1)
                    assert frame.locator('.agent-quota-window.low').evaluate("""row => {
                        const normal = row.parentElement.querySelector('.agent-quota-window:not(.low)');
                        const color = (node, selector) => getComputedStyle(node.querySelector(selector)).color;
                        return color(row, '.quota-label') === color(normal, '.quota-label') &&
                            color(row, 'b') !== color(normal, 'b') &&
                            getComputedStyle(row.querySelector('.track span')).backgroundColor === color(row, 'b');
                    }""")
                    ratio = quota_contrast(frame.locator('.agent-quota-window.low b'))
                    assert ratio >= 4.5, (theme, ratio)
                    print(f'{theme}: low quota contrast {ratio:.2f}:1')
                expect_detail_layout(frame)
                if platform == 'antigravity' or theme == 'dark' and platform in ('dsh', 'claude'):
                    page.mouse.move(400, 480)
                    capture(panel, output / f'{theme}-detail-{platform}.png')
                frame.locator('#sheet .sheet-head [data-action="back"]').click()
                expect(tab).to_have_attribute('aria-pressed', 'true')
                assert overview_geometry(frame) == geometry, platform
            assert len(series) == len(PLATFORMS)
            frame.locator('[data-action="usage-platform"][data-value="antigravity"]').click()
            rows.first.click()
            expect_detail_layout(frame)
            frame.locator('html').evaluate("""() => {
                const original = NXDemo.call;
                NXDemo.call = async (method, ...args) => {
                    const result = await original(method, ...args);
                    if (method === 'read_agent_usage') {
                        const antigravity = result.rows.find(r => r.platform === 'antigravity' && r.active);
                        Object.assign(antigravity, {
                            tokens: '10000', input: '3800', cached: '5500', output: '700',
                            costs: [{currency: 'USD', amount: '0.01', unpriced_models: []}]
                        });
                        const dsh = result.rows.find(r => r.platform === 'dsh');
                        dsh.costs = [];
                        dsh.daily = [];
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
            detail_header = None
            for period in ('7', '180', 'all', '30'):
                frame.locator(f'[data-action="usage-period"][data-value="{period}"]').click()
                expect(frame.locator('.usage-model')).to_have_count(5)
                expect(frame.locator('.usage-unpriced')).to_have_text('含未定价')
                header = expect_detail_layout(frame)
                if detail_header is None:
                    detail_header = header
                assert header == detail_header, (period, header, detail_header)
            frame.locator('.usage-model').last.scroll_into_view_if_needed()
            assert frame.locator('.usage-account-report').evaluate("""body => body.scrollTop > 0 &&
                body.querySelector('.usage-model:last-child').getBoundingClientRect().bottom <= body.getBoundingClientRect().bottom""")
            frame.locator('#sheet .sheet-head [data-action="back"]').click()
            frame.locator('[data-action="usage-platform"][data-value="codex"]').click()
            rows.first.click()
            expect(frame.locator('.usage-model')).to_have_count(5)
            expect_detail_layout(frame)
            frame.locator('#sheet .sheet-head [data-action="back"]').click()
            frame.locator('[data-action="usage-platform"][data-value="dsh"]').click()
            expect(frame.locator('.usage-cost')).to_be_empty()
            expect(frame.locator('.usage-chart-empty')).to_have_text('暂无用量记录')
            assert overview_geometry(frame) == geometry
            frame.locator('[data-action="usage-platform"][data-value="all"]').click()
            assert overview_geometry(frame) == geometry
            assert not errors, errors
            print(f'{theme}: home appearance, overview geometry, and account scrolling verified')
            context.close()
        chrome.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--browser', required=True)
    parser.add_argument('--baseline', type=Path, required=True)
    parser.add_argument('--output', type=Path, default=ROOT / '_wip' / 'item58-v2-screenshots')
    args = parser.parse_args()
    run(args.browser, args.baseline, args.output)
