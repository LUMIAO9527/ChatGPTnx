"""Check platform and account layouts in the offline panel."""
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session, demo_html

OUT = ROOT / '_wip/item71-screenshots'
LABELS = dict(all='所有账号', codex='Codex', antigravity='Antigravity', dsh='DeepSeek Harness',
              zcode='ZCode', claude='Claude Code', opencode='OpenCode', copilot='GitHub Copilot',
              gemini='Gemini CLI')


def check(browser, theme):
    page = browser.new_page(viewport=dict(width=400, height=540), reduced_motion='reduce')
    page.set_content(demo_html('appearance=' + theme))
    panel = page.locator('#app')

    def click(selector):
        page.locator(selector).first.click()
        page.mouse.move(1, 1)
        page.wait_for_timeout(350)

    def verify(name, capture):
        assert panel.evaluate('e=>[e.offsetWidth,e.offsetHeight]') == [312, 458]
        assert page.evaluate("""()=>[...document.querySelectorAll(
          '.sheet-body,.usage-scope-line>*,.usage-cost,.usage-headline,.metric,.usage-wallet'
        )].every(e=>e.scrollWidth<=e.clientWidth+1)"""), name
        if 'dsh' in name:
            cost = page.locator('.usage-cost').inner_text()
            assert 'API 折合' in cost and '–¥' in cost, cost
        if capture:
            panel.screenshot(path=OUT / f'{theme}-{name}.png', animations='disabled')

    click('[data-action=usage-all]')
    base = None
    quota_geometry = None
    def geometry_of(selector):
        return page.locator(selector).evaluate("""e=>{
          const style=getComputedStyle(e), box=e.getBoundingClientRect();
          return [box.x,box.width,style.borderRadius,style.boxShadow,style.backgroundColor];
        }""")
    card_geometry = geometry_of('.usage-context')
    for key, label in LABELS.items():
        if key != 'all':
            click(f'[data-action=usage-platform][data-value={key}]')
        page.locator('.sheet-body').evaluate('e=>e.scrollTop=0')
        line = page.locator('.usage-scope-line')
        assert line.locator('strong').inner_text() == label
        sub = line.locator('small').inner_text()
        assert '个账号' in sub and label not in sub, sub
        assert '本机' not in sub, sub
        if key == 'antigravity':
            assert sub == '2 个账号', sub
        if key == 'dsh':
            assert sub == '1 个账号 · 余额 ¥14.80', sub
        geometry = page.evaluate("""()=>['.usage-context','.usage-filter','.usage-summary',
          '.usage-summary + .usage-breakdown','.usage-breakdown + .usage-accounts'].map(s=>{
          const e=document.querySelector(s);return [e.offsetTop,e.offsetWidth]})""")
        base = base or geometry
        assert base == geometry, (key, base, geometry)
        verify('overview-'+key, key == 'dsh' or theme == 'light' and key in ('zcode', 'antigravity'))
        if key in ('codex', 'antigravity', 'dsh', 'zcode', 'claude'):
            click('.usage-account:has-text("当前")' if key == 'antigravity' else '.usage-account')
            assert geometry_of('.usage-context') == card_geometry
            if key in ('codex', 'antigravity', 'zcode'):
                subtitle = page.locator('.usage-context .identity-copy small')
                assert subtitle.inner_text().endswith(' 更新'), subtitle.inner_text()
                assert subtitle.evaluate('e=>e.scrollWidth<=e.clientWidth+1')
                positions = page.locator('.usage-context').evaluate("""card=>{
                  const identity=card.querySelector('.usage-top').getBoundingClientRect();
                  const subtitle=card.querySelector('small'), sub=subtitle.getBoundingClientRect();
                  const quota=card.querySelector('.agent-quota').getBoundingClientRect();
                  return [sub.x,sub.y-identity.y,quota.y-identity.bottom,getComputedStyle(subtitle).fontSize];
                }""")
                quota_geometry = quota_geometry or positions
                assert positions == quota_geometry, (key, positions, quota_geometry)
            if key == 'antigravity':
                assert '暂无可归属' not in page.locator('.usage-context').inner_text()
                assert '暂无可归属' in page.locator('.usage-chart-empty').inner_text()
            verify('detail-'+key, True)
            click('.sheet-head [data-action=back]')
    page.evaluate("""()=>{
      const read=NXDemo.call;
      NXDemo.call=async(method,...args)=>{
        const result=await read(method,...args);
        if(method==='read_agent_usage'){
          const row=result.rows.find(r=>r.platform==='dsh');
          row.wallets=[];
          row.costs=[{currency:'USD',amount:'1234.56',unpriced_models:[]},
                     {currency:'CNY',amount:'9876.54',amount_min:'4321.09',unpriced_models:['unknown']}];
          const zcode=result.rows.find(r=>r.platform==='zcode');
          zcode.wallet_status='failed';
          zcode.quota=window.zcodeWithoutCache?null:{...zcode.quota,updated_at:null,stale:true};
        }
        return result;
      };
    }""")
    click('[data-action=usage-platform][data-value=dsh]')
    click('[data-action=usage-period][data-value="7"]')
    assert page.locator('.usage-scope-line small').inner_text() == '1 个账号 · 清华'
    for name in ('overview', 'detail'):
        if name == 'detail':
            click('.usage-account')
        verify('mixed-dsh-'+name, False)
        cost = page.locator('.usage-cost').inner_text()
        assert all(part in cost for part in ('$1234.56', '¥4321.09–¥9876.54', '含未定价')), cost
    click('.sheet-head [data-action=back]')
    click('[data-action=usage-platform][data-value=zcode]')
    click('.usage-account')
    subtitle = page.locator('.usage-context .identity-copy small')
    assert subtitle.inner_text() == 'ZCode · 查询失败 · 上次额度'
    assert subtitle.evaluate('e=>getComputedStyle(e).whiteSpace==="nowrap" && e.scrollWidth<=e.clientWidth+1')
    assert page.locator('.usage-context .usage-top + .agent-quota[aria-label="上次查询额度"]').count() == 1
    page.evaluate('window.zcodeWithoutCache=true')
    click('[data-action=usage-refresh]')
    assert subtitle.inner_text() == 'ZCode · 查询失败'
    assert page.locator('.usage-context .agent-quota').count() == 0
    page.close()
    print(theme, '9 headers, 5 details and ZCode failed-query states passed')


if __name__ == '__main__':
    OUT.mkdir(parents=True, exist_ok=True)
    with browser_session(sys.argv[1]) as browser:
        for theme in ('light', 'dark'):
            check(browser, theme)
