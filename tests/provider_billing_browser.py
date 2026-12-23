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
        dict(id='c' * 32, provider='copilot', account='fixture', region='intl',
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
        if(method==='get_data')return {...await call(method,...args),provider_accounts:accounts};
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


def desktop(browser, theme, output, *, prior=False, unavailable=False):
    page = browser.new_page(viewport=dict(width=460, height=720), color_scheme=theme)
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    try:
        page.set_content(panel(demo=True))
        page.evaluate('NXPreviewReady')
        install_fixture(page, data(prior=prior, rate_limited=unavailable),
                        summary(unattributed=prior, unavailable=unavailable))
        page.evaluate("""async theme=>{
          await NXPreview.appearance(theme);
          await NXPreview.open(new URLSearchParams('open=quota-overview'));
        }""", theme)
        page.locator('.provider-row').last.wait_for()
        assert page.locator('.provider-row').count() == 3
        group = page.locator('.provider-section')
        values = group.locator('.provider-value')
        assert values.first.inner_text().splitlines()[0] == '¥128.64 · $9.20'
        assert values.last.inner_text().splitlines()[0] == '$3.18 · 318 credits'
        assert values.evaluate_all("""nodes=>nodes.map(node=>{
          const spans=[...node.querySelectorAll('span')];
          return new Set(spans.map(span=>span.offsetTop)).size;
        }).every(lines=>lines===1)""")
        if prior:
            detail = '2026-11 账单 · 请求受限' if unavailable else '2026-11 账单'
            expect(values.last.locator('small')).to_have_text(detail)
            assert '2026-11-01–2026-12-01' in values.last.get_attribute('title')
        else:
            expect(values.last.locator('small')).to_contain_text(' 更新')
        assert group.evaluate('(node)=>node.scrollWidth<=node.clientWidth+1')
        if not prior:
            group.screenshot(path=output / f'desktop-accounts-{theme}.png', animations='disabled')

        page.locator('[data-action=provider-refresh]').first.click()
        page.wait_for_function("billingCalls.some(([method,id])=>method==='provider_refresh'&&id==='a'.repeat(32))")
        page.locator('[data-action=provider-form]').click()
        page.select_option('#provider-choice', 'copilot')
        assert 'GitHub 用户名' in page.locator('#provider-bind-form').inner_text()
        assert page.locator('#provider-credential').get_attribute('type') == 'password'
        page.fill('#provider-account', 'sample-user')
        page.fill('#provider-credential', 'synthetic-browser-fixture')
        page.locator('#provider-bind-form button[type=submit]').click()
        page.wait_for_function("billingCalls.some(([m, b])=>m==='provider_bind'&&b.credential==='synthetic-browser-fixture')")
        page.locator('#provider-bind-form').wait_for(state='hidden')
        page.locator('[data-action=provider-unbind]').last.click()
        page.locator('[data-action=provider-unbind-confirm]').click()
        page.wait_for_function("document.querySelectorAll('.provider-row').length===2")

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
            page.locator('.provider-section').screenshot(path=output / f'desktop-savings-{theme}.png', animations='disabled')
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
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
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
            desktop(browser, theme, args.output)
            results.append(f'desktop-{theme}')
            mobile(browser, theme, args.output)
            results.append(f'mobile-{theme}')
        desktop(browser, 'light', args.output, prior=True)
        mobile(browser, 'light', args.output, prior=True)
        results.extend(['desktop-prior-unattributed', 'mobile-prior-unattributed'])
        desktop(browser, 'light', args.output, prior=True, unavailable=True)
        mobile(browser, 'light', args.output, prior=True, unavailable=True)
        results.extend(['desktop-prior-rate-limited-unavailable', 'mobile-prior-rate-limited-unavailable'])
    print(json.dumps({'passed': results, 'screenshots': 6}))


if __name__ == '__main__':
    main()
