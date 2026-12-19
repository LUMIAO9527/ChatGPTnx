"""Render only the synthetic device section in an offline, headless page."""
from pathlib import Path
from playwright.sync_api import sync_playwright
root=Path(__file__).resolve().parents[1]
ui=root/'src/ui'
with sync_playwright() as pw:
    browser=pw.chromium.launch(channel='chrome',headless=True,args=['--disable-background-networking','--disable-sync','--disable-gpu','--disable-extensions','--no-first-run','--host-resolver-rules=MAP * ~NOTFOUND'])
    ctx=browser.new_context(offline=True,service_workers='block',viewport={'width':344,'height':168},device_scale_factor=2)
    requests=[]
    ctx.on('request',lambda req:requests.append(req.resource_type))
    page=ctx.new_page()
    page.on('pageerror',lambda e: print(e))
    page.set_content('<main class="sheet" data-page="remote" style="padding:16px;background:#eef2f7;color:#202936;font-family:Microsoft YaHei;height:100%"></main>')
    for name in ['tokens.css','common.css','remote.css']:
        page.add_style_tag(path=ui/name)
    page.evaluate('window.NX_CONFIG={list_page_size:5}')
    for name in ['components.js','views/remote.js']:
        page.add_script_tag(path=ui/name)
    page.evaluate("""() => {
      window.messages=[];
      window.response={enabled:true,deviceManagementReady:true,desktop:'connected',routes:{},devices:[{id:'fake',mode:'wifi',name:'iPad',live:true}],stopSave:'pending',error:'共享已停止，但停止状态尚未保存'};
      window.root=document.querySelector('main');
      window.fake={api:async()=>({...response}),notify:m=>messages.push(m),active:()=>true,
        render:()=>{const t=document.createElement('template');t.innerHTML=NXRemote.view().body;root.replaceChildren(t.content.querySelector('.remote-devices'))}};
      return NXRemote.handle({dataset:{action:'remote-stop'}},fake,root)
    }""")
    for state,count in [('pending',1),('backup',0),('',0),('pending',1),('',0)]:
        if state!='pending' or page.evaluate("response.stopSave")!='pending':
            page.evaluate("s=>{response.stopSave=s;response.error='';return NXRemote.tick(fake,root)}",state)
        n=page.locator('[role=status]').count()
        print(state or 'saved','inline',n,'notifications',page.evaluate('messages.length'))
        assert n==count and not page.evaluate('messages')
        assert page.locator('main').inner_text().count('尚未保存')==count
        page.wait_for_timeout(300)
        page.screenshot(path=root/('state-'+(state or 'saved')+'.png'))
    print('network attempts',len(requests))
    assert not requests
    browser.close()
