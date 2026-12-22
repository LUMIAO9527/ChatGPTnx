"""Loopback-only compatibility matrix. Run legacy page rows with its matching source and NX_BUILD_ROOT."""
import json
import os
import sys
from pathlib import Path
from ui_remote_mobile_checks import fixture, browser_session


def check(browser, case, width=390, height=844):
    with fixture(True) as host:
        control=host.control
        mode=[case.split('-')[-1]]
        def simulate(ws):
            emit=ws.send
            def reply(raw):
                m=json.loads(raw)
                if m['type']=='acquired':
                    m.pop('inputAck',None)
                    if mode[0] not in ('old','unadvertised'):
                        m['inputAck']='lease-v1' if mode[0]!='unknown' else 'other'
                if m['type']=='ack' and mode[0] in ('old','missing'):
                    m.pop('leaseId',None)
                return emit(json.dumps(m))
            ws.send=reply
            control(ws)
        host.control=simulate
        p=browser.new_page(viewport=dict(width=width,height=height),is_mobile=True,has_touch=True,
                           color_scheme='dark' if width>height else 'light')
        p.set_default_timeout(4000)
        p.add_init_script('''window.WebSocket=class extends WebSocket {
            constructor(...a){super(...a);if(a[0].endsWith('/control'))window.ctl=this}
        }''')
        p.add_init_script("sessionStorage.setItem('nx-keyboard','fallback')")
        p.goto(host.url)
        p.tap('#choices [data-target=fixture]')
        p.wait_for_selector('#pick:visible')
        p.wait_for_timeout(420)
        start=0
        def wire():
            return [(m['type'],m.get('value')) for m in host.messages[start:] if m['type'] in ('tap','key','text')]
        def snap(label):
            p.screenshot(path=Path(os.environ['NX_SCREENSHOTS'])/f'{label}-{width}x{height}.png')
        def type_ab():
            p.tap('#keyboard')
            p.wait_for_timeout(300)
            for k in ('英','a','b'):
                p.locator('#keyRows').get_by_text(k,exact=True).tap()
        legacy=case.startswith('legacy-')
        if not legacy and mode[0] in ('old','unknown','unadvertised'):
            if p.is_enabled('#keyboard'):
                type_ab()
            p.evaluate("document.querySelectorAll('#keys button').forEach(b=>b.click())")
            p.wait_for_timeout(200)
            snap('update')
            print(case,width,'blocked wire',wire(),flush=True)
            assert wire()==[]
            assert p.is_disabled('#keyboard') and p.is_disabled('#voice')
            assert '更新' in p.inner_text('#bar') and not p.is_visible('#notice')
            assert p.eval_on_selector('#inputUpdate','b=>b.scrollWidth<=b.clientWidth')
            p.tap('#trackpad')
            p.wait_for_timeout(240)
            assert wire()==[('tap','left')],wire()
            start=len(host.messages)
            mode[0]='new'
            p.tap('#pick')
            p.tap('.fs-card[data-target=second]')
            p.wait_for_selector('#keyboard:enabled')
            assert not p.is_visible('#inputUpdate') and wire()==[]
            type_ab()
            p.wait_for_timeout(300)
            assert wire()==[('text','a'),('text','b')]
        else:
            type_ab()
            if mode[0] in ('missing','old'):
                pad=p.locator('#trackpad').bounding_box()
                p.wait_for_timeout(3250)
                snap('legacy-timeout' if legacy else 'interrupt')
                print(case,width,'no lease ACK',wire(),flush=True)
                assert wire()==[('text','a')]
                if not legacy:
                    assert not p.is_visible('#notice')
                    assert p.locator('#trackpad').bounding_box()==pad
                    assert p.eval_on_selector('#resumeInput',"""b=>b.scrollWidth<=b.clientWidth &&
                          b.getBoundingClientRect().bottom<=document.querySelector('#trackpad').getBoundingClientRect().top""")
                    p.locator('#keyRows').get_by_text('c',exact=True).tap()
                    p.tap('#resumeInput')
                    p.wait_for_timeout(200)
                    assert wire()==[('text','a')]
            else:
                p.wait_for_timeout(300)
                print(case,width,'wire',wire(),flush=True)
                assert wire()==[('text','a'),('text','b')]
                if not legacy:
                    mode[0]='old'
                    if case=='reconnect-new':
                        p.evaluate("window.oldCtl=ctl;ctl.close()")
                        for _ in range(65):
                            if p.evaluate('ctl!==oldCtl&&ctl.readyState===1'):break
                            p.wait_for_timeout(100)
                        else:raise AssertionError('no new control socket')
                        p.tap('#choices [data-target=fixture]')
                    else:
                        p.tap('#pick')
                        p.tap('.fs-card[data-target=second]')
                    p.wait_for_selector('#inputUpdate:visible')
                    assert p.is_disabled('#keyboard') and len(wire())==2
        p.close()
        print('PASS',case,width,height,flush=True)


if __name__=='__main__':
    with browser_session(Path(os.environ['NX_BROWSER'])) as browser:
        for case in sys.argv[1:] or ['current-new','current-unknown','current-unadvertised','reconnect-new','current-old','current-missing']:
            for w,h in ([(320,568),(480,320),(390,844),(568,320)] if case in ('current-old','current-missing') else [(390,844)]):
                check(browser,case,w,h)
