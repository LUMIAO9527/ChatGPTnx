"""Regressions for the Remote connection and phone pairing page.

Both appearances run against the offline demo panel: route dots, the sliding
chooser, the QR card's quiet zone and countdown states, copy feedback, pairing
success feedback, and inline device renaming and removal.
"""
from __future__ import annotations

import argparse
import os
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session, demo_html

def connection_checks(engine, palette, material='glass'):
    page = engine.new_page(viewport=dict(width=360, height=820), device_scale_factor=2,
                           color_scheme=palette, reduced_motion='reduce')
    page.set_default_timeout(4000)
    shots = os.getenv('NX_CONNECTION_SHOTS') if material == 'glass' else None
    back = page.locator('.sheet-head [data-action=back]')
    save = page.locator('.sheet-foot [data-value=save]')
    test = page.locator('.sheet-foot [data-value=test]')
    warning = page.locator('.private-warning')
    private = page.locator('[data-action=remote-mode][data-value=tailscale]')
    wifi = page.locator('[data-action=remote-mode][data-value=wifi]')
    relay = page.locator('[data-action=remote-mode][data-value=relay]')
    power = page.locator('.sheet-head .remote-power')
    settings = page.locator('.sheet-head .remote-power + [data-action=connection]')

    def on(route):
        page.wait_for_selector(f'.sheet[data-page="{route}"]')
        if route.startswith('connection'):
            content = page.locator(f'.sheet[data-page="{route}"] .connection-page')
            content.wait_for()
            assert content.evaluate("""content => {
                const cards = [...content.querySelectorAll('article')];
                const reference = getComputedStyle(document.querySelector('#home .current-card'));
                return cards.length > 0 && reference.boxShadow.includes('1px inset') && cards.every(card => {
                    const style = getComputedStyle(card);
                    return style.backgroundColor === reference.backgroundColor
                        && style.boxShadow === reference.boxShadow
                        && style.borderRadius === reference.borderRadius;
                });
            }""")

    def check_power(enabled):
        value = str(enabled).lower()
        power.and_(page.locator(f'[data-enabled={value}]:enabled')).wait_for()
        page.mouse.move(2, 2)
        label = '远程连接已开启，点击暂停' if enabled else '远程连接已暂停，点击开启'
        assert power.get_attribute('title') == label
        assert power.get_attribute('aria-label') == label
        assert power.get_attribute('aria-pressed') == value
        assert power.evaluate("""(button, enabled) => {
            const svg=button.querySelector('svg'), style=getComputedStyle(button);
            const shape=enabled ? 'circle' : 'path';
            const mark=svg.querySelector(shape+':not(.icon-halo)');
            const halo=svg.querySelector('.icon-halo');
            const next=button.nextElementSibling;
            const template=document.createElement('template');
            template.innerHTML=NXComponents.icon(enabled ? 'statusDot' : 'statusTriangle');
            if(!mark || !halo?.matches(shape) || svg.children.length!==2 ||
                !svg.isEqualNode(template.content.firstElementChild) || button.textContent.trim() ||
                ![button,next].every(n=>n.matches('.control.control--icon.tool')) ||
                button.offsetWidth!==next.offsetWidth ||
                button.offsetHeight!==next.offsetHeight ||
                style.backgroundColor!=='rgba(0, 0, 0, 0)' || style.borderTopColor!=='rgba(0, 0, 0, 0)')return false;
            if(!enabled) {
                const {x,y,width,height}=mark.getBBox();
                const middleY=y+height/2;
                const near=(a,b)=>Math.abs(a-b)<.05;
                const box=svg.viewBox.baseVal;
                const outline=mark.getAttribute('d');
                const scale=svg.getCTM().inverse().multiply(halo.getCTM());
                const tipX=x+width-.2;
                const corners=[...outline.matchAll(/A([0-9.]+) ([0-9.]+)/g)];
                if(halo.getAttribute('d')!==outline || corners.length!==3 ||
                   corners.some(([,rx,ry])=>Number(rx)<1.5 || Number(ry)<1.5) ||
                   scale.a<=1 || !near(scale.a,scale.d) || !near(scale.b,0) || !near(scale.c,0) ||
                   !near(scale.e/(1-scale.a),box.x+box.width/2) ||
                   !near(scale.f/(1-scale.d),box.y+box.height/2) ||
                   !near(mark.getPointAtLength(0).x,x) ||
                   !near(mark.getPointAtLength(mark.getTotalLength()-1).x,x) ||
                   !near(middleY,box.y+box.height/2) ||
                   !mark.isPointInFill(new DOMPoint(tipX,middleY)) ||
                   mark.isPointInFill(new DOMPoint(tipX,middleY-height/4)))return false;
            }
            const paint=document.createElement('canvas').getContext('2d');
            paint.fillStyle=getComputedStyle(mark).fill;
            const fill=paint.fillStyle;
            paint.fillStyle=style.getPropertyValue(enabled ? '--ok' : '--danger').trim();
            const haloStyle=getComputedStyle(halo);
            return fill===paint.fillStyle && haloStyle.fill===getComputedStyle(mark).fill &&
                haloStyle.stroke==='none' && getComputedStyle(mark).stroke==='none';
        }""", enabled)
        halo = power.locator('.icon-halo')
        opacity = float(halo.evaluate('n=>getComputedStyle(n).opacity'))
        power.hover()
        hover_opacity = float(halo.evaluate('n=>getComputedStyle(n).opacity'))
        assert hover_opacity > opacity > 0
        return opacity, hover_opacity

    def capture(name, *, full_form=False):
        assert page.evaluate("""() => [...document.querySelectorAll('#app,.sheet-body,.connection-page')]
            .every(n=>n.scrollWidth<=n.clientWidth+1)"""), name
        if shots:
            # Review all expanded sections at native width. Compact-height
            # scrolling is exercised separately on the same mounted page.
            if full_form:
                page.locator('#app').evaluate("""app=>{
                    const body=app.querySelector('.sheet-body');
                    const extra=body.scrollHeight-body.clientHeight;
                    if(extra>0)app.style.height=(app.clientHeight+extra+2)+'px';
                    body.scrollTop=0;
                }""")
                assert page.locator('.sheet-body').evaluate('n=>n.scrollHeight<=n.clientHeight+1')
            page.locator('#sheet-title').focus()
            page.mouse.move(2, 2)
            page.locator('#app').screenshot(path=Path(shots)/f'{name}-{palette}.png')
            if full_form:
                page.locator('#app').evaluate("(app)=>app.style.height='458px'")

    page.set_content(demo_html(f'open=settings&material={material}&appearance={palette}'))
    section_metrics = """node => {
        const style = getComputedStyle(node);
        return [style.fontSize, style.fontWeight, style.lineHeight, style.color,
                style.marginBlockStart, style.marginBlockEnd];
    }"""
    reference = page.locator('.section-heading').first.evaluate(section_metrics)

    def check_section_text(selector, content):
        label = page.locator(selector)
        assert label.evaluate(section_metrics) == reference
        axis = label.evaluate("""node => {
            const text = document.createRange();
            text.selectNodeContents(node);
            return text.getBoundingClientRect().left;
        }""")
        assert abs(axis - content.bounding_box()['x'] - 12) < .5, selector

    page.click('.settings-body [data-action=connection]')
    on('connection')
    lanes = page.locator('.connection-lanes')
    check_section_text('.connection-overview section:first-child > .section-heading',
                       page.locator('.connection-overview article').first)
    check_section_text('.connection-overview section:last-of-type > .section-heading', lanes)
    check_section_text('.connection-overview > .section-note', lanes)
    assert lanes.evaluate("""n=>[...n.children].slice(1).every(row=>{
        const divider=getComputedStyle(row,'::before');
        return divider.borderTopWidth==='1px' && divider.borderTopLeftRadius==='0px'
            && getComputedStyle(row.firstElementChild).borderTopWidth==='0px';
    })""")
    capture('03-connection-settings')
    page.click('.connection-lanes [data-action=connection-relay]')
    on('connection-relay')
    disclosure = page.get_by_role('button', name='部署说明')
    steps = page.locator('#relay-deployment-steps')
    assert disclosure.get_attribute('aria-expanded') == 'false' and not steps.is_visible()
    page.click('[data-value=custom]')
    field = page.locator('[data-connection=url]')
    field.fill('https://relay.example.com')
    page.evaluate('NXPreview.refresh()')
    assert field.input_value() == 'https://relay.example.com'
    test.click()
    page.get_by_text('中继连接正常', exact=True).wait_for()
    disclosure.focus()
    page.keyboard.press('Enter')
    assert disclosure.get_attribute('aria-expanded') == 'true'
    assert disclosure.evaluate('button => button === document.activeElement')
    on('connection-relay')
    assert steps.locator('li').count() == 3
    captions = steps.locator('.section-heading,.section-note')
    assert captions.count() == 6
    assert all(node.evaluate(section_metrics) == reference for node in captions.all())
    assert steps.locator('code').all_text_contents() == [
        'sudo sh tools/nx-relay/install.sh https://relay.example.com',
        'sudo systemctl kill --kill-whom=main --signal=HUP nx-relay',
        'curl -fsS http://127.0.0.1:18767/healthz',
    ]
    steps.locator('code').last.scroll_into_view_if_needed()
    assert steps.locator('code').last.evaluate("""code => {
        const body = code.closest('.sheet-body').getBoundingClientRect();
        const command = code.getBoundingClientRect();
        return command.top >= body.top && command.bottom <= body.bottom;
    }""")
    capture('04-relay-deployment', full_form=True)
    disclosure.click()
    assert disclosure.get_attribute('aria-expanded') == 'false' and not steps.is_visible()
    assert field.input_value() == 'https://relay.example.com'
    save.click()
    on('connection')
    back.click()
    on('settings')
    back.click()
    gear_path = page.locator('#home [data-action=settings] svg path').get_attribute('d')
    page.click('#home [data-action=remote]')
    on('remote')
    page.wait_for_selector('.remote-qr-image')
    check_section_text('#remote-devices-title', page.locator('.remote-device-list'))
    relay.click()
    page.wait_for_function("document.querySelector('.remote-address')?.title.startsWith('https://relay.example.com/h/')")
    # Simulate a late response belonging to the cloud while private pairing
    # is off. Neither the confirmation nor its QR may follow the selected tab.
    page.evaluate("""() => {
        const call=NXDemo.call;
        window.restoreRemoteDemo=()=>{NXDemo.call=call;};
        NXDemo.call=async(method,action,...args)=>{
          const before=method==='remote_connection' ? await call(method,'status') : null;
          const result=await call(method,action,...args);
          if(method==='remote_connection' && action==='clear')window.outgoingPair=before.pair;
          return method==='remote_connection' && ['clear','status'].includes(action) && window.outgoingPair
            ? {...result,routes:{...result.routes,tailscale:'ready'},pair:window.outgoingPair,issuing:true,
                pending:[{id:'12345678',ua:'手机',mode:'relay'}]} : result;
        };
    }""")
    private.click()
    page.get_by_text('手动扫码未开启', exact=True).wait_for()
    page.wait_for_function("!document.querySelector('.remote-power:disabled')")
    assert private.locator('.segment-dot').get_attribute('data-state') == 'off'
    assert not page.locator('.remote-qr-image,.remote-confirmation,.remote-issuing').count()
    page.evaluate('restoreRemoteDemo()')
    page.wait_for_function("document.querySelector('[data-value=relay] .segment-dot')?.dataset.state==='ready'")
    assert settings.is_visible() and settings.get_attribute('title') == '连接设置'
    assert settings.get_attribute('aria-label') == '连接设置'
    assert settings.evaluate("""button => button.getBoundingClientRect().left >=
        button.previousElementSibling.getBoundingClientRect().right""")
    sliders_path = settings.locator('svg path').get_attribute('d')
    assert sliders_path != gear_path
    assert sliders_path == page.evaluate("""() => new DOMParser()
        .parseFromString(NXComponents.icon('sliders'), 'image/svg+xml').querySelector('path').getAttribute('d')""")
    assert not page.locator('.remote-body [data-action=connection]').count()
    enabled_halo = check_power(True)
    capture('01-remote-private-off')

    # The top-bar button opens the overview on the ordinary back stack.
    settings.click()
    on('connection')
    back.click()
    on('remote')
    assert 'active' in private.get_attribute('class').split()
    assert power.get_attribute('data-enabled') == 'true'
    # The guidance card reaches the same form directly and returns in one step.
    page.click('.remote-actions-row [data-action=connection-private]')
    on('connection-private')
    assert 'Tailscale · 100.78.140.18/32' in page.locator('.private-status').inner_text()
    assert page.get_by_role('radio', name='自动直连', exact=False).is_checked()
    assert save.is_visible()
    capture('04-private-auto')
    page.get_by_role('radio', name='手动扫码直连', exact=False).check()
    for choices in page.locator('.private-choices').all():
        legend = choices.locator('legend')
        assert legend.evaluate(section_metrics) == reference
        assert legend.evaluate("node => parseFloat(getComputedStyle(node).paddingInlineStart)") == 12
        assert abs(legend.bounding_box()['x'] - choices.locator('.connection-choice').first.bounding_box()['x']) < .5
    assert not page.locator('select').count()
    adapter = page.get_by_role('radio', name='Tailscale', exact=False)
    other = page.get_by_role('radio', name='虚拟网卡', exact=False)
    adapter.check()
    adapter.press('ArrowDown')
    assert other.is_checked() and not adapter.is_checked()
    adapter.check()
    disclosure = page.get_by_role('button', name='高级选项', exact=False)
    assert disclosure.get_attribute('aria-expanded') == 'false'
    capture('05-private-manual', full_form=True)
    test.click()
    page.get_by_text('所选网卡为 /32，请填写允许的远端 CIDR', exact=True).wait_for()
    assert disclosure.get_attribute('aria-expanded') == 'true'
    page.fill('[data-connection=cidr]', '100.64.0.0/10')
    test.click()
    page.get_by_text('私网配置正常', exact=True).wait_for()
    disclosure.click()
    assert disclosure.get_attribute('aria-expanded') == 'false'
    disclosure.click()
    assert disclosure.get_attribute('aria-expanded') == 'true'
    port = page.get_by_role('textbox', name='端口', exact=True)
    port.fill('80000')
    save.click()
    page.get_by_text('端口须为 1–65535 的整数').wait_for()
    assert port.input_value() == '80000'
    port.fill('8767')
    page.evaluate("""() => {
      const call=NXDemo.call;
      NXDemo.call=async(method,action,...args)=>{
        if(method==='remote_connection'&&action==='configure-private'){
          NXDemo.call=call;
          return {error:'private_route_unavailable'};
        }
        return call(method,action,...args);
      };
    }""")
    save.click()
    page.get_by_text('请检查私网网卡、端口、公布地址与远端 CIDR', exact=True).wait_for()
    assert page.locator('[data-connection=cidr]').input_value() == '100.64.0.0/10'
    port.fill('8768')
    port.fill('8767')
    warning.scroll_into_view_if_needed()
    assert warning.evaluate("""n=>{
        const box=n.getBoundingClientRect(), text=n.querySelector('span').getBoundingClientRect();
        return text.left>box.left+8 && text.top>=box.top+8 && box.bottom-text.bottom>=8;
    }""")
    page.locator('#app .sheet-body').evaluate("n=>n.scrollTop=0")
    capture('06-private-advanced', full_form=True)
    disclosure.click()
    assert port.is_hidden()
    disclosure.click()
    assert port.input_value() == '8767'

    # Escape opens the discard prompt and then dismisses it without leaving the form.
    page.keyboard.press('Escape')
    discard = page.get_by_role('dialog', name='放弃未保存的连接设置？')
    discard.wait_for()
    assert discard.get_by_role('button', name='取消').evaluate('node=>node===document.activeElement')
    assert discard.evaluate("""(node,glass)=>getComputedStyle(node).backdropFilter===
        (glass?'blur(20px) saturate(1.6)':'none')""", material == 'glass')
    page.keyboard.press('Escape')
    discard.wait_for(state='hidden')
    assert page.locator('.sheet[data-page=connection-private]').is_visible()
    assert port.input_value() == '8767'
    save.click()
    on('remote')
    page.wait_for_selector('.remote-qr-image')
    assert 'active' in private.get_attribute('class').split()
    assert private.locator('.segment-dot').get_attribute('data-state') == 'ready'
    assert page.locator('.remote-address').get_attribute('title') == 'http://100.78.140.18:8767/'
    page.locator('.status-dismiss:visible').click()
    capture('02-remote-private-listening')

    power.click()
    paused_halo = check_power(False)
    assert paused_halo == enabled_halo
    page.wait_for_selector('.remote-qr-overlay [data-action=remote-toggle]')
    capture('07-remote-paused')
    settings.click()
    on('connection')
    back.click()
    on('remote')
    assert power.get_attribute('data-enabled') == 'false'
    assert private.is_disabled() and 'active' in private.get_attribute('class').split()
    settings.click()
    on('connection')
    page.click('.connection-lanes [data-action=connection-private]')
    on('connection-private')
    page.get_by_role('radio', name='自动直连', exact=False).check()
    assert save.is_visible() and test.is_hidden()
    save.click()
    on('connection')
    assert '自动直连' in page.locator('.connection-lanes [data-action=connection-private]').inner_text()
    back.click()
    on('remote')
    assert private.is_disabled() and 'active' in private.get_attribute('class').split()
    assert page.locator('.remote-power[data-enabled=false]').is_visible()
    assert not page.locator('.remote-qr-image').count()
    back.click()
    page.click('#home [data-action=remote]')
    page.wait_for_selector('.remote-qr-overlay [data-action=remote-toggle]')
    assert 'active' in private.get_attribute('class').split()
    assert page.locator('.remote-power[data-enabled=false]').is_visible()
    power.click()
    check_power(True)
    page.get_by_text('手动扫码未开启', exact=True).wait_for()
    page.click('.remote-actions-row [data-action=connection-private]')
    on('connection-private')
    page.get_by_role('radio', name='手动扫码直连', exact=False).check()
    back.click()
    page.get_by_role('dialog', name='放弃未保存的连接设置？').get_by_role('button', name='确认').click()
    on('remote')
    assert 'active' in private.get_attribute('class').split()
    assert private.locator('.segment-dot').get_attribute('data-state') == 'off'
    wifi.click()
    page.wait_for_selector('.remote-qr-image')
    page.close()


