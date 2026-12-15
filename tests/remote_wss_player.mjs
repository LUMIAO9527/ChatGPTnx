// Run with Node 22+. No browser permissions or real socket required.
import assert from 'node:assert/strict';
import test from 'node:test';

globalThis.location=new URL('http://127.0.0.1/');
const {annexPlayer}=await import('../src/ui/remote-mobile/window.js');

function fixture(){
  const acks=[],draws=[],closed=[],frames=new Map();
  let decoder,active=true,counter=0;
  globalThis.requestAnimationFrame=fn=>{frames.set(++counter,fn);return counter};
  globalThis.cancelAnimationFrame=id=>frames.delete(id);
  globalThis.EncodedVideoChunk=class{constructor(input){Object.assign(this,input)}};
  globalThis.VideoDecoder=class{
    constructor(callbacks){decoder=this;this.callbacks=callbacks}
    configure(){}
    decode(chunk){
      const id=Math.round(chunk.timestamp/55556);
      this.callbacks.output({timestamp:chunk.timestamp,close:()=>closed.push(id)});
    }
    close(){this.state='closed'}
  };
  const player=annexPlayer((id,action)=>acks.push([id,action]),()=>active,m=>draws.push(m.frameId));
  function push(id,key=false,epoch='a'){
    player.push({frameId:id,video:'annexb-v1',codec:'avc1.42401F',key,epoch,protection:1},new Uint8Array(8));
  }
  function paint(){for(const [id,fn] of frames){frames.delete(id);fn()}}
  return {acks,draws,closed,push,paint,player,mask(){active=false},fail(){decoder.callbacks.error()}};
}

test('missing frame suppresses deltas until a fresh key frame',()=>{
  const f=fixture();
  f.push(1,true);f.paint();f.push(3);f.push(4);f.push(5,true);f.paint();
  assert.deepEqual(f.draws,[1,5]);
  assert.deepEqual(f.acks,[[1,undefined],[3,'idr'],[4,'idr'],[5,undefined]]);
});

test('epoch, masking and detaching invalidate deferred draws',()=>{
  const f=fixture();
  f.push(1,true);f.push(2,false,'b');f.push(3,true,'b');f.mask();f.paint();
  assert.deepEqual(f.closed,[1,3]);
  assert.deepEqual(f.acks,[[1,'idr'],[2,'idr'],[3,'idr']]);
  assert.deepEqual(f.draws,[]);
  const g=fixture();
  g.push(4,true);g.player.reset();g.paint();
  assert.deepEqual(g.closed,[4]);assert.deepEqual(g.acks,[]);assert.deepEqual(g.draws,[]);
});

test('bound the queue, fall back on error, never display stale callbacks',()=>{
  for(const overload of [false,true]){
    const f=fixture();
    f.push(1,true);f.push(2);f.push(3);
    if(!overload)f.fail();
    f.push(4,true);f.paint();
    assert.deepEqual(f.acks,[[1,'jpeg'],[2,'jpeg'],[3,'jpeg'],[4,'jpeg']]);
    assert.deepEqual(f.closed,[1,2,3]);assert.deepEqual(f.draws,[]);
  }
});

test('a stalled compositor releases frames and requests JPEG',async()=>{
  const f=fixture();
  f.push(1,true);f.push(2);
  await new Promise(resolve=>setTimeout(resolve,800));
  f.paint();
  assert.deepEqual(f.acks,[[1,'jpeg'],[2,'jpeg']]);
  assert.deepEqual(f.closed,[1,2]);assert.deepEqual(f.draws,[]);
});
