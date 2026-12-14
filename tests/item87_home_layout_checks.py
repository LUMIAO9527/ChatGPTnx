"""Measure the native-size home surface using only offline demo data."""
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session
from build import panel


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
        ('#home [data-action=quota-overview]', 'quota-overview', '.quota-overview-list'),
        ('#home .current-card [data-action=detail]', 'detail', '.detail-body'),
        ('.header [data-action=usage-all]', 'usage', '.all-usage'),
        ('.header [data-action=usage-all]', 'usage', '.personal-usage'),
        ('.header [data-action=settings]', 'settings', '.settings-body'),
        ('.header [data-action=remote]', 'remote', '.remote-body'),
    ]:
        page.locator(action).evaluate('b=>b.click()')
        if selector == '.personal-usage':
            page.locator('.usage-account[data-platform=zcode]').evaluate('b=>b.click()')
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
        if selector == '.personal-usage':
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
            return result;
        };
        await NXPreview.refresh();
    }""", theme)
    page.wait_for_selector(f'html[data-appearance="{theme}"] .account-list .row:nth-child(9)')
    scroll = page.locator('.account-list')
    edges(scroll, 0, 1)
    footer = page.locator('#home .footer')
    assert footer.bounding_box() == dict(x=14, y=422, width=284, height=29)
    assert footer.locator('[data-action=add]').is_visible()
    assert footer.locator('[data-action=refresh]').is_visible()
    check_scroll(scroll)
    assert footer.bounding_box()['y'] == 422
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
