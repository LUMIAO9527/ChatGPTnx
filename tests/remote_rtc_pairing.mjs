import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
const source=readFileSync(new URL('../src/ui/remote-mobile/rtc.js',import.meta.url));
const {playback}=await import('data:text/javascript;base64,'+source.toString('base64'));
let pc,callback;
const ctl={}, draws=[];
globalThis.RTCPeerConnection=class{
  constructor(){pc=this}
  createDataChannel(name){return name==='ctl'?ctl:{}}
  addTransceiver(){return {setCodecPreferences(){}}}
  async createOffer(){return {sdp:'test'}}
  async setLocalDescription(offer){this.localDescription=offer}
  close(){}
};
globalThis.RTCRtpReceiver={getCapabilities:()=>({codecs:[
  {mimeType:'video/h264',sdpFmtpLine:'packetization-mode=1;profile-level-id=42e020'}
]})};
globalThis.MediaStream=class{};
globalThis.document={createElement:()=>({
  getContext(){return {drawImage:src=>{this.pixel=src.pixel}}}
})};
const video={videoWidth:8,videoHeight:8,async play(){},requestVideoFrameCallback(cb){callback=cb}};
const player=playback(video,()=>{},(frame,image)=>draws.push([frame.id,image.pixel]),
  ()=>{},()=>assert.fail('unexpected fallback'));
player.signal({op:'ready',peer:'test',ice:[]});
await new Promise(resolve=>setImmediate(resolve));
pc.ontrack({track:{}});
function show(ts){video.pixel=ts;callback(0,{rtpTimestamp:ts})}
function proof(ts){ctl.onmessage({data:JSON.stringify({type:'rtc-frame',rtpTimestamp:ts,frame:{id:ts}})})}
proof(11);show(11);
show(12);video.pixel=99;proof(12);
show(13);player.mask(true);show(14);player.mask(false);proof(13);proof(14);
show(15);show(16);proof(15);proof(16);
assert.deepEqual(draws,[[11,11],[12,12],[16,16]]);
player.close();
