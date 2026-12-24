"""Chrome regression with real mobile assets and simulated capture/authority."""
import json
from pathlib import Path
import shutil
import sys
import tempfile
from unittest.mock import patch

from PIL import Image

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tools'))
from browser_session import browser_session
from build_mobile_harness import fixture
from nx.remote_assets import FILES
from nx.remote_stream import packet


def continuity(browser, remote):
    page = browser.new_page(viewport={'width': 390, 'height': 820}, has_touch=True)
    page.set_default_timeout(8000)
    controls, frames, attachments, commands, errors = [], [], [], [], []
    background = set()
    page.on('pageerror', lambda error: errors.append(str(error)))
    rows = [dict(id=name, title=name) for name in ('first', 'second', 'third', 'closed')]

    def send(route, message):
        route.send(json.dumps(message))

    def catalogue(route, windows):
        send(route, dict(type='list', mediaSessions=True, status=remote.status(),
                         supported=True, windows=windows))

    def control(route):
        controls.append(route)

        def receive(raw):
            message = json.loads(raw)
            commands.append(message)
            if 'csrf' in message or message['type'] == 'windows':
                catalogue(route, rows)
            elif message['type'] == 'ping':
                send(route, {'type': 'pong'})
            elif message['type'] == 'acquire':
                scope = ('windowId', 'epoch', 'media_epoch', 'generation', 'protection', 'claim_id')
                receipt = {key: message[key] for key in scope}
                if message['windowId'] in background:
                    if message.get('automatic') is True:
                        send(route, dict(receipt, type='focus'))
                        return
                    background.remove(message['windowId'])
                send(route, dict(receipt, type='acquired', state='CONTROLLING',
                                 leaseId='fixture', inputAck='lease-v1', masked=False))

        route.on_message(receive)

    def media(route):
        frames.append(route)

        def receive(raw):
            message = json.loads(raw)
            if 'windowId' in message:
                attachments.append(message)

        route.on_message(receive)

    def wait_for(check):
        for _ in range(100):
            if check():
                return
            page.wait_for_timeout(40)
        raise AssertionError(f'Expected event missing, commands {[m.get("type") for m in commands]}')

    def frame(version, epoch, colour, number=1, size=(96, 64)):
        meta = dict(media_epoch=version, epoch=epoch, frameId=number, size=size,
                    protection=epoch, generation=epoch, frameBinding='protection-v1')
        frames[-1].send(packet(Image.new('RGB', size, colour), meta, 960))

    def full():
        return page.evaluate("document.fullscreenElement===document.querySelector('#screen')")

    def no_input():
        assert page.locator('#keyboard').is_disabled()
        assert full()

    def pixel():
        return page.locator('#plane canvas').evaluate(
            '(canvas)=>[...canvas.getContext("2d").getImageData(5,5,1,1).data]')

    def pick(target):
        if not page.locator('#filmstripTray').is_visible():
            page.locator('#pick').click()
        page.locator(f'.fs-card[data-target={target}]').click()

    page.route_web_socket('**/v2/control', control)
    page.route_web_socket('**/v2/frames', media)
    page.add_init_script("""{
      const Native = WebSocket;
      window.WebSocket = class extends Native {
        constructor(url) {
          super(url);
          if(url.endsWith('/control'))window.testControl=this;
        }
      };
    }""")
    page.goto(remote.url)
    page.locator('#choices [data-target=first]').click(timeout=8000)
    wait_for(lambda: len(attachments) == 1)
    frame(attachments[-1]['media_epoch'], 11, 'red')
    page.locator('#keyboard:enabled').wait_for()
    page.locator('#more').click()
    page.locator('#full').click()
    page.wait_for_function("document.fullscreenElement===document.querySelector('#screen')")

    def selections():
        return [m for m in commands if m.get('type') == 'selectTarget']

    pick('second')
    wait_for(lambda: len(selections()) == 1)
    second = selections()[-1]
    no_input()
    original = pixel()
    send(controls[-1], dict(second, type='targetSelected', error='target_pending'))
    catalogue(controls[-1], [row for row in rows if row['id'] != 'second'])
    wait_for(lambda: len(selections()) >= 2)
    assert selections()[-1] == second
    assert pixel() == original and page.locator('#plane canvas').is_visible()
    no_input()
    catalogue(controls[-1], rows)
    send(controls[-1], dict(second, type='targetSelected', epoch=12))
    frame(second['media_epoch'], 12, 'green')
    page.locator('#keyboard:enabled').wait_for()
    current_pixel = pixel()
    assert current_pixel != original

    pick('third')
    wait_for(lambda: selections()[-1]['windowId'] == 'third')
    third = selections()[-1]
    send(controls[-1], dict(second, type='targetSelected', epoch=12))
    frame(attachments[0]['media_epoch'], 11, 'red', number=2)
    page.wait_for_timeout(120)
    no_input()
    assert pixel() == current_pixel and page.locator('#plane canvas').is_visible()
    # The replacement frame can beat its receipt on the separate carrier.
    frame(third['media_epoch'], 13, 'blue')
    page.locator('#keyboard:enabled').wait_for()
    send(controls[-1], dict(third, type='targetSelected', epoch=13))
    assert len(controls) == len(frames) == 1 and full()
    assert not any(m.get('type') == 'leave' for m in commands)
    paint, claim = [m for m in commands if m.get('media_epoch') == third['media_epoch']
                    and m['type'] in ('painted', 'acquire')]
    assert paint['type'] == 'painted' and paint['ack'] == claim['frameId']

    # Move the desktop foreground without sending a focus event, then resize.
    background.add('third')
    frame(third['media_epoch'], 14, 'blue', size=(128, 72))
    page.locator('#more').click()
    page.locator('#retryFocus:visible').wait_for()
    no_input()
    assert page.locator('#plane canvas').is_visible()
    assert 'third' in background and len(controls) == len(frames) == 1
    resize_claims = lambda: [m for m in commands if m.get('type') == 'acquire' and m['epoch'] == 14]
    assert [m.get('automatic') for m in resize_claims()] == [True]
    page.locator('#retryFocus').click()
    page.locator('#keyboard:enabled').wait_for()
    assert [m.get('automatic') for m in resize_claims()] == [True, False]
    assert 'third' not in background

    # The desktop has committed B, but the phone still shows A when C fails.
    pick('second')
    wait_for(lambda: selections()[-1]['windowId'] == 'second')
    b = selections()[-1]
    pick('closed')
    wait_for(lambda: selections()[-1]['windowId'] == 'closed')
    c = selections()[-1]
    late = dict(b, type='targetSelected', epoch=15)
    send(controls[-1], late)
    original = pixel()
    frame(b['media_epoch'], 15, 'green')
    page.wait_for_timeout(100)
    no_input()
    assert pixel() == original
    send(controls[-1], dict(c, type='targetSelected', error='target_gone',
                            binding=dict(windowId='second', title='second',
                                         media_epoch=b['media_epoch'], epoch=15)))
    page.locator('#filmstripTray:visible').wait_for()
    assert page.locator('#plane canvas').is_hidden()
    assert page.locator('#cTargetName').inner_text() == 'second'
    no_input()
    send(controls[-1], late)
    frame(b['media_epoch'], 15, 'green', number=2)
    page.locator('#keyboard:enabled').wait_for(state='attached')
    assert pixel() != original
    assert any(m.get('type') == 'acquire' and m['media_epoch'] == b['media_epoch']
               and m['windowId'] == 'second' for m in commands)
    assert len(controls) == len(frames) == 1

    before = len(selections())
    pick('third')
    wait_for(lambda: len(selections()) > before)
    assert len(selections()) == before + 1 and selections()[-1]['windowId'] == 'third'
    frame(selections()[-1]['media_epoch'], 16, 'blue')
    page.locator('#keyboard:enabled').wait_for()

    catalogue(controls[-1], [])
    page.wait_for_timeout(120)
    assert full() and page.locator('#plane canvas').is_visible()

    page.evaluate('testControl.onroutechange()')
    wait_for(lambda: len(attachments) == 2)
    no_input()
    assert len(controls) == 1 and attachments[-1]['windowId'] == 'third'
    frame(attachments[-1]['media_epoch'], 17, 'blue')
    page.locator('#keyboard:enabled').wait_for()

    send(controls[-1], dict(type='pong', inputPaused='focus_lost', epoch=17,
                            media_epoch=attachments[-1]['media_epoch']))
    page.locator('#keyboard:disabled').wait_for()
    assert page.locator('#plane canvas').is_visible() and full()
    frame(attachments[-1]['media_epoch'], 18, 'blue')
    page.locator('#keyboard:enabled').wait_for()

    controls[-1].close()
    wait_for(lambda: len(attachments) == 3)
    no_input()
    assert len(controls) == 2 and attachments[-1]['windowId'] == 'third'
    frame(attachments[-1]['media_epoch'], 19, 'blue')
    page.locator('#keyboard:enabled').wait_for()
    assert len([m for m in commands if m.get('type') in ('key', 'text', 'click')]) == 0

    send(controls[-1], dict(type='pong', targetGone=attachments[-1]['media_epoch']))
    page.locator('#filmstripTray:visible').wait_for()
    no_input()
    assert page.locator('#plane canvas').is_hidden()
    assert not errors, errors
    page.close()


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(prefix='nx-control-session-') as folder:
        assets = Path(folder) / 'resources' / 'remote-mobile'
        assets.mkdir(parents=True)
        for name in FILES:
            shutil.copyfile(ROOT / 'src' / 'ui' / ('' if name == 'tokens.css' else 'remote-mobile') / name,
                            assets / name)
        with (patch.dict('os.environ', {'NX_BUILD_ROOT': folder}),
              fixture(True) as remote, browser_session(sys.argv[1]) as chrome):
            continuity(chrome, remote)
    print('Chrome passed interleaved switch recovery, catalog gaps, resize focus safety and route handoff.')
