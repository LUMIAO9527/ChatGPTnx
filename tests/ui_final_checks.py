"""5.7.6: final requested geometry, error recovery affordances and exclusive settings.

Uses production components with the isolated demo bridge, not Windows UIA.
Assertions measure actual elements; no screenshots are used as pass/fail proxies.
"""
import argparse,json,sys
from pathlib import Path
ROOT=Path(__file__).resolve().parents[1];sys.path.insert(0,str(ROOT/'tools'))
from browser_session import browser_session,demo_html
CASES=[]
def add(name,q,body):
    setup="const active=()=>document.querySelector('#sheet:not([hidden])')||document.querySelector('#home'),$=s=>active().querySelector(s)||document.querySelector(s),$$=s=>[...active().querySelectorAll(s)],sleep=ms=>new Promise(r=>setTimeout(r,ms)),rect=n=>(typeof n==='string'?$(n):n).getBoundingClientRect(),near=(a,b)=>Math.abs(a-b)<.6,same=(a,b)=>['x','y','width','height'].every(k=>near(a[k],b[k])),input=(id,value)=>{const n=$('#'+id);n.value=value;n.dispatchEvent(new Event('input',{bubbles:true}));return n;};"
    CASES.append((name,q,'async()=>{'+setup+body+'}'))

add('reference/detail-rows-and-gaps','open=detail',"const rows=$$('.detail-compact .detail-item').map(n=>n.querySelector('.control-header')||n);return rows.length===4&&rows.every(n=>rect(n).height===40)&&rows.slice(1).every((n,i)=>near(rect(n).top-rect(rows[i]).bottom,6));")
add('reference/settings-rows-and-gaps','open=settings',"const rows=$$('.settings-list > *');return rows.length===13&&rows.every(n=>rect(n).height===42&&near(parseFloat(getComputedStyle(n).borderRadius),42*.375))&&getComputedStyle($('.settings-list')).gap==='8px';")
add('shapes/avatars-round-not-clickable','',"return $$('.avatar').every(n=>getComputedStyle(n).borderRadius==='50%'&&n.getAttribute('aria-hidden')==='true'&&!n.dataset.action)&&getComputedStyle($('.avatar')).boxShadow==='none';")
add('shapes/segmented-pills-concentric','open=notifications&scenario=notify-low',"const groups=$$('.segmented').filter(n=>rect(n).height>0);return groups.length>0&&groups.every(n=>{const s=getComputedStyle(n),indicator=getComputedStyle(n,'::before');return near(parseFloat(s.borderRadius),parseFloat(indicator.borderRadius)+parseFloat(s.paddingLeft));});")
add('shapes/usage-range-pill','open=usage',"const n=$('.usage-filter');return $$('.usage-filter button').length===4&&near(parseFloat(getComputedStyle(n).borderRadius),parseFloat(getComputedStyle(n,'::before').borderRadius)+parseFloat(getComputedStyle(n).paddingLeft));")
add('roster/returned-windows-only','',"return $$('.account-list > .row').every(n=>{const a=NXDemo.state().accounts.find(a=>a.email===n.dataset.email),expected=NXComponents.displayWindows(a).map(w=>w.label),actual=[...n.querySelectorAll('.roster-quota em')].map(x=>x.textContent);return !n.querySelector(':scope > .icon')&&JSON.stringify(actual)===JSON.stringify(expected);});")
add('roster/labels-fixed-when-values-change','',"const rows=$$('.account-list > .row'),axes=rows.map(n=>[...n.querySelectorAll('.roster-quota em')].map(x=>rect(x).right));for(const r of rows)r.querySelectorAll('.roster-quota strong').forEach((n,i)=>n.textContent=i?'100%':'0.1%');return rows.every((n,i)=>[...n.querySelectorAll('.roster-quota em')].every((x,j)=>near(rect(x).right,axes[i][j])));")
add('roster/long-names-keep-both-quotas','scenario=long-names',"return $$('.account-list > .row').every(n=>{const q=rect(n.querySelector('.roster-quotas'));return q.width>0&&q.width<=150&&q.right<rect(n).right&&n.querySelector('.meta').scrollWidth<=n.querySelector('.meta').clientWidth+1;});")
add('dock/home-covers-third-row','scenario=resume-progress',"const d=rect('.status-notification'),r=rect('.account-list > .row:nth-child(3)');return near(d.height,r.height)&&near(d.top,r.top)&&d.left<=r.left+.5&&d.right>=r.right-.5;")
add('dock/home-scroll-does-not-move-slot','scenario=many',"NXDemo.simulate('start-resume');await NXPreview.refresh();const before=rect('.status-dock').toJSON();$('.account-list').scrollTop=100;await sleep(30);await NXPreview.refresh();return same(before,rect('.status-dock'));")
add('dock/detail-and-edit-and-settings-same-bottom','scenario=resume-progress',"for(const open of ['detail','edit','notifications']){await NXPreview.open(new URLSearchParams('open='+open));await sleep(20);if(!near(rect('#app').bottom-rect('.status-dock').bottom,12)||rect('.status-notification').height!==40)return false;}return true;")
add('dock/detail-opening-editor-does-not-raise','open=detail&scenario=resume-progress',"const b=rect('.status-dock').toJSON(),body=rect('.detail-body').toJSON();$('.account-editor summary').click();await sleep(20);$('[data-action=toggle-reset-credits]').click();await sleep(20);return same(b,rect('.status-dock'))&&same(body,rect('.detail-body'));")
add('dock/detail-archive-focus-stays-reachable','open=detail&email=backup@example.com&scenario=resume-progress',"const d=rect('.status-dock').toJSON(),body=rect('.detail-body').toJSON(),button=$('[data-action=remove]');button.focus();await sleep(40);const dr=rect('.status-dock');return document.activeElement===button&&getComputedStyle($('.status-dock')).visibility==='hidden'&&same(d,dr)&&same(body,rect('.detail-body'));")
add('dock/dismiss-allows-archive-click','open=detail&email=backup@example.com&scenario=resume-progress',"$('[data-action=dismiss-status]').click();const n=$('[data-action=remove]'),r=rect(n);return $('.status-dock').hidden&&n.contains(document.elementFromPoint(r.x+r.width/2,r.y+r.height/2));")
add('dock/settings-fixed-through-exclusive-expansion','open=settings&scenario=resume-progress',"const b=rect('.status-dock').toJSON();for(const k of ['notifications','relay','message','hotkeys','appearance']){$('[data-disclosure='+k+'] > summary').click();await sleep(25);if(!same(b,rect('.status-dock')))return false;}return true;")
add('dock/first-launch-only-one-progress-surface','scenario=first-launch-pending',"const b=$('[data-action=launch-chatgpt]');if(!b.disabled)b.click();await sleep(30);return $$('.status-notification').length===1&&$$('.status-bar').length===1&&!!$('[data-action=launch-chatgpt]:disabled')&&!$('[data-action=launch-chatgpt] .control-feedback');")
add('usage/identity-card-and-transparent-report','open=usage',"const body=$('.usage-report');return body.querySelectorAll(':scope > .card').length===1&&$('.usage-summary').parentElement===body&&$('.usage-filter').previousElementSibling===$('.usage-context')&&getComputedStyle($('.usage-summary')).backgroundColor==='rgba(0, 0, 0, 0)'&&rect('.trend').height===54;")
add('usage/period-change-keeps-geometry-in-each-scope','open=usage',"for(const email of ['all','work-01@example.com']){await NXPreview.open(new URLSearchParams('open=usage&email='+email));const parts=['#sheet .current-card','.usage-filter','.trend'],base=parts.map(s=>rect(s).toJSON());for(const days of ['7','all','180']){await NXPreview.open(new URLSearchParams('open=usage&email='+email+'&days='+days));if(!parts.every((s,i)=>same(base[i],rect(s))))return false;}}return true;")
add('usage/no-dash-after-today-if-missing','open=usage&scenario=usage-empty',"return !$('.usage-chart-heading').textContent.includes('—')&&!$('.usage-chart-heading').textContent.includes('今日')&&$('.usage-total').textContent.includes('—');")
add('usage/period-hides-accounts-with-no-records','open=usage&scenario=usage-empty',"return !$('.account-usage-row')&&$('.inline-empty')?.textContent.includes('暂无账号记录');")
add('usage/true-zero-stays-zero','open=usage&scenario=usage-zero',"return !$('.usage-total').textContent.includes('—')&&$('.usage-total').textContent.trim()==='0';")
add('usage/section-label-inset-aligned','open=usage',"return near(rect('.section-title h3').left,rect('.usage-hero').left);")
for case,scenario,params,action in [('timeout','detail-timeout-empty','','refresh-one'),('reauth','reauth','&email=remote@example.com','reauth'),('snapshot','detail-missing','','reauth'),('unsupported','detail-schema','',None)]:
    add('failure/'+case+'-readable-fixed-geometry','open=detail&scenario='+scenario+params,"const f=$('.quota-failure'),title=f.querySelector('strong'),copy=f.querySelector('small');return rect('.current-card').height===112&&rect(f).height===29&&parseFloat(getComputedStyle(title).fontSize)>=13&&parseFloat(getComputedStyle(copy).fontSize)>=11&&title.scrollWidth<=title.clientWidth+1&&copy.scrollWidth<=copy.clientWidth+1"+("&&rect(f.querySelector('button')).height===28&&f.querySelector('button').dataset.action==='"+action+"'" if action else "&&!f.querySelector('button')")+';')