def configure_cloud(page):
    page.click('.remote-actions-row [data-action=connection-relay]')
    page.click('.connection-page [data-value=custom]')
    page.fill('[data-connection=url]', 'https://relay.example.com')
    page.click('.sheet-foot [data-value=save]')
    page.wait_for_selector('.sheet[data-page=remote]')


CASES = [
    ('remote/restore-protected-relay', 'open=remote', r"""async () => {
      const real=NXDemo.call, wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
      let restored=false;
      NXDemo.call=async(method,action,payload)=>{
        if(method!=='remote_connection')return real(method,action,payload);
        if(action==='configure-relay' && payload?.profile==='default'){
          restored=true;
          payload={relay_url:'https://relay.example.com'};
        }
        return {...await real(method,action,payload),default_relay:true,using_default:restored};
      };
      const box=()=>document.querySelector('.remote-qr-card').getBoundingClientRect();
      await wait(450);
      const initial=box();
      document.querySelector('[data-value="relay"]').click();await wait(220);
      const restore=box();
      document.querySelector('[data-action="remote-restore"]').click();await wait(500);
      return restored && !!document.querySelector('.remote-qr-image')
        && [restore,box()].every(b=>['x','y','width','height'].every(k=>Math.abs(b[k]-initial[k])<.5));
    }"""),
    ('remote/stable-skeleton', 'open=remote', r'''async () => {
      const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms)), $=s=>document.querySelector(s);
      await wait(450);
      const selectors=['.sheet-head','.sheet-head h2','.remote-power','.remote-routes','.remote-qr-card','.remote-qr-meta','.remote-bar',
        '#remote-devices-title','.remote-device-list','.remote-device'];
      const snapshot=()=>JSON.stringify(selectors.map(sel=>{
        const {x,y,width,height}=$(sel).getBoundingClientRect();
        return [x,y,width,height];
      }));
      const initial=snapshot(), real=NXDemo.call;
      const image=$('.remote-qr-image'), layer=$('.remote-qr-overlay'), fades=[];
      layer.addEventListener('transitionstart',event=>{
        if(event.target===layer && event.propertyName==='opacity')
          fades.push([layer.dataset.active,!!layer.querySelector('.remote-confirmation')]);
      });
      let phase='', mismatch='',done=false;
      function sample(){
        if(done)return;
        try {if(snapshot()!==initial)mismatch=phase+snapshot();} catch {mismatch='missing '+phase;}
        requestAnimationFrame(sample);
      }
      sample();
      NXDemo.call=async(...args)=>{
        const result=await real(...args);
        if(args[0]==='remote_connection'){
          if(phase==='sharing')result.sharing={...result.devices[1],control:true,window:'Orca'};
          if(phase==='pending')result.pending=[{id:'12345678',ua:'手机'}];
        }
        return result;
      };
      for(phase of ['sharing','idle','pending','idle','paused','resume']){
        if(phase==='paused'||phase==='resume')$('.remote-power').click();
        else await NXPreview.refresh();
        await wait(phase==='paused'||phase==='resume'?500:1400);
        if(phase==='sharing' && !$('.remote-device:first-child[data-sharing] .remote-sharing-stop'))return false;
        if((phase==='sharing'||phase==='idle') && (!$('.remote-power[data-enabled="true"] .icon-halo')
          || $('.remote-power').title!=='远程连接已开启，点击暂停'))return false;
        if(phase==='pending'){
          const pin=$('.remote-qr-card .remote-pin-code');
          if(image!==$('.remote-qr-image')||!pin||pin.textContent!=='1234 5678'||pin.scrollWidth>148||$('.remote-body').inert||
             $('.remote-scrim')||getComputedStyle($('.remote-qr-slot')).filter!=='blur(6px)')return false;
        }
        if(phase==='idle' && $('.remote-confirmation,[data-sharing]'))return false;
        if(phase==='paused' && (!$('.remote-qr-overlay [data-action=remote-toggle]')||
           !$('.remote-address').disabled||$('.remote-routes button:enabled')))return false;
      }
      done=true;
      if(mismatch)throw Error(initial+' -> '+mismatch);
      if(JSON.stringify(fades.slice(0,2))!==JSON.stringify([['true',true],['false',true]]))
        throw Error('Missing confirmation fade: '+JSON.stringify(fades));
      document.documentElement.dataset.motion='off';
      if([layer,$('.remote-qr-slot')].some(n=>getComputedStyle(n).transitionDuration!=='0s'))return false;
      return !!$('.remote-qr-image');
    }'''),
    ('remote/approval-in-place-and-stop', 'open=remote', r'''async () => {
      const real=NXDemo.call, sizes=new Set(), wait=ms=>new Promise(r=>setTimeout(r,ms));
      let phase='pending',done=false;
      function sample(){
        const box=document.querySelector('.remote-routes').getBoundingClientRect();
        sizes.add([box.top,box.height,document.querySelector('.remote-body').offsetHeight].join('/'));
        if(!done)requestAnimationFrame(sample);
      }
      // Start at a stationary QR, after the initial page slide has finished.
      await wait(500);
      sample();
      NXDemo.call=async(method,action,payload)=>{
        const result=await real(method,action,payload);
        if(method!=='remote_connection')return result;
        if(action==='allow'&&payload.id==='a23c957b')phase='paired';
        if(action==='stop')phase='stopped';
        if(phase==='pending')result.pending=[{id:'a23c957b',ua:'iPhone'}];
        else {
          result.devices.push({id:'test',name:'iPhone'});
          result.pair=null;
          if(phase==='sharing')result.sharing={id:'unlisted',name:'iPhone',control:true,window:'Orca'};
        }
        return result;
      };
      await wait(1250);
      if(!document.querySelector('.remote-bar')||document.querySelector('.remote-pin-code')?.textContent!=='a23c 957b')return false;
      document.querySelector('[data-action="remote-allow"]').click();await wait(400);
      done=true;
      if(phase!=='paired'||sizes.size!==1)throw Error([...sizes].join(','));
      phase='sharing';await wait(1250);
      if(document.querySelector('.remote-qr-card')?.offsetWidth!==176)return false;
      document.querySelector('[data-sharing=true] [data-action="remote-stop"]').click();await wait(250);
      return phase==='stopped'&&!document.querySelector('[data-sharing=true]');
    }'''),
    ('remote/no-per-app-approval', 'open=remote', r'''async () => {
      return !document.querySelector('.remote-apps,[data-action="remote-allow-app"]');
    }'''),
    ('remote/remember-explicit-route', 'open=remote', r'''async () => {
      const wait=()=>new Promise(resolve=>setTimeout(resolve,250));
      document.querySelector('[data-value="wifi"]').click();await wait();
      document.querySelector('.sheet-head [data-action="back"]').click();
      document.querySelector('#home [data-action="remote"]').click();await wait();
      return document.querySelector('.remote-routes .active').dataset.value==='wifi';
    }'''),
    ('remote/retries-offline-relay-on-entry', 'open=remote', r'''async () => {
      const real=NXDemo.call, attempts=[];
      const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
      await real('remote_connection','configure-relay',{relay_url:'https://relay.example.com'});
      document.querySelector('[data-value="relay"]').click();
      await wait(200);
      let recovered=false;
      NXDemo.call=async(method,action,payload)=>{
        if(method!=='remote_connection') return real(method,action,payload);
        if(action==='pair')attempts.push(payload.mode);
        const result=await real(method,action,payload);
        return recovered ? result : {...result,pair:null,routes:{...result.routes,relay:'relay_offline'}};
      };
      document.querySelector('.sheet-head [data-action="back"]').click();
      document.querySelector('#home [data-action="remote"]').click();
      await wait(100);
      const offline=document.querySelector('.remote-stage').textContent.includes('电脑与中继已断开');
      recovered=true;
      await wait(1500);
      return offline && attempts.join(',')==='relay'
        && !!document.querySelector('.remote-qr-image') && document.querySelector('.remote-routes .active').dataset.value==='relay';
    }'''),
    ('remote/relay-configuration-stable-every-frame','open=remote', r"""async () => {
      // Finish the page entrance before measuring every frame of route switches.
      const body=document.querySelector('.remote-body');
      await Promise.allSettled(body.closest(".sheet").getAnimations({subtree:true})
        .filter(a=>Number.isFinite(a.effect?.getComputedTiming().endTime)).map(a=>a.finished));
      const heights=new Set(), wait=(ms=180)=>new Promise(resolve=>setTimeout(resolve,ms));
      let done=false;
      function sample(){
        const dimensions=['.remote-body','.remote-routes','.remote-qr-card','.remote-bar','.remote-devices'].flatMap(sel=>{
          const e=document.querySelector(sel);
          const {x,y,width,height}=e.getBoundingClientRect();
          return [x,y,width,height].map(v=>Math.round(v*devicePixelRatio));
        });
        const qr=document.querySelector('.remote-qr-card').getBoundingClientRect();
        const bar=document.querySelector('.remote-bar').getBoundingClientRect();
        const list=document.querySelector('.remote-devices').getBoundingClientRect();
        if(bar.top-qr.bottom>12||list.top-bar.bottom>12)heights.add('unexpected empty row');
        heights.add(dimensions.join('/'));
        if(!done)requestAnimationFrame(sample);
      }
      sample();
      document.querySelector('[data-value="relay"]').click();await wait();
      await NXDemo.call('remote_connection','configure-relay',{relay_url:'https://relay.example.com'});
      document.querySelector('[data-value="wifi"]').click();await wait(160);
      document.querySelector('[data-value="relay"]').click();await wait();

      const relay=document.querySelector('.remote-address').title==='https://relay.example.com/h/demo-host/demo-slot/'
        && Math.abs(document.querySelector('.remote-bar').getBoundingClientRect().width
          -document.querySelector('.remote-routes').getBoundingClientRect().width)<.5;
      document.querySelector('[data-value="wifi"]').click();await wait();
      done=true;
      if(heights.size!==1)throw Error([...heights].join(','));
      return relay && document.querySelector('.remote-routes .active').dataset.value==='wifi';
    }"""),
    ('remote/relay-setup-then-full-width-address', 'open=remote', r'''async () => {
      const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
      document.querySelector('[data-value="relay"]').click();await wait(120);
      if(!document.querySelector('.remote-glass-panel').innerText.includes('云中继未开启')
        || !document.querySelector('.remote-actions-row [data-action=connection-relay]')?.innerText.includes('配置云中继'))return false;
      await NXDemo.call('remote_connection','configure-relay',{relay_url:'https://relay.example.com'});
      document.querySelector('[data-value="wifi"]').click();await wait(160);
      document.querySelector('[data-value="relay"]').click();await wait(260);
      const before=document.querySelector('.remote-address').title;
      const address=document.querySelector('.remote-bar');
      return before==='https://relay.example.com/h/demo-host/demo-slot/'
        && !document.querySelector('.remote-bar [data-action="remote-config"]')
        && address.offsetWidth===document.querySelector('.remote-routes').offsetWidth
        && address.offsetWidth===document.querySelector('.remote-devices').offsetWidth
        && !!document.querySelector('.remote-qr-image');
    }'''),
    ('remote/disabled-entry-keeps-pause', 'open=remote', r'''async () => {
      const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
      document.querySelector('.sheet-head [data-action="remote-toggle"]').click();
      await wait(150);
      document.querySelector('.sheet-head [data-action="back"]').click();
      const real=NXDemo.call, actions=[];
      NXDemo.call=async(method,action,payload)=>{
        if(method==='remote_connection')actions.push(action);
        return real(method,action,payload);
      };
      document.querySelector('#home [data-action="remote"]').click();
      await wait(500);
      NXDemo.call=real;
      return actions.includes('recheck') && !actions.some(action=>['pair','enter','toggle'].includes(action))
        && !document.querySelector('.remote-qr-image') && document.querySelector('.remote-power').dataset.enabled==='false'
        && document.querySelector('.remote-routes .active').dataset.value==='wifi';
    }'''),
    ('remote/slow-switch-close-reopen-keeps-selected-lane', 'open=remote&private=manual', r'''async () => {
      const real=NXDemo.call, calls=[];
      const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
      NXDemo.call=async(method,action,...args)=>{
        if(method!=='remote_connection') return real(method,action,...args);
        calls.push(action);
        if(action==='pair') await wait(120);
        const state=await real(method,action,...args);
        return state;
      };
      document.querySelector('[data-action="remote-mode"][data-value="tailscale"]').click();
      document.querySelector('.sheet-head [data-action="back"]').click();
      document.querySelector('#home [data-action="remote"]').click();
      await wait(600);
      NXDemo.call=real;
      return calls.filter(x=>x!=='status').join(',')==='pair,close,recheck,pair'
        && document.querySelector('.remote-routes .active').dataset.value==='tailscale'
        && document.querySelector('.remote-address').title==='http://100.78.140.18:8767/'
        && !!document.querySelector('.remote-qr-image');
    }'''),
    ('remote/error-retry-stable-every-frame', 'open=remote', r'''async () => {
      const real=NXDemo.call, heights=[], floats=[];
      const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
      const stable=values=>Math.max(...values)-Math.min(...values)<0.05;
      if(!stable([391.499939,391.5,391.500061]) || stable([391.5,392.5]))
        throw Error('Stability threshold self-check failed');
      let failed=false, done=false, first=true;
      function sample(){
        const card=document.querySelector('.remote-body');
        heights.push(card.offsetHeight);
        floats.push(card.getBoundingClientRect().height);
        if(!done) requestAnimationFrame(sample);
      }
      NXDemo.call=async(method,action,...args)=>{
        const state=await real(method,action,...args);
        if(method!=='remote_connection') return state;
        if(action==='pair' && first){first=false;await wait(160);failed=true;}
        if(action==='recheck') {await wait(120);failed=false;}
        return failed?{...state,pair:null,routes:{wifi:'wifi_busy',tailscale:'ready'}}:state;
      };
      sample();
      document.querySelector('.remote-refresh-btn').click();
      await wait(320);
      const reason=document.querySelector('.remote-stage').innerText.includes('8767');
      document.querySelector('[data-action="remote-check"]').click();
      await wait(360);
      done=true;
      NXDemo.call=real;
      if(new Set(heights).size!==1) throw Error('Layout heights: '+[...new Set(heights)]);
      if(!stable(floats)) throw Error('Layout floats: '+[...new Set(floats)]);
      return reason && floats.length>3 && !!document.querySelector('.remote-qr-image');
    }'''),
    ('remote/direct-pair-and-pause', 'open=remote', r'''async () => {
      const qr = () => document.querySelector('.remote-qr-image')?.offsetHeight > 0;
      const toggle = () => document.querySelector('.sheet-head [data-action="remote-toggle"]').click();
      if (!qr() || /开始配对|启用|收起/.test(document.querySelector('#sheet').innerText)) return false;
      toggle();
      await new Promise(r => setTimeout(r, 1200));
      if (qr() || !document.querySelector('.remote-power[aria-label="远程连接已暂停，点击开启"] .icon--status-danger path')
          || document.querySelector('.remote-qr-card').dataset.paused!=='true') return false;
      if(!document.querySelector('.remote-bar')||document.querySelector('.remote-power').dataset.enabled!=='false')return false;
      document.querySelector('[data-action="remote-revoke"]').click();
      document.querySelector('[data-action="remote-confirm"]').click();
      await new Promise(r => setTimeout(r, 120));
      if(document.querySelectorAll('.remote-device').length!==1)return false;
      toggle();
      await new Promise(r => setTimeout(r, 150));
      return qr();
    }'''),
    ('remote/routes-are-one-sliding-chooser', 'open=remote', r'''async () => {
      await new Promise(resolve=>setTimeout(resolve,350));
      const group = document.querySelector('.remote-routes');
      const buttons = [...group.querySelectorAll('[data-action="remote-mode"]')];
      const style = getComputedStyle(group);
      const dots = buttons.map(button => button.querySelector('.segment-dot'));
      const boxes = buttons.map(button => button.getBoundingClientRect());
      return style.display === 'flex' && buttons.length === 3
        && Math.abs(boxes[0].width - boxes[1].width) < 1
        && dots.map(dot=>dot.dataset.state).join(',')==='off,off,ready'
        && dots.every(dot=>Math.abs(dot.getBoundingClientRect().width - 5.5) < .2)
        && buttons[2].getAttribute('aria-pressed') === 'true'
        && getComputedStyle(group, '::before').transitionDuration.includes('0.23s');
    }'''),
    ('remote/route-dot-reflects-each-lane', 'open=remote&scenario=no-relay', r'''async () => {
      const dots = [...document.querySelectorAll('.remote-routes .segment-dot')].map(dot => dot.dataset.state);
      return dots.length === 3 && dots.every(state => ['ready', 'checking', 'off'].includes(state));
    }'''),
    ('remote/abnormal-route-can-be-rechecked', 'open=remote&private=manual', r'''async () => {
      const real = NXDemo.call;
      NXDemo.call = (method, action, ...rest) => method === 'remote_connection'
        ? real(method, action, ...rest).then(state =>
            ({...state, routes: {tailscale: 'tailscale_disabled', wifi: 'wifi_error'}}))
        : real(method, action, ...rest);
      await new Promise(r => setTimeout(r, 1300));
      await new Promise(r => setTimeout(r, 80));
      document.querySelector('[data-action="remote-mode"][data-value="tailscale"]').click();
      await new Promise(r => setTimeout(r, 120));
      const dots = [...document.querySelectorAll('.remote-routes .segment-dot')].map(dot => dot.dataset.state);
      const retry = document.querySelector('[data-action="remote-check"]');
      const visible = retry && retry.offsetParent !== null;
      const enable = !!document.querySelector('[data-action="remote-enable-tailscale"]');
      retry.click();
      await new Promise(r => setTimeout(r, 120));
      NXDemo.call = real;
      return dots.every(state => state === 'off') && visible && enable;
    }'''),
    ('remote/wifi-explains-trust', 'open=remote', r'''async () => {
      await new Promise(r => setTimeout(r, 60));
      const height = () => document.querySelector('.remote-body').offsetHeight;
      const before = height();
      document.querySelector('[data-action="remote-mode"][data-value="wifi"]').click();
      const loading = height();
      await new Promise(r => setTimeout(r, 80));
      return before === loading && loading === height() && document.querySelector('.remote-routes .active').dataset.value==='wifi'
        && document.querySelector('.remote-qr-hint').textContent.includes('HTTP 明文')
        && document.querySelector('.remote-address').title==='https://remote.example.invalid/'
        && Math.abs(document.querySelector('.remote-bar').getBoundingClientRect().width
          -document.querySelector('.remote-routes').getBoundingClientRect().width)<.5;
    }'''),
    ('remote/optical-card-and-power', 'open=remote&case=remote-pairing&private=manual', r'''async () => {
      const card=document.querySelector('.remote-qr-card'), style=getComputedStyle(card);
      const scan=card.querySelector('.remote-qr-slot');
      const slotStyle=getComputedStyle(scan);
      return !!scan && getComputedStyle(scan).backgroundColor==='rgb(255, 255, 255)'
        && style.backgroundColor!==getComputedStyle(scan).backgroundColor && style.boxShadow.includes('inset')
        && parseFloat(slotStyle.borderRadius)>0
        && parseFloat(slotStyle.borderRadius)+parseFloat(style.paddingTop)===parseFloat(style.borderRadius)
        && !document.querySelector('.remote-qr-badge,.remote-desktop,.remote-session')
        && !card.querySelector('[data-remote-seconds]') && !!document.querySelector('.remote-qr-meta [data-remote-seconds]')
        && document.querySelector('.remote-power').getAttribute('aria-pressed')==='true';
    }'''),
    ('remote/qr-failure-copy-and-real-refresh', 'open=remote', r'''async () => {
      const wait=ms=>new Promise(r=>setTimeout(r,ms));
      const real=NXDemo.call,pairs=[];
      let fail=true;
      NXDemo.call=async(method,action,payload)=>{
        const result=await real(method,action,payload);
        if(method!=='remote_connection')return result;
        if(action==='pair')pairs.push(payload?.mode);
        if(result.pair&&fail){fail=false;result.pair={...result.pair,qr:''};}
        return result;
      };
      document.querySelector('.remote-refresh-btn').click();
      for(let i=0;i<30&&!document.querySelector('.remote-qr-overlay[data-active=true]');i++)await wait(50);
      const slot=document.querySelector('.remote-qr-slot');
      const message=document.querySelector('.remote-qr-overlay strong')?.textContent.trim();
      const failed=!!message&&!slot.querySelector('.remote-qr-image');
      const cardNode=document.querySelector('.remote-qr-card');
      const duration=cardNode.querySelector('.remote-qr-overlay');
      const refresh=duration.querySelector('[data-action="remote-pair"]');
      const enabled=!!refresh&&!refresh.disabled;
      const hiddenSeconds=document.querySelector('[data-remote-seconds]');
      const countdownHidden=!hiddenSeconds||getComputedStyle(hiddenSeconds).display==='none';
      const gap=parseFloat(getComputedStyle(duration).columnGap||getComputedStyle(duration).gap||'0');
      const failedCard=cardNode.getBoundingClientRect();
      const refreshBox=refresh.getBoundingClientRect();
      const centered=Math.abs(refreshBox.left+refreshBox.width/2-(failedCard.left+failedCard.width/2))<1;
      refresh?.click();
      for(let i=0;i<30&&!document.querySelector('.remote-qr-image');i++)await wait(50);
      const recovered=!!document.querySelector('.remote-qr-image')&&!document.querySelector('.remote-qr-overlay[data-active=true]');
      const card=document.querySelector('.remote-qr-card').getBoundingClientRect();
      const recoveredSeconds=document.querySelector('.remote-qr-meta [data-remote-seconds]');
      const countdownBack=!!recoveredSeconds&&getComputedStyle(recoveredSeconds).display!=='none'
        &&/^01:5[89]$|^02:00$/.test(recoveredSeconds.textContent);
      NXDemo.call=real;
      return message==='二维码生成失败' && failed && enabled
        && countdownHidden && gap>=6 && centered && Math.abs(card.height-failedCard.height)<.5
        && recovered && countdownBack && pairs.length===2 && pairs.join(',')==='wifi,wifi'
        && card.height>0 && Math.abs(document.querySelector('.remote-bar').getBoundingClientRect().width-284)<.5;
    }'''),
    ('remote/address-box-copies-link-only-on-explicit-action', 'open=remote',
     'Object.defineProperty(navigator, "clipboard", {value: {writeText: async () => {}}, configurable: true});',
     r'''async () => {
      const wait=ms=>new Promise(r=>setTimeout(r,ms));
      await wait(60);
      await wait(420);
      const copied=[];
      Object.defineProperty(navigator,'clipboard',{configurable:true,
        value:{writeText:async value=>{copied.push(value);}}});
      const box=document.querySelector('.remote-address');
      const card=document.querySelector('.remote-qr-card');
      const shown=box.title;
      const before=box.getBoundingClientRect().toJSON();
      const cardRect=document.querySelector('.remote-routes').getBoundingClientRect();
      box.click();await wait(80);
      const feedback=box.querySelector('.control-feedback');
      const during=box.getBoundingClientRect().toJSON();
      const showed=box.classList.contains('has-feedback')&&!!feedback
        && feedback.textContent.includes('已复制')&&!!feedback.querySelector('.icon');
      await wait(1500);
      box.querySelector('.remote-address-copy').click();await wait(80);
      const after=box.getBoundingClientRect().toJSON();
      return shown==='https://remote.example.invalid/'
        && box.title===shown
        && Math.abs(document.querySelector('.remote-bar').getBoundingClientRect().width-cardRect.width)<.5 && Math.abs(before.left-box.closest(".remote-pair-tools").getBoundingClientRect().left)<.5
        && before.top>=cardRect.bottom
        && copied.length===2 && copied.every(value=>value===shown+'#pair=demo-pair-ticket&k=demo-slot-key') && !box.outerHTML.includes('demo-slot-key')
        && showed && JSON.stringify(before)===JSON.stringify(during) && JSON.stringify(before)===JSON.stringify(after);
    }'''),
    ('remote/long-relay-address-keeps-secrets-off-screen', 'open=remote',
     'Object.defineProperty(navigator, "clipboard", {value: {writeText: async () => {}}, configurable: true});',
     r'''async () => {
      const wait=ms=>new Promise(r=>setTimeout(r,ms));
      const real=NXDemo.call;
      const long='https://relay-with-a-very-long-subdomain-name-for-layout-checking.example.com:8443/h/host-token-0123456789abcdef/slot-token-0123456789abcdef/#pair=secret-ticket&k=secret-slot-key';
      const expected='https://relay-with-a-very-long-subdomain-name-for-layout-checking.example.com:8443/h/host-token-0123456789abcdef/slot-token-0123456789abcdef/';
      NXDemo.call=async(method,action,payload)=>{
        const result=await real(method,action,payload);
        if(method==='remote_connection'&&result.pair)result.pair={...result.pair,url:long};
        return result;
      };
      const copied=[];
      Object.defineProperty(navigator,'clipboard',{configurable:true,
        value:{writeText:async value=>{copied.push(value);}}});
      document.querySelector('[data-action="remote-mode"][data-value="wifi"]').click();
      for(let i=0;i<30&&document.querySelector('.remote-address')?.title!==expected;i++)await wait(50);
      const box=document.querySelector('.remote-address');
      const card=document.querySelector('.remote-qr-card'),body=document.querySelector('.sheet-body');
      const shown=box.title;
      const clipped=!box.textContent.includes('https://')&&box.scrollWidth<=box.clientWidth+1
        && Math.abs(box.closest('.remote-bar').getBoundingClientRect().width-284)<.5
        && body.scrollWidth<=body.clientWidth+1;
      box.click();await wait(100);
      NXDemo.call=real;
      return shown===expected && clipped && box.title===expected
        && copied.length===1 && copied[0]===long
        && !box.title.includes('#pair')&&!box.title.includes('secret');
    }'''),
    ('remote/address-box-strips-query-and-rejects-userinfo-scheme-empty', 'open=remote',
     'Object.defineProperty(navigator, "clipboard", {value: {writeText: async () => {}}, configurable: true});',
     r'''async () => {
      const wait=ms=>new Promise(r=>setTimeout(r,ms));
      const real=NXDemo.call;
      let current=null;
      NXDemo.call=async(method,action,payload,...rest)=>{
        const result=await real(method,action,payload,...rest);
        if(method==='remote_connection'&&result.pair)
          result.pair={...result.pair,url:current};
        return result;
      };
      const copied=[];
      Object.defineProperty(navigator,'clipboard',{configurable:true,
        value:{writeText:async value=>{copied.push(value);}}});
      const cases=[
        ['https://relay.example.test:8443/h/demo/?token=secret#pair=ticket&k=slot',
         'https://relay.example.test:8443/h/demo/'],
        ['http://192.168.1.8:8767/?token=secret#pair=ticket',
         'http://192.168.1.8:8767/'],
        ['https://user:pw@relay.example.test/site?token=secret#pair=ticket', ''],
        ['https://user@relay.example.test/site', ''],
        ['https://:pw@relay.example.test/site', ''],
        ['ftp://relay.example.test/site?token=secret', ''],
        ['', ''],
        [null, '']
      ];
      const failures=[];
      for(const [value,expected] of cases){
        current=value;
        copied.length=0;
        document.querySelector('.remote-qr-timer [data-action="remote-pair"]').click();
        await wait(60);
        let box,text;
        for(let i=0;i<40;i++){
          box=document.querySelector('.remote-address');
          text=box?.title;
          if(expected ? text===expected : box?.hasAttribute('data-empty')) break;
          await wait(25);
        }
        const label=box?.getAttribute('aria-label')||'';
        const title=box?.getAttribute('title')||'';
        const key=box?.dataset.key||'';
        const attrsOk=expected
          ? text===expected&&title===expected&&label==='复制配对链接 '+expected&&key===expected
            &&!title.includes('secret')&&!title.includes('token')&&!label.includes('secret')
            &&!text.includes('secret')&&!text.includes('token')&&!box.hasAttribute('data-empty')
          : text===''&&!box?.hasAttribute('title')&&label==='复制配对链接'&&key==='empty'&&box?.hasAttribute('data-empty');
        box?.click();await wait(40);
        box?.querySelector('.remote-address-copy')?.click();await wait(50);
        const clicksOk=expected
          ? copied.length===2&&copied.every(v=>v===expected+new URL(value).hash&&!v.includes('token='))
          : copied.length===0;
        if(!attrsOk||!clicksOk)failures.push(JSON.stringify({value,expected,text,label,title,key,copied:[...copied]}));
        if(expected)for(let i=0;i<40&&document.querySelector('.remote-address')?.classList.contains('has-feedback');i++)await wait(50);
      }
      NXDemo.call=real;
      if(failures.length)throw Error(failures.join(' | '));
      return true;
    }'''),
    ('remote/meta-refresh-and-countdown-use-real-refresh-action', 'open=remote',
     r'''async () => {
      const wait=ms=>new Promise(r=>setTimeout(r,ms));
      await wait(80);
      const card=document.querySelector('.remote-qr-card');
      const tools=document.querySelector('.remote-pair-tools').getBoundingClientRect();
      const button=document.querySelector('.remote-refresh-btn');
      const rect=button.getBoundingClientRect();
      if(!button.contains(document.querySelector('[data-remote-seconds]'))||
         !button.querySelector('.icon')||rect.width!==80||rect.height!==36||
         tools.width!==card.offsetWidth||tools.height!==document.querySelector('.remote-routes').offsetHeight||
         Math.abs(tools.x+tools.width/2-card.getBoundingClientRect().x-card.offsetWidth/2)>1)return false;
      const duration=document.querySelector('.remote-qr-timer');
      const seconds=document.querySelector('[data-remote-seconds]');
      const refresh=duration.querySelector('[data-action="remote-pair"]');
      // The demo rounds the expiry down to whole seconds before the first paint.
      if(!duration||!seconds||!refresh||!['02:00','01:59'].includes(seconds.textContent))return false;
      const real=NXDemo.call,calls=[];
      NXDemo.call=async(method,action,payload)=>{
        if(method==='remote_connection'&&action==='pair')calls.push([payload?.mode,document.querySelector('.remote-qr-card')?.dataset.expired]);
        return real(method,action,payload);
      };
      refresh.click();await wait(320);
      const renewed=seconds.textContent.match(/^01:5[89]$|^02:00$/);
      NXDemo.simulate('expire-pair');
      await NXPreview.refresh();
      for(let i=0;i<30&&document.querySelector('.remote-qr-card')?.dataset.expired!=='true';i++)await wait(50);
      const overlay=document.querySelector('.remote-qr-card .remote-qr-overlay-btn');
      const expired=document.querySelector('.remote-qr-card')?.dataset.expired==='true';
      overlay?.click();await wait(320);
      NXDemo.call=real;
      return !!renewed && calls.length>=2 && calls[0][0]==='wifi'
        && expired && document.querySelector('.remote-qr-card')?.dataset.expired==='false'
        && !!document.querySelector('.remote-qr-image');
    }'''),
    ('remote/countdown-turns-amber-under-30s', 'open=remote',
     r'''async () => {
      const real = NXDemo.call;
      NXDemo.call = (method, action, payload) => {
        if (method !== 'remote_connection') return real(method, action, payload);
        return real(method, action, payload).then(state => state.pair
          ? {...state, pair: {...state.pair, expiresAt: Math.floor(Date.now() / 1000) + 20}} : state);
      };
      document.querySelector('[data-action="remote-pair"]').click();
      await new Promise(r => setTimeout(r, 1500));
      const duration = document.querySelector('.remote-qr-timer');
      const card = document.querySelector('.remote-qr-card');
      NXDemo.call = real;
      return duration.dataset.warn === 'true'
        && document.querySelector('[data-remote-seconds]').textContent.match(/^00:(1[0-9]|20)$/) !== null
        && getComputedStyle(duration).fontVariantNumeric === 'tabular-nums';
    }'''),
    ('remote/expired-code-shows-frosted-overlay-then-survives-clear', 'open=remote',
     r'''async () => {
      await new Promise(r => setTimeout(r, 60));
      NXDemo.simulate('expire-pair');
      await NXPreview.refresh();
      for (let i = 0; i < 40 && document.querySelector('.remote-qr-card')?.dataset.expired !== 'true'; i++)
        await new Promise(r => setTimeout(r, 100));
      const card = document.querySelector('.remote-qr-card');
      const overlay = card.querySelector('.remote-qr-overlay');
      const shown = getComputedStyle(overlay).display === 'flex';
      const frosted = getComputedStyle(overlay).backdropFilter.includes('blur');
      const text = overlay.textContent;
      const copy = document.querySelector('[data-action="remote-copy"]');
      NXDemo.simulate('drop-pair');
      await NXPreview.refresh();
      await new Promise(r => setTimeout(r, 1200));
      const kept = document.querySelector('.remote-qr-card')?.dataset.expired === 'true';
      const refreshable = !document.querySelector('[data-action="remote-pair"]').disabled;
      return shown && frosted && text.includes('配对码已过期') && text.includes('刷新二维码')
        && copy.disabled && kept && refreshable
        && document.querySelectorAll('[data-action="remote-pair"]').length===1 && document.querySelector('[data-remote-seconds]').textContent === '00:00';
    }'''),
    ('remote/copy-reports-copied-with-a-check', 'open=remote',
     'Object.defineProperty(navigator, "clipboard", {value: {writeText: async () => {}}, configurable: true});', r'''async () => {
      await new Promise(r => setTimeout(r, 60));
      const button = document.querySelector('[data-action="remote-copy"]');
      button.click();
      await new Promise(r => setTimeout(r, 120));
      const feedback = button.querySelector('.control-feedback');
      const showed = button.classList.contains('has-feedback') && !!feedback
        && feedback.textContent.includes('已复制') && !!feedback.querySelector('.icon');
      await new Promise(r => setTimeout(r, 1500));
      const cleared = !document.querySelector('[data-action="remote-copy"]').classList.contains('has-feedback');
      return showed && cleared;
    }'''),
    ('remote/pairing-stays-open-and-names-the-new-device', 'open=remote',
     r'''async () => {
      await new Promise(r => setTimeout(r, 60));
      const real = NXDemo.call;
      NXDemo.call = (method, action, payload) => real(method, action, payload).then(state => {
        if (method !== 'remote_connection') return state;
        return {...state, pair: null,
                devices: [...state.devices, {id: 'watch', name: '手表', lastActive: '刚刚', mode: 'tailscale'}]};
      });
      await new Promise(r => setTimeout(r, 1200));
      const counted = document.querySelector('.remote-devices h3 span').textContent === '3 台';
      const dock = document.querySelector('.status-dock:not([hidden]) .status-text');
      const notice = dock ? dock.textContent : '';
      const row = document.querySelector('.remote-device[data-key="watch"]');
      const highlighted = row && row.dataset.new === 'true';
      await new Promise(r => setTimeout(r, 2100));
      const cleared = document.querySelector('.remote-device[data-key="watch"]')?.dataset.new !== 'true';
      NXDemo.call = real;
      return counted && notice === '已配对：手表' && highlighted && cleared
        && row.querySelector('.remote-identity small').textContent.includes('最近活跃 刚刚');
    }'''),
    ('remote/rename-and-remove-swap-inline', 'open=remote', r'''async () => {
      const sheet = document.querySelector('#sheet');
      if (!(sheet.querySelector('.remote-devices h3 span').textContent === '2 台')
          || sheet.innerText.split('已配对设备').length !== 2) return false;
      const actions = () => document.querySelector('.remote-device-actions');
      document.querySelector('[data-action="remote-rename"]').click();
      await new Promise(r => setTimeout(r, 60));
      const field = document.querySelector('#remote-name');
      const renameMode = actions().dataset.motionIdentity.endsWith(':rename')
        && !!document.querySelector('[data-action="remote-save"]')
        && document.activeElement === field;
      field.value = '工作室平板';
      document.querySelector('[data-action="remote-save"]').click();
      await new Promise(r => setTimeout(r, 120));
      const renamed = document.querySelector('.remote-identity strong').textContent === '工作室平板';
      document.querySelector('[data-action="remote-revoke"]').click();
      await new Promise(r => setTimeout(r, 60));
      const removeMode = actions().dataset.motionIdentity.endsWith(':remove')
        && !!document.querySelector('[data-action="remote-confirm"]')
        && document.activeElement === document.querySelector('[data-action="remote-confirm"]');
      document.querySelector('[data-action="remote-cancel"]').click();
      await new Promise(r => setTimeout(r, 60));
      const back = actions().dataset.motionIdentity.endsWith(':idle')
        && document.querySelectorAll('.remote-device').length === 2;
      return renameMode && renamed && removeMode && back && !!document.querySelector('.remote-qr-image');
    }'''),
    ('remote/inline-empty-and-long-list', 'open=remote', r'''async () => {
      const real=NXDemo.call, wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
      let count=0;
      NXDemo.call=async(method,...args)=>{
        const result=await real(method,...args);
        if(method==='remote_connection')result.devices=Array.from({length:count},(_,i)=>({id:String(i),name:'手机'+i}));
        return result;
      };
      await wait(1250);
      if(document.querySelector('.remote-empty')?.innerText!=='暂无已配对设备'||
         document.querySelector('.remote-device-list').offsetHeight!==36)return false;
      count=16;
      await wait(1250);
      const body=document.querySelector('.remote-body');
      body.scrollTop=body.scrollHeight;
      document.querySelector('.remote-device:last-child [data-action="remote-revoke"]').click();
      count--;
      document.querySelector('[data-action="remote-confirm"]').click();
      await wait(350);
      const toast=document.querySelector('.status-notification').getBoundingClientRect();
      const bounds=body.getBoundingClientRect();
      NXDemo.call=real;
      return body.scrollTop>body.clientHeight && toast.top>=bounds.top && toast.bottom<=bounds.bottom
        && toast.right===document.querySelector('#sheet').getBoundingClientRect().right-16
        && toast.bottom===document.querySelector('#sheet').getBoundingClientRect().bottom-16;
    }'''),
    ('remote/device-without-metadata-keeps-one-line', 'open=remote', r'''async () => {
      const real = NXDemo.call;
      NXDemo.call = (method, action, payload) => real(method, action, payload).then(state =>
        method === 'remote_connection' ? {...state, devices: [{id: 'plain', name: '旧手机'}]} : state);
      await new Promise(r => setTimeout(r, 1200));
      const row = document.querySelector('.remote-device[data-key="plain"]');
      const small = row.querySelectorAll('.remote-identity small');
      const height = row.getBoundingClientRect().height;
      NXDemo.call = real;
      return small.length === 0 && height === 36;
    }'''),
    ('remote/motion-is-quiet-when-reduced', 'open=remote', r'''async () => {
      const expand = document.querySelector('.remote-routes');
      const dot = document.querySelector('.segment-dot');
      const actions = document.querySelector('.remote-qr-card');
      return getComputedStyle(expand).transitionDuration.split(',').every(value => parseFloat(value) < 0.002)
        && parseFloat(getComputedStyle(actions).animationDuration) < 0.002
        && getComputedStyle(dot).animationName === 'none';
    }'''),
]

