// Run with Node 22+. No browser permissions or real socket required.
import assert from 'node:assert/strict';
import test from 'node:test';

globalThis.location=new URL('http://127.0.0.1/');
const {annexPlayer}=await import('../src/ui/remote-mobile/window.js');

const v1Offer={video:'annexb-v1',codec:'avc1.42401F'};
const hdOffer={annexHD:'avc1.42C01F'};
const fullHdOffer={annexFullHD:'avc1.42C028'};
const v2Meta={video:'annexb-v2',codec:hdOffer.annexHD,version:2,encoded:[640,360],configRev:1,media_epoch:1};

function fixture({offer=v1Offer,supports=()=>true,accept=()=>true,displaySize}={}){
  const acks=[],draws=[],closed=[],configurations=[],chunks=[],frames=new Map();
  let decoder,active=true,counter=0;
  globalThis.requestAnimationFrame=fn=>{frames.set(++counter,fn);return counter};
  globalThis.cancelAnimationFrame=id=>frames.delete(id);
  globalThis.EncodedVideoChunk=class{constructor(input){Object.assign(this,input)}};
  globalThis.VideoDecoder=class{
    constructor(callbacks){decoder=this;this.callbacks=callbacks}
    configure(config){
      configurations.push(config);
      if(!supports(config))throw new DOMException('unsupported codec','NotSupportedError');
      this.config=config;
    }
    decode(chunk){
      chunks.push(chunk);
      if(!accept(chunk,this.config))throw new DOMException('rejected coded sample','DataError');
      const id=Math.round(chunk.timestamp/55556);
      const [displayWidth,displayHeight]=displaySize??[this.config.codedWidth,this.config.codedHeight];
      this.callbacks.output({timestamp:chunk.timestamp,displayWidth,displayHeight,close:()=>closed.push(id)});
    }
    close(){this.state='closed'}
  };
  const player=annexPlayer((id,action)=>acks.push([id,action]),()=>active,m=>draws.push(m.frameId),offer);
  function push(id,key=false,epoch='a',protection=1,metadata={}){
    player.push({frameId:id,...v1Offer,key,epoch,protection,...metadata},new Uint8Array(8));
  }
  function pushV2(id,key=false,epoch='a',metadata={}){
    push(id,key,epoch,1,{...v2Meta,...metadata});
  }
  function paint(){for(const [id,fn] of frames){frames.delete(id);fn()}}
  return {acks,draws,closed,configurations,chunks,push,pushV2,paint,player,get decoder(){return decoder},mask(){active=false},fail(){decoder.callbacks.error()}};
}