add('failure/retry-keeps-card-and-actions','open=detail&scenario=detail-timeout-empty',"const a=rect('.current-card').toJSON(),b=rect('.detail-actions').toJSON();$('.quota-failure [data-action=refresh-one]').click();await sleep(40);return same(a,rect('.current-card'))&&same(b,rect('.detail-actions'));")
add('failure/temporary-query-keeps-known-quota','open=detail&scenario=detail-timeout',"return !!$('.quota-bars')&&!$('.quota-failure')&&$('.detail-compact').textContent.includes('未提供')&&$('.reset-summary').textContent.includes('2 次');")
add('failure/missing-snapshot-can-reauth','open=detail&scenario=detail-missing',"$('.quota-failure [data-action=reauth]').click();return NXPreview.info().page==='reauth'&&!!$('[data-action=start-reauth]');")
add('accordion/only-one-across-all-sections','open=settings',"for(const k of ['appearance','notifications','relay','message','hotkeys','archives','appearance']){$('[data-disclosure='+k+'] > summary').click();await sleep(30);const open=$$('.settings-body details[open]');if(open.length!==1||open[0].dataset.disclosure!==k)return false;}return true;")
add('accordion/poll-and-history-preserve-single-open','open=settings',"$('[data-disclosure=notifications] > summary').click();$('[data-disclosure=relay] > summary').click();await NXPreview.refresh();if($$('.settings-body details[open]').map(n=>n.dataset.disclosure).join()!=='relay')return false;$('[data-disclosure=resume-history] > summary').click();await NXPreview.refresh();return $$('.settings-body details[open]').map(n=>n.dataset.disclosure).join()==='resume-history';")
add('accordion/message-draft-survives-switch','open=resume-message',"input('resume-message','还没有保存的消息');$('[data-disclosure=notifications] > summary').click();await NXPreview.refresh();$('[data-disclosure=message] > summary').click();return $('#resume-message').value==='还没有保存的消息'&&$$('.settings-body details[open]').length===1&&NXDemo.state().settings.resume_message==='继续';")
add('accordion/collapse-hotkey-cancels-recording','open=hotkeys',"let writes=0;const call=NXDemo.call;NXDemo.call=(m,...args)=>{if(m==='set_account_hotkey')writes++;return call(m,...args);};$('.keycap').click();$('[data-disclosure=appearance] > summary').click();document.dispatchEvent(new KeyboardEvent('keydown',{key:'2',ctrlKey:true,altKey:true,bubbles:true}));await sleep(40);return writes===0&&$('[data-disclosure=appearance]').open;")
add('accordion/queued-native-toggle-no-reopen','open=settings',"const keys=['notifications','relay','message','appearance'];for(let i=0;i<24;i++)$('[data-disclosure='+keys[i%4]+'] > summary').click();await NXPreview.refresh();await sleep(50);return $$('.settings-body details[open]').map(n=>n.dataset.disclosure).join()==='appearance';")
add('accordion/long-collection-width-no-jump','open=relay-accounts&scenario=many',"const w=$('.sheet-body').clientWidth;$('[data-collection=relay] [data-value=next]').click();if($('[data-collection=relay] [data-motion-pages]').dataset.page!=='2')return false;$('[data-disclosure=hotkeys] > summary').click();return $$('.settings-body details[open]').length===1&&$('.sheet-body').clientWidth===w&&$('.sheet-body').scrollWidth===w;")
add('accordion/hover-shell-not-rounded-inner-bottom','open=notifications',"const d=$('[data-disclosure=notifications]'),s=d.querySelector('summary');return getComputedStyle(s).borderBottomLeftRadius==='0px'&&getComputedStyle(s).borderBottomRightRadius==='0px'&&near(parseFloat(getComputedStyle(d).borderBottomLeftRadius),rect(s).height*.375);")
add('safety/one-panel-no-manual-resume-route','open=settings',"return NXPreview.info().width===NX_CONFIG.sizes.home[0]&&NXPreview.info().height===NX_CONFIG.sizes.home[1]&&!$('[data-key=panel_mode],[data-action=resume-manual],[data-action=copy-resume-message]')&&!NX_RESUME_POLICY.retryable.includes('action_outcome_unknown');")