FIT = """() => {
  const rect = selector => {
    const node = document.querySelector(selector);
    if (!node) return null;
    const box = node.getBoundingClientRect();
    return {left:box.left,top:box.top,right:box.right,bottom:box.bottom,width:box.width,height:box.height};
  };
  const body=document.querySelector('.remote-body');
  return {app:rect('#app'),radius:getComputedStyle(document.querySelector('#app')).borderRadius,
    overflow:body.scrollWidth-body.clientWidth,card:rect('.remote-qr-card'),slot:rect('.remote-qr-slot'),
    rows:['.remote-routes','.remote-stage','.remote-bar'].map(rect)};
}"""


def panel_fits(metrics, width, height):
    return (metrics['overflow'] <= 0
            and all(abs(row['width']-(width-28)) < .5 and abs(row['left']-14) < .5
                    and row['bottom'] <= height for row in metrics['rows'])
            and metrics['rows'][0]['height'] == 36 and metrics['rows'][-1]['height'] == 36
            and abs(metrics['rows'][-1]['top'] - metrics['card']['bottom'] - 10) < .5
            and metrics['card']['width'] == metrics['card']['height'] == 176
            and metrics['slot']['width'] == metrics['slot']['height'] == 152)


GEOMETRY = r"""() => {
  const body=document.querySelector('.remote-body');
  const selectors=['.sheet-head','.sheet-head h2','.remote-power','.remote-body','.remote-routes','.remote-qr-card','.remote-qr-meta',
    '.remote-qr-timer','.remote-refresh-btn','.remote-bar','.remote-address','#remote-devices-title','.remote-device-list','.remote-device'];
  const initial=new Map();
  let frames=0, delta=0, stopped=false, worst='';
  function check(label,values){
    if(!initial.has(label))initial.set(label,values);
    values.forEach((value,i)=>{
      const diff=Math.abs(value-initial.get(label)[i]);
      if(diff>delta){delta=diff;worst=label+'['+i+'] '+initial.get(label)[i]+' -> '+value;}
    });
  }
  function sample(){
    if(stopped)return;
    frames++;
    check('scroll',[body.scrollTop,body.scrollHeight,body.clientHeight,body.scrollWidth]);
    for(const selector of selectors){
      const node=document.querySelector(selector);
      if(!node)continue;
      const {x,y,width,height}=node.getBoundingClientRect();
      // The list alone loses a row on removal.
      check(selector,selector==='.remote-device-list'?[x,y,width]:[x,y,width,height]);
    }
    requestAnimationFrame(sample);
  }
  sample();
  window.finishGeometry=()=>{stopped=true;return {frames,delta,worst};};
}"""