test('missing frame suppresses deltas until a fresh key frame',()=>{
  const f=fixture();
  f.push(1,true);f.paint();f.push(3);f.push(4);f.push(5,true);f.paint();
  assert.deepEqual(f.draws,[1,5]);
  assert.deepEqual(f.acks,[[1,undefined],[3,'idr'],[4,'idr'],[5,undefined]]);
  assert.deepEqual(f.configurations.map(c=>c.codec),[v1Offer.codec,v1Offer.codec]);
  assert.deepEqual(f.chunks.map(c=>c.type),['key','key']);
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

test('negotiated HD and Full HD configure the actual dimensions and decode key then delta',()=>{
  for(const [offer,codec,encoded] of [
    [hdOffer,'avc1.42C01F',[1280,720]],
    [fullHdOffer,'avc1.42C028',[1920,1080]],
  ]){
    const f=fixture({offer}),metadata={codec,encoded};
    f.pushV2(1,true,'a',metadata);f.paint();f.pushV2(2,false,'a',metadata);f.paint();
    assert.deepEqual(f.configurations.map(c=>[c.codec,c.codedWidth,c.codedHeight]),[[codec,...encoded]]);
    assert.deepEqual(f.chunks.map(c=>c.type),['key','delta']);
    assert.deepEqual(f.draws,[1,2]);
    assert.deepEqual(f.acks,[[1,undefined],[2,undefined]]);
  }
});

test('an offer with HD codecs still supports the old v1 host and its fixed codec configuration',()=>{
  const f=fixture({offer:{...v1Offer,...hdOffer,...fullHdOffer}});
  f.push(1,true);f.paint();f.push(2);f.paint();
  assert.deepEqual(f.configurations.map(c=>[c.codec,c.codedWidth,c.codedHeight]),[['avc1.42401F',1056,704]]);
  assert.deepEqual(f.chunks.map(c=>c.type),['key','delta']);
  assert.deepEqual(f.draws,[1,2]);
  assert.deepEqual(f.acks,[[1,undefined],[2,undefined]]);
});

test('no compatible offer or an unsupported decoder requests JPEG without decoding',()=>{
  for(const [offer,metadata] of [
    [null],[{}],[v1Offer],[fullHdOffer],[{annexHD:'avc1.42C028'}],
    [{annexV2:'avc1.42C00D'},{codec:'avc1.42C00D',encoded:[320,240]}],
    [hdOffer,{codec:'avc1.42C028'}],
  ]){
    const f=fixture({offer});
    f.pushV2(1,true,'a',metadata);f.paint();
    assert.deepEqual(f.configurations,[]);
    assert.deepEqual(f.chunks,[]);
    assert.deepEqual(f.acks,[[1,'jpeg']]);
    assert.deepEqual(f.draws,[]);
  }
  const noLegacy=fixture({offer:hdOffer});
  noLegacy.push(1,true);noLegacy.paint();
  assert.deepEqual(noLegacy.configurations,[]);
  assert.deepEqual(noLegacy.acks,[[1,'jpeg']]);
  const unsupported=fixture({offer:hdOffer,supports:()=>false});
  unsupported.pushV2(1,true);unsupported.pushV2(2,true);unsupported.paint();
  assert.equal(unsupported.configurations.length,1);
  assert.equal(unsupported.decoder.state,'closed');
  assert.deepEqual(unsupported.chunks,[]);
  assert.deepEqual(unsupported.acks,[[1,'jpeg'],[2,'jpeg']]);
  assert.deepEqual(unsupported.draws,[]);
});

test('mismatched v2 metadata or decoded dimensions cannot paint a frame',()=>{
  for(const [offer,metadata] of [
    [hdOffer,{codec:'avc1.42401F'}],[hdOffer,{version:1}],[hdOffer,{configRev:0}],
    [hdOffer,{encoded:[641,360]}],[hdOffer,{encoded:[1296,360]}],[hdOffer,{encoded:[1280,736]}],
    [fullHdOffer,{codec:'avc1.42C028',encoded:[1936,1080]}],
    [fullHdOffer,{codec:'avc1.42C028',encoded:[1920,1104]}],
  ]){
    const f=fixture({offer});
    f.pushV2(1,true,'a',metadata);f.paint();
    assert.deepEqual(f.configurations,[]);
    assert.deepEqual(f.chunks,[]);
    assert.deepEqual(f.acks,[[1,'jpeg']]);
    assert.deepEqual(f.draws,[]);
  }
  const f=fixture({offer:hdOffer,displaySize:[640,352]});
  f.pushV2(1,true);f.paint();
  assert.deepEqual(f.chunks.map(c=>c.type),['key']);
  assert.deepEqual(f.closed,[1]);
  assert.deepEqual(f.draws,[]);
  assert.deepEqual(f.acks,[[1,'jpeg']]);
});

test('a decoder rejecting the coded key frame requests JPEG and suppresses later H.264',()=>{
  const f=fixture({offer:hdOffer,accept:()=>false});
  f.pushV2(1,true);f.pushV2(2);f.paint();
  assert.deepEqual(f.chunks.map(c=>c.type),['key']);
  assert.equal(f.decoder.state,'closed');
  assert.deepEqual(f.draws,[]);
  assert.deepEqual(f.acks,[[1,'jpeg'],[2,'jpeg']]);
});

test('v2 size, config revision, epoch and reconnect each require a fresh IDR',()=>{
  const f=fixture({offer:hdOffer});
  f.pushV2(1,true);f.paint();
  const old=f.decoder;
  const resized={encoded:[960,540]};
  f.pushV2(2,false,'a',resized);f.paint();
  assert.equal(old.state,'closed');
  f.pushV2(3,true,'a',resized);f.paint();
  const big=f.decoder;
  f.pushV2(4,false,'a',{...resized,configRev:3});
  assert.equal(big.state,'closed');
  f.pushV2(5,true,'a',{...resized,configRev:3});f.paint();
  const previousEpoch=f.decoder;
  f.pushV2(6,false,'b',{...resized,configRev:3});
  assert.equal(previousEpoch.state,'closed');
  f.pushV2(7,true,'b',{...resized,configRev:3});f.paint();
  assert.deepEqual(f.draws,[1,3,5,7]);
  assert.deepEqual(f.acks,[[1,undefined],[2,'idr'],[3,undefined],[4,'idr'],[5,undefined],[6,'idr'],[7,undefined]]);
  assert.deepEqual(f.configurations.map(c=>[c.codedWidth,c.codedHeight]),[[640,360],[960,540],[960,540],[960,540]]);
  f.player.reset();

  const reconnected=fixture({offer:hdOffer});
  reconnected.pushV2(1,false,'b');reconnected.paint();
  assert.deepEqual(reconnected.configurations,[]);
  reconnected.pushV2(2,true,'b');reconnected.paint();
  assert.deepEqual(reconnected.draws,[2]);
  assert.deepEqual(reconnected.acks,[[1,'idr'],[2,undefined]]);
});
