"""Re-login page carries the account's own password and 2FA card.

Every flow page with a bottom action bar must put its main cards on the same
left and right outline as the two 40px pill buttons, with zero difference.
The panel is the production component tree; data is synthetic demo data.
"""
from __future__ import annotations
import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session, demo_html  # noqa: E402

SAVED = 'open=reauth&scenario=reauth-saved&email=work-02@example.com'
EMPTY = 'open=reauth&scenario=reauth&email=remote@example.com'

# The card and both buttons describe their edges from the same panel origin, so
# an aligned page reports exactly 0 for both differences.
ALIGN = r'''
const round=value=>Math.round(value*100)/100;
const edges=()=>{
  const panel=document.querySelector('#app').getBoundingClientRect();
  const foot=document.querySelector('#sheet:not([hidden]) > .sheet-foot, #sheet:not([hidden]) > .onboarding-foot, #home.is-onboarding > .onboarding-foot');
  const content=document.querySelector('#sheet:not([hidden]) > .sheet-body, #home.is-onboarding > .onboarding-main');
  if(!foot||!content)return {bar:null,cards:[]};
  const buttons=[...foot.querySelectorAll(':scope > button:not([hidden])')].filter(b=>b.getBoundingClientRect().height>0).map(b=>b.getBoundingClientRect());
  if(!buttons.length)return {bar:null,cards:[]};
  const bar={left:round(Math.min(...buttons.map(b=>b.left))-panel.left),
    right:round(panel.right-Math.max(...buttons.map(b=>b.right))),
    width:round(Math.max(...buttons.map(b=>b.right))-Math.min(...buttons.map(b=>b.left))),
    height:round(buttons[0].height),count:buttons.length};
  const cards=[];
  for(const node of content.querySelectorAll('*')){
    const box=node.getBoundingClientRect(),style=getComputedStyle(node);
    if(!box.width||!box.height||node.closest('[hidden]'))continue;
    if(parseFloat(style.borderTopLeftRadius)<8)continue;
    if(/rgba\(0, 0, 0, 0\)|transparent/.test(style.backgroundColor))continue;
    // Only cards that already claim the full content column, never inner blocks.
    if(Math.abs(box.width-bar.width)>0.5)continue;
    cards.push({cls:String(node.className),left:round(box.left-panel.left),right:round(panel.right-box.right),width:round(box.width)});
  }
  return {bar,cards};
};
'''

