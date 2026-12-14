"""Measure the native-size home surface using only offline demo data."""
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session
from build import panel


def check_hover(target, theme):
    target.hover()
    target.evaluate('async b=>Promise.all(b.getAnimations().map(a=>a.finished))')
    assert target.evaluate("""(b, theme) => {
        const box = b.getBoundingClientRect(), card = b.closest('.mq-card').getBoundingClientRect();
        const style = getComputedStyle(b);
        return b.matches(':hover') && parseFloat(style.borderRadius) === 10
            && style.boxShadow === 'none' && style.opacity === '1'
            && style.backgroundColor === (theme === 'light' ? 'rgba(0, 0, 0, 0.04)' : 'rgba(255, 255, 255, 0.07)')
            && [...b.querySelectorAll('strong,small,em,b')].every(t=>getComputedStyle(t).opacity === '1')
            && box.left >= card.left+8 && box.right <= card.right-8
            && box.top >= card.top+8 && box.bottom <= card.bottom-8;
    }""", theme)


def edges(region, top, bottom):
    region.locator(f'xpath=self::*[@data-fade-top="{top}" and @data-fade-bottom="{bottom}"]').wait_for()
    assert region.evaluate("""(el, flags) => {
        const style = getComputedStyle(el);
        return style.maskImage.includes('linear-gradient') &&
            ['--fade-start','--fade-end'].every((key,i) =>
                (style.getPropertyValue(key).trim()==='rgba(0, 0, 0, 0)') === Boolean(flags[i]));
    }""", [top, bottom])


def check_scroll(region, screenshot=None):
    region.evaluate('el=>el.scrollTop=0')
    edges(region, 0, 1)
    region.evaluate('el=>el.scrollTop=(el.scrollHeight-el.clientHeight)/2')
    edges(region, 1, 1)
    if screenshot:
        # Let a row pass through the lower fade rather than a blank group gap.
        region.evaluate('el=>el.scrollTop+=8')
        edges(region, 1, 1)
        region.page.screenshot(path=screenshot)
    region.evaluate('el=>el.scrollTop=el.scrollHeight')
    edges(region, 1, 0)
    region.evaluate('el=>el.scrollTop=0')
    edges(region, 0, 1)


def check_pages(page, output, theme):
    for action, route, selector in [
        ('.mq-head [data-action=quota-overview]', 'quota-overview', '.quota-overview-list'),
        ('.mq-top [data-action=detail]', 'detail', '.detail-body'),
        ('.header [data-action=usage-all]', 'usage', '.all-usage'),
        ('[data-platform=zcode] [data-action=usage-account]', 'usage', '.personal-usage'),
        ('.header [data-action=settings]', 'settings', '.settings-body'),
        ('.header [data-action=remote]', 'remote', '.remote-body'),
    ]:
        page.locator(action).evaluate('b=>b.click()')
        region = page.locator(f'#sheet[data-page="{route}"] {selector}')
        region.wait_for()
        if route == 'quota-overview':
            assert page.locator('#sheet [data-action=add]').is_visible()
            edges(page.locator('.quota-overview-body'), 0, 0)
        overflow = region.evaluate('el=>el.scrollHeight-el.clientHeight')
        print(theme, route, overflow)
        if overflow <= 2:
            edges(region, 0, 0)
        if overflow < 10:
            # Short pages must also react when the native viewport shrinks.
            page.set_viewport_size({'width':312, 'height':300})
        check_scroll(region, output / 'other-scroll-fade-light.png'
                     if theme == 'light' and route == 'settings' else None)
        if overflow < 10:
            page.set_viewport_size({'width':312, 'height':458})
            if overflow <= 2:
                edges(region, 0, 0)
        page.keyboard.press('Escape')
        page.locator('#sheet').wait_for(state='hidden')


