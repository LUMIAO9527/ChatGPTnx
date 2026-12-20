/* Terminal continuation in the product surface: one disclosure line, one row
   vocabulary, and a home page that still hands over the baton without the
   desktop app. Offline demo data only; every request is blocked. */
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const {chromium} = require(process.env.PLAYWRIGHT_MODULE || 'playwright');
const root = path.resolve(__dirname, '..');
const output = process.env.NX_TEST_OUTPUT || path.join(root, '_wip', 'cli-lossless-resume');
fs.mkdirSync(output, {recursive:true});

(async()=>{
  const browser = await chromium.launch({executablePath:process.argv[2], headless:true});
  const results=[];
  try {
    const context=await browser.newContext({viewport:{width:520,height:690}});
    await context.route('**/*',route=>route.abort());
    const page=await context.newPage(),errors=[];
    page.on('pageerror',error=>errors.push(error.message));
    const html=fs.readFileSync(path.join(root,'_wip/build/resources/demo.html'),'utf8');
    async function load(query,{selector}= {}){
      await page.goto('about:blank');
      await page.setContent(html.replaceAll('location.search',JSON.stringify('?'+query)));
      await page.waitForFunction(()=>window.NX_CASE_READY===true);
      if(selector) await page.waitForSelector(selector);
      await page.evaluate(()=>NXMotion.setEnabled(false));
    }
    async function check(name,fn){
      await fn();results.push({name,passed:true});
    }
    for(const appearance of ['light','dark']){
      const name=test=>appearance+'/'+test;

      await load('scenario=chatgpt-off&appearance='+appearance,'.relay');
      await check(name('home-without-desktop-keeps-the-next-baton'),async()=>{
        const button=page.locator('.relay').first();
        assert.equal(await button.getAttribute('data-action'),'relay');
        assert.equal(await button.isEnabled(),true);
        assert((await button.innerText()).includes('下一棒'));
        assert.equal(await page.locator('[data-action="launch-chatgpt"]').count(),0);
        await button.click();
        await page.waitForSelector('#sheet:not([hidden])');
        assert.equal(await page.evaluate(()=>NXPreview.info().page),'confirm');
        assert((await page.locator('#sheet').innerText()).includes('下一棒，交给'));
        // The confirmation really offers the handover, not a launcher, and it
        // never promises to open a desktop that is not running.
        const scope=await page.locator('#sheet .note').first().innerText();
        assert.equal(scope,'桌面端未运行；只替换账号凭据，不打开 ChatGPT。');
        assert(!scope.includes('重启'));
        const confirm=page.locator('[data-action="execute-switch"]');
        assert.equal(await confirm.isEnabled(),true);
        assert((await confirm.innerText()).includes('开始接力'));
        await page.locator('#sheet .sheet-foot [data-action="back"]').click();
        await page.waitForFunction(()=>NXPreview.info().page==='home');
      });

      await load('open=settings&appearance='+appearance,'[data-disclosure="message"] > summary');
      await check(name('task-continuation-explains-the-terminal-in-one-line'),async()=>{
        const groups=await page.locator('.settings-section').count();
        assert.equal(groups,4);                                  // no new first-level card
        await page.locator('[data-disclosure="message"] > summary').click();
        const body=page.locator('[data-disclosure="message"] .disclosure-body');
        const note=body.locator('p.resume-scope-note');
        assert.equal(await note.count(),1);
        assert.equal(await note.innerText(),'支持桌面端、Codex 终端与 Orca 对话');
        assert.equal(await body.locator('[data-key="resume_transport"]').count(),0);  // no mode switch
        assert.equal(await body.locator('[data-key="task_continuation"]').count(),1);
        assert.equal(await body.locator('#resume-message').count(),1);
        const noteBox=await note.boundingBox(),bodyBox=await body.boundingBox();
        assert(noteBox.x>=bodyBox.x&&noteBox.x+noteBox.width<=bodyBox.x+bodyBox.width+1);
      });

      await load('open=settings&scenario=resume-terminal-channels&expand=resume-history&appearance='+appearance,
                 '[data-disclosure="resume-history"] .resume-inline-row');
      await check(name('terminal-records-explain-every-outcome'),async()=>{
        const rows=page.locator('[data-disclosure="resume-history"] .resume-inline-row');
        assert.equal(await rows.count(),5);
        const reasons=await page.locator('.resume-inline-reason').allTextContents();
        assert.deepEqual(reasons,[
          '已调用 CLI，请核对原任务',
          '外部工具正在自行选号，已避让',
          '外部工具正在使用系统凭据，自动接续已暂缓',
          '此会话由 Orca 负责接续',
          '原会话含跨账号不可解密的历史，请回原账号继续',
        ]);
        // A skipped row still shows why, and never offers a retry button.
        const skipped=rows.nth(1);
        assert.equal(await rows.nth(3).locator('.state-skipped').count(),1);
        assert.equal(await rows.nth(3).locator('[data-action="retry-resume-task"]').count(),0);
        assert.equal(await skipped.locator('.state-skipped').count(),1);
        assert.equal(await skipped.locator('[data-action="retry-resume-task"]').count(),0);
        assert((await skipped.locator('.resume-inline-reason').getAttribute('title'))
          .includes('外部工具正在自行选号，已避让'));
        const reason=skipped.locator('.resume-inline-reason');
        assert(await reason.evaluate(element=>{
          const row=element.closest('.resume-inline-row').getBoundingClientRect(),box=element.getBoundingClientRect();
          return box.bottom<=row.bottom&&box.top>=row.top&&box.right<=row.right && box.height>0;
        }));
        await page.locator('#app').screenshot({path:path.join(output,'resume-terminal-records-'+appearance+'.png')});
      });

      await check(name('running-desktop-confirmation-still-promises-a-restart'),async()=>{
        await load('appearance='+appearance,'.relay');
        await page.locator('.relay').first().click();
        await page.waitForSelector('#sheet:not([hidden])');
        assert.equal(await page.locator('#sheet .note').first().innerText(),'将重启 ChatGPT 桌面端。');
        await page.locator('#sheet .sheet-foot [data-action="back"]').click();
        await page.waitForFunction(()=>NXPreview.info().page==='home');
      });

      await load('scenario=chatgpt-off&appearance='+appearance,'.relay');
      await page.locator('#app').screenshot({path:path.join(output,'home-without-desktop-'+appearance+'.png')});
      await load('open=settings&appearance='+appearance);
      await page.locator('[data-disclosure="message"] > summary').click();
      await page.locator('#app').screenshot({path:path.join(output,'task-continuation-'+appearance+'.png')});
    }
    assert.deepEqual(errors,[]);
    fs.writeFileSync(path.join(output,'terminal-resume-ui-results.json'),JSON.stringify(results,null,2));
    console.log(`Terminal resume UI checks: ${results.length}/${results.length} passed (light and dark).`);
  } finally {await browser.close();}
})().catch(error=>{console.error(error);process.exitCode=1;});
