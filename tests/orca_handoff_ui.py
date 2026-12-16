"""Use Edge by default or pass a Chromium executable as the first argument."""
from pathlib import Path
import sys
import tempfile
from playwright.sync_api import sync_playwright
from test_orca_handoff import Handoff

root = Path(__file__).resolve().parents[1]
demo = root/'_wip/build/resources/demo.html'
if demo.is_file():
    html = demo.read_text(encoding='utf8')
else:
    sys.path.insert(0, str(root/'tools'))
    from build import panel
    with tempfile.TemporaryDirectory() as tmp:
        demo = Path(tmp)/'demo.html'
        demo.write_text(panel(demo=True), encoding='utf8')
        html = demo.read_text(encoding='utf8')
with sync_playwright() as playwright:
    options = dict(executable_path=sys.argv[1]) if len(sys.argv) > 1 else dict(channel='msedge')
    browser = playwright.chromium.launch(**options, headless=True,
        args=['--disable-background-networking','--disable-component-update','--no-first-run'])
    try:
        context = browser.new_context(viewport=dict(width=520,height=690))
        context.route('**/*',lambda route:route.abort())
        page = context.new_page()
        page.set_default_timeout(5000)
        page.set_content(html.replace('location.search',"'?open=resume&scenario=resume-subagent-history'"))
        page.wait_for_function('window.NX_CASE_READY===true')
        t = Handoff('test_chain_cancelled')
        t.setUp()
        try:
            t.setup_chain(cancel=True)
            t.flow.tick()
            t.restart()
            t.bridge.get_resume_details()
            t.flow.tick()
            details=t.bridge.get_resume_details()
            results=[]
            def retry(revision,thread):
                value=t.bridge.retry_resume_task(revision,thread)
                results.append(value)
                return value
            page.expose_function('retryWithBridge',retry)
            page.evaluate("""async details=>{
              const call=NXDemo.call;
              NXDemo.call=(method,...args)=>method==='get_resume_details'?details:
                method==='retry_resume_task'?window.retryWithBridge(...args):call(method,...args);
              await NXPreview.refresh();
            }""",details)
            button=page.locator('[data-action="retry-resume-task"]')
            assert button.count()==1 and button.is_enabled()
            assert '手动重试' in page.locator('.resume-inline-list').inner_text()
            if len(sys.argv)>2:
                button.scroll_into_view_if_needed()
                page.screenshot(path=sys.argv[2])
            button.click()
            page.wait_for_timeout(200)
            assert results==[{'ok':True}],results
            t.done()
            print('PASS: rendered retry -> Bridge -> one send -> confirmed new generation')
        finally:
            t.tearDown()
            t.doCleanups()
    finally:
        browser.close()
