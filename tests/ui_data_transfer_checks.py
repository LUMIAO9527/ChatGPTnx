"""Production panel -> native Bridge -> encrypted synthetic backup -> clean installation."""
import argparse,asyncio,json,sys,tempfile,time
from contextlib import ExitStack
from pathlib import Path
from unittest.mock import Mock, patch
ROOT=Path(__file__).resolve().parents[1];sys.path[:0]=[str(ROOT/'src'),str(ROOT/'tools'),str(ROOT/'tests')]
from build import panel,ui_source_digest
from nx.backup import unseal
from nx.core import Service
from nx.desktop import Bridge
from nx.storage import Paths,account_identity_key
from nx.credentials import write_credential_bytes,read_credential_bytes
from nx.usage import SOURCE
from test_backup import auth
from test_core import FakeQuery,limits
from nx.quota import normalize_limits
from playwright.async_api import async_playwright

async def equal_footer(page, selector):
    return await page.locator(selector).evaluate_all('''buttons => {
        const properties = ['paddingInlineStart', 'paddingInlineEnd', 'paddingBlockStart',
            'paddingBlockEnd', 'borderRadius', 'borderTopWidth', 'borderTopStyle',
            'fontSize', 'lineHeight'];
        const metrics = button => {
            const {width, height} = button.getBoundingClientRect();
            const style = getComputedStyle(button);
            return [width, height, ...properties.map(key => style[key])];
        };
        if (buttons.length !== 2) return false;
        const [left, right] = buttons.map(button => button.getBoundingClientRect());
        const panel = document.querySelector('#app').getBoundingClientRect();
        const footer = getComputedStyle(buttons[0].parentElement);
        return footer.borderTopWidth === '0px'
            && left.height === 40 && left.top === right.top
            && left.left - panel.left === 20 && panel.right - right.right === 20
            && panel.bottom - left.bottom === 20 && right.left - left.right === 8
            && buttons.every(button => button.clientWidth > 0 && button.scrollWidth <= button.clientWidth)
            && JSON.stringify(metrics(buttons[0])) === JSON.stringify(metrics(buttons[1]))
            && buttons[0].classList.contains('secondary') && buttons[1].classList.contains('primary');
    }''')

async def add_footer_clear(page):
    return await page.locator('.sheet-foot').evaluate('''footer => {
        const importButton = footer.querySelector('[data-action="import-credential-open"]');
        const login = footer.querySelector('.login-browser-split');
        const first = importButton?.getBoundingClientRect(), second = login?.getBoundingClientRect();
        return first && second && first.top === second.top && first.right <= second.left
            && first.height === 40 && second.height === 40;
    }''')

