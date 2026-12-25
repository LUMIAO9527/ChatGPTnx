"""Browser regression cases for the maintained product and standalone explorer."""
from __future__ import annotations
import argparse,json,sys
from pathlib import Path
ROOT=Path(__file__).resolve().parents[1];sys.path.insert(0,str(ROOT/'tools'))
from browser_session import browser_session,demo_html
from build import DESKTOP_VERSION

CASES = [
('first-use/full-panel-not-empty-dashboard', 'scenario=first-run', r'''()=>document.querySelector('#home').classList.contains('is-onboarding')&&!document.querySelector('.roster')&&!document.querySelector('[data-action="add"]')&&document.querySelector('.onboarding-foot').getBoundingClientRect().bottom<=document.querySelector('#app').getBoundingClientRect().bottom'''),
('first-use/waiting-has-clear-primary-action', 'scenario=first-waiting', r'''()=>document.querySelector('.onboarding-main').textContent.includes('等待你完成登录')&&document.querySelector('.onboarding-foot .primary').textContent.includes('回到 ChatGPT')'''),
('first-use/adoption-never-overlaps-write', 'scenario=first-saving', r'''()=>document.querySelector('[data-action="adopt"]').disabled&&document.querySelector('.onboarding-main').textContent.includes('正在保存')'''),
('home/long-relay-name-preserves-card-height-and-quota', 'scenario=long-names', r'''()=>{const relay=document.querySelector('.relay'),label=relay.querySelector('strong'),quota=relay.querySelector('small');return relay.getBoundingClientRect().height===62&&label.scrollWidth>label.clientWidth&&quota.scrollWidth<=quota.clientWidth+1;}'''),
('choices/participation-single-row-name-plan-checkbox', 'open=relay-accounts&scenario=long-names', r'''()=>[...document.querySelectorAll('[data-collection=relay] .relay-account-row')].every(row=>{
 const name=row.querySelector('.relay-account-name'),plan=row.querySelector('.badge'),selection=row.querySelector('.account-select');
 return name&&plan&&selection&&selection.getAttribute('role')==='checkbox'&&!row.querySelector('.choice-quotas,.current-chip')&&name.getBoundingClientRect().right<=plan.getBoundingClientRect().left;})'''),
('choices/membership-does-not-get-clipped', 'open=relay-accounts&scenario=plan-types', r'''()=>{const next=document.querySelector('[data-collection=relay] [data-value=next]'),fits=()=>[...document.querySelectorAll('[data-collection=relay] .badge')].every(q=>q.scrollWidth<=q.clientWidth+1);if(!fits()||next.disabled)return false;next.click();return fits()&&document.querySelector('[data-collection=relay]').textContent.includes('Enterprise');}'''),
('choices/toggle-is-persisted-across-refresh', 'open=relay-accounts', r'''async()=>{const selection=document.querySelector('.relay-account-row .account-select'),email=selection.dataset.email;selection.click();await new Promise(r=>setTimeout(r,120));await NXPreview.refresh();return NXDemo.state().settings.auto_relay_excluded.includes(email)&&document.querySelector('.relay-account-row .account-select').getAttribute('aria-checked')==='false';}'''),
('choices/checkmark-stays-inside-control', 'open=relay-accounts', r'''()=>[...document.querySelectorAll('[data-collection=relay] .relay-account-row .account-select')].every(s=>{const mark=s.querySelector('svg').getBoundingClientRect(),control=s.getBoundingClientRect();return mark.left>=control.left&&mark.right<=control.right;})'''),
('credits/unknown-stays-visible', 'open=detail', r'''()=>document.querySelector('.reset-summary .right strong').textContent.endsWith(' · 未提供')'''),
('credits/zero-is-not-hidden', 'open=detail&scenario=credits-zero', r'''()=>document.querySelector('.reset-summary .right strong').textContent.endsWith(' · 0.00')'''),
('credits/unlimited-is-not-zero', 'open=detail&scenario=credits-unlimited', r'''()=>document.querySelector('.reset-summary .right strong').textContent.endsWith(' · 不限额')'''),
('credits/precision-kept', 'open=detail&scenario=credits-precise', r'''()=>document.querySelector('.detail-compact').textContent.includes('123456789012345.6789')'''),
('credits/malformed-does-not-spoil-detail', 'open=detail&scenario=credits-invalid', r'''()=>document.querySelector('.reset-summary .right strong').textContent.endsWith(' · 数据异常')&&document.querySelectorAll('#sheet .quota-bars .track').length===2'''),
('credits/current-detail-fits-normal-frame', 'open=detail&scenario=detail-dense', r'''()=>{const b=document.querySelector('.sheet-body');return b.scrollHeight<=b.clientHeight+1;}'''),
('usage/single-account-scrolls-to-back', 'open=usage&email=work-01%40example.com', r'''()=>{const b=document.querySelector('.sheet-body');b.scrollTop=b.scrollHeight;const r=b.querySelector('.usage-bottom-back').getBoundingClientRect();return r.bottom<=b.getBoundingClientRect().bottom+1&&r.top>=b.getBoundingClientRect().top&&b.scrollWidth<=b.clientWidth+1;}'''),
('demo/reset-invalidates-late-operations', '', r'''async()=>{await NXDemo.call('switch','work-02@example.com');NXDemo.scenario('first-run');await new Promise(r=>setTimeout(r,1650));return NXDemo.state().accounts.length===0&&NXDemo.state().current===null;}'''),
('demo/add-login-auto-save-roundtrip', 'open=add', r'''async()=>{
 document.querySelector('[data-action="start-add"]').click();await new Promise(r=>setTimeout(r,1100));NXDemo.simulate('login');await NXPreview.refresh();
 for(let attempt=0;attempt<10&&!document.querySelector('[data-action="finish-add-view"]');attempt++){await new Promise(r=>setTimeout(r,150));await NXPreview.refresh();}const done=document.querySelector('[data-action="finish-add-view"]');if(!done||document.querySelector('[data-action="start-add"]')||NXDemo.state().accounts.length!==6)return false;done.click();return NXPreview.info().page==='home';}'''),
('update/project-link-and-single-release-capsule', 'open=update&scenario=update-available', r'''()=>{
 const github=document.querySelector('.update-identity [data-action="open-github"]'),state=document.querySelector('.update-state'),style=getComputedStyle(state),link=getComputedStyle(github);
 return github?.textContent.trim()===`v${NX_CONFIG.version}`&&github.querySelectorAll('svg').length===2&&
  github.getAttribute('aria-label').includes('GitHub')&&link.backgroundColor==='rgba(0, 0, 0, 0)'&&link.borderColor==='rgba(0, 0, 0, 0)'&&
  style.backgroundColor==='rgba(0, 0, 0, 0)'&&style.boxShadow==='none'&&
  !state.querySelector('.update-message')&&state.querySelector('#update-notes-toggle').textContent.trim()===`新版本 ${NXDemo.state().update.version}`;
}'''),
('update/current-shows-only-one-status-line', 'open=update&scenario=update-current', r'''()=>{
 const state=document.querySelector('.update-state'),message=state.querySelector('.update-message');
 const line=message.getBoundingClientRect(),github=document.querySelector('.update-github');
 return state.innerText.trim()==='已是最新版本'&&getComputedStyle(message).color===getComputedStyle(github).color&&
  !document.querySelector('.update-preserve,.update-version-entry')&&
  Math.abs(line.top-github.getBoundingClientRect().bottom-16)<.5&&
  document.querySelector('#update-primary').dataset.action==='check-update';
}'''),
('update/checking-shows-only-one-status-line', 'open=update&scenario=update-checking', r'''()=>document.querySelector('#update-primary').disabled&&
  document.querySelector('.update-state').innerText.trim()==='正在检查更新…'&&!document.querySelector('.update-preserve,.update-version-entry')'''),
('update/anchored-spacing-and-shared-action-rail', 'open=update&scenario=update-available&appearance=dark&material=solid', r'''async()=>{
 const $=s=>document.querySelector(s),rect=s=>$(s).getBoundingClientRect(),near=(a,b)=>Math.abs(a-b)<.5;
 const mark=rect('.update-mark'),brand=rect('.update-brand'),github=rect('.update-github');
 const version=rect('#update-notes-toggle'),head=rect('.sheet-head'),preserve=rect('.update-preserve');
 const update=rect('#update-primary'),style=getComputedStyle($('#update-primary'));
 const snapshot=(css,keys)=>keys.map(key=>css[key]).join('/');
 const styleKeys=['borderTopLeftRadius','paddingInlineStart','paddingInlineEnd','fontSize','fontWeight'];
 const loginKeys=['borderTopLeftRadius','fontSize','fontWeight','backgroundColor','color'];
 const updateStyle=snapshot(style,styleKeys),loginStyle=snapshot(style,loginKeys);
 if(!near(mark.top-head.bottom,20)||!near(mark.height,54)||!near(brand.top-mark.bottom,10)||
    !near(github.top-brand.bottom,8)||!near(version.top-github.bottom,16)||
    !near(preserve.top,update.bottom)||!near(preserve.bottom,rect('#app').bottom)||
    !near(preserve.left+preserve.right,rect('#app').left+rect('#app').right)||
    getComputedStyle($('.update-preserve')).fontSize!=='10px')return false;
 await NXPreview.open(new URLSearchParams('open=add'));
 const add=rect('.login-footer'),addButton=rect('.login-browser-start'),addStyle=getComputedStyle($('.login-browser-start'));
 if(!near(update.left,add.left)||!near(update.right,add.right)||!near(update.top,addButton.top)||
    !near(update.bottom,addButton.bottom)||loginStyle!==snapshot(addStyle,loginKeys))return false;
 await NXPreview.open(new URLSearchParams('open=uninstall'));
 const other=$('[data-action="uninstall-start"]');
 return !!other&&updateStyle===snapshot(getComputedStyle(other),styleKeys);
}'''),
('update/version-entry-expands-without-moving-surrounding-content', 'open=update&scenario=update-notes', r'''async()=>{
 const positions=()=>['.update-identity','#update-notes-toggle','.update-primary','.update-state','.update-footer'].map(selector=>{const r=document.querySelector(selector).getBoundingClientRect();return [r.x,r.y,r.width,r.height];});
 const before=JSON.stringify(positions()),entry=document.querySelector('#update-notes-toggle');if(!entry||!entry.textContent.includes(NXDemo.state().update.version))return false;
 entry.click();await new Promise(r=>setTimeout(r,200));const notes=document.querySelector('#update-notes-body'),gap=notes.getBoundingClientRect().top-entry.getBoundingClientRect().bottom;
 const textHeight=notes.clientHeight-parseFloat(getComputedStyle(notes).paddingTop);
 notes.scrollTop=notes.scrollHeight;
 return document.querySelector('#update-notes-toggle').getAttribute('aria-expanded')==='true'&&!notes.hidden&&textHeight>=6*parseFloat(getComputedStyle(notes).lineHeight)&&notes.scrollHeight>notes.clientHeight&&notes.scrollTop+notes.clientHeight>=notes.scrollHeight-1&&JSON.stringify(positions())===before&&notes.closest('.update-release')===entry.closest('.update-release')&&gap>=0&&gap<=8&&getComputedStyle(notes).scrollbarWidth==='none';}'''),
('update/download-progress-and-cancel-stay-on-the-action-rail', 'open=update&scenario=update-available', r'''async()=>{
 const $=s=>document.querySelector(s),rect=s=>$(s).getBoundingClientRect(),near=(a,b)=>Math.abs(a-b)<.5;
 const footer=rect('.update-footer'),primary=$('#update-primary');
 primary.click();
 for(let attempt=0;attempt<20&&!$('.update-cancel');attempt++)await new Promise(r=>setTimeout(r,15));
 const cancel=$('.update-cancel'),progress=$('.update-progress'),busy=$('#update-primary');
 if(!cancel||progress?.getAttribute('aria-valuenow')!=='50'||!busy.disabled||!busy.textContent.includes('50%')||
    $('.update-message')||!near(rect('#update-notes-toggle').top-rect('.update-github').bottom,16)||
    !near(rect('.update-progress').top-rect('#update-notes-toggle').bottom,12)||
    !near(rect('.update-progress').width,216)||!near(rect('.update-progress').height,5)||
    !near(rect('.update-footer').top,footer.top)||!near(rect('.update-footer').bottom,footer.bottom)||
    !near(rect('.update-cancel').width,rect('#update-primary').width)||
    !near(rect('.update-preserve').top,rect('#update-primary').bottom)||
    !near(rect('.update-preserve').bottom,rect('#app').bottom)||
    !near(rect('.update-preserve').left+rect('.update-preserve').right,rect('#app').left+rect('#app').right))return false;
 cancel.click();
 await new Promise(r=>setTimeout(r,700));
 await NXPreview.refresh();
 return NXDemo.state().update.status==='error'&&$('#update-primary').dataset.action==='download-update'&&
   !!$('.update-message')?.textContent&&!$('.update-progress,.update-version-entry,.update-preserve');
}'''),
('demo/message-validation-matches-product', '', r'''async()=>{const before=NXDemo.state().settings.resume_message;const r=await NXDemo.call('set_preferences',{resume_message:'x\ny'});return r.ok===false&&NXDemo.state().settings.resume_message===before;}'''),
]

