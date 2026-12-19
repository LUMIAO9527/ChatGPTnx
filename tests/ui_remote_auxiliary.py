"""Offline mobile auxiliary-button regression. Run with a Chromium executable path."""
import base64
import hashlib
from pathlib import Path
import sys
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session
from sync_mobile_assets import source_files


def offline_assets():
    files = source_files()
    version = hashlib.sha256(b''.join(files[k] for k in sorted(files))).hexdigest()[:12]
    files = {k: data.replace(b'__NXV__', version.encode()) for k, data in files.items()}
    for name in ('app.js', 'mobile.css', 'tokens.css'):
        digest = base64.b64encode(hashlib.sha256(files[name]).digest())
        files['index.html'] = files['index.html'].replace(f'__SRI_{name}__'.encode(), digest)
    return files


# Only the transport is synthetic. Decode a JPEG through the normal frame path
# and observe complete input messages at the outgoing control socket.
SOCKETS = """
window.RTCPeerConnection = undefined;
window.commands = [];
addEventListener('pointerdown', e => { window.pressId = e.pointerId; }, true);
window.WebSocket = class {
  constructor(url) {
    this.control = url.endsWith('/control');
    window[this.control ? 'ctl' : 'videoSocket'] = this;
    this.readyState = 1;
    queueMicrotask(() => this.onopen?.());
  }
  send(data) {
    const msg = JSON.parse(data);
    if (this.control && msg.type && !['ping','windows','hideWindows'].includes(msg.type))
      commands.push(msg);
  }
  close() { this.readyState = 3; }
};
window.deliver = msg => ctl.onmessage({data: JSON.stringify(msg)});
window.paint = async frameId => {
  const meta = {version:2, frameId, protection:1, epoch:'screen',
                frameBinding:'protection-v1', size:[320,180], encoded:[320,180]};
  const head = new TextEncoder().encode(JSON.stringify(meta));
  const canvas = document.createElement('canvas');
  canvas.width = 320; canvas.height = 180;
  const jpeg = await new Promise(resolve => canvas.toBlob(resolve, 'image/jpeg'));
  const size = new DataView(new ArrayBuffer(4));
  size.setUint32(0, head.length);
  const data = await new Blob([size, head, jpeg]).arrayBuffer();
  await videoSocket.onmessage({data});
};
"""