def check(browser, output, theme):
    page = browser.new_page(viewport={'width': 312, 'height': 458}, reduced_motion='reduce')
    page.set_default_timeout(5000)
    page.set_content(panel(demo=True))
    page.wait_for_selector('.footer')
    page.evaluate("""async theme => {
        // Keep the offline bridge but remove the explorer's outer presentation mat.
        document.body.className = 'live';
        NXDemo.appearance(theme);
        const call = NXDemo.call;
        NXDemo.call = async (method, ...args) => {
            const result = await call(method, ...args);
            if (method === 'get_data') {
                result.accounts = Array.from({length:10}, (_, i) => {
                    const alias = ['long-alias-01.demo+tag','alpha-01','beta-02'][i] || 'work-0'+i;
                    const email = alias+'@example.com';
                    return {...result.accounts[i%4], alias, email, identity_key:'email:'+email};
                });
                result.current = result.accounts[0].email;
                result.relay_email = result.accounts[1].email;
            }
            const usage = method === 'read_agent_usage' ? result : result.agent_usage;
            if (usage?.rows) {
                usage.rows = usage.rows.filter(r => ['antigravity','dsh','zcode'].includes(r.platform));
                const wallets = usage.rows.find(r=>r.platform==='dsh').wallets;
                wallets[0].amount = '8.42873576';
                wallets[1].amount = 0;
                Object.assign(usage.rows.find(r=>r.platform==='zcode'), {quota:null, lifetime_tokens:'3877229241'});
            }
            return result;
        };
        await NXPreview.refresh();
    }""", theme)
    page.wait_for_selector(f'html[data-appearance="{theme}"] .account-list .row:nth-child(9)')
    for mode in ('chatgpt', 'multi'):
        if mode == 'multi':
            page.locator('[data-action=home-mode]').evaluate('b=>b.click()')
            page.locator('[data-action=home-scan]').evaluate('b=>b.click()')
            page.wait_for_selector('[data-platform=zcode]')
            assert page.locator('.mq-chat').count() == 9
            assert page.locator('.mq-card').evaluate_all('es=>es.map(e=>e.dataset.platform)') == [
                'codex', 'antigravity', 'dsh', 'zcode']
            assert page.locator('[data-platform=antigravity] .mq-agent').count() == 2
            # Both quota rows of the first account must clear the lower fade at rest.
            assert page.locator('.mq-list').evaluate("""list => {
                const area = list.getBoundingClientRect();
                const fade = parseFloat(getComputedStyle(list).paddingBottom);
                const card = list.querySelector('[data-platform=antigravity]');
                const first = card.querySelector('.mq-agent');
                return list.scrollTop === 0 && card.getBoundingClientRect().top >= area.top
                    && card.querySelector('.mq-head').getBoundingClientRect().bottom <= area.bottom-fade
                    && first.querySelectorAll('.mq-line').length === 3
                    && first.getBoundingClientRect().bottom <= area.bottom-fade
                    && [...list.querySelectorAll('.mq-chat')].every(row =>
                        row.offsetHeight >= 21 && row.offsetHeight <= 23);
            }""")
            assert page.locator('[data-platform=dsh] .mq-line b').all_text_contents()[-2:] == ['¥8.43', '¥0.00']
            assert page.locator('[data-platform=zcode] .mq-line b').inner_text() == '3.88B tokens'
            assert all(label not in page.locator('.mq-list').inner_text() for label in ('本机账号', '本机用量'))
        scroll = page.locator('.account-list' if mode == 'chatgpt' else '.mq-list')
        edges(scroll, 0, 1)
        if mode == 'multi' or theme == 'light':
            page.screenshot(path=output / f'{mode}-redesign-{theme}.png')
        footer = page.locator('#home .footer')
        if mode == 'chatgpt':
            assert footer.bounding_box() == dict(x=14, y=422, width=284, height=29)
            assert footer.locator('[data-action=add]').is_visible()
            assert footer.locator('[data-action=refresh]').is_visible()
            check_scroll(scroll)
            assert footer.bounding_box()['y'] == 422
        else:
            assert not page.locator('#home footer, #home [data-action=add]').count()
            assert scroll.evaluate('el=>el.getBoundingClientRect().bottom===innerHeight')
            check_hover(page.locator('.mq-chat .mq-line').first, theme)
            check_scroll(scroll)
            scroll.evaluate('el=>el.scrollTop=el.scrollHeight')
            edges(scroll, 1, 0)
            assert scroll.evaluate("""el=>el.lastElementChild.getBoundingClientRect().bottom
                <= el.getBoundingClientRect().bottom-8""")
            scroll.evaluate('el=>el.scrollTop-=6')
            edges(scroll, 1, 1)
            assert page.locator('.mq-list').evaluate("""list => {
                const lines = [...list.querySelectorAll('.mq-head,.mq-line')];
                return lines.length > 11 && lines.every(line => {
                    const card = line.closest('.mq-card').getBoundingClientRect();
                    const walker = document.createTreeWalker(line, NodeFilter.SHOW_TEXT);
                    const range = document.createRange();
                    while (walker.nextNode()) {
                        if (!walker.currentNode.textContent.trim()) continue;
                        range.selectNodeContents(walker.currentNode);
                        const box = range.getBoundingClientRect();
                        if (box.left < card.left+10 || box.right > card.right-10) return false;
                    }
                    return line.scrollWidth <= line.clientWidth;
                }) && [...list.querySelectorAll('strong,b,small,em')].every(t=>t.scrollWidth<=t.clientWidth);
            }""")
            static = page.locator('[data-platform=dsh] > .mq-line').last
            static.hover()
            assert static.evaluate("""e=>!e.closest('button') &&
                getComputedStyle(e).backgroundColor==='rgba(0, 0, 0, 0)'""")
            check_hover(page.locator('[data-platform=antigravity] .mq-agent').last, theme)
            assert page.locator('.mq-list').evaluate("""list => {
                const rect = list.getBoundingClientRect();
                return [...list.children].slice(1).every(card => {
                    const box = card.getBoundingClientRect();
                    return box.top >= rect.top+8 && box.bottom <= rect.bottom;
                });
            }""")
            page.screenshot(path=output / f'multi-redesign-hover-{theme}.png')
            scroll.evaluate('el=>el.scrollTop=0')
            edges(scroll, 0, 1)
        assert page.locator('[data-action=home-mode]').get_attribute('aria-pressed') == str(mode == 'multi').lower()
        assert page.locator('.header').evaluate("""header => {
            const buttons = [...header.querySelectorAll('button')];
            const boxes = buttons.map(b=>b.getBoundingClientRect()), first = boxes[0];
            const rect = header.getBoundingClientRect(), style = getComputedStyle(buttons[0]);
            return boxes.length === 4 && boxes.every((b,i) =>
                b.height === first.height && b.width === first.width && b.top === first.top
                && b.top+b.height/2 === first.top+first.height/2
                && b.top >= rect.top && b.bottom <= rect.bottom && b.right <= rect.right
                && (!i || b.left-boxes[i-1].right === 5))
                && (!buttons[0].matches('[aria-pressed=true]') ||
                    (parseFloat(style.borderRadius) <= 8 && style.boxShadow === 'none'));
        }""")
    check_pages(page, output, theme)
    # At either end a two-pixel rounding remainder must not leave a veil.
    scroll.evaluate('el=>el.scrollTop=2')
    edges(scroll, 0, 1)
    scroll.evaluate('el=>el.scrollTop=el.scrollHeight-el.clientHeight-2')
    edges(scroll, 1, 0)
    assert scroll.evaluate("el=>getComputedStyle(el).transitionDuration === '0s'")
    page.emulate_media(reduced_motion='no-preference')
    page.locator('html[data-motion=on]').wait_for(state='attached')
    assert scroll.evaluate("""async el=>{
        el.scrollTop=0;
        await new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)));
        const fades=el.getAnimations().filter(a=>a.transitionProperty?.startsWith('--fade-'));
        await Promise.all(fades.map(a=>a.finished));
        return fades.length===2;
    }""")
    edges(scroll, 0, 1)
    page.close()


if __name__ == '__main__':
    with browser_session(sys.argv[1]) as browser:
        for theme in ('light', 'dark'):
            check(browser, Path(sys.argv[2]), theme)
