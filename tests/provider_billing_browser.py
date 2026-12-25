"""Exercise the rendered desktop and paired phone billing views in Chrome."""
import argparse
import json
import os
from pathlib import Path
import sys
import time
from playwright.sync_api import expect

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from build import panel
from browser_session import browser_session
from build_mobile_harness import fixture
from nx.remote_assets import FILES


def wallet(amount, currency='CNY'):
    return {'available': {'currency': currency, 'amount': amount}}


def data(*, prior=False, rate_limited=False):
    captured = int(time.time())
    return [
        dict(id='a' * 32, provider='deepseek', account='日常调用', region='intl', status='fresh',
             snapshot=dict(captured_at=captured, wallets=[wallet('128.64'), wallet('9.2', 'USD')])),
        dict(id='b' * 32, provider='moonshot', account='研究工作区', region='cn', status='fresh',
             snapshot=dict(captured_at=captured, wallets=[wallet('48.2')])),
        dict(id='c' * 32, provider='copilot', account='fixture', region='intl', plan='Pro',
             status='rate_limited' if rate_limited else 'fresh',
             snapshot=dict(captured_at=captured, wallets=[], delayed=True, stale=prior, billing=dict(
                 start='2026-11-01' if prior else '2026-12-01',
                 end='2026-12-01' if prior else '2027-01-01', current_period=not prior,
                 net_amount=dict(currency='USD', amount='3.18'), net_credits='318'))),
    ]


def summary(*, unattributed=False, unavailable=False):
    if unavailable:
        return dict(ok=True, start='2026-12-01', end='2027-01-01', status='unavailable',
                    api_equivalent=None, paid=dict(currency='USD', amount='20'),
                    difference=None, difference_scope='unavailable', minimum_savings=None,
                    sampled=False, priced_tokens='0', observed_tokens='78000',
                    unattributed_tokens='78000', unattributed_records=1,
                    unmatched_records=0, unknown_token_fields=0)
    return dict(ok=True, start='2026-12-01', end='2027-01-01', status='partial',
                api_equivalent=dict(currency='USD', amount='37.24'), paid=dict(currency='USD', amount='20'),
                difference=None, difference_scope='unavailable', sampled=True, priced_tokens='78000',
                observed_tokens='156000' if unattributed else '100000',
                unattributed_tokens='78000' if unattributed else '0',
                unattributed_records=int(unattributed),
                minimum_savings=dict(currency='USD', amount='17.24'),
                unmatched_records=0 if unattributed else 1, unknown_token_fields=0)


def install_fixture(page, accounts, savings):
    page.evaluate("""([accounts,savings])=>{
      const call=NXDemo.call;
      window.billingCalls=[];
      NXDemo.call=async(method,...args)=>{
        if(method==='get_data'){
          const value=await call(method,...args);
          const codex=window.expireCodexWindows?value.accounts.map(account=>({...account,
            windows:account.windows?.map(window=>({...window,resets_at:1}))})):value.accounts;
          return {...value,accounts:codex,provider_accounts:accounts};
        }
        if(method==='provider_savings')return savings;
        if(method.startsWith('provider_')){
          billingCalls.push([method,...args]);
          if(method==='provider_unbind')accounts.splice(accounts.findIndex(a=>a.id===args[0]),1);
          return {ok:true,id:'d'.repeat(32)};
        }
        return call(method,...args);
      };
    }""", [accounts, savings])


def expect_unavailable(card, caption):
    expect(card.get_by_text('—', exact=True)).to_have_count(2)
    expect(caption).to_have_text('12/01–01/01 · 暂无可定价用量 · 7.8万 归属未知')
    assert caption.evaluate("""node=>{
      const range=document.createRange();
      range.selectNodeContents(node);
      return range.getClientRects().length===1;
    }"""), 'unavailable attribution caption wraps'