def pairing_link_and_device_cap(browser, out):
    page = browser.new_page(viewport=dict(width=360,height=560), device_scale_factor=2,
                            reduced_motion='reduce')
    try:
        page.set_content(demo_html('open=remote&appearance=light'))
        page.wait_for_selector('.remote-qr-image')
        page.evaluate('''() => {
          window.copied = [];
          Object.defineProperty(navigator, 'clipboard', {configurable:true,
            value:{writeText:async value=>copied.push(value)}});
        }''')
        assert page.locator('.remote-pair-link,[data-action=remote-copy-pair]').count()==0
        copy = page.locator('[data-action=remote-copy]')
        copy.click()
        assert page.evaluate('copied') == [
            'https://remote.example.invalid/#pair=demo-pair-ticket&k=demo-slot-key']
        page.evaluate("NXDemo.simulate('expire-pair')")
        page.wait_for_selector('.remote-qr-card[data-expired=true]')
        assert copy.is_disabled()
        page.evaluate("NXDemo.simulate('drop-pair')")
        page.wait_for_timeout(1200)
        assert copy.is_disabled()
        assert len(page.evaluate('copied')) == 1

        page.evaluate('''() => {
          const real = NXDemo.call;
          let count = 10;
          NXDemo.call = async (method, action, payload) => {
            const result = await real(method, action, payload);
            if (method !== 'remote_connection') return result;
            if (action === 'revoke') count--;
            return {...result, pair: null,
              relay_url:'https://relay.example.com', routes:{...result.routes, relay:'ready'},
              relayDeviceLimit:count===10 ? 10 : null,
              devices:Array.from({length:count}, (_, i)=>({id:'phone-'+i, name:'iPhone '+(i+1),mode:'relay'}))};
          };
        }''')
        page.click('[data-action=remote-mode][data-value=relay]')
        cap = page.locator('.remote-qr-card .remote-qr-overlay')
        assert cap.get_by_text('已达中继设备上限').is_visible()
        assert cap.get_by_text('最多连接 10 台设备。移除一台后可继续配对。').is_visible()
        assert not page.get_by_text('生成配对码',exact=True).count()
        assert not copy.count()
        page.screenshot(path=str(out/'relay-device-cap.png'))
        cap.get_by_role('button',name='管理设备').click()
        assert page.locator('#remote-devices-title').evaluate('(el)=>el===document.activeElement')
        page.locator('[data-action=remote-revoke]').first.click()
        page.locator('[data-action=remote-confirm]').click()
        page.get_by_role('button',name='生成二维码').wait_for()
    finally:
        page.close()


