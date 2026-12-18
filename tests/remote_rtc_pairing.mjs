import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
const source=readFileSync(new URL('../src/ui/remote-mobile/rtc.js',import.meta.url));
const {playback}=await import('data:text/javascript;base64,'+source.toString('base64'));
let pc,callback,buffer,loaded=0;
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
globalThis.document={createElement:()=>buffer=({
  getContext(){return {drawImage:src=>{this.pixel=src.pixel}}}
})};
const classes=new Set();
const video={classList:{add:name=>classes.add(name),remove:name=>classes.delete(name)},pause(){},load(){loaded++},videoWidth:8,videoHeight:8,async play(){},requestVideoFrameCallback(cb){callback=cb}};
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
proof(16);
assert.equal(draws.length,3);
show(17);
const late=callback;
player.mask(true,false);
assert.equal(buffer.width,0);
assert.ok(video.srcObject);
assert.ok(classes.has('decoding'));
player.mask(true,true);
assert.ok(!classes.has('decoding'));
assert.equal(video.srcObject,null);
assert.ok(loaded);
proof(18);
player.mask(false);
assert.ok(video.srcObject);
late(0,{rtpTimestamp:19});proof(19);
show(18);
assert.equal(draws.length,3);
show(20);proof(20);
assert.deepEqual(draws.at(-1),[20,20]);
show(21);
const stale=callback,oldProof=ctl.onmessage;
player.close();
assert.equal(buffer.width,0);
assert.equal(buffer.height,0);
assert.equal(video.srcObject,null);
assert.ok(video.hidden);
player.signal({op:'ready',peer:'second',ice:[]});
await new Promise(resolve=>setImmediate(resolve));
pc.ontrack({track:{}});
oldProof({data:JSON.stringify({type:'rtc-frame',rtpTimestamp:22,frame:{id:22}})});
show(22);stale(0,{rtpTimestamp:23});proof(23);
assert.equal(draws.length,4);
proof(24);show(24);
assert.deepEqual(draws.at(-1),[24,24]);
player.close();
assert.ok(!classes.has('decoding'));
let reject;
video.play=()=>new Promise((_,fail)=>{reject=fail});
player.signal({op:'ready',peer:'third',ice:[]});
await new Promise(resolve=>setImmediate(resolve));
pc.ontrack({track:{}});
player.mask(true);
video.play=async()=>{};
player.mask(false);
reject(new Error('detached play'));
await new Promise(resolve=>setImmediate(resolve));
proof(25);show(25);
assert.deepEqual(draws.at(-1),[25,25]);
player.close();
console.log('PASS stale play rejection and detached decoder class');
console.log('PASS matching, reordered, duplicate, masked proof, hard detach, late callbacks, close and replacement');
