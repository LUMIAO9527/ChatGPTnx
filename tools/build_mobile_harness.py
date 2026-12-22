"""Local-only browser fixture. Uses the production HTTP parser, auth and WS transport."""
from contextlib import contextmanager
from pathlib import Path
import ipaddress
import os
import sys
import tempfile
import threading
import time
from types import SimpleNamespace
import json
from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0,str(ROOT/'src'))
from nx.remote import Remote
from nx.remote_routes import Listener, Route
from nx.remote_stream import packet


class Demo(Remote):
    def save(self):
        pass

    def status(self):
        now = self.now
        accounts = [dict(name=name,id=str(i),current=i==0,plan='Plus',available=True,windows=[
            dict(label=label,remaining=remaining,resetsAt=now+delay)
            for label,remaining,delay in [('5h',quota,7200),('周',quota-10,86400)]])
            for i,(name,quota) in enumerate([('研究',62),('日常',88),('备用',41)])]
        return dict(revision=1,quotaUpdatedAt=now,accounts=accounts,current=accounts[0],nextId='1',
                    usage=dict(today=12345,week=84321,agents={'codex':60000,'claude':24321},
                               costs=[dict(currency='USD',min='1.23',max='1.23',partial=False)]),
                    switching={'active':False},resume=dict(enabled=True,autoRelay=True,
                    latest=dict(label='正在接续',updatedAt=now,done=2,failed=1,blocked=1,waiting=1,total=5)))

    def control(self,ws):
        listing = dict(type='list',status=self.status(),supported=True,
                                windows=[dict(id='main',label='整个桌面 · 屏幕 1（主屏）',control=True),
                                         dict(id='second',label='整个桌面 · 屏幕 2',control=True),
                                         dict(id='orca',label='Orca · 1',control=True),
                                         dict(id='fixture',label='Terminal · 2',control=True),
                                         dict(id='chrome',label='Chrome · 3',control=True)])
        for i,row in enumerate(listing['windows']):
            row.update(kind='display' if i<2 else 'window',primary=i==0)
        if getattr(self,'native_titles',False):
            listing['windows']=[dict(id='1a-2b-3c',title='文档 · 测试'),dict(id='2a-2b-3c',title='终端')]
        ws.send(json.dumps(dict(listing, windows=[], note='unknown')))
        while True:
            m = json.loads(ws.recv(timeout=6))
            self.messages.append(m)
            if m['type']=='windows':
                if getattr(self,'silent',False):
                    continue
                response = dict(listing,windows=[],note='empty') if getattr(self,'empty',False) else listing
            elif m['type']=='acquire':
                response = dict(type='acquired',leaseId='demo',inputAck='lease-v1')
                if hasattr(self,'activate_test_window') and not self.activate_test_window(m):
                    response = dict(type='focus',windowId=m['windowId'],epoch=m['epoch'])
            elif m['type']=='leave':
                with self.lock:
                    old=ws.session['channels'].pop('/v2/frames',None)
                response = dict(type='released',left=True)
                if old:
                    old.close()
            else:
                response = dict(type='ack',seq=m.get('seq'))
                if m['type'] in ('key','text'):
                    response.update(leaseId=m['leaseId'])
                if m['type'] in ('mouse_down','mouse_up'):
                    response.update(gestureId=m['gestureId'])
            ws.send(json.dumps(response))

    def frames(self,ws,hello):
        image = Image.new('RGB',(800,520),'#17191d')
        draw = ImageDraw.Draw(image)
        draw.rectangle((0,0,800,52),fill='#313438')
        font = ImageFont.truetype('consola.ttf',26)
        for y,t,color in [(10,'  >_  Terminal                              +   ×','#ffffff'),
                          (90,'  C:\\Projects> python check.py','#f1f1f1'),
                          (152,'  Running local checks...','#c0c4cf'),
                          (214,'  [OK]  Desktop preview','#74dba1'),
                          (264,'  [OK]  Mobile preview','#74dba1'),
                          (352,'  C:\\Projects> _','#f1f1f1')]:
            draw.text((4,y),t,fill=color,font=font)
        overlay = hello.get('pointer')=='overlay-v1'
        if not overlay:
            draw.polygon([(420,270),(420,306),(430,296),(441,315),(448,311),(437,292),(452,292)],fill='white')
        i=0
        while True:
            i+=1
            ws.send(packet(image,dict(epoch='demo',frameId=i,size=image.size,overlay=overlay,protection=0),960))
            assert json.loads(ws.recv(timeout=3))=={'ack':i}
            time.sleep(.1)


@contextmanager
def fixture(approve=False):
    with tempfile.TemporaryDirectory() as folder:
        r = Demo(SimpleNamespace(data=Path(folder),resources=Path(os.getenv('NX_BUILD_ROOT', ROOT/'_wip/build'))/'resources'))
        r.bridge,r.messages,r.now = r,[],int(time.time())
        sock = Listener('127.0.0.1',0,ipaddress.ip_network('127.0.0.1/32'))
        origin = 'http://127.0.0.1:'+str(sock.getsockname()[1])
        route = Route(r,'wifi',sock,origin)
        route.enabled = r.enabled = True
        r.routes['wifi']=route
        r.url = r.auth.issue('wifi',origin)
        r.origin = origin
        def confirm():
            while not r.stop.wait(.05):
                with r.lock:
                    if r.auth.pending:
                        r.auth.decide(next(iter(r.auth.pending)),True,True)
                        return
        if approve:
            threading.Thread(target=confirm,daemon=True).start()
        try:
            yield r
        finally:
            r.close()
