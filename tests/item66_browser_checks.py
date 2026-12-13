"""Native-size offline acceptance tests for usage navigation."""
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session, demo_html

OUT = ROOT / '_wip/item66-screenshots'
OUT.mkdir(parents=True, exist_ok=True)
PADDED_OUT = ROOT / '_wip/item66-padding-shots'


def check(browser, theme, count, scale):
    page = browser.new_page(viewport=dict(width=400, height=540), device_scale_factor=scale)
    page.set_default_timeout(4500)
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.set_content(demo_html('appearance=' + theme))
    page.wait_for_selector('#home .header')
    page.evaluate("""n=>{
      const read=NXDemo.call;
      NXDemo.call=async(method,...args)=>{
        const result=await read(method,...args);
        if(method==='read_agent_usage'){
          if(window.holdRefresh&&args[3]){
            await new Promise(resolve=>window.finishRefresh=resolve);
            throw Error('fixture unavailable');
          }
          if(window.noPlan)delete result.rows.find(r=>r.platform==='zcode').quota;
          const keep=['codex','antigravity','dsh','zcode','claude','opencode','copilot','gemini'].slice(0,n);
          result.rows=result.rows.filter(r=>keep.includes(r.platform));
          for(const k in result.available)result.available[k]=keep.includes(k);
        }
        return result;
      }
    }""", count)

    def click(selector):
        page.locator(selector).first.click()
        page.mouse.move(1, 1)
        page.wait_for_timeout(520)

    def shot(name, output=OUT):
        panel = page.locator('#app')
        rect = panel.bounding_box()
        assert (rect['width'], rect['height']) == (312, 458), rect
        panel.screenshot(path=output / f'{theme}-{name}.png', scale='css', animations='disabled')

    def geometry(scroll_top=0):
        return page.evaluate("""scrollTop=>['.usage-platform-line>button:first-child','.usage-platform-line>button:last-child',
          '.usage-context','.usage-platform-rail','.usage-scope-line','.usage-filter','.usage-summary','.usage-accounts'].map(s=>{
            const r=document.querySelector(s).getBoundingClientRect();
            const position=[r.x,r.y+scrollTop,r.width];
            return s==='.usage-accounts' ? position : [...position,r.height];
          })""", scroll_top)

    click('#home [data-action=usage-all]')
    rail = page.locator('.usage-platform-rail')
    assert rail.locator('button').count() == count
    base = geometry()

    def position():
        return rail.evaluate("""r=>[r.scrollLeft,r.clientWidth,r.scrollWidth,
          r.hasAttribute('data-fade-left'),r.hasAttribute('data-fade-right')]""")

    start, width, full, left, right = position()
    assert width == 188 and not start and not left and right == (count > 5), position()
    if count == 8 and theme == 'light':
        shot('overview-padded', PADDED_OUT)
    if right:
        rail.hover()
        page.mouse.wheel(0, 80)
        page.wait_for_timeout(180)
        assert page.locator('.sheet-body').evaluate('e=>e.scrollTop') > 0
        assert position()[0] == 0
        page.locator('.sheet-body').evaluate('e=>e.scrollTop=0')
        rail.hover()
        page.keyboard.down('Shift')
        page.mouse.wheel(0, 360)
        page.keyboard.up('Shift')
        page.wait_for_timeout(180)
        assert position() == [full-width, width, full, True, False], position()
        assert geometry() == base
        if count == 8 and theme == 'dark':
            page.mouse.move(1, 1)
            shot('overview-padded', PADDED_OUT)
        rail.locator('button').first.focus()
        page.wait_for_timeout(80)
        assert position()[0] == 0
        for _ in range(count-1):
            page.keyboard.press('Tab')
        page.wait_for_timeout(100)
        assert position()[0] == full-width, position()
    assert page.locator('.usage-model').count() == 5
    assert page.locator('.usage-breakdown .metric').count() == 3
    last = rail.locator('button').last
    last.click()
    page.wait_for_timeout(500)
    assert geometry() == base
    saved = position()
    if count == 7:
        page.evaluate('window.holdRefresh=true')
        page.locator('[data-action=usage-refresh]').click()
        page.wait_for_function('!!window.finishRefresh')
        assert page.locator('[data-action=usage-refresh] .spinner').count() == 1
        assert geometry() == base and position() == saved
        page.evaluate('window.finishRefresh()')
        page.wait_for_timeout(500)
        assert geometry() == base and position() == saved
        assert last.get_attribute('aria-pressed') == 'true'
        page.evaluate('window.holdRefresh=false')
    for selector in ('[data-action=usage-refresh]', '[data-action=usage-period][data-value="7"]'):
        click(selector)
        assert geometry() == base, (selector, base, geometry())
        assert position() == saved and last.get_attribute('aria-pressed') == 'true', (selector, saved, position())
    body = page.locator('.sheet-body')
    # The pointer click can scroll the account row into view before navigation.
    page.locator('.usage-account').first.evaluate("""row=>row.addEventListener('click', ()=>{
      window.usageReturnScroll=row.closest('.sheet-body').scrollTop;
    }, {capture:true, once:true})""")
    click('.usage-account')
    scroll_top = page.evaluate('window.usageReturnScroll')
    click('.sheet-head [data-action=back]')
    assert body.evaluate('e=>e.scrollTop') == scroll_top, (scroll_top, body.evaluate('e=>e.scrollTop'))
    assert geometry(scroll_top) == base
    assert position() == saved and last.get_attribute('aria-pressed') == 'true'
    if count == 8:
        for agent in ('dsh', 'zcode'):
            click('[data-action=usage-platform][data-value='+agent+']')
            click('.usage-account')
            card = page.locator('.usage-context').inner_text()
            if agent == 'dsh':
                assert all(word in card for word in ('默认推理 · 清华', '充值', '赠金', '更新')), card
                shot('detail-dsh-wallet')
            else:
                assert 'MCP' in card and page.locator('.agent-quota-window').count() == 3
                assert page.locator('.usage-model').count() == 2
                shot('detail-zcode')
                page.evaluate('window.noPlan=true')
                click('[data-action=usage-refresh]')
                assert not page.locator('.agent-quota').count()
                assert page.locator('.usage-model').count() == 2
            click('.sheet-head [data-action=back]')
    assert not errors, errors
    print(theme, count, scale, width, 'px, drift 0px')
    page.close()


if __name__ == '__main__':
    with browser_session(sys.argv[1]) as browser:
        for n in (5, 6, 7, 8):
            for theme, scale in (('light', 1), ('dark', 2)):
                check(browser, theme, n, scale)
