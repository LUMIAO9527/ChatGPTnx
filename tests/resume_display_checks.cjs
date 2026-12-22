/* Offline history display/navigation fixtures; all browser requests are blocked. */
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const {chromium} = require(process.env.PLAYWRIGHT_MODULE || 'playwright');
const root = path.resolve(__dirname, '..');
const output = process.env.NX_TEST_OUTPUT || path.join(root, '_wip', 'hardening-ui');
fs.mkdirSync(output, {recursive:true});

(async()=>{
  const browser = await chromium.launch({executablePath:process.argv[2],headless:true});
  const results=[];
  try {
    const context=await browser.newContext({viewport:{width:520,height:690}});
    await context.route('**/*',route=>route.abort());
    const page=await context.newPage(),errors=[];
    page.on('pageerror',error=>errors.push(error.message));
    const html=fs.readFileSync(path.join(root,'_wip/build/resources/demo.html'),'utf8');
    async function load(scenario,appearance){
      await page.goto('about:blank');
      await page.setContent(html.replaceAll('location.search',JSON.stringify('?open=resume&scenario='+scenario+'&appearance='+appearance)));
      await page.waitForFunction(()=>window.NX_CASE_READY===true);
      await page.waitForSelector('[data-disclosure="resume-history"][open] .resume-inline-row');
      await page.evaluate(()=>NXMotion.setEnabled(false));
    }
    async function check(name,fn){
      await fn();results.push({name,passed:true});
    }
    for(const appearance of ['light','dark']){
      const name=test=>appearance+'/'+test;
      await load('resume-subagent-history',appearance);
      await check(name('orca-retry-only-before-dispatch'),async()=>{
        await page.evaluate(async()=>{
          const call=NXDemo.call;
          const [session]=await call('get_resume_details');
          const items=['orca_cli_missing','owned_by_orca_native','orca_unconfirmed','orca_chat_queued']
            .map((reason,index)=>({...session.items[0],is_subagent:false,reason,title:reason,
              state:['blocked','blocked','failed','sent'][index],note:index===3?'消息正在排队':reason,retry_action:index===0?'retry':null}));
          NXDemo.call=(method,...args)=>method==='get_resume_details'?[{...session,phase:'failed',items}]:call(method,...args);
          await NXPreview.refresh();
        });
        const enabled=page.locator('[data-action="retry-resume-task"]');
        assert.equal(await enabled.count(),1);
        assert((await enabled.getAttribute('aria-label')).includes('orca_cli_missing'));
        assert((await page.locator('.resume-inline-list').innerText()).includes('消息正在排队'));
      });
      await load('resume-subagent-history',appearance);
      await check(name('compact-progress-and-retained-task-history'),async()=>{
        assert((await page.locator('[data-disclosure="resume-history"] > summary').innerText()).includes('6 条'));
        assert.equal(await page.locator('.resume-session-stats').count(),0);
        assert.equal(await page.locator('.resume-inline-row').count(),5);
        await page.locator('.resume-inline-tools').scrollIntoViewIfNeeded();
        const before=await page.locator('.resume-inline-list').boundingBox();
        await page.locator('[data-action="resume-page"][data-value="next"]').click();
        assert.equal(await page.locator('.resume-inline-row').count(),1);
        assert.deepEqual(await page.locator('.resume-inline-list').boundingBox(),before);
        await page.locator('[data-action="resume-page"][data-value="prev"]').click();
      });
      await check(name('children-retain-history-and-no-retry'),async()=>{
        const children=page.locator('.is-subagent');
        assert.equal(await children.count(),4);
        assert((await children.locator('.resume-inline-title').allTextContents()).every(text=>text.startsWith('后台子任务：')));
        assert((await children.nth(0).locator('.resume-inline-reason').getAttribute('title')).includes('该回合已处理，未重复操作'));
        assert((await children.nth(3).locator('.resume-inline-reason').getAttribute('title')).includes('结果未确认；已停止自动接续，请查看原任务'));
        assert.equal(await children.locator('[data-action="retry-resume-task"]').count(),0);
      });
      await page.evaluate(()=>{
        const call=NXDemo.call;window.resumeNavigationCalls=[];
        NXDemo.call=async(method,...args)=>{
          if(method==='open_resume_task')window.resumeNavigationCalls.push(args[0]);
          return call(method,...args);
        };
      });
      await check(name('child-opens-confirmed-main-task'),async()=>{
        const button=page.locator('.is-subagent .resume-inline-task').first();
        assert((await button.getAttribute('aria-label')).includes('打开所属主任务：整理研究资料'));
        await button.click();
        await page.waitForFunction(()=>window.resumeNavigationCalls.length===1);
        assert.deepEqual(await page.evaluate(()=>window.resumeNavigationCalls),['67cc833f-6330-5bae-a638-9232b5ddfa21']);
      });
      await check(name('unknown-main-task-disables-navigation'),async()=>{
        const button=page.locator('.is-subagent .resume-inline-task').nth(2);
        assert.equal(await button.isDisabled(),true);
        assert.equal(await button.getAttribute('data-action'),null);
        assert.equal(await button.getAttribute('data-value'),null);
        assert.equal(await button.getAttribute('title'),'所属主任务未确认');
        await button.evaluate(element=>element.click());
        assert.equal(await page.evaluate(()=>window.resumeNavigationCalls.length),1);
      });
      await check(name('ordinary-task-keeps-own-navigation'),async()=>{
        await page.locator('[data-action="resume-page"][data-value="next"]').click();
        const button=page.locator('.resume-inline-row:not(.is-subagent) .resume-inline-task').first();
        assert.equal(await button.getAttribute('title'),null);
        assert.equal(await button.locator('.resume-inline-title').getAttribute('title'),await button.locator('.resume-inline-title').textContent());
        await button.click();
        await page.waitForFunction(()=>window.resumeNavigationCalls.length===2);
        assert.equal(await page.evaluate(()=>window.resumeNavigationCalls[1]),'ea10a953-d3a4-53b9-b010-6361794c2a22');
        await page.locator('[data-action="resume-page"][data-value="prev"]').click();
      });
      await load('resume-subagent-history',appearance);
      await check(name('compact-panel-contains-titles'),async()=>{
        assert.equal(await page.evaluate(()=>{
          const body=document.querySelector('.sheet-body');
          const copy=[...document.querySelectorAll('.resume-inline-task')];
          const rect=element=>element.getBoundingClientRect();
          return NXPreview.info().width===NX_CONFIG.sizes.home[0]&&NXPreview.info().height===NX_CONFIG.sizes.home[1]
            &&body.scrollWidth<=body.clientWidth+1
            &&copy.length>0
            &&copy.every(element=>rect(element).width>0&&[...element.children].every(child=>rect(child).right<=rect(element).right+1))
            &&[...document.querySelectorAll('.is-subagent .resume-inline-title')].every(element=>getComputedStyle(element).textOverflow==='ellipsis');
        }),true);
      });
      await page.locator('.is-subagent .resume-inline-task').first().scrollIntoViewIfNeeded();
      await page.locator('#app').screenshot({path:path.join(output,'resume-subagent-'+appearance+'.png')});
      await check(name('child-cannot-inherit-manual-retry'),async()=>{
        await page.evaluate(async()=>{
          const call=NXDemo.call,details=await call('get_resume_details');
          details[0].items[0].state='failed';details[0].items[0].note='等待桌面连接恢复';
          NXDemo.call=(method,...args)=>method==='get_resume_details'?structuredClone(details):call(method,...args);
          await NXPreview.refresh();
        });
        assert.equal(await page.locator('.is-subagent [data-action="retry-resume-task"]').count(),0);
        assert((await page.locator('.is-subagent .resume-inline-reason').first().getAttribute('title')).includes('等待桌面连接恢复'));
      });
      await check(name('newly-skipped-child-has-specific-reason'),async()=>{
        await page.evaluate(async()=>{
          const call=NXDemo.call,details=await call('get_resume_details');
          details[0].items[0].state='skipped';details[0].items[0].note='后台子任务，不单独接续';
          NXDemo.call=(method,...args)=>method==='get_resume_details'?structuredClone(details):call(method,...args);
          await NXPreview.refresh();
        });
        assert((await page.locator('.is-subagent .resume-inline-reason').first().getAttribute('title')).includes('后台子任务，不单独接续'));
        assert.equal(await page.locator('.is-subagent [data-action="retry-resume-task"]').count(),0);
      });
      await load('resume-bridge-unavailable',appearance);
      await check(name('unavailable-bridge-has-no-retry'),async()=>{
        assert.equal(await page.locator('[data-action="retry-resume-task"]').count(),0);
        assert.equal(await page.locator('.resume-subagent-note').count(),0);
      });
      await check(name('waiting-reason-visible-without-opening-tooltip'),async()=>{
        await page.evaluate(async()=>{
          const call=NXDemo.call,details=await call('get_resume_details');
          details[0].items[0].state='waiting';
          details[0].items[0].note='等待桌面连接恢复';
          NXDemo.call=(method,...args)=>method==='get_resume_details'?structuredClone(details):call(method,...args);
          await NXPreview.refresh();
        });
        const reason=page.locator('.resume-inline-reason').first();
        assert.equal(await reason.innerText(),'等待桌面连接恢复');
        assert.equal(await reason.isVisible(),true);
        assert(await reason.evaluate(element=>{
          const row=element.closest('.resume-inline-row').getBoundingClientRect(),box=element.getBoundingClientRect();
          return box.bottom<=row.bottom&&box.top>=row.top&&box.right<=row.right;
        }));
        await page.locator('#app').screenshot({path:path.join(output,'resume-waiting-'+appearance+'.png')});
      });
    }
    assert.deepEqual(errors,[]);
    fs.writeFileSync(path.join(output,'resume-display-results.json'),JSON.stringify(results,null,2));
    console.log(`Resume display checks: ${results.length}/${results.length} passed (light and dark).`);
  } finally {await browser.close();}
})().catch(error=>{console.error(error);process.exitCode=1;});
