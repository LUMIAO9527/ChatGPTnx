"""Exercise desktop TOTP display, rollover and copy with a synthetic Bridge."""
import argparse
from datetime import datetime, timezone
from pathlib import Path
import sys

from playwright.sync_api import expect

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session
from build import panel


BRIDGE_FIXTURE = '''<script>
  window.copiedCodes = [];
  const account = {email:'vault@example.invalid', plan:'plus', windows:[],
    ok:false, error_code:'reauth_required'};
  window.pywebview = {api:new Proxy({}, {get:(_,method)=>async(...args)=>{
    if(method==='get_data'){
      const now = Math.floor(Date.now()/1000);
      const expires = now < 60 ? 60 : 90;
      return {accounts:[account], current:account.email, settings:{appearance:'light'},
        vault:[{email:account.email, has_password:true, has_secret:true,
          code:now < 60 ? '287082' : '359152', remain:expires-now, code_expires_at:expires}]};
    }
    if(method==='copy_text')copiedCodes.push(args[0]);
    return {ok:true};
  }})};
</script>'''


def check_view(browser, view):
    page = browser.new_page(viewport={'width': 480, 'height': 650}, reduced_motion='reduce')
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.set_default_timeout(5_000)
    try:
        page.clock.install(time=datetime.fromtimestamp(39, timezone.utc))
        page.clock.pause_at(datetime.fromtimestamp(40, timezone.utc))
        page.set_content(panel().replace('<head>', '<head>' + BRIDGE_FIXTURE, 1))
        page.evaluate('nxShown()')
        page.locator('#home .current-identity[data-action="detail"]').click()
        if view == 'reauth':
            page.locator('#sheet [data-action="reauth"]').click()
        sheet = page.locator(f'#sheet[data-page="{view}"]')
        if view == 'detail':
            sheet.locator('[data-action="toggle-vault"]').click()

        code = sheet.locator('.vault-code')
        countdown = sheet.locator('.vault-remain')
        copy = sheet.locator('[data-action="vault-copy"][data-value="code"]')
        expect(code).to_have_text('287 082')
        expect(countdown).to_have_text('20s')
        expect(copy).to_be_enabled()
        copy.click()

        sheet.locator('[data-action="vault-import-authenticator"]').click()
        qr_reader = sheet.locator('#account-binding-form [data-action="binding-read"]')
        expect(qr_reader).to_be_visible()
        expect(code).to_have_text('287 082')
        expect(copy).to_be_enabled()
        copy.click()

        page.clock.run_for(19_000)
        expect(countdown).to_have_text('1s')
        page.clock.run_for(1_000)
        expect(code).to_have_text('359 152')
        expect(countdown).to_have_text('30s')
        expect(qr_reader).to_be_visible()
        expect(copy).to_be_enabled()
        copy.click()
        assert page.evaluate('copiedCodes') == ['287082', '287082', '359152']
        assert not errors, errors
    finally:
        page.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('browser', type=Path, help='Path to the installed Chrome executable')
    args = parser.parse_args()
    with browser_session(args.browser) as chrome:
        for view in ('detail', 'reauth'):
            check_view(chrome, view)
            print(f'PASS {view}: display, countdown, Bridge copy and rollover')
