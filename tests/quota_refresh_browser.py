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


def check_focus_reasons(browser):
    page = browser.new_page(viewport={'width': 480, 'height': 650}, reduced_motion='reduce')
    errors = []
    page.on('pageerror', lambda error: errors.append(error.stack))
    try:
        html = panel(demo=False).replace('<head>', '''<head><script>
          window.focusCalls=[];
          const account={email:'work@example.invalid',plan:'plus',windows:[],ok:true};
          window.pywebview={api:new Proxy({}, {get:(_,method)=>async(...args)=>{
            if(method==='get_data')return {accounts:[account],current:account.email,settings:{appearance:'light'}};
            if(method==='remote_connection')return {enabled:false,devices:[],pair:null};
            if(method==='set_panel_focus_guard')focusCalls.push(args);
            return {ok:true};
          }})};
        </script>''', 1)
        page.set_content(html)
        page.evaluate('nxShown()')
        page.locator('#home [data-action=remote]').click()
        page.wait_for_function('focusCalls.at(-1)?.[3]===true')
        page.keyboard.press('Escape')
        page.wait_for_function('focusCalls.at(-1)?.[3]===false')
        page.get_by_role('button', name='查看全部账号额度').click()
        page.locator('[data-action=provider-form]').click()
        page.wait_for_function('focusCalls.at(-1)?.[4]===true')
        page.locator('#provider-account').focus()
        page.locator('#provider-account').blur()
        assert page.evaluate('focusCalls.at(-1)?.[4]===true')
        page.locator('#provider-account').focus()
        page.locator('[data-action=provider-form]').click()
        page.wait_for_function('focusCalls.at(-1)?.[4]===false')
        page.keyboard.press('Escape')
        page.locator('#home [data-action=settings]').click()
        page.locator('#sheet [data-action=purchase-account]').click()
        page.locator('#purchase-qq').click()
        page.wait_for_function('focusCalls.at(-1)?.[4]===true')
        page.locator('.purchase-note').click()
        assert page.evaluate("document.activeElement === document.body")
        page.wait_for_function('focusCalls.at(-1)?.[4]===false')
        page.locator('#purchase-qq').focus()
        page.wait_for_function('focusCalls.at(-1)?.[4]===true')
        page.keyboard.press('Escape')
        page.wait_for_function('focusCalls.at(-1)?.[4]===false')
        page.keyboard.press('Escape')
        page.locator('#home [data-action=add]').click()
        page.wait_for_function('focusCalls.at(-1)?.[0]===true')
        page.evaluate('nxHidden()')
        page.wait_for_function('focusCalls.at(-1)?.every((value,index)=>index===2||value===false)')
        assert not errors, errors
    finally:
        page.close()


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
              ...account,ok:false,error_code:state.reauth?'reauth_required':state.denied?403:'network',
              quota_legacy:!!state.denied,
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
          Object.assign(quotaCase,{reauth:false,denied:true});
          await NXPreview.refresh();
        }''')
        expect(current.locator('.quota-failure-copy strong')).to_have_text('查询已暂停')
        expect(page.locator('.detail-overview .quota-failure-copy small')).to_contain_text('服务拒绝访问')
        expect(page.get_by_role('button', name='恢复查询', exact=True)).to_be_visible()
        expect(page.locator('.detail-overview .quota-bars')).to_have_count(0)
        page.evaluate('NXPreview.open(new URLSearchParams("open=quota-overview"))')
        expect(page.locator('.quota-overview-row').filter(has=page.locator('.current-chip')).locator('.quota-overview-windows')).to_have_text('查询已暂停')

        page.evaluate('''async()=>{
          Object.assign(quotaCase,{reauth:false,empty:true,failures:1});
          quotaCase.denied=false;
          await NXPreview.open(new URLSearchParams('open=detail'));
        }''')
        expect(page.locator('.detail-overview .quota-failure-copy strong')).to_have_text('等待更新')
        assert not errors, errors
    finally:
        page.close()


def check_full_refresh_and_switch(browser, theme, output):
    page = browser.new_page(viewport={'width': 500, 'height': 760},
                            color_scheme=theme, reduced_motion='reduce')
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    try:
        html = panel(demo=True).replace('<head>', '''<head><script>
          window.chrome ??= {};
          window.chrome.webview = new EventTarget();
        </script>''', 1)
        page.set_content(html)
        page.evaluate('NXPreviewReady')
        page.evaluate('''async theme=>{
          const call=NXDemo.call;
          const clock=Math.floor(Date.now()/1000);
          window.fixture={completed:0,refreshes:0,operation:null,ready:false,switches:0,seen:[]};
          window.stages=['正在核验目标账号凭据…','正在停止客户端…','正在保存当前账号凭据…',
            '正在更换账号凭据…','正在核验新账号凭据…','正在重启客户端…','账号已切换'];
          window.sendStage=(text,{start=false,active=true,tone='progress'}={})=>
            chrome.webview.dispatchEvent(new MessageEvent('message',{
              data:{event:'switch_notice',text,start,active,tone}
            }));
          new MutationObserver(()=>{
            const node=document.querySelector('.status-notification .status-text');
            if(node&&fixture.seen.at(-1)!==node.textContent)
              fixture.seen.push(node.textContent);
          }).observe(document.querySelector('#app'),{subtree:true,childList:true,characterData:true});
          NXDemo.call=async(method,...args)=>{
            if(method==='refresh'){
              fixture.refreshes++;
              fixture.operation='refresh-1';
              return {ok:true,operation_id:'refresh-1'};
            }
            if(method==='switch'){
              fixture.switches++;
              sendStage('正在准备切换账号…',{start:true});
              await new Promise(resolve=>fixture.completeSwitch=resolve);
              return {ok:true};
            }
            const value=await call(method,...args);
            if(method!=='get_data')return value;
            const {completed,operation,ready}=fixture;
            return {...value,
              operation:operation?{id:operation,kind:'refresh',phase:`正在刷新额度 ${completed}/5`,completed,total:5}:null,
              last_result:ready?{id:'refresh-1',kind:'refresh',ok:true,completed:5,failed:0}:null,
              accounts:value.accounts.map((a,i)=>ready||i<2?{...a,ok:true,error_code:null}:
                {...a,ok:false,plan:'unknown',windows:[],fetched_at:null,
                 error_code:i===2?'network':null,quota_pending:!!operation})
            };
          };
          await NXPreview.appearance(theme);
          await NXPreview.refresh();
        }''', theme)
        roster = page.locator('.account-list')
        assert roster.get_by_text('—', exact=True).count() >= 2
        expect(roster.get_by_text('额度暂不可用')).to_have_count(0)
        page.get_by_role('button', name='查看全部账号额度').click()
        rows = page.locator('.quota-overview-row')
        expect(rows).to_have_count(5)
        expect(rows.get_by_text('—', exact=True)).to_have_count(3)
        expect(rows.get_by_text('额度暂不可用')).to_have_count(0)
        page.locator('.sheet [data-action="back"]').click()
        page.get_by_role('button', name='刷新全部额度').click()
        expect(page.locator('.refresh-status')).to_contain_text('0/5')
        page.evaluate('async()=>{fixture.completed=3;await NXPreview.refresh()}')
        expect(page.locator('.refresh-status')).to_contain_text('3/5')
        assert page.evaluate('fixture.refreshes') == 1
        expect(roster.get_by_text('刷新中…', exact=True)).to_have_count(3)
        page.evaluate('''async()=>{
          Object.assign(fixture,{completed:5,operation:null,ready:true});
          await NXPreview.refresh();
          await NXPreview.open(new URLSearchParams('open=quota-overview'));
        }''')
        expect(rows).to_have_count(5)
        expect(rows.locator('.quota-overview-window strong')).to_have_count(9)
        expect(rows.get_by_text('刷新中…', exact=True)).to_have_count(0)
        expect(page.locator('.refresh-status')).not_to_contain_text('刷新中')

        page.evaluate('''()=>{
          fixture.seen=[];
          sendStage('正在准备自动接力…',{start:true});
          sendStage(stages[0]);
          sendStage(stages[1]);
          sendStage(stages[2]);
        }''')
        dock = page.get_by_role('region', name='状态提示', exact=True)
        expect(page.locator('.status-dock')).to_have_count(1)
        status = dock.locator('.status-notification .status-text')
        expect(status).to_have_text('正在保存当前账号凭据…')
        roster_scroll = page.locator('.quota-overview-list')
        list_bottom, dock_top, last_account_bottom, providers_top = roster_scroll.evaluate('''list=>{
          const dock=list.closest('.sheet').querySelector('.status-dock').getBoundingClientRect();
          const bottom=list.getBoundingClientRect().bottom;
          const last=list.querySelector('.quota-overview-row:last-of-type').getBoundingClientRect();
          const providers=list.querySelector('.provider-section').getBoundingClientRect();
          return [bottom,dock.top,last.bottom,providers.top];
        }''')
        assert last_account_bottom <= list_bottom < dock_top, (last_account_bottom, list_bottom, dock_top)
        assert providers_top >= list_bottom, (providers_top, list_bottom)
        page.locator('#app').screenshot(path=output / f'accounts-switch-{theme}.png')
        bind_provider = roster_scroll.get_by_role('button', name='绑定账号', exact=True)
        bind_provider.scroll_into_view_if_needed()
        assert bind_provider.evaluate('''button=>button.getBoundingClientRect().bottom<=
          button.closest('.sheet').querySelector('.status-dock').getBoundingClientRect().top''')
        page.evaluate('''()=>{
          for(const text of stages.slice(3,-1))sendStage(text);
          sendStage(stages.at(-1),{active:false,tone:'success'});
          sendStage('账号已切换，正在接续任务…',{active:false});
          sendStage('任务已接续',{active:false,tone:'success'});
        }''')
        page.wait_for_function("fixture.seen.includes('任务已接续')", timeout=12000)
        assert page.evaluate('fixture.seen') == page.evaluate(
            "['正在准备自动接力…',...stages,'账号已切换，正在接续任务…','任务已接续']")

        page.evaluate("NXPreview.open(new URLSearchParams('open=confirm'))")
        page.get_by_role('button', name='确认切换').click()
        expect(status).to_have_text('正在准备切换账号…')
        expect(page.locator('#sheet > .status-dock')).to_have_count(1)
        expect(page.get_by_role('button', name='确认切换')).to_be_disabled()
        page.evaluate('''()=>{
          fixture.seen=['正在准备切换账号…'];
          for(const text of stages.slice(0,-1))sendStage(text);
        }''')
        expect(status).to_have_text('正在重启客户端…', timeout=5000)
        page.locator('#app').screenshot(path=output / f'manual-switch-{theme}.png')
        page.evaluate("""()=>{
          sendStage(stages.at(-1),{active:false,tone:'success'});fixture.completeSwitch();
        }""")
        expect(status).to_have_text('账号已切换')
        assert page.evaluate('fixture.seen') == page.evaluate("['正在准备切换账号…',...stages]")
        assert page.evaluate('fixture.switches') == 1
        assert not errors, errors
    finally:
        page.close()


def check_switch_recovery(browser, theme, output):
    page = browser.new_page(viewport={'width': 312, 'height': 640},
                            color_scheme=theme, reduced_motion='reduce')
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    bridge = '''
    <script>
      const target='synthetic_long_name+with_extra_characters@example.invalid';
      const origin='origin@example.invalid';
      const now=Math.floor(Date.now()/1000);
      const records=[origin,target].map(email=>({email,plan:'plus',ok:true,fetched_at:now,
        windows:[{label:'5h',duration_mins:300,used:0,resets_at:now+3600},
                 {label:'周',duration_mins:10080,used:53,resets_at:now+50000}]}));
      window.fixture={current:origin,recovery:false,outcome:'rollback',calls:0};
      window.chrome.webview=new EventTarget();
      window.pywebview={api:new Proxy({}, {get:(_,method)=>async(...args)=>{
        if(method==='get_data')return {accounts:records,current:fixture.current,switching:false,
          switch_recovery_needed:fixture.recovery,settings:{appearance:THEME}};
        if(method==='switch'){
          fixture.calls++;
          chrome.webview.dispatchEvent(new MessageEvent('message',{data:{event:'switch_notice',
            text:'正在重启客户端…',tone:'progress',active:true,start:true}}));
          if(fixture.outcome==='success'){
            fixture.current=args[0];
            return {ok:true,committed:true,operation_id:'switch-1'};
          }
          fixture.recovery=fixture.outcome==='recover';
          return {ok:false,error:fixture.recovery?'切换未完成，请先恢复账号':'账号切换失败'};
        }
        if(method==='recover_switch')fixture.recovery=false;
        return {ok:true};
      }})};
    </script>
    '''
    try:
        html = panel(demo=False).replace('<head>', '<head>' + bridge.replace('THEME', repr(theme)), 1)
        page.set_content(html)
        page.evaluate('nxShown()')
        page.locator('#home .account-list [data-action="detail"]').first.click()
        page.locator('#sheet [data-action="switch"]').click()
        root = page.locator('#app')
        badge = page.locator('.confirm-account .identity-title .badge')
        expect(badge).to_have_text('Plus')
        assert badge.evaluate('''badge=>{
          const label=badge.previousElementSibling, style=getComputedStyle(label);
          return label.getBoundingClientRect().right<=badge.getBoundingClientRect().left&&
            label.scrollWidth>label.clientWidth&&style.textOverflow==='ellipsis'&&
            getComputedStyle(badge).flexShrink==='0'&&document.documentElement.clientWidth===312;
        }''')
        root.screenshot(path=output / f'confirm-312-{theme}.png')

        confirm = page.locator('#sheet [data-action="execute-switch"]')
        confirm.click()
        expect(confirm).to_be_enabled()
        expect(page.locator('.status-text').filter(has_text='正在重启客户端')).to_have_count(0)
        page.evaluate("fixture.outcome='recover'")
        confirm.click()
        recovery = page.locator('#sheet [data-action="recover-switch"]')
        expect(recovery).to_be_enabled()
        recovery.click()
        expect(page.locator('#sheet')).to_be_hidden()
        expect(page.locator('#home [data-action="recover-switch"]')).to_have_count(0)

        page.locator('#home .account-list [data-action="detail"]').first.click()
        page.locator('#sheet [data-action="switch"]').click()
        page.evaluate("fixture.outcome='success'")
        confirm.click()
        expect(page.locator('#sheet')).to_be_hidden()
        expect(page.locator('#home .current-card')).to_contain_text('synthetic_long_name')
        expect(page.locator('.status-text').filter(has_text='正在重启客户端')).to_have_count(0)
        root.screenshot(path=output / f'switch-complete-312-{theme}.png')
        assert page.evaluate('fixture.calls') == 3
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
        check_focus_reasons(browser)
        print('panel focus reasons passed')
        for appearance in ('light', 'dark'):
            check_switch_recovery(browser, appearance, args.output)
            print(f'{appearance} narrow switch and recovery checks passed')
            check(browser, appearance, args.output)
            print(f'{appearance} quota refresh checks passed')
            check_full_refresh_and_switch(browser, appearance, args.output)
            print(f'{appearance} full refresh and switch stage checks passed')
