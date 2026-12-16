"""Loopback picker driver. All observations are numeric or fixture-defined labels."""
import json
import sys
import threading
import time
import traceback
from contextlib import contextmanager
from pathlib import Path
from types import MethodType

from PIL import Image, ImageDraw
import ui_picker_checks as ui
from test_remote_picker import ROOT, PICK, NEST, SingleWindow, SIZE, stream, win, native_probe
from nx import remote_routes as routes
from nx.remote_assets import FILES, source_digest


def run(launch, mode):
    start = time.monotonic()
    done = threading.Event()
    events, epochs, actions, claims = [], {}, [], []
    live = {ROOT}
    sim = SingleWindow()
    sim.setUp()

    output = threading.Lock()

    def log(event, *values):
        row = (round((time.monotonic()-start)*1000), event, *values)
        with output:
            events.append(row)
            print(*row, flush=True)

    request = routes.Route.request
    def receive(route, ws, req):
        if req.path == '/diagnostics' and not req.error:
            for event, n, at in json.loads(req.body):
                assert event.isalpha() and len(event)<32 and type(n) is int and type(at) is int
                log(event, n, at)
                if event in ('passed','failed'):
                    done.set()
            return route.reply(200)
        return request(route, ws, req)

    @contextmanager
    def capture(resources, hwnd, *, monitor, overlay):
        assert not monitor and hwnd in live
        log('open', hwnd)
        image = Image.new('RGB',SIZE,{ROOT:'red',PICK:'blue',NEST:'lime'}[hwnd])
        if hwnd==PICK:
            draw=ImageDraw.Draw(image)
            for x,label in [(200,'Select'),(400,'Cancel'),(600,'Close')]:
                draw.rectangle((x-70,270,x+70,330),outline='white')
                draw.text((x-20,295),label,fill='white')
        ready = time.monotonic() + (.25 if hwnd!=ROOT else 0)
        def read():
            if hwnd not in live:
                log('destroyed', hwnd)
                raise OSError()
            if time.monotonic() >= ready:
                return image,time.monotonic_ns()
        try:
            yield read
        finally:
            log('closed', hwnd)

    def observe(a,screen):
        assert not screen
        a.follow.probe=MethodType(native_probe,a.follow)
        threading.Thread(target=a.follow.inspect,args=(lambda:False,),daemon=True).start()

    def channel(method):
        def wrapped(ws,*args):
            if method == 'frames':
                send, recv = ws.send, ws.recv
                def transmit(data):
                    m=json.loads(data[4:4+int.from_bytes(data[:4],'big')])
                    log('waitAck',m['targetRev'],epochs.setdefault(m['epoch'],len(epochs)),
                        m['protection'],m['frameId'])
                    send(data)
                def read(timeout):
                    raw=recv(timeout=timeout)
                    log('ack',json.loads(raw)['ack'])
                    return raw
                ws.send,ws.recv=transmit,read
            try:
                getattr(stream.Streams,method)(remote,ws,*args)
            except Exception as e:
                log(method,type(e).__name__,getattr(e,'rcvd_then_sent',None),
                    [(f.name,f.lineno) for f in traceback.extract_tb(e.__traceback__)])
                raise
            finally:
                log(method+'Exit')
        return wrapped

    def command(s,m,peer=None):
        k=m['type']
        if k=='windows':
            s['autoEnter']=True
        r=stream.Streams.command(remote,s,m,peer)
        if k=='acquire':
            log(k,sim.fg,m['frameId'],bool(m.get('shown')),r['type'])
            assert r['type']=='acquired' and m['shown']
            claims.append((sim.fg,remote.grant.follow.fields()['viewId'],remote.grant.lease))
        if k=='tap':
            assert r['type']=='ack' and sim.injected[-1]==sim.fg
            actions.append(sim.fg)
            log('tap',sim.fg,len(actions))
            if sim.fg==ROOT and len(actions)%3==1:
                live.add(PICK)
                sim.open_picker()
            elif sim.fg==PICK:
                x,y=m['x']*800,m['y']*600
                button, = [i for i in (200,400,600) if abs(x-i)<=70 and abs(y-300)<=30]
                assert button==(200,400,400,600)[len(actions)//3]
                log('button',button)
                sim.disabled=sim.visible=False
                sim.fg=ROOT
                remote.monitor()
                log('parentEnabled',remote.grant.follow.waiting)
                def destroy():
                    with remote.lock:
                        live.remove(PICK)
                        log('destroy',PICK)
                        remote.monitor()
                threading.Timer(.11,destroy).start()
            remote.monitor()
        return r

    try:
        win.gui.IsWindow=live.__contains__
        win.u.SetThreadDpiAwarenessContext=lambda _: -4
        sim.replace(routes.Route,request=receive)
        sim.replace(stream,unlocked=lambda:None,threading=threading,time=time,capture=capture,
                    observe=observe,supports_overlay=lambda _:True,catalogue=lambda _: {'app':win.identity(ROOT)})
        sim.replace(stream.rtc,upgrade=lambda *_:None)
        with ui.fixture(True) as remote:
            remote.paths.resources=remote.paths.data
            dest=remote.paths.resources/'remote-mobile'
            dest.mkdir()
            for name in FILES:
                folder=ui.ROOT_DIR/'src/ui' if name=='tokens.css' else ui.ROOT_DIR/'src/ui/remote-mobile'
                data=(folder/name).read_bytes()
                if name=='app.js':
                    data=data.replace(b'win.message(m);',b"win.message(m);if(m.type==='ack')fixtureAck();")
                    data+=b'\n'+Path(__file__).with_suffix('.js').read_bytes().replace(b'__CASE__',mode.encode())
                if name=='window.js':
                    for needle,event,var in [('if(valid(meta))boundary(meta);','rx','meta'),
                                             ('rendered=m;renderedAt=when;','shown','m'),
                                             ('function claim(type,m,generation){','claim','m'),
                                             ('try{paint(meta,image)','paint','meta')]:
                        assert needle.encode() in data
                        data=data.replace(needle.encode(),(needle+';diag("'+event+'",'+var+'.frameId);').encode())
                (dest/name).write_bytes(data)
            sim.replace(routes,SOURCE_SHA256=source_digest({name:(dest/name).read_bytes() for name in FILES}))
            remote.supported=True
            remote.control,remote.frames,remote.command=channel('control'),channel('frames'),command
            with launch(remote.url):
                assert done.wait(24), 'host timeout'
                assert any(row[1]=='passed' for row in events)
                if mode=='hidden':
                    time.sleep(.4)
                    assert not remote.grant and any(row[1]=='hidden' for row in events)
                else:
                    if mode in ('drop','late'):
                        assert sum(row[1]=='held' for row in events)==4
                    assert actions==[ROOT,PICK,ROOT]*4
                    assert [c[0] for c in claims]==[ROOT]+[PICK,ROOT]*4
                    assert len({v for h,v,l in claims if h==ROOT})==1
                    assert len({l for h,v,l in claims})==9
                    assert not any(row[1].endswith('Exit') for row in events)
    finally:
        sim.doCleanups()


if __name__=='__main__':
    with ui.browser_session(Path(sys.argv[1])) as browser:
        @contextmanager
        def launch(url):
            page=browser.new_page(viewport=dict(width=390,height=844),has_touch=True)
            page.on('pageerror',lambda e:print('pageerror',e.name))
            try:
                page.goto(url)
                yield
            finally:
                page.close()
        for case in sys.argv[2:] or ('normal','drop','late','hidden'):
            run(launch,case)