def expect_floating_surface(popup, material):
    assert popup.evaluate(r"""(node, glass)=>{
      const css=getComputedStyle(node);
      const alpha=Number(css.backgroundColor.match(/[,/]\s*(0\.\d+)\)$/)?.[1] ?? 1);
      return css.borderTopWidth==='1px'&&css.boxShadow!=='none'&&(glass
        ? alpha>.5&&alpha<.8&&css.backdropFilter==='blur(20px) saturate(1.6)'
        : alpha===1&&css.backdropFilter==='none');
    }""", material == 'glass')


def desktop(browser, theme, output, *, material='glass', prior=False, unavailable=False):
    page = browser.new_page(viewport=dict(width=312, height=458), color_scheme=theme, reduced_motion='reduce')
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    try:
        page.set_content(panel(demo=True))
        page.evaluate('NXPreviewReady')
        install_fixture(page, data(prior=prior, rate_limited=unavailable),
                        summary(unattributed=prior, unavailable=unavailable))
        page.evaluate("""async ([theme,material])=>{
          await NXPreview.appearance(theme);
          NXPreview.material(material);
          await NXPreview.open(new URLSearchParams('open=quota-overview'));
        }""", [theme, material])
        root = page.locator('#app')
        expect(page.locator('html')).to_have_attribute('data-material', material)
        expect(page.locator('html')).to_have_attribute('data-appearance', theme)
        assert root.evaluate('(node)=>node.clientWidth') == 312
        group = page.locator('.quota-overview-list')
        rail = page.get_by_role('group', name='按平台筛选')
        all_accounts = rail.get_by_role('button', name='全部账号')
        expect(all_accounts).to_have_attribute('aria-pressed', 'true')
        expect(all_accounts.locator('.mark svg')).to_have_count(1)
        assert rail.locator('button svg').evaluate_all("""icons=>icons.every(svg=>{
          const height=svg.getBBox().height*svg.getScreenCTM().d;
          return height>=17&&height<=19.5;
        })""")
        assert rail.evaluate('(node)=>node.scrollWidth>node.clientWidth')
        assert rail.evaluate("""node=>{
          const head=node.closest('.sheet-head');
          const title=head?.querySelector('h2')?.getBoundingClientRect();
          const add=head?.querySelector('[data-action=add]')?.getBoundingClientRect();
          const strip=node.getBoundingClientRect();
          return strip.left-title?.right>=14&&strip.right<add?.left&&
            Math.abs(strip.top+strip.bottom-title.top-title.bottom)<1;
        }""")
        inactive = rail.get_by_role('button', name='ChatGPT / Codex')
        assert inactive.evaluate("""node=>{
          const s=getComputedStyle(node);
          return node.offsetWidth===24&&s.backgroundColor==='rgba(0, 0, 0, 0)'&&s.borderTopColor==='rgba(0, 0, 0, 0)';
        }""")
        assert page.locator('#sheet').evaluate('(node)=>node.scrollWidth<=node.clientWidth+1')
        combined = page.locator('.quota-overview-body > .quota-summary')
        expect(combined).to_have_class('quota-summary surface-card')
        expect(group.locator('.quota-summary')).to_have_count(0)
        expect(combined.get_by_text('共 6 个账号', exact=True)).to_be_visible()
        for window, value in [('5h', '60.3%'), ('weekly', '41.5%')]:
            bar = combined.locator(f'.quota-summary-group [data-summary-window="{window}"]')
            expect(bar.locator('b')).to_have_text(value)
            assert bar.locator('.track > span').evaluate('node=>node.style.width') == value
        local = combined.locator('.quota-summary-local')
        antigravity = local.filter(has_text='Antigravity · Gemini')
        expect(antigravity.locator('b')).to_have_text(['84%', '7%'])
        expect(local.filter(has_text='ZCode').locator('b')).to_have_text(['73%', '46%'])
        assert local.evaluate_all('rows=>rows.every(row=>row.offsetHeight<=16&&row.scrollWidth<=row.clientWidth)'), 'local quota rows must fit on one line'
        expect(combined).not_to_contain_text('满额周期')
        expect(combined.locator('.quota-summary-money small')).to_have_text('可用余额')
        expect(combined.locator('.quota-summary-money strong')).to_have_text('¥191.64 · $9.20')
        expect(group.locator('.quota-overview-row .avatar[data-agent-mark=codex] svg')).to_have_count(5)
        assert sorted(group.locator('.quota-overview-row .badge').all_text_contents()) == ['Plus'] * 4 + ['Pro']
        expect(group.locator('.quota-overview-row').filter(has=page.locator('.current-chip')).locator('.badge')).to_have_text('Plus')
        deepseek = group.locator('[data-platform=deepseek]')
        copilot = group.locator('[data-platform=copilot]')
        expect(deepseek.locator('.badge')).to_have_text('按量')
        expect(copilot.locator('.badge')).to_have_text('Pro')
        expect(deepseek.locator('.quota-source-values')).to_contain_text('¥128.64 · $9.20')
        expect(copilot.locator('.quota-source-values')).to_contain_text('$3.18 · 318 credits')
        expect(group.locator('[data-platform=antigravity]').first).to_be_attached()
        expect(group.locator('[data-platform=dsh]').get_by_text('¥12.80', exact=True)).to_be_attached()
        expect(group.locator('button:not([data-action=detail]), form, select')).to_have_count(0)
        if prior:
            detail = '2026-11 账单 · 请求受限' if unavailable else '2026-11 账单'
            expect(copilot.locator('small')).to_have_text(detail)
            assert '2026-11-01–2026-12-01' in copilot.locator('.quota-source-values').get_attribute('title')
        else:
            expect(copilot.locator('small')).to_contain_text(' 更新')
        assert group.evaluate('(node)=>node.scrollWidth<=node.clientWidth+1')
        if not prior:
            root.screenshot(path=output / f'quota-{material}-{theme}.png', animations='disabled')
        assert combined.evaluate("""card=>{
          const list=card.nextElementSibling, top=card.getBoundingClientRect().top;
          list.scrollTop=100;
          const stays=list.scrollTop>0&&card.getBoundingClientRect().top===top;
          list.scrollTop=0;
          return stays&&card.getBoundingClientRect().bottom<=list.getBoundingClientRect().top;
        }""")
        sort = combined.get_by_role('button', name='排序', exact=True)
        popup = combined.locator('#quota-sort-options')
        trigger_size = sort.bounding_box()
        assert (trigger_size['width'], trigger_size['height']) == (24, 24)
        expect(popup).to_be_hidden()
        sort.click()
        expect(popup).to_be_visible()
        expect_floating_surface(popup, material)
        metric = popup.get_by_role('group', name='排序依据')
        scope = popup.get_by_role('group', name='额度窗口')
        expect(metric.get_by_role('button', name='额度')).to_have_attribute('aria-pressed', 'true')
        expect(scope.get_by_role('button', name='接力')).to_have_attribute('aria-pressed', 'true')
        if not prior:
            root.screenshot(path=output / f'quota-sort-{material}-{theme}.png', animations='disabled')
        before = group.locator('.quota-overview-row').evaluate_all('rows=>rows.map(n=>n.dataset.email)')
        metric.get_by_role('button', name='时间').click()
        expect(popup).to_be_hidden()
        expect(sort).to_be_focused()
        assert before != group.locator('.quota-overview-row').evaluate_all('rows=>rows.map(n=>n.dataset.email)')
        sort.click()
        expect(scope.get_by_role('button', name='5h')).to_have_attribute('aria-pressed', 'true')
        scope.get_by_role('button', name='周').click()
        expect(popup).to_be_hidden()
        sort.click()
        expect(scope.get_by_role('button', name='周')).to_have_attribute('aria-pressed', 'true')
        scope.get_by_role('button', name='接力').click()
        expect(popup).to_be_hidden()
        sort.click()
        expect(metric.get_by_role('button', name='额度')).to_have_attribute('aria-pressed', 'true')
        page.locator('#sheet-title').click()
        expect(popup).to_be_hidden()
        sort.click()
        sort.press('Escape')
        expect(popup).to_be_hidden()
        rail.get_by_role('button', name='ChatGPT / Codex').click()
        expect(combined.get_by_text('共 4 个账号', exact=True)).to_be_visible()
        expect(group.locator('.quota-source-row')).to_have_count(0)
        expect(combined.locator('.quota-summary-money')).to_have_count(0)
        rail.get_by_role('button', name='Antigravity').click()
        expect(sort).to_have_count(0)
        expect(combined.get_by_text('共 1 个账号', exact=True)).to_be_visible()
        expect(combined.locator('[data-summary-window="5h"] b')).to_have_text(['84%', '100%'])
        expect(combined.locator('[data-summary-window="weekly"] b')).to_have_text(['7%', '62%'])
        expect(group.locator('[data-platform]')).to_have_count(2)
        rail.get_by_role('button', name='DeepSeek', exact=True).click()
        expect(group.locator('[data-platform]')).to_have_count(1)
        expect(combined.locator('.quota-summary-money strong')).to_have_text('¥128.64 · $9.20')
        rail.get_by_role('button', name='ZCode').focus()
        assert rail.evaluate('(node)=>node.scrollLeft') > 0
        rail.get_by_role('button', name='GitHub Copilot').click()
        expect(group.locator('[data-platform]')).to_have_count(1)
        expect(combined.get_by_text('暂无可汇总额度')).to_be_visible()
        expect(combined.locator('.quota-summary-money')).to_have_count(0)
        all_accounts.click()
        page.evaluate('async()=>{window.expireCodexWindows=true;await NXPreview.refresh()}')
        expect(combined.locator('.quota-summary-group')).to_have_count(0)
        expect(combined.get_by_text('共 2 个账号', exact=True)).to_be_visible()
        expect(antigravity.locator('b')).to_have_text(['84%', '7%'])
        expect(combined.get_by_text('暂无可汇总额度')).to_have_count(0)
        page.evaluate('async()=>{window.expireCodexWindows=false;await NXPreview.refresh()}')

        page.locator('#sheet [data-action=add]').click()
        expect(page.get_by_role('heading', name='添加账号', exact=True)).to_be_visible()
        trigger = page.locator('.sheet-head [data-action=toggle-account-platform]')
        hero = page.get_by_role('heading', name='添加新账号', exact=True)
        expect(hero).to_be_visible()
        expect(page.locator('.login-hero .confirm-mark svg')).to_be_visible()
        layout = page.locator('.login-hero, .login-material, .sheet-foot')
        boxes = "(nodes)=>nodes.map(n=>[n.offsetTop,n.offsetHeight])"
        closed_layout = layout.evaluate_all(boxes)
        picker = page.get_by_role('radiogroup', name='选择平台')
        codex = picker.get_by_role('radio', name='ChatGPT / Codex')
        expect(trigger).to_have_attribute('aria-expanded', 'false')
        expect(picker).to_have_count(0)
        expect(page.locator('[data-action=import-credential-open]')).to_be_visible()
        if not prior:
            root.screenshot(path=output / f'add-{material}-{theme}.png', animations='disabled')
        login_browser = page.locator('.login-browser-trigger')
        login_browser.click()
        expect_floating_surface(page.locator('#login-browser-menu'), material)
        page.keyboard.press('Escape')
        expect(login_browser).to_be_focused()
        trigger.click()
        expect_floating_surface(page.locator('#account-platform-options'), material)
        assert layout.evaluate_all(boxes) == closed_layout
        expect(codex).to_have_attribute('aria-checked', 'true')
        expect(picker.get_by_role('radio')).to_have_text(['ChatGPT / Codex', 'DeepSeek', 'Moonshot', 'GitHub Copilot'])
        expect(picker.locator('.agent-mark svg')).to_have_count(4)
        assert picker.evaluate("""node=>{
          const popup=node.parentElement;
          const menu=popup.getBoundingClientRect();
          const trigger=document.querySelector('.account-platform-trigger').getBoundingClientRect();
          const card=document.querySelector('.login-material').getBoundingClientRect();
          const choices=[...node.querySelectorAll('[role=radio]')];
          const rows=choices.map(choice=>choice.getBoundingClientRect());
          const near=(a,b)=>Math.abs(a-b)<1;
          return menu.width>=168&&menu.width<=186&&menu.left>=card.left&&
            near(menu.right,trigger.right)&&near(menu.right,card.right)&&near(menu.top,trigger.bottom+4)&&
            rows.every((row,index)=>near(row.left,rows[0].left)&&near(row.right,rows[0].right)&&
              row.height>=28&&row.height<=32&&(!index||row.top>=rows[index-1].bottom))&&
            choices.every(choice=>choice.scrollWidth===choice.clientWidth);
        }"""), 'platform menu must align with the trigger and card and fit four compact rows'
        expect(codex.locator('.icon')).to_be_visible()
        expect(picker.locator('[aria-checked="false"] .icon:visible')).to_have_count(0)
        assert codex.evaluate("node=>getComputedStyle(node).backgroundColor!=='rgba(0, 0, 0, 0)'")
        if not prior:
            root.screenshot(path=output / f'add-expanded-{material}-{theme}.png', animations='disabled')
        trigger.press('Escape')
        expect(trigger).to_have_attribute('aria-expanded', 'false')
        page.locator('[data-action=toggle-add-fields]').click()
        page.locator('#add-email').fill('codex@example.invalid')
        trigger.click()
        page.locator('#sheet-title').click()
        expect(trigger).to_have_attribute('aria-expanded', 'false')
        expect(page.locator('#add-email')).to_have_value('codex@example.invalid')
        trigger.click()
        codex.focus()
        page.keyboard.press('ArrowDown')
        expect(trigger).to_be_focused()
        expect(trigger).to_have_attribute('aria-expanded', 'false')
        expect(trigger).to_have_accessible_name('切换平台（DeepSeek）')
        expect(hero).to_have_count(0)
        expect(page.locator('#provider-bind-form')).to_be_visible()
        trigger.click()
        expect(picker.get_by_role('radio', name='DeepSeek').locator('.icon')).to_be_visible()
        codex.click()
        expect(trigger).to_have_attribute('aria-expanded', 'false')
        expect(hero).to_be_visible()
        expect(page.locator('#add-email')).to_have_value('codex@example.invalid')
        expect(page.locator('[data-action=add-save]')).to_be_visible()

        trigger.click()
        picker.get_by_role('radio', name='DeepSeek', exact=True).click()
        expect(trigger).to_have_attribute('aria-expanded', 'false')
        expect(page.locator('#sheet select')).to_have_count(0)
        expect(page.locator('#provider-credential')).to_have_attribute('type', 'password')
        overflow = page.locator('#sheet :is(.account-platform-picker,.account-platform-picker button,.provider-form,.provider-management-row)').evaluate_all(
            "(nodes)=>nodes.filter(node=>node.scrollWidth>node.clientWidth+1).map(node=>[node.textContent.trim(),node.scrollWidth,node.clientWidth])")
        assert not overflow, overflow
        assert trigger.locator('.agent-mark[data-agent-mark=deepseek] svg').evaluate('(node)=>node.getBoundingClientRect().width') == 16
        page.locator('[data-action=provider-refresh]').click()
        page.wait_for_function("billingCalls.some(([method,id])=>method==='provider_refresh'&&id==='a'.repeat(32))")
        page.fill('#provider-credential', 'discard-on-platform-change')
        trigger.click()
        picker.get_by_role('radio', name='Moonshot').click()
        expect(page.locator('#provider-credential')).to_have_value('')
        region = page.get_by_role('radiogroup', name='地区')
        cn = region.get_by_role('radio', name='中国')
        cn.focus()
        page.keyboard.press('ArrowRight')
        expect(region.get_by_role('radio', name='国际')).to_be_focused()
        page.fill('#provider-account', 'moonshot-test')
        page.fill('#provider-credential', 'synthetic-moonshot-fixture')
        page.locator('#provider-credential').press('Enter')
        page.wait_for_function("billingCalls.some(([m,b])=>m==='provider_bind'&&b.provider==='moonshot'&&b.region==='intl')")
        copilot_radio = picker.get_by_role('radio', name='GitHub Copilot')
        expect(page.get_by_role('button', name='绑定', exact=True)).to_be_enabled()
        trigger.click()
        copilot_radio.click()
        expect(page.locator('#provider-bind-form')).to_contain_text('GitHub 用户名')
        expect(region).to_have_count(0)
        page.fill('#provider-account', 'sample-user')
        page.fill('#provider-credential', 'synthetic-browser-fixture')
        page.get_by_role('button', name='绑定', exact=True).click()
        page.wait_for_function("billingCalls.some(([m, b])=>m==='provider_bind'&&b.credential==='synthetic-browser-fixture')")
        expect(page.get_by_role('button', name='绑定', exact=True)).to_be_enabled()
        expect(page.locator('#provider-credential')).to_have_value('')
        expect(page.locator('#provider-account')).to_have_value('')
        page.locator('[data-action=provider-unbind]').click()
        page.locator('[data-action=provider-unbind-confirm]').click()
        expect(page.locator('.provider-management-row')).to_have_count(0)
        page.locator('.sheet-foot [data-action=back]').click()
        expect(page.locator('#sheet-title')).to_have_text('额度总览')
        expect(page.locator('.quota-source-row[data-platform=copilot]')).to_have_count(0)

        page.evaluate("""async()=>{
          const data=await NXDemo.call('get_data');
          await NXPreview.open(new URLSearchParams({open:'usage',email:data.current}));
        }""")
        estimate = page.locator('.provider-estimate')
        estimate.wait_for()
        caption = estimate.locator('small')
        if unavailable:
            expect_unavailable(estimate, caption)
        else:
            expect(estimate.get_by_text('$37.24', exact=True)).to_be_visible()
            expect(estimate.get_by_text('至少省 $17.24', exact=True)).to_be_visible()
        if prior and not unavailable:
            expect(caption).to_contain_text('50% 已定价估值')
            expect(caption).to_contain_text('归属未知')
        elif not prior:
            expect(caption).to_have_text('12/01–01/01 · 78% 已定价估值')
        if not prior:
            page.evaluate("NXPreview.open(new URLSearchParams('open=resume-message'))")
            field = page.locator('#resume-message')
            expect(field).to_be_visible()
            expect(field).to_have_value('继续')
            style = """node=>{const s=getComputedStyle(node);
                return [s.borderTopWidth,s.borderTopStyle,s.borderTopColor,s.backgroundColor,s.borderRadius];}"""
            idle = field.evaluate(style)
            assert idle[0:2] == ['1px', 'solid'] and all(value != 'rgba(0, 0, 0, 0)' for value in idle[2:4])
            assert idle[4] != '0px'
            field.focus()
            assert field.evaluate(style)[2] != idle[2]
            field.blur()
            assert field.evaluate(style) == idle
            root.screenshot(path=output / f'settings-resume-{material}-{theme}.png', animations='disabled')
        assert not errors, errors
    finally:
        page.close()


