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
    mode = frame.locator('.header [data-action=home-mode]')

    def check_header(active):
        brand = frame.locator('.header .brand')
        assert 'ChatGPTnx' in brand.inner_text()
        brand.click()
        assert mode.get_attribute('aria-pressed') == str(active).lower()
        assert mode.get_attribute('title') == ('返回 ChatGPT 首页' if active else '多 Agent 额度')
        assert frame.locator('.header').evaluate('''header => {
            const buttons = [...header.querySelectorAll('button')];
            const boxes = buttons.map(b => b.getBoundingClientRect());
            return buttons.map(b=>b.dataset.action).join() === 'home-mode,remote,usage-all,settings'
                && header.scrollWidth <= header.clientWidth
                && boxes.every((b,i)=>b.top===boxes[0].top && b.width===boxes[0].width
                    && b.height===boxes[0].height && (!i || b.left-boxes[i-1].right===5));
        }''')

    def toggle(reduced):
        page.emulate_media(reduced_motion='reduce' if reduced else 'no-preference')
        mode.evaluate("b=>b.click()")
        durations = mode.evaluate('''b=>b.ownerDocument.getAnimations()
            .filter(a=>a.animationName==='home-enter').map(a=>a.effect.getTiming().duration)''')
        if reduced:
            assert not durations
        else:
            assert durations and set(durations) == {200}

    check_header(False)
    toggle(True)
    frame.locator('.mq-top').wait_for()
    # The mode reaches the backend settings, so a desktop restart keeps it.
    assert frame.locator('body').evaluate('''async () => {
        for (let i = 0; i < 20; i++) {
            const state = await NXDemo.call('get_data');
            if (state.settings.home_mode === 'multi') return 'multi';
            await new Promise(resolve => setTimeout(resolve, 50));
        }
        return (await NXDemo.call('get_data')).settings.home_mode;
    }''') == 'multi'
    assert frame.locator('.mq-card[data-platform]').count() == 1
    scan = frame.locator('[data-action=home-scan]')
    # A failed read must keep the guide. Pending collectors must not be forced twice.
    scan.evaluate('''() => {
        const call = NXDemo.call;
        window.scanCalls = [];
        NXDemo.call = async (method, ...args) => {
            if (method === 'read_agent_usage') {
                scanCalls.push(args);
                if (scanCalls.length === 1) throw new Error('扫描失败，请重试');
                if (scanCalls.length === 2) return {pending:true, rows:[]};
            }
            return call(method, ...args);
        };
    }''')
    scan.click()
    frame.locator('#announcer').filter(has_text='扫描失败').wait_for(state='attached')
    scan.click()
    assert scan.is_disabled()
    frame.locator('[data-platform=antigravity]').wait_for()
    # A finished first scan is persisted too, so the guide never returns.
    assert frame.locator('body').evaluate('''async () => {
        for (let i = 0; i < 20; i++) {
            const state = await NXDemo.call('get_data');
            if (state.settings.home_scanned === true) return true;
            await new Promise(resolve => setTimeout(resolve, 50));
        }
        return (await NXDemo.call('get_data')).settings.home_scanned;
    }''') is True
    assert mode.evaluate('()=>window.scanCalls') == [
        [30, 'all', None, True, False],
        [30, 'all', None, True, False],
        [30, 'all', None, False, False],
    ]
    page.reload()
    frame.locator('.mq-top').wait_for()
    check_header(True)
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
    assert not frame.locator('#home .footer').count()
    frame.locator('.mq-head [data-action=refresh]').click()
    frame.locator('.mq-head [aria-busy=true]:disabled').wait_for()
    frame.locator('.mq-head [aria-busy=false]:enabled').wait_for()
    page.emulate_media(reduced_motion='no-preference')
    frame.locator('html[data-motion=on]').wait_for(state='attached')
    toggle(False)
    frame.locator('#home .current-card').wait_for()
    toggle(False)
    frame.locator('[data-platform=dsh]').wait_for()
    # A cached report is untrusted input: only a number or a non-blank numeric
    # string is a quota, null members inside groups/buckets must not break the
    # panel, and a real 0 still renders 0%.
    frame.locator('body').evaluate('''() => {
        const call = NXDemo.call;
        NXDemo.call = async (method, ...args) => {
            const data = await call(method, ...args);
            if (method === 'get_data' && data?.agent_usage) {
                data.agent_usage = {pending: false, available: {claude: true}, rows: [{
                    id: 'guard:null', platform: 'claude', name: 'Guard', active: true,
                    quota: {groups: [null, 'broken', {name: 'Main', buckets: [
                        null, 'broken',
                        {window: '5h', remaining_fraction: null, reset_time: null},
                        {window: 'weekly', remaining_fraction: undefined},
                        {window: 'mcp', remaining_fraction: ''},
                        {window: '5h', remaining_fraction: '   '},
                        {window: '5h', remaining_fraction: []},
                        {window: '5h', remaining_fraction: [0]},
                        {window: '5h', remaining_fraction: {}},
                        {window: '5h', remaining_fraction: true},
                        {window: '5h', remaining_fraction: 0, reset_time: null},
                        {window: '5h', remaining_fraction: '0'},
                        {window: '5h', remaining_fraction: 0.5, reset_time: null},
                        {window: '5h', remaining_fraction: '0.5'},
                    ]}]},
                }]};
            }
            return data;
        };
    }''')
    frame.locator('body').evaluate('async () => { await NXPreview.refresh(); }')
    guard = frame.locator('[data-platform=claude]')
    guard.wait_for()
    assert guard.locator('.mq-agent .mq-line').count() == 2
    assert guard.locator('.mq-meter b').evaluate_all('es=>es.map(e=>e.textContent)') == [
        '—', '—', '—', '—', '—', '—', '—', '—', '0%', '0%', '50%', '50%']
    assert 'NaN' not in guard.inner_text()
    assert '本地连接中断' not in frame.locator('#home').inner_text()
    page.close()


if __name__ == '__main__':
    with browser_session(sys.argv[1]) as browser:
        check(browser, Path(sys.argv[2]).resolve())