CASES = [
    ('relogin/card-is-the-account-password-and-2fa', SAVED, r'''async()=>{
      const card=document.querySelector('.flow-credential-card');
      if(!card)return false;
      const summary=card.querySelector('.vault-summary');
      return summary.textContent.includes('密码与 2FA')&&summary.textContent.includes('已保存')
        &&summary.getAttribute('aria-expanded')==='false'&&!card.querySelector('.vault-line');
    }'''),
    ('relogin/card-matches-the-action-bar', SAVED, '()=>{'+ALIGN+r'''
      const {bar,cards}=edges();
      const card=document.querySelector('.flow-credential-card');
      if(!bar||!card||cards.length!==1)return false;
      const box=card.getBoundingClientRect(),panel=document.querySelector('#app').getBoundingClientRect();
      return bar.count===2&&bar.height===40
        &&round(box.left-panel.left)===bar.left&&round(panel.right-box.right)===bar.right
        &&round(box.width)===bar.width
        &&cards[0].left===bar.left&&cards[0].right===bar.right&&cards[0].width===bar.width;
    }'''),
    ('relogin/card-opens-email-password-and-live-code', SAVED, r'''async()=>{
      document.querySelector('.flow-credential-card .vault-summary').click();
      await new Promise(r=>setTimeout(r,260));
      const card=document.querySelector('.flow-credential-card');
      const rows=[...card.querySelectorAll('.vault-line')];
      const code=card.querySelector('.vault-code'),remain=card.querySelector('.vault-remain');
      const body=document.querySelector('.sheet-body');
      return rows.length===3
        &&rows[0].textContent.includes('work-02@example.com')
        &&rows[1].textContent.includes('密码')&&card.querySelector('.vault-value')
        &&rows[2].textContent.includes('2FA')
        &&/^[0-9]{3} [0-9]{3}$/.test(code.textContent.trim())
        &&/^[0-9]{1,2}s$/.test(remain.textContent.trim())
        &&[1,2].every(i=>card.querySelectorAll('[data-action="vault-copy"]').length>=3)
        &&body.scrollHeight<=body.clientHeight+1;
    }'''),
    ('relogin/copy-email-password-and-code', SAVED, r'''async()=>{
      const copied=[];
      Object.defineProperty(navigator,'clipboard',{configurable:true,
        value:{writeText:async text=>{copied.push(text);}}});
      document.querySelector('.flow-credential-card .vault-summary').click();
      await new Promise(r=>setTimeout(r,260));
      const card=document.querySelector('.flow-credential-card');
      const code=card.querySelector('.vault-code').textContent.replace(/\s/g,'');
      for(const field of ['email','password','code']){
        card.querySelector(`[data-action="vault-copy"][data-value="${field}"]`).click();
        await new Promise(r=>setTimeout(r,160));
      }
      return copied.length===3&&copied[0]==='work-02@example.com'
        &&copied[1]==='demo-password'&&copied[2]===code;
    }'''),
    ('relogin/card-reveals-the-saved-password', SAVED, r'''async()=>{
      document.querySelector('.flow-credential-card .vault-summary').click();
      await new Promise(r=>setTimeout(r,260));
      const card=document.querySelector('.flow-credential-card');
      const before=card.querySelector('.vault-value strong').textContent;
      card.querySelector('[data-action="vault-reveal"]').click();
      await new Promise(r=>setTimeout(r,260));
      const after=document.querySelector('.flow-credential-card .vault-value');
      return before==='••••••••'&&after.textContent.trim()==='demo-password'
        &&after.closest('.vault-value-slot').classList.contains('is-revealed');
    }'''),
    ('relogin/card-stays-open-through-a-data-refresh', SAVED, r'''async()=>{
      document.querySelector('.flow-credential-card .vault-summary').click();
      await new Promise(r=>setTimeout(r,260));
      await NXPreview.refresh();
      await new Promise(r=>setTimeout(r,260));
      const card=document.querySelector('.flow-credential-card');
      return !!card&&card.querySelector('.vault-summary').getAttribute('aria-expanded')==='true'
        &&card.querySelectorAll('.vault-line').length===3
        &&NXPreview.info().page==='reauth';
    }'''),
    ('relogin/missing-material-offers-a-completion-entry', EMPTY, r'''async()=>{
      const card=document.querySelector('.flow-credential-card');
      if(!card||!card.querySelector('.vault-summary').textContent.includes('未保存'))return false;
      card.querySelector('.vault-summary').click();
      await new Promise(r=>setTimeout(r,260));
      const open=document.querySelector('.flow-credential-card');
      const pending=[...open.querySelectorAll('[data-action="vault-edit"],[data-action="vault-import-authenticator"]')];
      return pending.length===2&&pending.every(b=>b.textContent.includes('待补全'))
        &&open.textContent.includes('remote@example.com')
        &&!open.querySelector('.vault-code');
    }'''),
    ('relogin/completion-entry-opens-the-password-editor', EMPTY, r'''async()=>{
      document.querySelector('.flow-credential-card .vault-summary').click();
      await new Promise(r=>setTimeout(r,260));
      document.querySelector('.flow-credential-card [data-action="vault-edit"]').click();
      await new Promise(r=>setTimeout(r,260));
      const input=document.querySelector('#vault-password');
      return !!input&&document.activeElement===input&&NXPreview.info().page==='reauth';
    }'''),
    ('relogin/completion-entry-opens-the-authenticator-binding', EMPTY, r'''async()=>{
      document.querySelector('.flow-credential-card .vault-summary').click();
      await new Promise(r=>setTimeout(r,260));
      document.querySelector('.flow-credential-card [data-action="vault-import-authenticator"]').click();
      await new Promise(r=>setTimeout(r,260));
      const form=document.querySelector('#account-binding-form');
      return !!form&&!!form.querySelector('[data-action="binding-read"]')&&NXPreview.info().page==='reauth';
    }'''),
    ('relogin/a-saved-password-lands-on-the-same-card', EMPTY, r'''async()=>{
      document.querySelector('.flow-credential-card .vault-summary').click();
      await new Promise(r=>setTimeout(r,260));
      document.querySelector('.flow-credential-card [data-action="vault-edit"]').click();
      await new Promise(r=>setTimeout(r,260));
      const input=document.querySelector('#vault-password');
      input.value='SyntheticPass2026';
      input.dispatchEvent(new Event('input',{bubbles:true}));
      document.querySelector('[data-action="vault-save"]').click();
      await new Promise(r=>setTimeout(r,600));
      await NXPreview.refresh();
      await new Promise(r=>setTimeout(r,260));
      const card=document.querySelector('.flow-credential-card');
      return NXPreview.info().page==='reauth'&&!!card
        &&card.querySelector('.vault-summary').textContent.includes('待补全')
        &&!!card.querySelector('.vault-value')
        &&!document.querySelector('#vault-password');
    }'''),
]

