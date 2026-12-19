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
  function push(id,key=false,epoch='a',protection=1){
    player.push({frameId:id,video:'annexb-v1',codec:'avc1.42401F',key,epoch,protection},new Uint8Array(8));
  }
  function paint(){for(const [id,fn] of frames){frames.delete(id);fn()}}
  return {acks,draws,closed,push,paint,player,get decoder(){return decoder},mask(){active=false},fail(){decoder.callbacks.error()}};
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

test('an empty prepared decoder requires a fresh key frame and matching protection',()=>{
  const f=fixture();
  f.push(1,true);f.paint();f.push(2);
  const old=f.decoder;
  f.player.reset('idr');
  f.player.prepare({epoch:'a',protection:2});
  const ready=f.decoder;
  assert.notEqual(ready,old);
  assert.equal(old.state,'closed');
  f.push(3,false,'a',2);f.paint();
  assert.deepEqual(f.draws,[1]);
  assert.deepEqual(f.acks,[[1,undefined],[2,'idr'],[3,'idr']]);
  f.push(4,true,'a',2);f.paint();
  assert.equal(f.decoder,ready);
  f.player.reset('idr');
  f.player.prepare({epoch:'a',protection:3});
  const other=f.decoder;
  f.push(5,false,'a',4);
  assert.equal(other.state,'closed');
  f.push(6,true,'a',4);f.mask();f.paint();
  assert.deepEqual(f.draws,[1,4]);
  assert.deepEqual(f.acks.slice(-2),[[5,'idr'],[6,'idr']]);
});

test('speculative setup failure leaves normal key frame setup available',()=>{
  const f=fixture();
  f.push(1,true);f.paint();f.player.reset();
  const old=f.decoder;
  f.player.prepare({epoch:'other',protection:2});
  assert.equal(f.decoder,old);
  f.player.prepare({epoch:'a',protection:2});
  f.fail();
  f.push(2,true,'a',2);f.paint();
  assert.deepEqual(f.draws,[1,2]);
  assert.deepEqual(f.acks,[[1,undefined],[2,undefined]]);
});
