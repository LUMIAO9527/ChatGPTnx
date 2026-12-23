"""Cold render, account quota attribution and frame-by-frame pairing geometry."""
import json
from pathlib import Path
import sys

from playwright.sync_api import expect

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session, demo_html

OUT = ROOT / '_wip/item65-screenshots'


def check(browser, quota):
    page = browser.new_page(viewport={'width': 400, 'height': 540}, device_scale_factor=1.75)
    page.set_default_timeout(6000)
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))

    def show(route, theme='light'):
        page.goto('about:blank')
        page.set_content(demo_html(f'appearance={theme}&open={route}'))
        page.wait_for_selector('.sheet-head' if route else '#home .header')
        page.wait_for_timeout(700)

    def click(selector):
        page.locator(selector).first.click()
        page.mouse.move(1, 1)
        page.wait_for_timeout(520)

    def snap(name):
        panel = page.locator('#app')
        assert panel.bounding_box()['width'] == 312
        panel.screenshot(path=OUT / (name + '.png'))

    def origin():
        return page.evaluate("""() => {
          const h=document.querySelector('.sheet-head').getBoundingClientRect();
          const body=document.querySelector('.sheet-body'), style=getComputedStyle(body);
          return [h.height,body.getBoundingClientRect().top-h.bottom,style.paddingTop,style.maskImage];
        }""")

    show('settings')
    header = origin()
    assert header[:3] == [45, 0, '8px'] and '6px' in header[3], header
    for route in ('purchase', 'update', 'relay-accounts'):
        show(route)
        # Fade opacity depends on overflow. Compare the shared geometry.
        actual = origin()
        assert actual[:3] == header[:3] and '6px' in actual[3] and '8px' in actual[3], (route, actual)
    show('')
    page.evaluate("""quota=>{
      const original=NXDemo.call;
      let release;
      const held=new Promise(resolve=>release=resolve);
      window.release=release;
      NXDemo.call=async(method,...args)=>{
        const r=await original(method,...args);
        if(method==='read_agent_usage'){
          await held;
          const managed=r.rows.filter(row=>row.platform==='antigravity');
          if(quota)managed.find(row=>row.active).quota=quota;
          managed.find(row=>!row.active).quota=window.hasHistory?
            {...managed.find(row=>row.active).quota,source:'orca',stale:true}:null;
          if(window.official)Object.assign(r.rows.find(row=>row.platform==='dsh'),
            {route:'official',balances:[{currency:'CNY',amount:'12.00'},{currency:'USD',amount:'2.00'}]});
        }
        return r;
      };
    }""", quota)
    page.evaluate("""()=>document.querySelector('#home [data-action=usage-all]').click()""")
    tabs = page.locator('.usage-platforms [data-action=usage-platform]')
    assert tabs.evaluate_all('els=>els.map(e=>e.dataset.value)') == ['all','codex','antigravity','dsh','zcode','claude','opencode','copilot','gemini']
    page.wait_for_timeout(750)
    assert origin() == header
    snap('light-usage-cold-open')
    page.evaluate('release()')
    page.wait_for_timeout(400)
    assert page.locator('.sheet-body').evaluate('e=>{e.scrollTop=102;return e.scrollTop>0}')
    snap('light-usage-top-scrolled')
    page.locator('.sheet-body').evaluate('e=>e.scrollTop=0')
    click('[data-action=usage-platform][data-value=antigravity]')
    rows = page.locator('.usage-account')
    assert rows.count() == 2 and '当前' in rows.first.inner_text()
    assert rows.evaluate_all('els=>els.every(e=>!e.querySelector(".usage-number").dataset.countValue)')
    assert '本机合计' in page.locator('.usage-headline').inner_text()
    snap('light-overview-antigravity-multi')
    click('.usage-account')
    detail_origin = origin()
    assert detail_origin[:3] == header[:3] and '6px' in detail_origin[3] and '8px' in detail_origin[3], detail_origin
    assert page.locator('.agent-quota-window').count() == 4
    if quota:
        expected = [round(b['remaining_fraction'] * 100, 1) for g in quota['groups'] for b in g['buckets']]
        assert [float(s[:-1]) for s in page.locator('.agent-quota-window b').all_inner_texts()] == expected
    snap('light-detail-antigravity-quota')
    back = '.sheet-head [data-action=back]'
    click(back)
    rows.last.click()
    page.mouse.move(1, 1)
    expect(page.locator('.usage-context .identity-copy small')).to_have_text('本机订阅账号')
    expect(page.locator('.usage-chart-empty')).to_have_text('暂无用量记录')
    assert page.locator('.usage-total').get_attribute('data-count-value') == ''
    assert page.locator('[data-action=usage-refresh]').get_attribute('aria-label') == '刷新用量与已保存额度'
    assert not page.locator('.agent-quota-window').count()
    page.evaluate('window.hasHistory=true')
    click('[data-action=usage-refresh]')
    expect(page.locator('.usage-context .identity-copy small')).to_contain_text('上次查询')
    expect(page.locator('.usage-context')).not_to_contain_text('Orca')
    expect(page.locator('.usage-context')).not_to_contain_text('暂无可归属')
    expect(page.locator('.agent-quota-window')).to_have_count(4)
    click(back)
    click('[data-action=usage-platform][data-value=dsh]')
    click('.usage-account')
    assert '默认推理 · 清华' in page.locator('.usage-context').inner_text()
    assert '充值 CNY 12.80' in page.locator('.usage-wallet').inner_text()
    snap('light-detail-dsh-balance')
    page.evaluate('window.official=true')
    click('[data-action=usage-refresh]')
    assert 'CNY 12.00 / USD 2.00' in page.locator('.usage-wallet').inner_text()

    for theme in ('light', 'dark'):
        show('remote', theme)
        assert origin()[:3] == [44, 0, '4px']
        if theme == 'light':
            click('.sheet-head [data-action=remote-toggle]')
            assert not page.locator('.remote-guide').count()
            assert page.locator('.remote-qr-card .remote-qr-overlay [data-action=remote-toggle]').is_visible()
            assert page.locator('.remote-qr-card .remote-qr-overlay[data-active=true]').evaluate(
                "e=>e.offsetWidth===176 && e.offsetHeight===176 && getComputedStyle(e).opacity==='1'")
            assert page.locator('.remote-address').is_disabled()
            snap('light-remote-paused')
            click('.sheet-head [data-action=remote-toggle]')
        page.evaluate("""()=>{
          window.samples=[];
          const fixed=['.sheet-head','.sheet-head h2','.remote-power','.remote-routes'];
          function sample(){
            const boxes=fixed.map(s=>document.querySelector(s).getBoundingClientRect());
            const card=document.querySelector('.remote-body').getBoundingClientRect();
            samples.push([...boxes.flatMap(b=>[b.x,b.y,b.width,b.height]),card.x,card.y,card.width,card.height]);
            requestAnimationFrame(sample);
          }
          sample();
        }""")
        for step in ('[data-action=remote-mode][data-value=wifi]',
                     '[data-action=remote-mode][data-value=tailscale]'):
            click(step)
            samples = page.evaluate('()=>{const a=samples;samples=[a.at(-1)];return a}')
            assert len(samples) >= 3
            assert all(frame[:-1] == samples[0][:-1] for frame in samples), (step, samples[0], samples[-1])
            assert len(set(frame[-1] for frame in samples)) == 1, step
            if 'tailscale' in step and theme == 'dark':
                assert page.locator('.remote-qr-image').is_visible()
                snap('dark-remote-pairing')
        print(theme, 'pairing header drift 0px')
    assert not errors, errors
    page.close()


if __name__ == '__main__':
    OUT.mkdir(exist_ok=True, parents=True)
    # Optional local capture includes parsed quota windows only.
    live = json.loads(Path(sys.argv[2]).read_text()) if len(sys.argv) > 2 else None
    with browser_session(sys.argv[1]) as browser:
        check(browser, live)
