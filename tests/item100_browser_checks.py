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
        window.emptyPool=false;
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
            d.settings.auto_relay=true;
            d.resume={id:'fixture',phase:'waiting_account',done:0,total:1};
            return d;
        };
        await NXPreview.refresh();
    }""", theme)
    dock = page.locator('#home > .status-dock')
    rows = page.locator('.account-list > .row')
    region = page.locator('.account-list')
    assert dock.is_hidden()
    assert rows.nth(2).evaluate("r=>r.getBoundingClientRect().bottom<=r.parentElement.getBoundingClientRect().bottom")
    suffix = f'{theme}-{dpr}.png'
    page.screenshot(path=output / ('A-' + suffix))
    page.evaluate('async()=>{emptyPool=true;await NXPreview.refresh()}')
    dock.wait_for()
    assert '暂无可用接力账号' in dock.inner_text()
    for position in ('top', 'bottom'):
        if position == 'bottom':
            region.evaluate('n=>n.scrollTop=n.scrollHeight')
            page.wait_for_function("()=>document.querySelector('.account-list').dataset.fadeBottom==='0'")
            assert rows.last.evaluate("""r=>{
                const b=r.getBoundingClientRect(),v=r.parentElement.getBoundingClientRect();
                return b.top>=v.top && b.bottom<=v.bottom &&
                    r.contains(document.elementFromPoint(b.x+b.width/2,b.y+b.height/2));
            }""")
        assert dock.evaluate("""d=>d.previousElementSibling.querySelector('.account-list').getBoundingClientRect().bottom
            <=d.getBoundingClientRect().top && d.getBoundingClientRect().bottom<=d.nextElementSibling.getBoundingClientRect().top""")
        page.screenshot(path=output / (f'B-{position}-' + suffix))
    page.evaluate('async()=>{emptyPool=false;await NXPreview.refresh()}')
    dock.wait_for(state='hidden')
    page.close()


if __name__ == '__main__':
    directory = Path(sys.argv[2]) if len(sys.argv)>2 else ROOT / '_wip/item100-shots'
    directory.mkdir(parents=True, exist_ok=True)
    with browser_session(sys.argv[1]) as engine:
        for mode in ('light', 'dark'):
            for scale in (1, 1.25, 1.5):
                check(engine, directory, mode, scale)
