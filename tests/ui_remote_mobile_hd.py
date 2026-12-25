"""Chrome checks of the live mobile media and input entry points with synthetic carriers."""
import os

from playwright.sync_api import expect, sync_playwright
from ui_remote_mobile_startup import ORIGIN, fixture


SOCKETS = """
window.VideoDecoder = window.EncodedVideoChunk = window.RTCPeerConnection = undefined;
window.commands = [];
window.opens = 0;
window.WebSocket = class {
  constructor(url) {
    this.control = url.endsWith('/control');
    window[this.control ? 'ctl' : 'media'] = this;
    if (!this.control) opens++;
    this.readyState = 1;
    queueMicrotask(() => this.onopen?.());
  }
  send(raw) {
    const message = JSON.parse(raw);
    if (this.control) commands.push(message);
    else if (message.windowId) window.hello = message;
  }
  close() { this.readyState = 3; }
};
window.deliver = msg => ctl.onmessage({data: JSON.stringify(msg)});
window.records = async ({id, mediaEpoch=hello.media_epoch, epoch=11, kind='jpeg', roi, rev, padded=0, color='#de2020'}) => {
  const size = [1920, 1080];
  const meta = {version:2, frameId:id, protection:1, epoch, media_epoch:mediaEpoch,
    frameBinding:'protection-v1', size, client:[20,10,1880,1060], generation:1,
    image:{kind,roi,revision:rev,fallback:true}};
  const head = new TextEncoder().encode(JSON.stringify(meta));
  const canvas = document.createElement('canvas');
  [canvas.width, canvas.height] = roi ? roi.slice(2) : size;
  const ctx = canvas.getContext('2d');
  ctx.fillStyle = color;
  ctx.fillRect(0,0,canvas.width,canvas.height);
  if (kind === 'png') {
    ctx.fillStyle = '#ffffff';
    ctx.font = '20px monospace';
    ctx.fillText('COLOR TEXT / 1920 × 1080', 20, 40);
  }
  const image = await new Promise(resolve => canvas.toBlob(resolve, 'image/'+kind));
  const length = new DataView(new ArrayBuffer(4));
  length.setUint32(0,head.length);
  const bytes = new Uint8Array(await new Blob([length,head,image,new Uint8Array(padded)]).arrayBuffer());
  const chunks = [];
  for (let offset=0;offset<bytes.length;offset+=49152) {
    const part = bytes.subarray(offset,offset+49152);
    const chunk = new Uint8Array(34+part.length), header = new DataView(chunk.buffer);
    header.setUint32(0,0x4e584631);
    header.setBigUint64(4,BigInt(mediaEpoch));
    header.setBigUint64(12,BigInt(epoch));
    header.setBigUint64(20,BigInt(id));
    header.setUint32(28,bytes.length);
    header.setUint16(32,chunks.length);
    chunk.set(part,34);
    chunks.push(chunk.buffer);
  }
  return chunks;
};
window.feed = async chunks => {
  for (const data of chunks) await media.onmessage({data});
};
window.pixel = () => {
  const c = document.querySelector('#plane canvas');
  return [...c.getContext('2d').getImageData(c.width/2,c.height/2,1,1).data];
};
"""


