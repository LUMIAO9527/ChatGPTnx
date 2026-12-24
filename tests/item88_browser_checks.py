"""Native-size offline checks for the home, route transitions and usage cards."""
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'tools'))
from browser_session import browser_session
from build import panel


def check(browser, output, theme):
    page = browser.new_page(viewport=dict(width=312, height=458), reduced_motion='reduce')
    page.set_default_timeout(4000)
    page.set_content(panel(demo=True))
    page.wait_for_selector('#home .current-card')
    page.evaluate("""async theme=>{
        document.body.className='live';
        NXDemo.appearance(theme);
        const call=NXDemo.call;
        window.phase='connecting';
        NXDemo.call=async (method,action,payload,...rest)=>{
            if(method==='remote_connection'&&action==='pair')await new Promise(r=>setTimeout(r,120));
            const result=await call(method,action,payload,...rest);
            const usage=method==='read_agent_usage'?result:result?.agent_usage;
            for(const row of usage?.rows||[])if(row.id==='antigravity:1')row.quota=null;
            if(method==='remote_connection'){
                result.preferred_mode='relay';
                result.relay_url='https://relay.example.com';
                result.registration='demo';
                result.routes.relay=phase==='connecting'?'relay_idle':'ready';
                if(phase==='connecting'){result.pair=null;result.issuing=action!=='enter'}
                else if(action==='pair'&&payload.mode==='relay'){
                    result.pair=null;result.issuing=true;result.routes.relay='relay_connecting';
                }
                else if(result.pair?.mode==='relay')result.pair.url=result.relay_url;
                if(result.pair?.mode==='wifi')result.pair.qr=NX_DEMO_IMAGES['remote:pair'];
                result.devices[0].lastActive=String(Date.now());
            }
            return result;
        };
        await NXPreview.refresh();
    }""", theme)
    page.wait_for_selector(f'html[data-appearance="{theme}"] .account-list')
    assert not page.locator('[data-action=home-mode],.mq-list').count()

    def capture(name):
        if theme == 'light':
            page.screenshot(path=output / (name+'-light.png'))

    capture('home-clean')
    page.click('[data-action=remote]')
    page.wait_for_selector('.remote-issuing:has-text("正在连接中继")')
    page.wait_for_timeout(330)
    assert page.locator('.remote-address').is_disabled()
    assert not page.locator('.remote-gear-btn').count()
    capture('remote-connecting')
    page.evaluate("window.phase='ready'")
    page.wait_for_selector('.remote-qr-image')
    assert page.evaluate("""()=>{
        const body=document.querySelector('.remote-body');
        return body.scrollWidth<=body.clientWidth
          && document.querySelector('.remote-bar').getBoundingClientRect().bottom<=body.getBoundingClientRect().bottom && !document.querySelector('.remote-qr-badge')
          && ['.remote-routes','.remote-stage','.remote-address','.remote-devices']
            .every(s=>document.querySelector(s).offsetWidth===284)
          && !!document.querySelector('.remote-power[data-enabled="true"] .icon-halo');
    }""")
    assert page.locator('.remote-qr-card').bounding_box()['width'] == 176
    capture('remote-clean')
    page.evaluate("""()=>{
        window.card=document.querySelector('.remote-qr-card');
        window.img=card.querySelector('img');
        window.layer=card.querySelector('.remote-qr-overlay');
        window.blanks=0;
        function sample(){
            if(!card.isConnected||!img.isConnected||getComputedStyle(img).visibility!=='visible'
                ||(!document.querySelector('.remote-issuing')&&getComputedStyle(img).opacity!=='1'))blanks++;
            window.sampleId=requestAnimationFrame(sample);
        }
        sample();
    }""")
    for lane, label in [('wifi','Wi-Fi'), ('tailscale','Tailscale'), ('relay','云中继')]:
        if lane == 'relay':
            page.evaluate("""()=>{
                window.issuing={appeared:0,disappeared:0,active:!!document.querySelector('.remote-issuing')};
                const sync=()=>{
                    const present=!!document.querySelector('.remote-issuing');
                    if(present===window.issuing.active)return;
                    window.issuing.active=present;
                    if(present)window.issuing.appeared++;
                    else window.issuing.disappeared++;
                };
                window.issuingObserver=new MutationObserver(sync);
                window.issuingObserver.observe(document.getElementById('app'),{
                    subtree:true,childList:true,attributes:true,attributeFilter:['inert','aria-hidden','class']
                });
            }""")
        page.click(f'[data-action=remote-mode][data-value={lane}]')
        page.wait_for_selector(f'.remote-routes .active:has-text("{label}")')
        if lane == 'relay':
            page.wait_for_function('() => window.issuing.appeared > 0 && window.issuing.disappeared > 0', timeout=3000)
            assert page.evaluate("() => !document.querySelector('.remote-issuing')")
    page.wait_for_timeout(1150)
    assert page.evaluate("""()=>{cancelAnimationFrame(sampleId);
        return !blanks && layer===card.querySelector('.remote-qr-overlay[data-active=false]') && card===document.querySelector('.remote-qr-card') && img===card.querySelector('img');
    }""")
    page.keyboard.press('Escape')
    page.wait_for_selector('#sheet',state='hidden')
    for account in (1, 0):
        page.evaluate("""i=>NXPreview.open(new URLSearchParams('open=usage&email=agent:antigravity:'+i))""",account)
        page.wait_for_selector('.personal-usage .usage-context .identity-copy small')
        if account:
            assert page.inner_text('.usage-context .identity-copy small') == '本机订阅账号'
            assert not page.locator('.agent-quota').count()
        else:
            assert page.inner_text('.usage-context .identity-copy small').endswith(' 更新')
        assert page.evaluate("""()=>{
            const rect=s=>document.querySelector(s).getBoundingClientRect();
            const hero=rect('.usage-context'), note=rect('.usage-context .identity-copy small');
            return note.top>=hero.top && note.bottom<=hero.bottom && hero.bottom<=rect('.usage-filter').top-8;
        }""")
        if account:
            capture('usage-detail-antigravity')
        page.keyboard.press('Escape')
        page.wait_for_selector('#sheet',state='hidden')
    page.close()


if __name__ == '__main__':
    output = Path(sys.argv[2])
    output.mkdir(parents=True, exist_ok=True)
    with browser_session(sys.argv[1]) as browser:
        for theme in ('light', 'dark'):
            check(browser, output, theme)
            print(theme, 'passed')