def main(browser,output,explorer=None):
 results=[]
 with browser_session(browser) as engine:
  for name,query,script in CASES:
   context=engine.new_context(viewport={'width':520,'height':680},reduced_motion='reduce');page=context.new_page();errors=[];page.on('pageerror',lambda e:errors.append(str(e)))
   try:
    page.set_content(demo_html(query));page.wait_for_function('window.NX_CASE_READY',timeout=5000)
    passed=page.evaluate("() => Promise.race([Promise.resolve().then(() => ("+script+")()),new Promise((_,reject)=>setTimeout(()=>reject(new Error('Behavior assertion timed out')),4000))])") is True
   except Exception as e:passed=False;errors.append(str(e))
   results.append({'name':name,'passed':passed and not errors,'errors':errors});context.close()
  # Exercise the delivered standalone file (injected because managed Chromium blocks file navigation).
  context=engine.new_context(viewport={'width':1440,'height':960});page=context.new_page();errors=[];requests=[]
  page.on('pageerror',lambda e:errors.append(str(e)));page.on('request',lambda req:requests.append(req.url))
  try:
   page.set_content((explorer or ROOT/f'ChatGPTnx-v{DESKTOP_VERSION}.html').read_text(encoding='utf-8'))
   page.locator('#status').filter(has_text="可操作").wait_for(timeout=5000)
   frame=page.frames[1]
   results.append({'name':'explorer/initial-home-operable','passed':frame.locator('.current-card').count()==1,'errors':list(errors)})
   page.locator('[data-case="first-run"]').click();frame=page.frames[1];frame.wait_for_selector('.onboarding-main')
   page.locator('[data-simulate="login"]').click();frame.wait_for_selector('[data-action="adopt"]');frame.locator('[data-action="adopt"]').click()
   frame.wait_for_selector('.current-card',timeout=5000)
   results.append({'name':'explorer/external-login-then-real-ui-save','passed':frame.evaluate('NXDemo.state().accounts.length')==1,'errors':list(errors)})
   page.locator('#search').fill('参与账号');page.locator('[data-case="relay-accounts"]').click()
   frame=page.frames[1];frame.wait_for_selector('.relay-account-row')
   page.locator('[data-theme="dark"]').click();frame.locator('html[data-appearance="dark"]').wait_for(timeout=5000)
   results.append({'name':'explorer/navigation-and-live-theme','passed':frame.locator('[data-collection=relay] .relay-account-row').count()==5,'errors':list(errors)})
   results.append({'name':'explorer/no-network-requests','passed':not requests,'errors':requests})
   repository='https://github.com/luirai/ChatGPTnx'
   context.route(repository,lambda route:route.fulfill(content_type='text/html',body='<title>ChatGPTnx</title>'))
   page.locator('#search').fill('版本更新');page.locator('[data-case="version-update-available"]').click()
   frame=page.frames[1];link=frame.get_by_role('button',name='打开 ChatGPTnx GitHub 项目',exact=False)
   opened=[]
   for activate in (link.click,lambda:page.keyboard.press('Enter')):
    frame.get_by_role('button',name='返回',exact=True).focus()
    page.keyboard.press('Tab')
    focused=link.evaluate('node=>node===document.activeElement')
    with context.expect_page(timeout=5000) as new_page:
     activate()
    popup=new_page.value
    popup.wait_for_url(repository,wait_until='domcontentloaded',timeout=5000)
    opened.append(focused and popup.url==repository and popup.evaluate('window.opener === null'))
    popup.close()
   results.append({'name':'explorer/github-repository-opens-with-click-and-keyboard','passed':all(opened) and not errors,'errors':list(errors)})
  except Exception as e:results.append({'name':'explorer/runtime','passed':False,'errors':errors+[str(e)]})
  context.close()
 output.parent.mkdir(parents=True,exist_ok=True);output.write_text(json.dumps(results,ensure_ascii=False,indent=2))
 print(f"Iteration UI: {sum(r['passed'] for r in results)}/{len(results)}")
 for r in results:
  if not r['passed']:print(r)
 return int(any(not r['passed'] for r in results))

if __name__=='__main__':
 p=argparse.ArgumentParser();p.add_argument('--browser',required=True,type=Path);p.add_argument('--output',type=Path,default=ROOT/'docs/validation/ui-iteration-tests.json');p.add_argument('--explorer',type=Path);a=p.parse_args();raise SystemExit(main(a.browser,a.output,a.explorer))
