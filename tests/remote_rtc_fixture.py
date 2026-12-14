"""Opt-in WGC -> native H.264 -> Pion -> Chromium smoke. No OS input injection."""
import ctypes
import os
from pathlib import Path
import queue
import sys
import threading
import time
import tkinter as tk
from concurrent.futures import ThreadPoolExecutor
from types import SimpleNamespace
from unittest.mock import patch
from contextlib import contextmanager

import psutil
from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0,str(ROOT/'src'))
from nx import remote_rtc as rtc
from nx.remote_capture import capture
from nx.remote_windows import geometry, Grant
from nx.remote_stream import Streams, inputs as desktop_input
from nx.remote_control import Authority

class FixtureGrant(SimpleNamespace):
    lease = Grant.lease


class Desktop(Streams,SimpleNamespace):
    pass


def probe(hwnd):
    resources = Path(os.environ['NX_BUILD_ROOT'])/'resources'
    out = queue.Queue()
    g = FixtureGrant(wid='fixture',epoch='jpeg',authority=Authority(),seq=0,
        session={'mode':'wifi','notify':out.put,'channels':{'/v2/control':None}},
        frames={1:time.monotonic()},control=True,stream=object(),item=(hwnd,),deadline=time.monotonic()+30,
        check_identity=lambda:None,sync_pause=lambda:None)
    def reset():
        g.epoch='video'
        g.frames.clear()
    g.reset_geometry=reset
    with capture(resources,hwnd) as read:
        while not (frame:=read()):
            assert time.monotonic()<g.deadline
            time.sleep(.01)
        g.size=frame[0].size
        g.bounds=geometry(hwnd,g.size)
    inputs=[]
    def execute(grant,msg):
        assert msg["frameId"] in grant.frames and msg["generation"]==grant.authority.generation
        grant.seq=msg["seq"]
        inputs.append(msg['type'])
        return True
    owner=Desktop(paths=SimpleNamespace(resources=resources),lock=threading.RLock(),
        routes={'wifi':SimpleNamespace(interface=[SimpleNamespace(ip='127.0.0.1')])},
        grant=g,changes=0,live=lambda _:None)
    peer=g.peer=rtc.Peer(owner,g)
    @contextmanager
    def measure(*args):
        with encoder(*args) as (read,rect):
            print('hardware encoder',read.encoder_name)
            yield read,rect
    encoder=rtc.encoder
    with (sync_playwright() as pw, patch.object(rtc,'encoder',measure),
          patch.dict(os.environ,NX_ICE_SERVERS='[]'), patch.object(desktop_input,'acquire'),
          patch.object(desktop_input,'execute',execute)):
        browser=pw.chromium.launch(executable_path=os.environ['NX_BROWSER'],args=[
            '--allow-loopback-in-peer-connection','--no-proxy-server'])
        page=browser.new_page()
        page.route('http://127.0.0.1/',lambda r:r.fulfill(
            content_type='text/html',body='<video autoplay muted playsinline hidden></video>'))
        page.goto('http://127.0.0.1/')
        page.add_script_tag(content=(ROOT/'src/ui/remote-mobile/rtc.js').read_text().replace('export function','function'))
        page.evaluate("""()=>{
          const video=document.querySelector('video');
          window.rows=[]; window.messages=[]; window.ack=false; window.failed=false;
          window.player=playback(video,m=>messages.push(m),m=>{
            video.hidden=false;
            rows.push([performance.now()-start,m.encodeUs,video.videoWidth,video.videoHeight]);
            if(rows.length===1)player.send({type:'acquire',windowId:'fixture',epoch:m.epoch});
            if(window.lease&&!window.moved){
              window.moved=rows.length;
              player.send({...lease,type:'move',x:.2,y:.3,frameId:m.frameId,moveId:1});
            }
            if(rows.length===window.moved+8)
              player.send({...lease,type:'tap',value:'left',seq:1,frameId:m.frameId,moveId:1});
          },m=>{
            if(m.type==='acquired')window.lease=m;
            if(m.type==='ack'&&m.seq===1)ack=true;
          },()=>failed=true);
          window.start=performance.now()
        }""")
        worker=threading.Thread(target=peer.run)
        worker.start()
        media=None
        try:
            while time.monotonic()<g.deadline:
                while not out.empty():
                    row=out.get()
                    if row['op']=='trickle':
                        assert row['candidate']['candidate'].split()[4]=='127.0.0.1'
                    page.evaluate('m=>player.signal(m)',row)
                messages,count,failed=page.evaluate('()=>[messages.splice(0),rows.length,failed]')
                assert not failed and not peer.dead.is_set(),(count,peer.channels)
                for msg in messages:
                    if msg['op']=='trickle' and msg['candidate']['candidate'].split()[4]!='127.0.0.1':
                        # The browser can answer connectivity checks on localhost.
                        continue
                    if msg['op']=='offer':
                        msg['high']=False
                    msg["serial"]=peer.seq+1
                    peer.signal(msg)
                if peer.connected.is_set() and media is None:
                    media=threading.Thread(target=peer.video)
                    media.start()
                if count>=210:
                    break
                page.wait_for_timeout(10)
            rows,ack=page.evaluate('()=>[rows,ack]')
            assert len(rows)>=210 and all(r[2:]==[1056,704] for r in rows)
            assert sorted(inputs)==['move','tap'] and ack,inputs
            us=sorted(r[1] for r in rows)
            print('frames',len(rows),'first ms',round(rows[0][0],1),'steady fps',
                  round((len(rows)-31)*1000/(rows[-1][0]-rows[30][0]),2),
                  'encode us',us[len(us)//2],us[int(len(us)*.95)],'channels',inputs)
            addresses=set()
            for child in psutil.Process().children():
                if child.name()=='nx-webrtc.exe':
                    addresses={sock.laddr.ip for sock in child.net_connections()}
                    print('helper sockets',addresses)
            assert addresses=={'127.0.0.1'}
        finally:
            peer.close()
            if media: media.join(3)
            worker.join(3)
            browser.close()

if __name__=='__main__':
    root=tk.Tk()
    root.geometry('800x520+100+100')
    root.title('NX WGC fixture')
    label=tk.Label(root,bg='#164254',fg='white',font=('Consolas',34))
    label.pack(fill='both',expand=True)
    root.update()
    hwnd=ctypes.windll.user32.GetAncestor(root.winfo_id(),2)
    with ThreadPoolExecutor(1) as pool:
        result=pool.submit(probe,hwnd)
        while not result.done():
            label.config(text='NX WebRTC  %.3f'%time.monotonic())
            root.update()
            time.sleep(.016)
        root.destroy()
        result.result()