async def main(browser,output,screenshots=None):
    checks=[];errors=[];services=[];calls=[]
    with tempfile.TemporaryDirectory() as temporary,ExitStack() as cleanup:
        cleanup.enter_context(patch('nx.desktop.chatgpt_running', return_value=False))
        task=Path(temporary);backup=task/'portable.nxbackup';email='portable@example.com'
        archived='archived@example.com'
        def setup(name,seed):
            paths=Paths(task/name,task/(name+'-desktop'))
            service=Service(paths,query=FakeQuery(),runner=Mock());services.append(service)
            def close():
                service.stop.set()
                for handler in list(service.log.handlers):handler.close();service.log.removeHandler(handler)
            cleanup.callback(close)
            if seed:
                service.accounts.write([email]);write_credential_bytes(paths.snapshot(email),auth(email))
                write_credential_bytes(paths.auth,auth(email))
                for address in (archived,'extra-archive@example.com'):
                    write_credential_bytes(paths.snapshots/'removed'/f'{address}.json',auth(address))
                key=account_identity_key(paths.snapshot(email),email)
                service.state.update(account_meta={email:{'alias':'可移植账号','subscription_date':'2026-12-31'}},cache={'updated':int(time.time()),'current':email,'accounts':[normalize_limits(limits(),email)]},
                    usage={email:{'ok':True,'source':SOURCE,'identity_key':key,'fetched_at':int(time.time())-100,'summary':{'lifetimeTokens':123},'dailyUsageBuckets':[{'startDate':'2026-11-01','tokens':123}]}})
            host=Mock();host.choose_backup_file.return_value={'ok':True,'path':str(backup)}
            return service,Bridge(service,host)
        first,first_bridge=setup('first',True)
        second,second_bridge=setup('second',False)
        async with async_playwright() as p:
            engine=await p.chromium.launch(executable_path=str(browser),headless=True)
            async def load(bridge, appearance='light'):
                page=await engine.new_page(viewport={'width':312,'height':458},
                                           reduced_motion='reduce',color_scheme=appearance)
                page.on('pageerror',lambda e:errors.append(str(e)))
                async def native(method,args):
                    calls.append(method)
                    if method == 'codex_capability':
                        return {'state': 'available', 'source': 'system'}
                    return await asyncio.to_thread(getattr(bridge,method),*args)
                await page.expose_function('nativeCall',native)
                html=panel(demo=False).replace('window.NX_CONFIG=','window.pywebview={api:new Proxy({},{get:(_,method)=>(...args)=>window.nativeCall(method,args)})};window.NX_CONFIG=',1)
                await page.set_content(html);await page.evaluate("window.dispatchEvent(new Event('pywebviewready'))")
                await page.wait_for_selector('#home .header' if bridge._service.accounts.all() else '#home .onboarding-import')
                return page
            page=await load(first_bridge)
            await page.locator('[data-action="settings"]').click()
            await page.locator('[data-action="transfer-open"]').click()
            await page.locator('[data-action="transfer-export"]').click()
            await page.locator('#backup-password').fill('synthetic-password-2026')
            await page.locator('#backup-confirm').fill('synthetic-password-2026')
            await page.locator('.sheet-head [data-action="back"]').click()
            await page.locator('[data-action="transfer-export"]').click()
            checks.append({'name':'leaving-export-clears-password-fields','ok':await page.locator('#backup-password').input_value()=='' and await page.locator('#backup-confirm').input_value()==''})
            await page.locator('#backup-password').fill('synthetic-password-2026')
            await page.locator('#backup-confirm').fill('synthetic-password-2026')
            await page.locator('[data-action="export-save"]').click()
            await page.wait_for_function("document.querySelector('.transfer-outcome h3')?.textContent==='备份已导出'")
            checks.append({'name':'production-export-writes-encrypted-file','ok':backup.exists() and b'synthetic-refresh' not in backup.read_bytes() and email.encode() not in backup.read_bytes()})
            await page.close()
            if screenshots:
                screenshots.mkdir(parents=True, exist_ok=True)
            picker_opened=asyncio.Event()
            loop=asyncio.get_running_loop()
            def cancel_picker():
                loop.call_soon_threadsafe(picker_opened.set)
                return {'ok':True,'cancelled':True}
            second_bridge._host.choose_credential_files.side_effect=cancel_picker
            for appearance in ('light', 'dark'):
                page=await load(second_bridge, appearance)
                entry=page.locator('.onboarding-foot [data-action="import-credential-open"]')
                checks.append({'name':f'onboarding-equal-footer-{appearance}',
                               'ok':await entry.is_visible() and await equal_footer(page,'.onboarding-foot > .control')})
                if screenshots:
                    await page.locator('#app').screenshot(path=screenshots/f'onboarding-{appearance}.png')
                picker_opened.clear()
                await entry.click()
                await asyncio.wait_for(picker_opened.wait(), timeout=5)
                await page.locator('#sheet').wait_for(state='hidden')
                checks.append({'name':f'onboarding-opens-credential-picker-{appearance}',
                               'ok':await entry.is_visible()})
                await page.locator('[data-action="transfer-import"]').click()
                checks.append({'name':f'first-import-equal-footer-{appearance}',
                               'ok':await equal_footer(page,'.transfer-footer > .control')})
                if screenshots:
                    await page.locator('#app').screenshot(path=screenshots/f'first-import-{appearance}.png')
                await page.close()
            second_bridge._host.choose_credential_files.side_effect=None
            page=await load(second_bridge)
            await page.locator('[data-action="transfer-import"]').click()
            checks.append({'name':'credential-entry-is-available-from-the-initial-import-page',
                           'ok':await page.locator('.sheet-foot [data-action="import-credential-open"]').is_visible()})
            await page.locator('[data-action="import-file"]').click()
            await page.locator('#backup-unlock').fill('incorrect-password')
            before=calls.count('backup_unlock')
            await page.locator('[data-action="import-unlock"]').evaluate('(b)=>{b.click();b.click();}')
            await page.wait_for_function("document.querySelector('#transfer-error')?.textContent==='密码错误或备份损坏'")
            checks.append({'name':'wrong-password-stays-on-unlock','ok':await page.locator('#backup-unlock').is_visible() and not second.accounts.all()})
            checks.append({'name':'repeated-unlock-uses-one-operation','ok':calls.count('backup_unlock')==before+1})
            await page.locator('.sheet-head [data-action="back"]').click()
            await page.wait_for_function("document.querySelector('#sheet').hidden||!document.querySelector('#backup-unlock')")
            for _ in range(30):
                if second.backups.encrypted is None:break
                await asyncio.sleep(.02)
            checks.append({'name':'leaving-import-releases-native-buffer','ok':second.backups.encrypted is None and second.backups.document is None})
            await page.locator('[data-action="transfer-import"]').click()
            await page.locator('[data-action="import-file"]').click()
            await page.locator('#backup-unlock').fill('synthetic-password-2026')
            await page.locator('[data-action="import-unlock"]').click()
            await page.locator('[data-action="import-start"]').wait_for()
            checks.append({'name':'unlocked-preview-has-no-credential','ok':'synthetic-refresh' not in await page.content() and '可移植账号' in await page.content()})
            await page.locator('[data-action="import-start"]').click()
            await page.wait_for_function("document.querySelector('.transfer-outcome h3')?.textContent==='导入完成'")
            checks.append({'name':'production-import-restores-account','ok':second.accounts.all()==[email] and read_credential_bytes(second.paths.snapshot(email))==auth(email)})
            checks.append({'name':'production-import-restores-usage','ok':second.state.get('usage')[email]['summary']['lifetimeTokens']==123})
            checks.append({'name':'desktop-auth-remains-independent','ok':not second.paths.auth.exists()})
            await page.locator('[data-action="import-finish"]').click()
            await page.locator('.quota-overview-row').wait_for()
            checks.append({'name':'imported-account-is-visible','ok':'可移植账号' in await page.locator('#sheet').text_content()})
            await page.close()
            page=await load(first_bridge)
            await page.locator('[data-action="settings"]').click()
            await page.locator('[data-action="transfer-open"]').click()
            await page.locator('[data-action="transfer-export"]').click()
            chooser=page.locator('[data-disclosure="transfer-accounts"]')
            await chooser.locator('summary').click()
            await chooser.locator(f'[data-action="export-account"][data-email="{email}"]').click()
            await chooser.locator('[data-action="export-scope"][data-value="archived"]').click()
            archive_choice=chooser.locator(f'[data-action="export-account"][data-email="{archived}"]')
            await archive_choice.click()
            checks.append({'name':'archive-can-be-found-and-selected-individually',
                           'ok':await archive_choice.get_attribute('aria-checked')=='true'
                           and '已归档' in await archive_choice.locator('..').inner_text()
                           and await chooser.locator('.disclosure-meta').inner_text()=='1 个'})
            options=page.locator('[data-disclosure="export-data"]')
            await options.locator('summary').click()
            bulk=options.get_by_role('checkbox',name='已归档账号')
            checks.append({'name':'archive-bulk-checkbox-reflects-partial-selection',
                           'ok':await bulk.get_attribute('aria-checked')=='mixed'})
            row=options.locator('.transfer-option').filter(has_text='用量与额度')
            resting_fill=await row.evaluate('row=>getComputedStyle(row).backgroundColor')
            await row.hover()
            await page.wait_for_function(
                "fill=>getComputedStyle(document.querySelector('[data-disclosure=export-data] .transfer-option:hover')).backgroundColor !== fill",
                arg=resting_fill)
            checks.append({'name':'attachment-hover-uses-the-shared-row-radius',
                           'ok':await row.evaluate('''row=>{
                             const style=getComputedStyle(row), radius=style.borderTopLeftRadius;
                             const header=row.closest('details').querySelector('summary');
                             return style.boxShadow==='none'&&parseFloat(radius)>0&&radius===getComputedStyle(header).borderTopLeftRadius;
                           }''')})
            save=page.locator('[data-action="export-save"]')
            await page.locator('#backup-password').fill('synthetic-password-2026')
            checks.append({'name':'archive-export-requires-matching-confirmation','ok':await save.is_disabled()})
            await page.locator('#backup-confirm').fill('synthetic-password-2026')
            await save.click()
            await page.wait_for_function("document.querySelector('.transfer-outcome h3')?.textContent==='备份已导出'")
            archived_rows=unseal(backup.read_bytes(),'synthetic-password-2026')['accounts']
            checks.append({'name':'archive-only-export-writes-the-selected-account',
                           'ok':[(entry['email'],entry['archived']) for entry in archived_rows]==[(archived,True)]})
            await page.close()
            new_email, other_email = 'imported@example.com', 'batch@example.com'
            single, batch, broken = (task / f'{name}.json' for name in ('single', 'batch', 'broken'))
            single.write_bytes(auth(new_email))
            batch.write_bytes(b'[' + b','.join(map(auth, (other_email, new_email, email))) + b']')
            broken.write_bytes(b'{bad json')
            files = {'ok': True, 'paths': list(map(str, [single, batch, broken]))}
            first_bridge._host.choose_credential_files.side_effect = [
                {'ok': True, 'cancelled': True}, files, files,
            ]
            desktop_auth_before = first.paths.auth.read_bytes()
            page = await load(first_bridge)
            await page.locator('#home [data-action="add"]').click()
            entry = page.locator('.sheet-foot [data-action="import-credential-open"]')
            checks.append({'name':'credential-entry-replaces-footer-back',
                           'ok':await entry.inner_text()=='导入已有凭据' and await page.locator('.sheet-foot [data-action="back"]').count()==0})
            checks.append({'name':'add-account-clear-footer','ok':await add_footer_clear(page)})
            if screenshots:
                await page.locator('#app').screenshot(path=screenshots/'add-account-light.png')
            await entry.click()
            await entry.wait_for()
            checks.append({'name':'credential-picker-cancel-returns-to-add',
                           'ok':await entry.is_visible()})
            await entry.click()
            review = page.get_by_role('heading',name='识别成功 2 个账号')
            await review.wait_for()
            checks.append({'name':'credential-review-equal-footer',
                           'ok':await equal_footer(page,'.transfer-footer > .control')})
            summary = await page.locator('#sheet').inner_text()
            checks.append({'name':'credential-review-shows-accounts-and-isolates-invalid-input',
                           'ok':all(name in summary for name in (new_email, other_email, 'broken.json', '跳过 3 项'))
                           and 'synthetic-refresh' not in summary})
            checks.append({'name':'credential-review-uses-separate-surface-cards-with-inner-dividers',
                           'ok':await page.locator('.credential-body').evaluate('''body=>{
                             const cards=[...body.querySelectorAll('.transfer-card')];
                             return cards.length===2&&cards.every(card=>{
                               const style=getComputedStyle(card);
                               const rows=[...card.querySelectorAll('.collection-row')];
                               return style.backgroundColor!=='rgba(0, 0, 0, 0)'&&parseFloat(style.borderRadius)>0
                                 &&rows.length>1&&getComputedStyle(rows[0],'::before').content==='none'
                                 &&rows.slice(1).every(row=>getComputedStyle(row,'::before').borderTopWidth==='1px');
                             });
                           }''')})
            await page.locator('.sheet-head [data-action="back"]').click()
            await entry.wait_for()
            for _ in range(30):
                if not first_bridge._credential_import.pending:break
                await asyncio.sleep(.02)
            checks.append({'name':'credential-review-back-releases-native-buffer',
                           'ok':not first_bridge._credential_import.pending and first.accounts.all()==[email]})
            await entry.click()
            await review.wait_for()
            await page.get_by_role('button',name='全部导入').click()
            await page.locator('.transfer-card').get_by_role('heading',name='凭据导入完成').wait_for()
            await page.get_by_role('button',name='查看账号').click()
            await page.locator(f'.quota-overview-row[data-email="{new_email}"]').wait_for()
            checks.append({'name':'credential-import-refreshes-visible-accounts',
                           'ok':first.accounts.all()==[email,new_email,other_email]
                           and first.paths.auth.read_bytes()==desktop_auth_before})
            await page.close()
            filler='filler@example.com';filler_password='FillerPass2026';seed='JBSWY3DPEHPK3PXP'
            filler_file=task/'filler.json';filler_file.write_bytes(auth(filler))
            first.vault.put(filler,secret=seed)
            first.vault.put(other_email,password='KeptPass')
            first_bridge._host.choose_credential_files.side_effect=[{'ok':True,'paths':[str(filler_file)]}]
            page=await load(first_bridge)
            await page.locator('#home [data-action="add"]').click()
            await page.locator('.sheet-foot [data-action="import-credential-open"]').click()
            await page.get_by_role('heading',name='识别成功 1 个账号').wait_for()
            await page.get_by_role('button',name='全部导入').click()
            await page.locator('.transfer-card').get_by_role('heading',name='凭据导入完成').wait_for()
            done=await page.locator('#sheet').inner_text()
            checks.append({'name':'credential-done-shows-one-gentle-pending-hint',
                           'ok':'新增 1 个账号' in done and '有 1 个账号待补全账密与 2FA。' in done})
            checks.append({'name':'credential-done-keeps-the-40px-equal-footer',
                           'ok':await equal_footer(page,'.transfer-footer > .control')
                           and await page.locator('.sheet-foot .control').nth(1).inner_text()=='导入账密 2FA'})
            if screenshots:
                await page.locator('#app').screenshot(path=screenshots/'credential-done-light.png')
            await page.locator('[data-action="credential-fill-open"]').click()
            fill_page=page.locator('#fill-text')
            await fill_page.wait_for()
            checks.append({'name':'credential-fill-input-starts-with-an-empty-draft',
                           'ok':await fill_page.input_value()=='' and await page.locator('[data-action="credential-fill-preview"]').is_disabled()})
            checks.append({'name':'credential-fill-input-is-one-card-sized-to-the-panel',
                           'ok':await page.locator('.credential-fill-draft').evaluate('''card=>{
                             const shown=node=>!node.hidden&&node.getBoundingClientRect().height>0;
                             const field=card.querySelector('#fill-text'),body=card.closest('.sheet-body');
                             const box=card.getBoundingClientRect(),inner=field.getBoundingClientRect();
                             const bodyBox=body.getBoundingClientRect();
                             return [...card.children].filter(shown).length===1&&shown(field)
                               &&inner.height>bodyBox.height*0.8&&Math.abs(inner.height-box.height)<1
                               &&[...body.children].filter(shown).length===1;
                           }''')})
            checks.append({'name':'credential-fill-input-uses-the-shared-type-scale',
                           'ok':await page.locator('#sheet').evaluate('''sheet=>{
                             const family=getComputedStyle(document.documentElement).fontFamily;
                             const body='11px',control='12px';
                             const size=node=>getComputedStyle(node).fontSize;
                             const field=sheet.querySelector('#fill-text');
                             const buttons=[...sheet.querySelectorAll('.sheet-foot > .control')];
                             return getComputedStyle(field).fontFamily===family
                               &&buttons.every(button=>getComputedStyle(button).fontFamily===family&&size(button)===control)
                               &&size(field)===body
                               &&[...sheet.querySelectorAll('*')].every(node=>getComputedStyle(node).fontFamily===family);
                           }''')})
            checks.append({'name':'credential-fill-input-keeps-two-equal-footer-actions',
                           'ok':await equal_footer(page,'.transfer-footer > .control')
                           and await page.locator('.sheet-foot .control').nth(0).inner_text()=='读取剪贴板'
                           and await page.locator('.sheet-foot .control').nth(1).inner_text()=='匹配账号'})
            await fill_page.fill(f'{filler}----{filler_password}----{seed}\n'
                                 f'{other_email}----OverwriteMe----{seed}\n'
                                 'stranger@example.com----Whatever')
            checks.append({'name':'credential-fill-input-enables-matching',
                           'ok':not await page.locator('[data-action="credential-fill-preview"]').is_disabled()})
            if screenshots:
                await page.locator('#app').screenshot(path=screenshots/'credential-fill-input-light.png')
            await page.locator('[data-action="credential-fill-preview"]').click()
            summary=page.get_by_role('heading',name='匹配成功 2 个账号 · 未匹配 1 行')
            await summary.wait_for()
            review_text=await page.locator('#sheet').inner_text()
            checks.append({'name':'credential-fill-review-protects-saved-material',
                           'ok':f'{other_email}' in review_text and '保留已有密码' in review_text
                           and 'stranger@example.com' in review_text})
            checks.append({'name':'credential-fill-review-equal-footer',
                           'ok':await equal_footer(page,'.transfer-footer > .control')})
            if screenshots:
                await page.locator('#app').screenshot(path=screenshots/'credential-fill-review-light.png')
            await page.get_by_role('button',name='确认补全 2 个账号').click()
            await page.wait_for_function("document.querySelector('.transfer-outcome h3')?.textContent==='补全完成'")
            saved_filler=first.vault.get(filler);saved_other=first.vault.get(other_email)
            checks.append({'name':'credential-fill-writes-only-the-missing-fields',
                           'ok':(saved_filler.password,saved_filler.secret)==(filler_password,seed)
                           and (saved_other.password,saved_other.secret)==('KeptPass',seed)})
            checks.append({'name':'credential-fill-never-touches-an-unmatched-line',
                           'ok':first.vault.get('stranger@example.com') is None})
            checks.append({'name':'credential-fill-refreshes-the-visible-roster',
                           'ok':'2FA 密钥' in await page.locator('#sheet').inner_text()})
            await page.locator('.sheet-foot [data-action="transfer-finish"]').click()
            await page.locator('.transfer-card').get_by_role('heading',name='凭据导入完成').wait_for()
            checks.append({'name':'credential-done-drops-the-hint-once-nothing-is-missing',
                           'ok':'待补全' not in await page.locator('#sheet').inner_text()
                           and await page.locator('.sheet-foot .control').count()==1})
            await engine.close()
        for service in services:
            service.stop.set()
            for handler in list(service.log.handlers):handler.close();service.log.removeHandler(handler)
    output.parent.mkdir(parents=True,exist_ok=True);output.write_text(json.dumps({'digest':ui_source_digest(),'checks':checks,'errors':errors},ensure_ascii=False,indent=2),encoding='utf-8')
    failed=[r for r in checks if not r['ok']]
    print(json.dumps({'checks':len(checks),'failed':failed,'errors':errors},ensure_ascii=False))
    return bool(failed or errors)
if __name__=='__main__':
    parser=argparse.ArgumentParser();parser.add_argument('--browser',required=True,type=Path);parser.add_argument('--output',required=True,type=Path)
    parser.add_argument('--screenshots',type=Path);args=parser.parse_args()
    raise SystemExit(asyncio.run(main(args.browser,args.output,args.screenshots)))