FLOWS = [
    ('relogin', SAVED, True),
    ('relogin-empty', EMPTY, True),
    ('add', 'open=add', True),
    ('add-filled', 'open=add&scenario=add-confirm', True),
    ('first-use', 'scenario=first-run', False),
    ('first-use-location', 'scenario=first-location', True),
    ('credential-fill', 'open=credential-fill&flow=fill', True),
    ('account-fill', 'open=account-fill&scenario=account-fill-input', True),
    ('data-import', 'open=data-import', False),
    ('data-export', 'open=data-export', True),
]
for flow, query, cards_expected in FLOWS:
    CASES.append((f'flow/{flow}-main-cards-share-the-action-bar-outline', query,
                  f'()=>{{{ALIGN}const {{bar,cards}}=edges();'
                  f'if(!bar||cards.length<{1 if cards_expected else 0})return false;'
                  'return bar.height===40&&cards.every(card=>'
                  'card.left===bar.left&&card.right===bar.right&&card.width===bar.width);}'))


def main(browser, output):
    results = []
    with browser_session(browser) as engine:
        for palette in ('light', 'dark'):
            for name, query, script in CASES:
                context = engine.new_context(viewport={'width': 520, 'height': 700},
                                             reduced_motion='reduce', color_scheme=palette)
                page = context.new_page()
                errors = []
                page.on('pageerror', lambda e: errors.append(str(e)))
                try:
                    page.set_content(demo_html(query + '&appearance=' + palette))
                    page.wait_for_function('window.NX_CASE_READY', timeout=6000)
                    passed = page.evaluate(
                        '() => Promise.race([Promise.resolve().then(() => (' + script + ')()),'
                        "new Promise((_,reject)=>setTimeout(()=>reject(new Error('Behavior assertion timed out')),5000))])") is True
                except Exception as error:
                    errors.append(str(error))
                    passed = False
                results.append({'name': name, 'appearance': palette,
                                'passed': passed and not errors, 'errors': errors})
                context.close()
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(results, ensure_ascii=False, indent=2), encoding='utf-8')
    print('Re-login card:', sum(result['passed'] for result in results), '/', len(results))
    for result in results:
        if not result['passed']:
            print(result)
    return int(any(not result['passed'] for result in results))


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--browser', required=True, type=Path)
    parser.add_argument('--output', type=Path, default=ROOT / 'docs/validation/ui-relogin-card-tests.json')
    args = parser.parse_args()
    raise SystemExit(main(args.browser.resolve(), args.output))