def mobile(browser, theme, output, *, prior=False, unavailable=False):
    with fixture(True) as remote:
        original = remote.status
        remote.status = lambda: dict(original(), provider_accounts=data(prior=prior, rate_limited=unavailable),
                                     provider_savings=summary(unattributed=prior, unavailable=unavailable))
        page = browser.new_page(viewport=dict(width=390, height=932), color_scheme=theme, has_touch=True)
        requests = []
        errors = []
        page.on('pageerror', lambda error: errors.append(str(error)))

        def refresh(route):
            requests.append(route.request.post_data_json)
            route.fulfill(status=200, headers={'X-NX': '2'}, json={'ok': True})

        try:
            page.route('**/v2/providers/refresh', refresh)
            page.goto(remote.url)
            page.locator('#permission:visible').wait_for(timeout=7000)
            page.locator('#home').click()
            title = page.locator('#panel').get_by_text('厂商账号', exact=True)
            title.wait_for()
            provider_list = title.locator('..').locator('.pool-list')
            assert provider_list.get_by_role('button', name='刷新').count() == 3
            provider_list.get_by_role('button', name='刷新').first.click()
            assert requests == [{'providerId': 'a' * 32}], requests
            expect(provider_list.get_by_role('button', name='刷新').first).to_be_enabled()
            panel = page.locator('#panel')
            expect(provider_list.get_by_text('$3.18 · 318 credits', exact=True)).to_be_visible()
            caption = panel.locator('.billing-coverage')
            if prior:
                detail = '2026-11 账单 · 请求受限' if unavailable else '2026-11 账单'
                expect(provider_list.get_by_text(detail, exact=True)).to_be_visible()
            if unavailable:
                expect_unavailable(panel.locator('.billing-summary'), caption)
            else:
                expect(panel.get_by_text('$37.24', exact=True)).to_be_visible()
                expect(panel.get_by_text('至少省 $17.24', exact=True)).to_be_visible()
            if prior and not unavailable:
                expect(caption).to_contain_text('50% 已定价估值')
                expect(caption).to_contain_text('归属未知')
            elif not prior:
                expect(caption).to_have_text('12/01–01/01 · 78% 已定价估值')
                caption.evaluate("(node)=>node.scrollIntoView({block:'end'})")
                page.screenshot(path=output / f'mobile-billing-{theme}.png', animations='disabled')
            assert not errors, errors
        finally:
            page.close()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--browser', required=True, type=Path)
    parser.add_argument('--output', required=True, type=Path)
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    screenshots = args.screenshots or args.output
    screenshots.mkdir(parents=True, exist_ok=True)
    os.environ['NX_BUILD_ROOT'] = str(args.output / 'build')
    assets = args.output / 'build' / 'resources' / 'remote-mobile'
    assets.mkdir(parents=True, exist_ok=True)
    for name in FILES:
        ui = ROOT / 'src' / 'ui'
        source = (ui if name == 'tokens.css' else ui / 'remote-mobile') / name
        (assets / name).write_bytes(source.read_bytes())
    with browser_session(args.browser) as browser:
        results = []
        for theme in ('light', 'dark'):
            for material in ('glass', 'solid'):
                desktop(browser, theme, screenshots, material=material)
                results.append(f'desktop-{material}-{theme}')
            mobile(browser, theme, args.output)
            results.append(f'mobile-{theme}')
        desktop(browser, 'light', args.output, prior=True)
        mobile(browser, 'light', args.output, prior=True)
        results.extend(['desktop-prior-unattributed', 'mobile-prior-unattributed'])
        desktop(browser, 'light', args.output, prior=True, unavailable=True)
        mobile(browser, 'light', args.output, prior=True, unavailable=True)
        results.extend(['desktop-prior-rate-limited-unavailable', 'mobile-prior-rate-limited-unavailable'])
    print(json.dumps({'passed': results, 'screenshots': 22}))


if __name__ == '__main__':
    main()
