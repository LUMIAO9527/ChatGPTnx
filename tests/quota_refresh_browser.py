"""Check retained quota, failure thresholds and re-login in installed Chrome."""
import argparse
import re
from pathlib import Path
import sys

from playwright.sync_api import expect

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session
from build import panel


def check(browser, theme, output):
    page = browser.new_page(viewport={'width': 480, 'height': 650},
                            color_scheme=theme, reduced_motion='reduce')
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    try:
        page.set_content(panel(demo=True))
        page.evaluate('NXPreviewReady')
        page.evaluate('''async theme=>{
          const call=NXDemo.call;
          const clock=Math.floor(Date.now()/1000);
          window.quotaCase={failures:1,expired:false,reauth:false,empty:false};
          NXDemo.call=async(method,...args)=>{
            const value=await call(method,...args);
            if(method!=='get_data')return value;
            const state=window.quotaCase;
            return {...value,accounts:value.accounts.map(account=>account.email!==value.current?account:{
              ...account,ok:false,error_code:state.reauth?'reauth_required':'network',
              quota_failures:state.reauth?null:state.failures,quota_retained:!state.empty&&!state.reauth,
              fetched_at:state.empty?null:clock-90,
              windows:state.empty?[]:account.windows.map((w,i)=>({...w,resets_at:clock+(state.expired&&i===0?-1:3600)})),
            })};
          };
          await NXPreview.appearance(theme);
          await NXPreview.refresh();
        }''', theme)

        current = page.locator('.current-card').first
        expect(current.locator('.quota-update')).to_have_text(re.compile(r'^上次更新 \d\d:\d\d$'))
        expect(current.locator('.quota-bar-head b').first).to_have_text(re.compile(r'\d+%'))
        expect(current.get_by_text('额度更新连续失败')).to_have_count(0)

        page.evaluate('async()=>{quotaCase.failures=3;quotaCase.expired=true;await NXPreview.refresh();}')
        expect(current.locator('.quota-update')).to_have_text(re.compile(r'^额度更新连续失败 · 上次更新 \d\d:\d\d$'))
        expect(current.locator('.quota-history')).to_have_count(1)
        assert current.locator('.quota-update').evaluate('node=>node.getBoundingClientRect().bottom<=node.closest(".current-card").getBoundingClientRect().bottom')
        assert current.locator('.quota-update').evaluate('''node=>node.getBoundingClientRect().top -
          Math.max(...[...node.parentElement.querySelectorAll('.track')].map(track=>track.getBoundingClientRect().bottom))>=6''')
        page.locator('#app').screenshot(path=output / f'quota-refresh-{theme}.png')

        page.evaluate('NXPreview.open(new URLSearchParams("open=quota-overview"))')
        expect(page.locator('.quota-overview-row').filter(has=page.locator('.current-chip')).locator('.quota-update')).to_contain_text('额度更新连续失败')
        page.evaluate('''async()=>{
          quotaCase.reauth=true;
          await NXPreview.open(new URLSearchParams('open=detail'));
        }''')
        expect(page.get_by_role('button', name='重新登录', exact=True)).to_be_visible()
        expect(page.locator('.detail-overview .quota-history')).to_have_count(0)

        page.evaluate('''async()=>{
          Object.assign(quotaCase,{reauth:false,empty:true,failures:1});
          await NXPreview.refresh();
        }''')
        expect(page.locator('.detail-overview .quota-failure-copy strong')).to_have_text('等待更新')
        assert not errors, errors
    finally:
        page.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--browser', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    with browser_session(args.browser) as browser:
        for appearance in ('light', 'dark'):
            check(browser, appearance, args.output)
            print(f'{appearance} quota refresh checks passed')
