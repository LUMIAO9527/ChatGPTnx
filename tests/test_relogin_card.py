"""Re-login shows the account's own credentials, and flow pages share one edge.

The page assertions run in the browser suites; these keep the wiring, the single
horizontal edge and the catalog coverage from drifting.
"""
import re
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'src'))
sys.path.insert(0, str(ROOT / 'tools'))
from screen_catalog import CASES  # noqa: E402

APP = (ROOT / 'src/ui/app.js').read_text(encoding='utf-8')
TOKENS = (ROOT / 'src/ui/tokens.css').read_text(encoding='utf-8')
COMMON = (ROOT / 'src/ui/common.css').read_text(encoding='utf-8')
PREVIEW = (ROOT / 'src/ui/preview.js').read_text(encoding='utf-8')
DEMO = (ROOT / 'src/ui/demo.js').read_text(encoding='utf-8')


def route_body(name):
    """One renderSheet case body, so assertions cannot match another page."""
    marker = f"case '{name}':"
    assert marker in APP, marker
    body = APP.split(marker)[1].split("case '")[0]
    if name == 'reauth':
        # The shared case continues into the add-only view after re-login exits.
        body, separator, _ = body.partition("title='添加账号'; cls='add-body'")
        assert separator and "if(ui.page==='reauth')" in body
    return body


class ReloginCardTests(unittest.TestCase):
    def test_relogin_renders_the_account_credential_card(self):
        body = route_body('reauth')
        self.assertIn('flow-credential-card', body)
        self.assertIn('window.NXVault.row(viewContext(),a,manage)', body)

    def test_relogin_keeps_title_and_actions_without_a_decorative_mark(self):
        body = route_body('reauth')
        self.assertIn('confirm-title', body)
        self.assertNotIn('confirm-mark', body)
        self.assertIn('${esc(name(a))}</h3>', body)
        self.assertNotIn('${esc(name(a))}。</h3>', body)
        self.assertIn("openLoginButton('start-reauth'", body)
        self.assertIn("data-action=\"finish-reauth\"", body)
        self.assertIn('仅更新此账号。', body)
        self.assertIn('data-action="finish-${flow.kind}"', body)

    def test_shared_login_split_button_replaces_browser_switch(self):
        self.assertNotIn('login-existing-browser', APP)
        self.assertIn('aria-haspopup="menu"', APP)
        self.assertIn('role="menuitemradio"', APP)
        self.assertIn("['空白浏览器','默认浏览器']", APP)
        self.assertIn('function openLoginButton', APP)
        self.assertIn("openLoginButton('start-add'", APP)
        self.assertIn("openLoginButton('start-reauth'", APP)
        self.assertNotIn('保留当前账号', APP)
        self.assertNotIn('login-browser-mode', APP)
        self.assertNotIn('browser_profiles', APP)

    def test_vault_actions_are_enabled_on_the_relogin_page(self):
        self.assertIn("const credentialPages = new Set(['detail', 'reauth']);", APP)
        gates = {
            'open-or-close': "if(!credentialPages.has(page))ui.vaultExpanded.clear();",
            'reveal': "if(!credentialPages.has(page)||target!==ui.email)ui.vaultReveal=null;",
            'password-editor': "if(!credentialPages.has(ui.page)||target!==ui.email||!ui.vaultExpanded.has(target))break;",
            'authenticator-binding': ("if(!credentialPages.has(ui.page)||!binding||binding.email!==ui.email"
                                      "||binding.busy||binding.pending)return;"),
            'binding-entry': ("if(credentialPages.has(ui.page)&&target===ui.email"
                              "&&data.accounts.some(account=>account.email===target)){"),
            'binding-commit': ("if(!credentialPages.has(ui.page)||!binding||binding.email!==ui.email"
                               "||binding.busy||!preview?.code)break;"),
        }
        for name, gate in gates.items():
            self.assertTrue(gate in APP, name)

    def test_missing_material_still_offers_the_completion_entry(self):
        # The shared card marks unsaved material and keeps both entry controls.
        vault = (ROOT / 'src/ui/vault.js').read_text(encoding='utf-8')
        self.assertIn("'未保存'", vault)
        self.assertIn('pendingMark', vault)
        self.assertIn('录入密码，补全登录资料', vault)
        self.assertIn('绑定验证器，补全 2FA', vault)

    def test_live_code_comes_from_the_shared_totp_window(self):
        vault = (ROOT / 'src/ui/vault.js').read_text(encoding='utf-8')
        self.assertIn('function codeWindow(entry, now = Date.now() / 1000)', vault)
        self.assertIn('/^[0-9]{6}$/', vault)

    def test_demo_scenario_pairs_a_saved_account_with_relogin(self):
        self.assertIn("which==='reauth-saved'", DEMO)

    def test_catalog_covers_the_card_states(self):
        cases = {case['id']: case for case in CASES}
        for key in ('reauth-card', 'reauth-card-open', 'reauth-card-empty'):
            self.assertIn(key, cases)
            self.assertEqual(cases[key]['route'], 'reauth')
            self.assertEqual(cases[key]['expected'], 'reauth')
        self.assertEqual(cases['reauth-card-open']['steps'],
                         [{'click': '[data-action="toggle-vault"]'}])

    def test_catalog_card_case_uses_the_saved_account(self):
        case = {case['id']: case for case in CASES}['reauth-card']
        self.assertIn('scenario=reauth-saved', case['query'])
        self.assertIn('work-02%40example.com', case['query'])


class FlowEdgeTests(unittest.TestCase):
    def test_one_token_defines_the_flow_edge(self):
        self.assertIn('--flow-edge: 20px;', TOKENS)
        self.assertNotIn('--flow-content-edge', TOKENS)
        self.assertNotIn('--flow-content-edge', COMMON)

    def test_action_bar_and_card_column_use_the_same_edge(self):
        footer = re.search(r'\.onboarding-foot, \.sheet-foot \{[^}]*\}', COMMON)
        self.assertIsNotNone(footer)
        self.assertIn('var(--panel-edge) var(--flow-edge) var(--flow-edge)', footer[0])
        flow_body = re.search(r'\.sheet-body\.flow-body \{[^}]*\}', COMMON)
        self.assertIsNotNone(flow_body)
        self.assertIn('var(--flow-edge)', flow_body[0])
        onboarding = re.search(r'\.onboarding-main \{[^}]*\}', COMMON)
        self.assertIsNotNone(onboarding)
        self.assertIn('var(--flow-edge)', onboarding[0])

    def test_no_flow_body_keeps_a_narrower_content_edge(self):
        for match in re.finditer(r'\.sheet-body(?:\.flow-body)? \{[^}]*\}', COMMON):
            rule = match[0]
            self.assertNotIn('--flow-content-edge', rule)
            if 'flow-body' in rule:
                self.assertIn('var(--flow-edge)', rule)

    def test_credential_card_uses_the_shared_row_geometry(self):
        rule = re.search(r'\.flow-credential-card \{[^}]*\}', COMMON)
        self.assertIsNotNone(rule)
        self.assertIn('--detail-row-size:var(--height-action)', rule[0])
        self.assertIn('calc(var(--detail-row-size) * var(--control-radius-ratio))', rule[0])

    def test_layout_audit_reports_a_card_that_leaves_the_action_bar(self):
        self.assertIn('流程主卡片未与底部操作栏同宽', PREVIEW)


if __name__ == '__main__':
    unittest.main()