def run(browser):
    files = offline_assets()
    caps = dict(multiClick=True, middleButton=True, xButtons=True)
    errors = []

    def route(request):
        url = urlsplit(request.request.url)
        name = url.path.rsplit('/', 1)[-1] or 'index.html'
        if url.hostname != 'fixture.invalid':
            request.abort()
        elif url.path == '/v2/session':
            request.fulfill(headers={'X-NX': '2'}, json=dict(
                csrf='fixture', write=True, route='wifi', capabilities=caps))
        elif name in files:
            mime = {'css':'text/css', 'html':'text/html', 'js':'text/javascript'}
            request.fulfill(content_type=mime[name.split('.')[-1]] + '; charset=utf-8', body=files[name])
        else:
            request.abort()

    context = browser.new_context(offline=True, service_workers='block', has_touch=True,
                                  is_mobile=True, viewport=dict(width=390, height=844))
    context.route('**/*', route)
    page = context.new_page()
    page.set_default_timeout(5000)
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.add_init_script(SOCKETS)
    page.goto('https://fixture.invalid/')
    page.wait_for_function('!!window.ctl')
    status = dict(revision=1, accounts=[], current=None, resume=dict(enabled=False),
                  switching=dict(active=False))
    listing = dict(type='list', supported=True, status=status,
                   windows=[dict(id='fixture', kind='display', label='fixture', control=True)])

    def deliver(msg):
        page.evaluate('msg => deliver(msg)', msg)

    def drain():
        return page.evaluate('commands.splice(0)')

    def authority(state, generation, **extra):
        deliver(dict(type='acquired' if state == 'CONTROLLING' else 'authority',
                     windowId='fixture', epoch='screen', protection=1, masked=False,
                     revision=generation, generation=generation, state=state, **extra))

    def check(label, expected=None):
        got = [(m['type'], m.get('value'), m.get('leaseId'), m.get('generation'))
               for m in drain()]
        want = [] if expected is None else [(*expected, lease, generation)]
        print(label, got, 'OK' if got == want else 'FAIL')
        if got != want:
            errors.append((label, got, want))

    deliver(dict(listing, windows=[], note='unknown'))
    page.evaluate("document.querySelector('#view').click()")
    deliver(listing)
    page.locator('#choices [data-target=fixture]').tap()
    page.wait_for_function('!!window.videoSocket')
    page.evaluate('paint(1)')
    assert [m['type'] for m in drain()] == ['acquire']
    generation, lease = 1, 'lease-1'
    authority('CONTROLLING', generation, leaseId=lease, inputAck='lease-v1')
    page.locator('[aria-controls=overlaySheet]:visible').first.tap()
    buttons = page.locator('.aux-btn:not(#slowBtn)')
    assert buttons.count() == 4
    cdp = context.new_cdp_session(page)

    def down(button):
        button.tap(trial=True)
        box = button.bounding_box()
        point = dict(x=box['x']+box['width']/2, y=box['y']+box['height']/2, id=1)
        cdp.send('Input.dispatchTouchEvent', dict(type='touchStart', touchPoints=[point]))

    def up():
        cdp.send('Input.dispatchTouchEvent', dict(type='touchEnd', touchPoints=[]))

    actions = [('double_click', None), ('tap', 'right'), ('middle_click', None), ('xbutton', 'back')]
    for i, action in enumerate(actions):
        button = buttons.nth(i)
        page.evaluate('paint(' + str(i+2) + ')')
        down(button)
        authority('LOCAL_BUSY', generation+1, held=True)
        assert button.is_disabled()
        authority('LOCAL_READY', generation+2, autoResume=True)
        if not page.evaluate("commands.some(m => m.type === 'resume')"):
            # Hosts with manual recovery require the explicit consent action.
            page.evaluate("document.querySelector('#authority button').click()")
        assert [(m['type'], m['generation']) for m in drain()] == [('resume', generation+2)]
        generation += 3
        lease = f'lease-{generation}'
        authority('CONTROLLING', generation, leaseId=lease, inputAck='lease-v1')
        assert button.is_enabled()
        check(f'{i} before lift')
        up()
        check(f'{i} old lift')
        button.tap()
        check(f'{i} fresh touch', action)

    # A mouse release outside the button must clear its pending press instead
    # of leaving a stale unfinished press that consumes the next valid click.
    outside = buttons.nth(1)
    page.evaluate('paint(11)')
    box = outside.bounding_box()
    page.mouse.move(box['x'] + box['width'] / 2, box['y'] + box['height'] / 2)
    page.mouse.down()
    page.mouse.move(4, 4)
    page.mouse.up()
    check('outside release')
    outside.click()
    check('outside release fresh', actions[1])

    right = buttons.nth(1)
    for label, event in [('cancel', 'pointercancel'), ('blur', 'blur')]:
        down(right)
        if event == 'blur':
            page.evaluate("dispatchEvent(new Event('blur'))")
        else:
            right.dispatch_event('pointercancel', dict(pointerId=page.evaluate('window.pressId')))
        up()
        check(label)
        right.tap()
        check(label+' fresh', actions[1])
    down(right)
    page.evaluate('paint(10)')
    up()
    check('continuous frame', actions[1])
    right.focus()
    for key in ('Enter', 'Space'):
        right.press(key)
        check(key, actions[1])
    context.close()
    assert not errors, errors


if __name__ == '__main__':
    with browser_session(Path(sys.argv[1])) as browser:
        run(browser)
