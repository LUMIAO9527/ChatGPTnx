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

CASES = [
    ('remote/approval-in-place-and-stop', 'open=remote', r'''async () => {
      const real=NXDemo.call, sizes=new Set(), wait=ms=>new Promise(r=>setTimeout(r,ms));
      let phase='pending',done=false;
      function sample(){
        const box=document.querySelector('.remote-qr-card').getBoundingClientRect();
        sizes.add([box.top,box.height,document.querySelector('.remote-session').offsetHeight].join('/'));
        if(!done)requestAnimationFrame(sample);
      }
      // Start at a stationary QR, after the initial page slide has finished.
      await wait(500);
      sample();
      NXDemo.call=async(method,action,payload)=>{
        const result=await real(method,action,payload);
        if(method!=='remote_connection')return result;
        if(action==='allow'&&payload.id==='12345678')phase='paired';
        if(action==='stop')phase='stopped';
        if(phase==='pending')result.pending=[{id:'12345678',ua:'iPhone'}];
        else {
          result.devices.push({id:'test',name:'iPhone'});
          result.pair=null;
          if(phase==='sharing')result.sharing={name:'iPhone',control:true,window:'Orca'};
        }
        return result;
      };
      await wait(1250);
      document.querySelector('[data-action="remote-allow"]').click();await wait(400);
      done=true;
      if(phase!=='paired'||sizes.size!==1)throw Error([...sizes].join(','));
      phase='sharing';await wait(1250);
      document.querySelector('.remote-sharing [data-action="remote-stop"]').click();await wait(250);
      return phase==='stopped'&&!document.querySelector('.remote-sharing');
    }'''),
    ('remote/no-per-app-approval', 'open=remote', r'''async () => {
      return !document.querySelector('.remote-apps,[data-action="remote-allow-app"]');
    }'''),
    ('remote/remember-explicit-route', 'open=remote', r'''async () => {
      const wait=()=>new Promise(resolve=>setTimeout(resolve,250));
      document.querySelector('[data-value="wifi"]').click();await wait();
      document.querySelector('.sheet-head [data-action="back"]').click();
      document.querySelector('#home [data-action="remote"]').click();await wait();
      return document.querySelector('.remote-qr-badge').textContent.includes('Wi-Fi');
    }'''),
    ('remote/retries-offline-relay-on-entry', 'open=remote', r'''async () => {
      const real=NXDemo.call, attempts=[];
      const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
      const offline={relay:'relay_offline',tailscale:'ready',wifi:'ready'};
      NXDemo.call=async(method,action,payload)=>{
        if(method!=='remote_connection') return real(method,action,payload);
        if(action==='pair'){
          attempts.push(payload.mode);
          await wait(200);
        }
        const result=await real(method,action,payload);
        return {...result,preferred_mode:'relay',pair:null,relay_url:'https://relay.example.com',registration:'demo',routes:offline};
      };
      document.querySelector('.sheet-head [data-action="back"]').click();
      document.querySelector('#home [data-action="remote"]').click();
      await wait(100);
      const connecting=document.querySelector('.remote-route-status').textContent.includes('正在连接中继');
      await wait(1500);
      return connecting && attempts.join(',')==='relay'
        && !!document.querySelector('.remote-route-actions [data-action="remote-pair"]');
    }'''),
    ('remote/relay-configuration-stable-every-frame','open=remote', r"""async () => {
      const heights=new Set(), wait=()=>new Promise(resolve=>setTimeout(resolve,180));
      let done=false;
      function sample(){
        const dimensions=['.remote-session','#remote-picker'].flatMap(sel=>{
          const e=document.querySelector(sel);
          return [e.offsetHeight,Math.round(e.getBoundingClientRect().height*devicePixelRatio)];
        });
        heights.add(dimensions.join('/'));
        if(!done)requestAnimationFrame(sample);
      }
      sample();
      document.querySelector('[data-value="relay"]').click();await wait();
      document.querySelector('#relay-url').value='https://relay.example.com';
      document.querySelector('[data-action="remote-configure-relay"]').click();await wait();

      const relay=document.querySelector('.remote-address-text').textContent==='https://relay.example.com/h/demo-host/demo-slot/'
        && Math.abs(document.querySelector('.remote-address').getBoundingClientRect().width
          -document.querySelector('.remote-qr-card').getBoundingClientRect().width)<.5;
      document.querySelector('[data-value="wifi"]').click();await wait();
      done=true;
      if(heights.size!==1)throw Error([...heights].join(','));
      return relay && document.querySelector('.remote-qr-badge').textContent.includes('Wi-Fi');
    }"""),
    ('remote/relay-address-settings-stay-reachable-with-pair', 'open=remote', r'''async () => {
      const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
      document.querySelector('[data-value="relay"]').click();await wait(120);
      document.querySelector('#relay-url').value='https://relay.example.com';
      document.querySelector('[data-action="remote-configure-relay"]').click();await wait(260);
      const before=document.querySelector('.remote-address-text').textContent;
      const settings=document.querySelector('#remote-trust [data-action="remote-config"]');
      if(!settings)return false;
      settings.click();await wait(60);
      const field=document.querySelector('#relay-url');
      const editing=!!field&&field.value==='https://relay.example.com';
      const label=document.querySelector('#remote-trust button')?.textContent.trim()==='中继设置';
      document.querySelector('[data-action="remote-cancel-config"]').click();await wait(80);
      return label && editing && before==='https://relay.example.com/h/demo-host/demo-slot/'
        && document.querySelector('.remote-address-text').textContent===before
        && !!document.querySelector('.remote-qr-image');
    }'''),
    ('remote/disabled-entry-falls-back-on-serve-failure', 'open=remote', r'''async () => {
      const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
      document.querySelector('.sheet-head [data-action="remote-toggle"]').click();
      await wait(150);
      document.querySelector('.sheet-head [data-action="back"]').click();
      const real=NXDemo.call, modes=[];
      NXDemo.call=async(method,action,payload)=>{
        const result=await real(method,action,payload);
        if(method!=='remote_connection' || action!=='pair') return result;
        modes.push(payload.mode);
        if(payload.mode==='tailscale') return {...result,pair:null,routes:{tailscale:'tailscale_offline',wifi:'ready'}};
        return result;
      };
      document.querySelector('#home [data-action="remote"]').click();
      await wait(500);
      NXDemo.call=real;
      return modes.join(',')==='tailscale,wifi' && !!document.querySelector('.remote-qr-image')
        && document.querySelector('.remote-qr-badge').textContent.includes('Wi-Fi');
    }'''),
    ('remote/slow-switch-close-reopen-prefers-available-lane', 'open=remote', r'''async () => {
      const real=NXDemo.call, calls=[];
      const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
      NXDemo.call=async(method,action,...args)=>{
        if(method!=='remote_connection') return real(method,action,...args);
        calls.push(action);
        if(action==='pair') await wait(120);
        const state=await real(method,action,...args);
        return {...state,routes:{tailscale:'tailscale_missing',wifi:'ready'}};
      };
      document.querySelector('[data-action="remote-mode"][data-value="wifi"]').click();
      document.querySelector('.sheet-head [data-action="back"]').click();
      document.querySelector('#home [data-action="remote"]').click();
      await wait(600);
      NXDemo.call=real;
      return calls.filter(x=>x!=='status').join(',')==='pair,close,enter,pair'
        && document.querySelector('.remote-qr-badge').textContent.includes('Wi-Fi')
        && document.querySelector('.remote-address-text').textContent==='https://remote.example.invalid/'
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
        const card=document.querySelector('.remote-session');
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
      document.querySelector('[data-action="remote-mode"][data-value="wifi"]').click();
      await wait(320);
      const reason=document.querySelector('.remote-route-status').innerText.includes('8767');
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
      if (qr() || !document.querySelector('[aria-label="恢复远程连接"]')) return false;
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
        && dots.length === 3 && dots[0].dataset.state==='off' && dots.slice(1).every(dot => dot.dataset.state === 'ready'
             && Math.abs(dot.getBoundingClientRect().width - 6) < .2)
        && buttons[1].getAttribute('aria-pressed') === 'true'
        && getComputedStyle(group, '::before').transitionDuration.includes('0.23s');
    }'''),
    ('remote/route-dot-reflects-each-lane', 'open=remote&scenario=no-relay', r'''async () => {
      const dots = [...document.querySelectorAll('.remote-routes .segment-dot')].map(dot => dot.dataset.state);
      return dots.length === 3 && dots.every(state => ['ready', 'checking', 'off'].includes(state));
    }'''),
    ('remote/abnormal-route-can-be-rechecked', 'open=remote', r'''async () => {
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
      const height = () => document.querySelector('.remote-session').offsetHeight;
      const before = height();
      document.querySelector('[data-action="remote-mode"][data-value="wifi"]').click();
      const loading = height();
      await new Promise(r => setTimeout(r, 80));
      return before === loading && loading === height() && document.querySelector('.remote-qr-badge').textContent.includes('Wi-Fi')
        && document.querySelector('#remote-trust').textContent.includes('HTTP 明文')
        && document.querySelector('.remote-address-text').textContent==='https://remote.example.invalid/'
        && Math.abs(document.querySelector('.remote-address').getBoundingClientRect().width
          -document.querySelector('.remote-qr-card').getBoundingClientRect().width)<.5;
    }'''),
    ('remote/qr-card-has-badge-quiet-zone-and-frame', 'open=remote',
     r'''async () => {
      const card = document.querySelector('.remote-qr-card');
      const slot = card.querySelector('.remote-qr-slot');
      const address = document.querySelector('.remote-address');
      const stage = document.querySelector('.remote-stage');
      const pair = document.querySelector('.remote-pair-content');
      const style = getComputedStyle(card);
      const cardBox = card.getBoundingClientRect();
      const slotBox = slot.getBoundingClientRect();
      const paddingTop = parseFloat(style.paddingTop);
      const paddingX = parseFloat(style.paddingLeft);
      const border = parseFloat(style.borderLeftWidth);
      const slotFills = Math.abs(slotBox.width - (cardBox.width - 2 * border - 2 * paddingX)) < .5;
      const quietBalanced = Math.abs((slotBox.left - cardBox.left) - (border + paddingX)) < .5
        && Math.abs((cardBox.right - slotBox.right) - (border + paddingX)) < .5;
      const corners = node => ['TopLeft','TopRight','BottomLeft','BottomRight'].map(corner => getComputedStyle(node)['border'+corner+'Radius']);
      const radius = corners(card);
      return !!card.querySelector('.remote-qr-badge') && card.querySelector('.remote-qr-badge').textContent.includes('Tailscale')
        && style.borderTopLeftRadius === '14px' && style.borderTopColor === 'rgb(82, 86, 99)'
        && radius.every(value => value === '14px')
        && corners(address).every((value, index) => value === radius[index])
        && Math.abs(paddingTop - 7) < .1
        && Math.abs(paddingX - 10) < .1
        && slotFills && quietBalanced
        && !!card.querySelector('.remote-qr-image')
        && Math.abs(slotBox.width - 166) < .5
        && cardBox.height < 240
        && Math.abs(stage.getBoundingClientRect().height - pair.getBoundingClientRect().height) < .5
        && !!card.querySelector('.remote-duration') && !!card.querySelector('.remote-duration [data-action="remote-pair"]')
        && !!card.querySelector('[data-remote-seconds]')
        && !document.querySelector('.remote-pair-tools')
        && Math.abs(address.getBoundingClientRect().width - cardBox.width) < .5
        && getComputedStyle(card.querySelector('.remote-qr-image')).animationName === 'none';
    }'''),
    ('remote/header-copy-single-line-and-icon-proportion', 'open=remote',
     r'''async () => {
      const desktop=document.querySelector('.remote-desktop');
      const copy=desktop.querySelector('.remote-copy');
      const hint=copy.querySelector('small');
      const mark=desktop.querySelector('.remote-mark');
      const icon=mark.querySelector('.icon');
      const range=document.createRange();range.selectNodeContents(hint);
      const lines=[...range.getClientRects()].filter(rect=>rect.width).length;
      const d=desktop.getBoundingClientRect(),m=mark.getBoundingClientRect(),c=copy.getBoundingClientRect();
      const radius=getComputedStyle(mark).borderTopLeftRadius;
      const round=radius==='50%'||Math.abs(parseFloat(radius)-m.width/2)<.5;
      return hint.textContent==='允许后可在手机端切号与远程控屏。' && lines===1
        && getComputedStyle(desktop).alignItems==='center'
        && Math.abs(m.width-40)<.5 && Math.abs(m.height-40)<.5 && round
        && Math.abs(icon.getBoundingClientRect().width-20)<.5
        && Math.abs(icon.getBoundingClientRect().height-20)<.5
        && Math.abs((m.top+m.height/2)-(c.top+c.height/2))<1
        && Math.abs(d.height-54)<.5;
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
      document.querySelector('[data-action="remote-mode"][data-value="wifi"]').click();
      for(let i=0;i<30&&!document.querySelector('.remote-qr-failed');i++)await wait(50);
      const slot=document.querySelector('.remote-qr-slot');
      const message=slot?.querySelector('.remote-qr-failed')?.textContent.trim();
      const failed=!!message&&!slot.querySelector('.remote-qr-image');
      const cardNode=document.querySelector('.remote-qr-card');
      const duration=cardNode.querySelector('.remote-duration');
      const refresh=duration.querySelector('[data-action="remote-pair"]');
      const enabled=!!refresh&&!refresh.disabled;
      const hiddenSeconds=cardNode.querySelector('[data-remote-seconds]');
      const countdownHidden=!hiddenSeconds||getComputedStyle(hiddenSeconds).display==='none';
      const gap=parseFloat(getComputedStyle(duration).columnGap||getComputedStyle(duration).gap||'0');
      const failedCard=cardNode.getBoundingClientRect();
      const refreshBox=refresh.getBoundingClientRect();
      const centered=Math.abs(refreshBox.left+refreshBox.width/2-(failedCard.left+failedCard.width/2))<1;
      refresh?.click();
      for(let i=0;i<30&&!document.querySelector('.remote-qr-image');i++)await wait(50);
      const recovered=!!document.querySelector('.remote-qr-image')&&!document.querySelector('.remote-qr-failed');
      const card=document.querySelector('.remote-qr-card').getBoundingClientRect();
      const recoveredSeconds=document.querySelector('.remote-qr-card [data-remote-seconds]');
      const countdownBack=!!recoveredSeconds&&getComputedStyle(recoveredSeconds).display!=='none'
        &&/^01:5[89]$|^02:00$/.test(recoveredSeconds.textContent);
      NXDemo.call=real;
      return message==='二维码生成失败，请刷新后重新扫码。' && failed && enabled
        && countdownHidden && gap>=6 && centered && Math.abs(card.height-failedCard.height)<.5
        && recovered && countdownBack && pairs.length===2 && pairs.join(',')==='wifi,wifi'
        && card.height>0 && Math.abs(document.querySelector('.remote-address').getBoundingClientRect().width-card.width)<.5;
    }'''),
    ('remote/address-box-copies-full-site-without-ticket', 'open=remote',
     'Object.defineProperty(navigator, "clipboard", {value: {writeText: async () => {}}, configurable: true});',
     r'''async () => {
      const wait=ms=>new Promise(r=>setTimeout(r,ms));
      await wait(60);
      const copied=[];
      Object.defineProperty(navigator,'clipboard',{configurable:true,
        value:{writeText:async value=>{copied.push(value);}}});
      const box=document.querySelector('.remote-address');
      const card=document.querySelector('.remote-qr-card');
      const shown=box.querySelector('.remote-address-text').textContent;
      const before=box.getBoundingClientRect().toJSON();
      const cardRect=card.getBoundingClientRect();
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
        && Math.abs(before.width-cardRect.width)<.5 && Math.abs(before.left-cardRect.left)<.5
        && before.top>=cardRect.bottom
        && copied.length===2 && copied.every(value=>value===shown&&!value.includes('#pair')&&!value.includes('k='))
        && showed && JSON.stringify(before)===JSON.stringify(during) && JSON.stringify(before)===JSON.stringify(after);
    }'''),
    ('remote/long-relay-address-fits-and-copies-whole-site-without-ticket', 'open=remote',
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
      for(let i=0;i<30&&document.querySelector('.remote-address-text')?.textContent!==expected;i++)await wait(50);
      const box=document.querySelector('.remote-address'),text=box.querySelector('.remote-address-text');
      const card=document.querySelector('.remote-qr-card'),body=document.querySelector('.sheet-body');
      const shown=text.textContent;
      const clipped=text.scrollWidth>text.clientWidth&&box.scrollWidth<=box.clientWidth+1
        && Math.abs(box.getBoundingClientRect().width-card.getBoundingClientRect().width)<.5
        && body.scrollWidth<=body.clientWidth+1;
      box.click();await wait(100);
      NXDemo.call=real;
      return shown===expected && clipped && box.title===expected
        && copied.length===1 && copied[0]===expected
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
        document.querySelector('.remote-duration [data-action="remote-pair"]').click();
        await wait(60);
        let box,text;
        for(let i=0;i<40;i++){
          box=document.querySelector('.remote-address');
          text=box?.querySelector('.remote-address-text')?.textContent;
          if(expected ? text===expected : box?.hasAttribute('data-empty')) break;
          await wait(25);
        }
        const label=box?.getAttribute('aria-label')||'';
        const title=box?.getAttribute('title')||'';
        const key=box?.dataset.key||'';
        const attrsOk=expected
          ? text===expected&&title===expected&&label==='复制网址 '+expected&&key===expected
            &&!title.includes('secret')&&!title.includes('token')&&!label.includes('secret')
            &&!text.includes('secret')&&!text.includes('token')&&!box.hasAttribute('data-empty')
          : text===''&&!box?.hasAttribute('title')&&label==='复制网址'&&key==='empty'&&box?.hasAttribute('data-empty');
        box?.click();await wait(40);
        box?.querySelector('.remote-address-copy')?.click();await wait(50);
        const clicksOk=expected
          ? copied.length===2&&copied.every(v=>v===expected&&!v.includes('secret')&&!v.includes('token')&&!v.includes('#pair'))
          : copied.length===0;
        if(!attrsOk||!clicksOk)failures.push(JSON.stringify({value,expected,text,label,title,key,copied:[...copied]}));
        if(expected)for(let i=0;i<40&&document.querySelector('.remote-address')?.classList.contains('has-feedback');i++)await wait(50);
      }
      NXDemo.call=real;
      if(failures.length)throw Error(failures.join(' | '));
      return true;
    }'''),
    ('remote/in-card-refresh-and-countdown-use-real-refresh-action', 'open=remote',
     r'''async () => {
      const wait=ms=>new Promise(r=>setTimeout(r,ms));
      await wait(80);
      const card=document.querySelector('.remote-qr-card');
      const duration=card.querySelector('.remote-duration');
      const seconds=card.querySelector('[data-remote-seconds]');
      const refresh=duration.querySelector('[data-action="remote-pair"]');
      if(!duration||!seconds||!refresh||seconds.textContent!=='02:00')return false;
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
      const overlay=document.querySelector('.remote-qr-card .remote-qr-refresh');
      const expired=document.querySelector('.remote-qr-card')?.dataset.expired==='true';
      overlay?.click();await wait(320);
      NXDemo.call=real;
      return !!renewed && calls.length>=2 && calls[0][0]==='tailscale'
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
      const duration = document.querySelector('.remote-duration');
      const card = document.querySelector('.remote-qr-card');
      NXDemo.call = real;
      return duration.dataset.warn === 'true' && card.dataset.warn === 'true'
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
      const overlay = card.querySelector('.remote-qr-expired');
      const shown = getComputedStyle(overlay).display === 'grid';
      const frosted = getComputedStyle(overlay).backdropFilter.includes('blur');
      const text = overlay.textContent;
      const copy = document.querySelector('[data-action="remote-copy"]');
      NXDemo.simulate('drop-pair');
      await NXPreview.refresh();
      await new Promise(r => setTimeout(r, 1200));
      const kept = document.querySelector('.remote-qr-card')?.dataset.expired === 'true';
      const refreshable = !document.querySelector('[data-action="remote-pair"]').disabled;
      return shown && frosted && text.includes('配对码已过期') && text.includes('点击刷新')
        && copy.disabled && kept && refreshable && document.querySelector('[data-remote-seconds]').textContent === '00:00';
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
      const open = document.querySelector('#remote-picker').offsetHeight > 200;
      const dock = document.querySelector('.status-dock:not([hidden]) .status-text');
      const notice = dock ? dock.textContent : '';
      const row = document.querySelector('.remote-device[data-key="watch"]');
      const highlighted = row && row.dataset.new === 'true';
      await new Promise(r => setTimeout(r, 2100));
      const cleared = document.querySelector('.remote-device[data-key="watch"]')?.dataset.new !== 'true';
      NXDemo.call = real;
      return open && notice === '已配对：手表' && highlighted && cleared
        && row.querySelector('.remote-identity small').textContent.includes('最近活跃 刚刚');
    }'''),
    ('remote/rename-and-remove-swap-inline', 'open=remote', r'''async () => {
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
      return renameMode && renamed && removeMode && back;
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
      return small.length === 0 && height <= 46;
    }'''),
    ('remote/motion-is-quiet-when-reduced', 'open=remote', r'''async () => {
      const expand = document.querySelector('#remote-picker');
      const dot = document.querySelector('.segment-dot');
      const actions = document.querySelector('.remote-device-actions');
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
  const hint = document.querySelector('.remote-desktop .remote-copy small');
  let hintLines = 0;
  if (hint) {
    const range = document.createRange();
    range.selectNodeContents(hint);
    hintLines = [...range.getClientRects()].filter(rect => rect.width).length;
  }
  return {app:rect('#app'),trust:rect('#remote-trust'),session:rect('.remote-session'),
    card:rect('.remote-qr-card'),address:rect('.remote-address'),slot:rect('.remote-qr-slot'),
    header:rect('.remote-desktop'),mark:rect('.remote-mark'),icon:rect('.remote-mark .icon'),
    headerCopy:rect('.remote-desktop .remote-copy'),hint:hint?.textContent||'',hintLines,
    radius:getComputedStyle(document.querySelector('#app')).borderTopLeftRadius,
    trustLabel:document.querySelector('#remote-trust button')?.textContent.trim()||''};
}"""


def panel_fits(metrics, width, height):
    mark, copy = metrics['mark'], metrics['headerCopy']
    return (metrics['app']['left'] >= -.5 and metrics['app']['top'] >= -.5
            and metrics['app']['right'] <= width + .5 and metrics['app']['bottom'] <= height + .5
            and metrics['trust']['bottom'] <= metrics['app']['bottom'] - 12
            and metrics['session']['bottom'] <= metrics['app']['bottom'] - 1
            and abs(metrics['slot']['width'] - 166) < .5
            and abs(metrics['card']['width'] - 188) < .5
            and metrics['card']['height'] < 240
            and abs((metrics['card']['width'] - metrics['slot']['width']) - 22) < 1
            and abs(metrics['address']['width'] - 188) < .5
            and abs(metrics['card']['width'] - metrics['address']['width']) < .5
            and abs(metrics['mark']['width'] - 40) < .5
            and abs(metrics['mark']['height'] - 40) < .5
            and abs(metrics['icon']['width'] - 20) < .5
            and abs((mark['top'] + mark['height'] / 2) - (copy['top'] + copy['height'] / 2)) < 1
            and abs(metrics['header']['height'] - 54) < .5
            and metrics['hint'] == '允许后可在手机端切号与远程控屏。'
            and metrics['hintLines'] == 1
            and metrics['trustLabel'] == '中继设置')


def main(browser_path: Path, output: Path) -> int:
    results = []
    cases = [(name, query, '') + tuple(rest) if len(rest) == 1 else (name, query) + tuple(rest)
             for name, query, *rest in CASES]
    with browser_session(browser_path) as engine:
        for palette in ('light', 'dark'):
            if os.getenv('NX_RELAY_SHOTS'):
                page = engine.new_page(viewport=dict(width=360,height=560),device_scale_factor=2,
                                       color_scheme=palette,reduced_motion='reduce')
                page.set_content(demo_html('open=remote&appearance='+palette))
                page.wait_for_selector('.remote-qr-image')
                page.click('[data-value="relay"]')
                page.fill('#relay-url','https://relay.example.com')
                page.click('[data-action="remote-configure-relay"]')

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
                page.fill('#relay-url','https://relay.example.com')
                page.click('[data-action="remote-configure-relay"]')
                page.wait_for_selector('.remote-qr-image')
                page.wait_for_timeout(350)
                bounds = lambda: [page.locator(sel).bounding_box() for sel in
                                  ('.remote-session','.remote-qr-card','.remote-qr-slot','.remote-address')]
                before = bounds()
                page.screenshot(path=Path(os.environ['NX_SCREENSHOTS'])/f'desktop-qr-{palette}.png')
                page.evaluate("""async()=>{
                  const call=NXDemo.call;
                  NXDemo.call=async(method,...args)=>{
                    const result=await call(method,...args);
                    if(method==='remote_connection')Object.assign(result,{
                      pending:args[0]==='deny'?[]:[{id:'a23c957b',ip:'云中继',ua:'鸿蒙手机'}]});
                    if(args[0]==='deny')NXDemo.call=call;
                    return result;
                  };
                  await NXPreview.refresh();
                }""")
                page.wait_for_selector('[data-action="remote-allow"]',timeout=4000)
                assert page.locator('[data-action="remote-deny"]').is_visible()
                assert '云中继 · 鸿蒙手机' in page.locator('.remote-confirm').inner_text()
                assert not page.locator('.remote-body input[type=checkbox]').count()
                assert before==bounds(),(before,bounds())
                page.screenshot(path=Path(os.environ['NX_SCREENSHOTS'])/f'desktop-pending-inplace-{palette}.png')
                page.click('[data-action="remote-deny"]')
                page.wait_for_selector('.remote-qr-image')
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
                    if setup:
                        page.evaluate('async () => { ' + setup + '; }')
                        page.wait_for_timeout(220)
                    passed = page.evaluate('() => Promise.race([Promise.resolve().then(() => (' + script + ')()),'
                                           'new Promise((_, reject) => setTimeout(() => reject(new Error('
                                           '"断言超时")), 9000))])') is True
                except Exception as error:  # noqa: BLE001 - the report carries the reason
                    errors.append(str(error).splitlines()[0])
                results.append({'name': name, 'appearance': palette, 'passed': passed and not errors,
                                'errors': errors})
                context.close()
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
                    page.fill('#relay-url', 'https://relay.example.com')
                    page.click('[data-action="remote-configure-relay"]')
                    page.wait_for_function(
                        "document.querySelector('.remote-address-text')?.textContent.startsWith('https://relay.example.com/h/')",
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