def main(browser,output):
    result=[]
    with browser_session(browser) as engine:
        for palette in ('light','dark'):
            for name,query,script in CASES:
                ctx=engine.new_context(viewport={'width':520,'height':700},color_scheme=palette,reduced_motion='reduce')
                p=ctx.new_page();errors=[];p.on('pageerror',lambda e:errors.append(str(e)))
                try:
                    p.set_content(demo_html(query+'&appearance='+palette));p.wait_for_function('window.NX_CASE_READY',timeout=6000)
                    ok=p.evaluate('() => Promise.race([('+script+')(),new Promise((_,reject)=>setTimeout(()=>reject(new Error("Assertion timed out")),5000))])') is True
                except Exception as e:ok=False;errors.append(str(e))
                result.append({'name':name,'appearance':palette,'passed':ok and not errors,'errors':errors});ctx.close()
    output.parent.mkdir(parents=True,exist_ok=True);output.write_text(json.dumps(result,ensure_ascii=False,indent=2))
    print('Final UI:',sum(r['passed'] for r in result),'/',len(result))
    for r in result:
        if not r['passed']:print(r)
    return int(any(not r['passed'] for r in result))
if __name__=='__main__':
    p=argparse.ArgumentParser();p.add_argument('--browser',required=True,type=Path);p.add_argument('--output',type=Path,default=ROOT/'docs/validation/ui-final-tests.json');a=p.parse_args();raise SystemExit(main(a.browser,a.output))
