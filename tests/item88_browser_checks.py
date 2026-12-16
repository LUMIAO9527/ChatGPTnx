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
    page.wait_for_selector('.remote-route-note:has-text("正在连接中继")')
    page.wait_for_timeout(330)
    assert not page.locator('.remote-route-actions button').count()
    assert page.inner_text('#remote-trust') == '中继设置'
    capture('remote-connecting')
    page.evaluate("window.phase='ready'")
    page.wait_for_selector('.remote-qr-image')
    assert page.evaluate("""()=>{
        const desktop=document.querySelector('.remote-desktop');
        const copy=desktop.querySelector('.remote-copy');
        const hint=copy.querySelector('small');
        const mark=desktop.querySelector('.remote-mark');
        const icon=mark.querySelector('.icon');
        const range=document.createRange();range.selectNodeContents(hint);
        const lines=[...range.getClientRects()].filter(rect=>rect.width).length;
        const d=desktop.getBoundingClientRect(),m=mark.getBoundingClientRect(),c=copy.getBoundingClientRect();
        return hint.textContent==='允许后可在手机端切号与远程控屏。' && lines===1
          && Math.abs(m.width-40)<.5 && Math.abs(m.height-40)<.5
          && Math.abs(icon.getBoundingClientRect().width-20)<.5
          && getComputedStyle(desktop).alignItems==='center'
          && Math.abs((m.top+m.height/2)-(c.top+c.height/2))<1
          && Math.abs(d.height-54)<.5;
    }""")
    capture('remote-clean')
    page.evaluate("""()=>{
        window.card=document.querySelector('.remote-qr-card');
        window.img=card.querySelector('img');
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
        page.wait_for_selector(f'.remote-qr-badge:has-text("{label}")')
        if lane == 'relay':
            page.wait_for_function('() => window.issuing.appeared > 0 && window.issuing.disappeared > 0', timeout=3000)
            assert page.evaluate("() => !document.querySelector('.remote-issuing')")
    page.wait_for_timeout(1150)
    assert page.evaluate("""()=>{cancelAnimationFrame(sampleId);
        return !blanks && card===document.querySelector('.remote-qr-card') && img===card.querySelector('img');
    }""")
    page.keyboard.press('Escape')
    page.wait_for_selector('#sheet',state='hidden')
    for account in (1, 0):
        page.evaluate("""i=>NXPreview.open(new URLSearchParams('open=usage&email=agent:antigravity:'+i))""",account)
        page.wait_for_selector('.personal-usage .usage-source-note')
        if account:
            assert '非当前活跃账号' in page.inner_text('.usage-source-note')
        assert page.evaluate("""()=>{
            const rect=s=>document.querySelector(s).getBoundingClientRect();
            const hero=rect('.usage-context'), note=rect('.usage-source-note');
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
