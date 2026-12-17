"""Native home, synthetic offline accounts, real Chromium geometry and hit testing."""
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session
from build import panel


def check(browser, output, theme, dpr):
    page = browser.new_page(viewport=dict(width=312, height=458), device_scale_factor=dpr,
                            reduced_motion='reduce')
    page.set_content(panel(demo=True))
    page.wait_for_selector('#home .footer')
    page.evaluate("""async theme => {
        document.body.className='live';
        NXDemo.appearance(theme);
        const call=NXDemo.call;
        window.emptyPool=false;window.mode='waiting';
        NXDemo.call=async(method,...args)=>{
            const d=await call(method,...args);
            if(method!=='get_data')return d;
            const a=d.accounts;
            while(a.length<10){
                const alias='工作 '+String(a.length+1).padStart(2,'0');
                a.push({...structuredClone(a[3]),alias,email:'work'+a.length+'@example.com',identity_key:alias});
            }
            a[0].windows[0].used=100;
            a[1].windows[0].used=0;
            a[2].windows[0].used=45;
            a[4].paused=true;
            a[4].error_code='reauth_required';
            if(emptyPool)for(const account of a)account.windows.forEach(w=>w.used=100);
            d.relay_email=d.auto_relay_email=emptyPool?null:a[1].email;
            d.settings.auto_relay=mode!=='disabled';
            d.resume=mode==='disabled'?null:mode==='progress'?{id:window.resumeId||'progress',phase:'resuming',done:1,total:3}:{id:'fixture',phase:'waiting_account',done:0,total:1};
            return d;
        };
        await NXPreview.refresh();
    }""", theme)
    dock = page.locator('#home > .status-dock')
    rows = page.locator('.account-list > .row')
    region = page.locator('.account-list')
    list_size = region.evaluate('n=>[n.clientHeight,n.scrollHeight]')
    def capture(name, count, bottom=False):
        region.evaluate("""(n,bottom)=>n.scrollTop=bottom?n.scrollHeight:0""", bottom)
        page.wait_for_function("()=>document.querySelector('.account-list').dataset.fadeBottom==='0'" if bottom else
                               "()=>document.querySelector('.account-list').scrollTop===0")
        height, visible = region.evaluate("""n=>{
            const v=n.getBoundingClientRect();
            return [v.height,[...n.children].filter(r=>{
                const b=r.getBoundingClientRect();
                return b.y+b.height/2>=v.top && b.y+b.height/2<=v.bottom &&
                    r.contains(document.elementFromPoint(b.x+b.width/2,b.y+b.height/2));
            }).length];
        }""")
        print(theme, dpr, name, height, visible, flush=True)
        assert height >= 142 and visible == count
        assert region.evaluate('n=>[n.clientHeight,n.scrollHeight]') == list_size
        assert dock.is_hidden()==(count==3)
        if count==2:
            assert dock.evaluate("""d=>Math.abs(document.querySelector('#home [data-action-rail]').getBoundingClientRect().top
                -d.getBoundingClientRect().bottom-12)<=1""")
        page.screenshot(path=output / f'{name}-{theme}-{dpr}.png')

    assert '下一棒' in page.locator('.relay-label').inner_text()
    capture('normal', 3)
    page.evaluate('async()=>{emptyPool=true;await NXPreview.refresh()}')
    assert '等待可用接力账号' in page.locator('.relay-label').inner_text()
    capture('empty', 3)
    for mode, text in [('disabled','额度已耗尽 · 自动接力未开启'), ('progress','任务接续中 1/3')]:
        page.evaluate('async m=>{window.mode=m;await NXPreview.refresh()}', mode)
        dock.wait_for()
        assert text in dock.inner_text()
        capture(mode+'-top', 2)
        capture(mode+'-bottom', 2, True)
    dock.locator('.status-dismiss').click()
    rows.last.click()
    page.evaluate("async()=>{window.resumeId='next';await NXPreview.refresh()}")
    detail = page.locator('#sheet .status-dock')
    detail.wait_for()
    assert '任务接续中 1/3' in detail.inner_text()
    page.screenshot(path=output / f'detail-{theme}-{dpr}.png')
    page.close()


if __name__ == '__main__':
    directory = Path(sys.argv[2]) if len(sys.argv)>2 else ROOT / '_wip/item100-shots'
    directory.mkdir(parents=True, exist_ok=True)
    with browser_session(sys.argv[1]) as engine:
        for mode in ('light', 'dark'):
            for scale in (1, 1.25, 1.5):
                check(engine, directory, mode, scale)