def check_geometry(page):
    result = page.evaluate('finishGeometry()')
    assert result['frames'] > 2 and result['delta'] <= .5, result


def main(browser_path: Path, output: Path) -> int:
    results = []
    cases = [(name, query, '') + tuple(rest) if len(rest) == 1 else (name, query) + tuple(rest)
             for name, query, *rest in CASES]
    output.parent.mkdir(parents=True, exist_ok=True)
    with browser_session(browser_path) as engine:
        pairing_link_and_device_cap(engine, output.parent)
        for palette in ('light', 'dark'):
            connection_checks(engine,palette)
            connection_checks(engine,palette,"solid")
            if os.getenv('NX_RELAY_SHOTS'):
                page = engine.new_page(viewport=dict(width=360,height=560),device_scale_factor=2,
                                       color_scheme=palette,reduced_motion='reduce')
                page.set_content(demo_html('open=remote&appearance='+palette))
                page.wait_for_selector('.remote-qr-image')
                page.click('[data-value="relay"]')
                configure_cloud(page)

                page.wait_for_selector('.remote-qr-image')
                page.wait_for_timeout(350)
                widths=page.locator('.remote-routes button').evaluate_all(
                    '(bs)=>bs.map(b=>[b.getBoundingClientRect().width,b.scrollWidth,b.clientWidth])')
                assert len(widths)==3 and all(scroll<=client for _,scroll,client in widths),widths
                page.screenshot(path=Path(os.environ['NX_RELAY_SHOTS'])/f'remote-relay-{palette}.png')
                page.close()
            if os.getenv('NX_SCREENSHOTS'):
                page = engine.new_page(viewport={'width': 360, 'height': 560}, device_scale_factor=1.75,
                                       color_scheme=palette, reduced_motion='reduce')
                page.set_content(demo_html('open=remote&appearance=' + palette))
                page.wait_for_function('window.NX_CASE_READY')
                page.wait_for_selector('.remote-qr-image')
                page.click('[data-value="relay"]')
                configure_cloud(page)
                page.wait_for_selector('.remote-qr-image')
                page.wait_for_timeout(350)
                bounds = lambda: [page.locator(sel).bounding_box() for sel in
                                  ('.remote-body','.remote-routes','.remote-qr-card','.remote-qr-meta','.remote-bar','#remote-devices-title','.remote-device-list')]
                page.locator('.remote-power').focus()
                before = bounds()
                page.screenshot(path=Path(os.environ['NX_SCREENSHOTS'])/f'desktop-qr-{palette}.png')
                page.evaluate("""async()=>{
                  const call=NXDemo.call;
                  NXDemo.call=async(method,...args)=>{
                    const result=await call(method,...args);
                    if(method==='remote_connection')Object.assign(result,{
                      pending:args[0]==='deny'?[]:[{id:'482910',ip:'云中继',ua:'鸿蒙手机'}]});
                    if(args[0]==='deny')NXDemo.call=call;
                    return result;
                  };
                  await NXPreview.refresh();
                }""")
                page.wait_for_selector('[data-action="remote-allow"]',timeout=4000)
                assert page.locator('[data-action="remote-deny"]').is_visible()
                assert '云中继 · 鸿蒙手机' in page.locator('.remote-pin-source').inner_text()
                assert not page.locator('.remote-body input[type=checkbox]').count()
                assert before==bounds(),(before,bounds())
                page.screenshot(path=Path(os.environ['NX_SCREENSHOTS'])/f'desktop-pending-inplace-{palette}.png')
                assert page.locator('.remote-pin-code').inner_text() == '482 910'
                assert page.evaluate('document.activeElement.dataset.action') == 'remote-toggle'
                page.focus('[data-action=remote-deny]')
                page.keyboard.press('Tab')
                assert page.evaluate('document.activeElement.dataset.action') == 'remote-allow'
                page.keyboard.press('Tab')
                assert not page.evaluate("!!document.activeElement.closest('.remote-confirmation')")
                page.click('[data-action=remote-deny]')
                page.wait_for_selector('.remote-confirmation',state='detached')
                assert before==bounds()
                print(palette,'QR/pending/QR delta 0px')
                page.close()
            for name, query, setup, script in cases:
                reduced = 'reduce' if 'motion-is-quiet' in name else 'no-preference'
                narrow = 'relay-configuration' in name
                context = engine.new_context(viewport={'width': 360 if narrow else 520, 'height': 700},
                                             device_scale_factor=2 if narrow else 1,
                                             color_scheme=palette, reduced_motion=reduced)
                context.grant_permissions(['clipboard-read', 'clipboard-write'])
                page = context.new_page()
                errors: list[str] = []
                page.on('pageerror', lambda error: errors.append(str(error)))
                passed = False
                try:
                    page.set_content(demo_html(query + '&appearance=' + palette))
                    page.wait_for_function('window.NX_CASE_READY', timeout=6000)
                    page.evaluate('async () => { await NXPreview.refresh(); }')
                    page.wait_for_selector('.remote-qr-image', timeout=3000)
                    track = name.startswith(('remote/qr-failure-', 'remote/expired-code-'))
                    if track:
                        page.wait_for_timeout(350)
                        page.evaluate(GEOMETRY)
                    if setup:
                        page.evaluate('async () => { ' + setup + '; }')
                        page.wait_for_timeout(220)
                    passed = page.evaluate('() => Promise.race([Promise.resolve().then(() => (' + script + ')()),'
                                           'new Promise((_, reject) => setTimeout(() => reject(new Error('
                                           '"断言超时")), 9000))])') is True
                    if track:
                        page.wait_for_timeout(120)
                        check_geometry(page)
                except Exception as error:  # noqa: BLE001 - the report carries the reason
                    errors.append(str(error).splitlines()[0])
                results.append({'name': name, 'appearance': palette, 'passed': passed and not errors,
                                'errors': errors})
                context.close()
            page = engine.new_page(viewport={'width': 312, 'height': 458},
                                   color_scheme=palette, reduced_motion='reduce')
            errors = []
            try:
                page.set_default_timeout(4000)
                page.set_content(demo_html('open=remote&private=manual&material=glass&appearance=' + palette))
                page.wait_for_selector('.remote-qr-image')
                refresh = page.locator('.remote-refresh-btn')
                refresh.hover()
                for hovered in (True, False):
                    if not hovered:
                        refresh.click()
                        page.mouse.move(2, 2)
                        page.wait_for_timeout(350)
                    assert refresh.evaluate("""(b,hovered)=>{
                      const r=b.getBoundingClientRect(), i=b.querySelector('span').getBoundingClientRect();
                      const style=getComputedStyle(b);
                      return Math.abs(r.x+r.width/2-i.x-i.width/2)<=.5
                        && Math.abs(r.y+r.height/2-i.y-i.height/2)<=.5
                        && style.boxShadow==='none' && b.matches(':hover')===hovered
                        && (hovered || style.backgroundColor==='rgba(0, 0, 0, 0)');
                    }""", hovered), 'refresh geometry or shadow'
                page.wait_for_timeout(350)
                page.click('[data-value=relay]')
                configure_cloud(page)
                page.wait_for_selector('.remote-qr-image')
                # Navigation replaces the sheet. Measure the mounted scan page.
                page.wait_for_timeout(350)
                page.evaluate(GEOMETRY)
                page.evaluate("""()=>Object.defineProperty(navigator,'clipboard',{
                    value:{writeText:async()=>{}},configurable:true})""")
                for mode in ('wifi','tailscale','relay'):
                    page.click(f'[data-action=remote-mode][data-value={mode}]')
                    page.wait_for_selector('.remote-qr-image')
                    page.wait_for_timeout(320)
                before = page.locator('[data-remote-seconds]').inner_text()
                page.click('.remote-address')
                page.wait_for_selector('.remote-address.has-feedback')
                page.wait_for_selector('.remote-address.has-feedback',state='detached')
                assert before != page.locator('[data-remote-seconds]').inner_text()
                check_geometry(page)
                page.locator('.remote-device').last.scroll_into_view_if_needed()
                page.wait_for_timeout(200)
                page.evaluate(GEOMETRY)
                page.locator('[data-action=remote-rename]').first.click()
                page.fill('#remote-name','')
                page.click('[data-action=remote-save]')
                page.wait_for_selector('.status-notification')
                page.click('.status-dismiss:visible')
                page.wait_for_selector('.status-notification',state='hidden')
                page.fill('#remote-name','测试设备')
                page.click('[data-action=remote-save]')
                page.wait_for_selector('.status-notification:has-text("设备名称已更新")')
                page.click('.status-dismiss:visible')
                page.wait_for_selector('.status-notification',state='hidden')
                page.locator('[data-action=remote-revoke]').first.click()
                page.click('[data-action=remote-cancel]')
                back = page.locator('.sheet-head button').first
                back.focus()
                assert back.evaluate("b=>getComputedStyle(b).outlineStyle==='none'"), 'pointer ring'
                page.keyboard.press('Tab')
                page.keyboard.press('Shift+Tab')
                assert back.evaluate("b=>b.matches(':focus-visible') && getComputedStyle(b).outlineStyle==='solid'"), 'keyboard ring'
                page.locator('[data-action=remote-revoke]').first.click()
                page.click('[data-action=remote-confirm]')
                page.wait_for_selector('.status-notification')
                page.wait_for_timeout(350)
                assert page.evaluate("""()=>{
                  const toast=document.querySelector('.status-notification');
                  const css=toast&&getComputedStyle(toast);
                  return css?.backgroundColor.startsWith('rgba(')&&css.backdropFilter==='blur(20px) saturate(1.6)'
                    && document.querySelector('#sheet').getBoundingClientRect().bottom-toast.getBoundingClientRect().bottom===16;
                }"""), 'notification material and bottom inset'
                page.wait_for_selector('.status-notification',state='hidden',timeout=6500)
                check_geometry(page)
                back.click()
                page.wait_for_selector('.remote-body',state='hidden')
            except Exception as error:
                errors.append(str(error))
            finally:
                page.close()
            results.append({'name': 'remote/notification-and-focus', 'appearance': palette,
                            'passed': not errors, 'errors': errors})
            for width, height in ((311, 455), (312, 458)):
                context = engine.new_context(viewport={'width': width, 'height': height},
                                             color_scheme=palette, reduced_motion='reduce')
                page = context.new_page()
                errors = []
                page.on('pageerror', lambda error: errors.append(str(error)))
                passed = False
                try:
                    page.set_content(demo_html('open=remote&appearance=' + palette))
                    page.wait_for_function('window.NX_CASE_READY', timeout=6000)
                    page.evaluate('async () => { await NXPreview.refresh(); }')
                    page.wait_for_selector('.remote-qr-image', timeout=3000)
                    page.click('[data-value="relay"]')
                    configure_cloud(page)
                    page.wait_for_function(
                        "document.querySelector('.remote-address')?.title.startsWith('https://relay.example.com/h/')",
                        timeout=3000)
                    page.wait_for_timeout(120)
                    demo = page.evaluate(FIT)
                    page.evaluate("""() => {
                      document.body.className = 'live';
                      const app = document.querySelector('#app');
                      app.style.removeProperty('width');
                      app.style.removeProperty('height');
                    }""")
                    page.wait_for_timeout(60)
                    live = page.evaluate(FIT)
                    passed = (panel_fits(demo, width, height) and panel_fits(live, width, height)
                              and abs(demo['app']['width'] - min(312, width)) < .5
                              and abs(demo['app']['height'] - min(458, height)) < .5
                              and abs(live['app']['width'] - width) < .5
                              and abs(live['app']['height'] - height) < .5
                              and demo['radius'] == '16px')
                    if not passed:
                        errors.append(json.dumps({'demo': demo, 'live': live}, ensure_ascii=False))
                except Exception as error:  # noqa: BLE001 - the report carries the reason
                    errors.append(str(error).splitlines()[0])
                results.append({'name': f'remote/panel-fit-{width}x{height}', 'appearance': palette,
                                'passed': passed and not errors, 'errors': errors})
                context.close()
    failed = [row for row in results if not row['passed']]
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(results, ensure_ascii=False, indent=2), encoding='utf-8')
    print('Remote page:', len(results) - len(failed), '/', len(results))
    for row in failed:
        print(row['name'], row['appearance'], row['errors'])
    return int(bool(failed))


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--browser', required=True, type=Path)
    parser.add_argument('--output', type=Path, default=ROOT / 'docs/validation/ui-remote-tests.json')
    arguments = parser.parse_args()
    raise SystemExit(main(arguments.browser.resolve(), arguments.output))
