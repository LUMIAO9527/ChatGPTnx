"""Compare the rendered settings and transfer menus at native panel size."""
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'tools'))
from browser_session import browser_session, demo_html


def check(browser, theme, material, output):
    page = browser.new_page(viewport=dict(width=400, height=550), color_scheme=theme,
                            reduced_motion='reduce', device_scale_factor=1.75)
    page.set_default_timeout(5000)
    reference = None
    for route in ('settings', 'data-transfer', 'account-transfer'):
        page.goto('about:blank')
        backdrop = 'midnight' if theme == 'dark' else 'dawn'
        page.set_content(demo_html(f'open={route}&appearance={theme}&material={material}&backdrop={backdrop}'))
        page.wait_for_function('window.NX_CASE_READY')
        page.wait_for_selector(f'#sheet[data-page="{route}"] .settings-list')
        metrics = page.evaluate("""()=>{
          const root=document.querySelector('#sheet');
          function sample(node, props){
            const style=getComputedStyle(node);
            return props.split(' ').map(name=>style[name]);
          }
          const row=root.querySelector('.settings-list > .link-row');
          const list=row.parentElement;
          const head=root.querySelector('.sheet-head');
          const body=root.querySelector('.sheet-body');
          const groups=[...root.querySelectorAll('.settings-list')];
          const controls=groups.flatMap(group=>[...group.children]);
          const bounds=node=>node.getBoundingClientRect();
          const menuItems=root.querySelectorAll('.settings-list > .link-row, .settings-list > details > summary');
          const heading=root.querySelector('.section-heading');
          const axis=bounds(heading).left+parseFloat(getComputedStyle(heading).paddingInlineStart);
          return {
            aligned:[...menuItems].every(item=>bounds(item.firstElementChild).left===axis &&
              (!item.lastElementChild.matches('.icon') || bounds(item.lastElementChild).right===bounds(row).right-12)),
            head:sample(head,'padding gap height'),
            heading:sample(heading,'margin paddingInlineStart fontSize fontWeight color'),
            group:sample(list,'gap backgroundColor boxShadow'),
            row:sample(row,'height fontSize padding borderRadius backgroundColor color'),
            arrow:sample(row.lastElementChild,'width height color'),
            fits:body.scrollWidth<=body.clientWidth && (root.dataset.page==='settings'
                || body.scrollHeight<=body.clientHeight+1),
            separate:controls.every(node=>bounds(node).height===42 &&
                (!node.previousElementSibling || bounds(node).top-bounds(node.previousElementSibling).bottom===8)
                && getComputedStyle(node).backgroundImage==='none'),
            flat:groups.every(g=>getComputedStyle(g).boxShadow==='none')
          };
        }""")
        assert metrics['aligned'] and metrics['fits'] and metrics['separate'] and metrics['flat'], (route, metrics)
        if reference is None:
            reference = metrics
        assert metrics == reference, (route, metrics, reference)
        if route == 'account-transfer':
            assert page.locator('.account-target .identity .avatar').is_visible()
        if output:
            page.locator('#app').screenshot(path=output / f'{route}-{theme}-{material}.png')
        if route == 'data-transfer':
            for key in ('credential-import', 'authenticator-import'):
                disclosure = page.locator(f'[data-disclosure="{key}"] > summary')
                disclosure.click()
                assert disclosure.get_attribute('aria-expanded') == 'true'
                disclosure.click()
        if route == 'account-transfer':
            row = page.locator('.transfer-action:enabled').first
            before = row.bounding_box()
            row.hover()
            assert row.bounding_box() == before
    page.close()


if __name__ == '__main__':
    output = Path(sys.argv[2]) if len(sys.argv)>2 else None
    if output:
        output.mkdir(parents=True, exist_ok=True)
    with browser_session(sys.argv[1]) as browser:
        for theme in ('light', 'dark'):
            for material in ('glass', 'solid'):
                check(browser, theme, material, output)
                print(theme, material, 'passed')