def main():
    with sync_playwright() as engine:
        executable = os.getenv('NX_BROWSER')
        browser = engine.chromium.launch(channel=None if executable else 'chrome', executable_path=executable)
        context, page, _ = fixture(browser, init=SOCKETS, dpr=3, mock_socket=False, replies=[
            (200, {'route': 'wifi', 'csrf': 'fixture', 'write': True})])
        errors = []
        page.set_default_timeout(8000)
        page.on('pageerror', lambda err: errors.append(str(err)))
        page.goto(ORIGIN + '/')
        page.wait_for_function('() => !!window.ctl')
        status = {'revision': 1, 'accounts': [], 'current': None,
                  'resume': {'enabled': False}, 'switching': {'active': False}}
        listing = {'type': 'list', 'status': status, 'supported': True, 'mediaSessions': True, 'windows': [
            {'id': char, 'kind': 'window', 'label': char, 'control': True} for char in ('a', 'b')]}
        page.evaluate('deliver', {**listing, 'windows': [], 'note': 'unknown'})
        page.evaluate('deliver', listing)
        page.locator('#pick').tap()
        page.locator('#choices [data-target=a]').tap()
        page.wait_for_function('() => !!window.hello')
        hello = page.evaluate('hello')
        assert hello['mediaFragments'] == 'frame-v1' and hello['viewport']['dpr'] == 300
        count = page.evaluate('''async () => {
            const frame = await records({id:1,padded:310000});
            await feed(frame);
            return frame.length;
        }''')
        assert count >= 7
        expect(page.locator('#plane canvas')).to_be_visible()
        resolution = page.evaluate('''() => {
            const c=document.querySelector('#plane canvas'), r=c.getBoundingClientRect();
            return [c.width,c.height,Math.round(r.width*devicePixelRatio),Math.round(r.height*devicePixelRatio)];
        }''')
        assert resolution[:2] == resolution[2:], resolution
        assert page.evaluate('pixel()[0]') > 200

        page.wait_for_function("() => commands.some(m=>m.type==='acquire')")
        page.evaluate('''() => {
            const claim=commands.find(m=>m.type==='acquire');
            deliver({...claim,type:'acquired',state:'CONTROLLING',revision:1,leaseId:'fixture',inputAck:'lease-v1'});
        }''')
        expect(page.locator('#qualityStatus')).to_be_hidden()
        page.locator('#more').tap()
        page.locator('#openQuality').tap()
        page.get_by_role('radiogroup', name='画质').get_by_role('radio', name='清晰').tap()
        page.locator('#qualitySheet [data-close]').tap()
        page.locator('#touchMode').tap()
        expect(page.locator('#overlaySheet')).to_be_hidden()
        box = page.locator('#pad').bounding_box()
        x, y = box['x'] + box['width'] / 2, box['y'] + box['height'] / 2
        cdp = context.new_cdp_session(page)
        for kind, distance in (('Start', 35), ('Move', 100), ('End', 0)):
            points = [{'x': x + sign * distance, 'y': y, 'id': i} for i, sign in enumerate((-1, 1), 1)] if distance else []
            cdp.send('Input.dispatchTouchEvent', {'type': 'touch' + kind, 'touchPoints': points})
        page.wait_for_function("() => commands.some(m=>m.type==='viewport'&&m.viewport.zoom>105&&m.viewport.preset==='hd')")
        view = page.evaluate("commands.filter(m=>m.type==='viewport'&&m.viewport.zoom>105).at(-1).viewport")
        assert view['roi'][2] - view['roi'][0] < 5000, view
        roi = [round(n * scale / 10000) for n, scale in zip(view['roi'], (1920, 1080, 1920, 1080))]
        roi[2] -= roi[0]
        roi[3] -= roi[1]
        page.evaluate('async args=>feed(await records(args))',
                      {'id': 2, 'kind': 'png', 'rev': view['revision'], 'roi': roi, 'color': '#00eb00'})
        assert page.evaluate('pixel()[1]') > 200
        point = page.locator('#plane canvas').bounding_box()
        tap_x, tap_y = point['x'] + .62 * point['width'], point['y'] + .45 * point['height']
        plane = page.locator('#plane').bounding_box()
        page.touchscreen.tap(tap_x, tap_y)
        tap = page.evaluate("commands.filter(m=>m.type==='tap').at(-1)")
        assert tap and abs(tap['x'] - (((tap_x - plane['x']) / plane['width'] * 1920 - 20) / 1880)) < .004, tap
        assert abs(tap['y'] - (((tap_y - plane['y']) / plane['height'] * 1080 - 10) / 1060)) < .004, tap

        page.evaluate('''async rev => {
            window.late = await records({id:3,padded:300000,kind:'png',rev});
            await feed(late.slice(0,1));
        }''', view['revision'])
        page.wait_for_timeout(1100)
        page.evaluate('feed(late.slice(1))')
        assert page.evaluate('pixel()[1]') > 200
        page.evaluate("async () => feed(await records({id:4,color:'#0000ff'}))")
        assert page.evaluate('pixel()[2]') > 200

        page.evaluate("async () => { window.old = await records({id:5,padded:300000}); await feed(old.slice(0,1)); }")
        page.locator('#pick').evaluate('button => button.click()')
        page.locator('#filmstripTray [data-target=b]').tap()
        page.wait_for_function("() => commands.some(m=>m.type==='selectTarget')")
        page.evaluate('''async () => {
            const selection=commands.find(m=>m.type==='selectTarget');
            deliver({...selection,type:'targetSelected',epoch:12});
            await feed(old.slice(1));
            await feed(await records({id:1,mediaEpoch:selection.media_epoch,epoch:12,color:'#fdea00'}));
        }''')
        assert page.evaluate('opens') == 1
        assert page.evaluate('pixel()[0]>200&&pixel()[1]>200')
        page.set_viewport_size({'width': 844, 'height': 390})
        page.wait_for_function("() => commands.some(m=>m.type==='viewport'&&m.viewport.orientation==='landscape')")
        page.locator('#pick').evaluate('button => button.click()')
        page.locator('#filmstripTray [data-target=a]').tap()
        page.wait_for_function("() => commands.some(m=>m.type==='selectTarget'&&m.windowId==='a')")
        page.evaluate('media.onclose()')
        page.wait_for_function("() => opens===2&&hello.windowId==='a'")
        page.evaluate("async () => feed(await records({id:1,epoch:13,color:'#00eb00'}))")
        assert page.evaluate('pixel()[1]>200')
        page.locator('#pick').evaluate('button => button.click()')
        page.locator('#filmstripTray [data-target=b]').tap()
        page.wait_for_function("() => commands.filter(m=>m.type==='selectTarget'&&m.windowId==='b').length===2")
        page.evaluate('''() => {
            const request=commands.filter(m=>m.type==='selectTarget').at(-1);
            media.onclose();
            deliver({...request,type:'targetSelected',error:'target_gone',
                binding:{windowId:'a',epoch:13,media_epoch:hello.media_epoch}});
        }''')
        page.wait_for_function("() => opens===3&&hello.windowId==='a'")
        assert not errors, errors
        print(f'Chrome DPR 3: canvas {resolution[0]}×{resolution[1]}, {count} chunks, ROI, source tap, still expiry, switch, and carrier replacement passed')
        context.close()
        browser.close()


if __name__ == '__main__':
    main()
