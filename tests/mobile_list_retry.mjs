import {readFileSync} from 'node:fs';
import {createHash} from 'node:crypto';
import {runInNewContext} from 'node:vm';
import {test} from 'node:test';
import assert from 'node:assert/strict';

function source(name){
  const data=readFileSync(new URL('../src/ui/remote-mobile/'+name,import.meta.url),'utf8').replaceAll('\r\n','\n');
  console.log(name,'LF SHA-256',createHash('sha256').update(data).digest('hex'));
  return data;
}
const app=source('app.js'),ui=source('window.js');
function cut(text,from,to){
  const a=text.indexOf(from),b=text.indexOf(to,a);
  assert.ok(a>=0&&b>a);
  return text.slice(a,b);
}
const error={type:'list',note:'error',stopped:true,windows:[]};
const full={type:'list',status:{revision:7},supported:true,windows:[{id:'example'}]};
const stop={type:'list',note:'stopped',stopped:true,windows:[]};

function fixture(){
  let now=10000,id=0,active;
  const jobs=new Map(),sent=[],elements=new Map();
  const $=name=>{
    if(!elements.has(name)){
      const attrs=new Set();
      elements.set(name,{hidden:false,classList:{add(){},remove(){},toggle(){}},
        setAttribute:k=>attrs.add(k),hasAttribute:k=>attrs.has(k),removeAttribute:k=>attrs.delete(k)});
    }
    return elements.get(name);
  };
  const state={rows:0,opens:0,hint:''};
  function socket(){
    const channel=active={readyState:1,close(){this.readyState=3},
      send(raw){
        const m=JSON.parse(raw);
        assert.deepEqual(m,{type:'windows'});
        sent.push(now);
        state.onRequest?.(channel);
      }};
    return channel;
  }
  const view={stopFiles(){},leave(){state.rows=0;env.finishList('')},open(){state.opens++;env.requestList()},
    listTimeout(){env.finishList('timeout')},refresh(){env.requestList()},bind(){},message(m){
      if(m.type==='list'){state.rows=m.windows.length;state.hint=m.note||'';env.finishList('')}
    }};
  const env={$,socket,ws:null,online:false,session:{csrf:'view-1',write:true},last:null,
    document:{hidden:false},win:view,route:()=>'',directLabel:()=>'',status(){},note(){},clearInterval(){},ping:null,retry:null,
    page:$('#screen'),refresh:$('#refresh'),choices:[],Date:{now:()=>now},
    clearTimeout:k=>jobs.delete(k),setTimeout(fn,ms){jobs.set(++id,{fn,at:now+ms});return id}};
  // Only list handling, manual refresh and teardown run. Transport, view and time are in memory.
  runInNewContext([
    cut(app,'function showRoute(){','async function refreshStatus'),
    cut(app,'function command(data)','const win=windows'),
    cut(ui,'  const reasons=','  // Keep pointer'),
    cut(app,'let generation=','  const opened=')+'}',
    cut(app,'function hide(event){','addEventListener(\'pagehide\''),
    'connect()'
  ].join('\n'),env,{timeout:500});
  function advance(ms){
    const end=now+ms;
    for(let guard=0;guard<10000;guard++){
      const item=[...jobs].sort((a,b)=>a[1].at-b[1].at)[0];
      if(!item||item[1].at>end){now=end;return}
      jobs.delete(item[0]);now=item[1].at;item[1].fn();
    }
    assert.fail('timer loop');
  }
  function emit(m,s=active){s.onmessage({data:JSON.stringify(m)})}
  return {state,sent,advance,emit,jobs,manual:()=>env.requestList(),busy:()=>$('#refresh').hasAttribute('aria-busy'),active:()=>active,
    reply(m){state.onRequest=s=>env.setTimeout(()=>emit(m,s),1)},
    disconnect:()=>env.disconnect(active,false),hide(){env.document.hidden=true;env.hide()},
    reconnect(){env.disconnect(active,false);env.session={csrf:'view-2',write:true};env.connect()}};
}

for(const mode of ['initial','reconnect']){
  test(mode+' same revision only sent on windows',()=>{
    const f=fixture();
    if(mode==='reconnect'){f.emit(full);f.reconnect()}
    const n=f.sent.length;f.reply(full);f.emit(error);
    f.advance(2999);assert.equal(f.sent.length,n);
    f.advance(2);assert.equal(f.state.rows,1);assert.equal(f.state.opens,0);
    f.advance(120000);assert.equal(f.sent.length,n+1);assert.equal(f.jobs.size,0);
  });
}
test('sustained errors back off and unsolicited errors do not delay retry',()=>{
  const f=fixture();f.reply(error);f.emit(error);
  for(let i=0;i<600;i++){f.advance(100);f.emit(error)}
  assert.deepEqual(f.sent.map(t=>t-10000),[3000,9000,21000,45000]);
  f.advance(540000);assert.equal(f.sent.length,13);
  console.log('ten-minute offsets (ms)',f.sent.map(t=>t-10000).join(','));
  f.emit(full);assert.equal(f.jobs.size,0);assert.equal(f.state.opens,0);
});
test('silence expires one request before scheduling another',()=>{
  const f=fixture();f.emit(error);f.advance(3000);assert.equal(f.sent.length,1);
  f.manual();f.manual();f.advance(5999);assert.equal(f.sent.length,1);
  f.advance(6001);assert.equal(f.sent.length,2);
  f.emit(full);f.advance(120000);assert.equal(f.sent.length,2);
});
test('manual refresh coalesces, including with a pending automatic retry',()=>{
  const f=fixture();f.emit(error);f.advance(2000);f.manual();f.manual();
  f.advance(2000);assert.equal(f.sent.length,1);f.emit(full);
  assert.equal(f.jobs.size,0);assert.equal(f.state.opens,0);
});
for(const action of ['stop','disconnect','hide','reconnect','success']){
  for(const inFlight of [false,true])test(action+' cancels '+(inFlight?'in-flight deadline':'backoff'),()=>{
    const f=fixture();f.emit(error);if(inFlight)f.advance(3000);
    const old=f.active(),callbacks=[...f.jobs.values()].map(x=>x.fn);
    assert.ok(callbacks.length);
    const n=f.sent.length;
    if(action==='stop')f.emit(stop);
    else if(action==='success')f.emit(full);
    else f[action]();
    assert.equal(f.jobs.size,0);
    if(action!=='success'){f.emit(full,old);f.emit(error,old);assert.equal(f.state.rows,0)}
    callbacks.forEach(fn=>fn());f.advance(120000);
    assert.equal(f.sent.length,n);assert.equal(f.jobs.size,0);
    if(action==='stop')assert.equal(f.state.hint,'stopped');
  });
}
test('incomplete reply does not end recovery; complete empty list does',()=>{
  const f=fixture();f.emit(error);f.advance(3000);f.emit({...full,status:undefined});
  assert.equal(f.state.rows,0);assert.equal(f.jobs.size,1);
  f.emit({...full,windows:[],note:'empty'});assert.equal(f.jobs.size,0);
});
test('manual timeout releases the spinner and unlocks the next manual request',()=>{
  const f=fixture();f.emit(error);f.manual();assert.equal(f.jobs.size,1);assert.ok(f.busy());
  f.advance(6000);assert.ok(!f.busy());f.manual();assert.equal(f.sent.length,2);
  f.emit(full);assert.equal(f.jobs.size,0);assert.ok(!f.busy());
});
test('handshake asks for the list only, not a target',()=>{
  const f=fixture();f.emit({...full,note:'unknown',windows:[]});
  assert.equal(f.state.opens,0);assert.equal(f.sent.length,1);f.manual();
  assert.equal(f.sent.length,1);f.emit(full);assert.equal(f.jobs.size,0);
});
test('late completion during backoff cancels a timed-out request chain',()=>{
  const f=fixture();f.emit(error);f.advance(9000);
  const [saved]=f.jobs.values();assert.ok(saved);
  f.emit(full);saved.fn();f.advance(60000);
  assert.equal(f.sent.length,1);assert.equal(f.state.rows,1);assert.equal(f.jobs.size,0);
});
test('unflagged error and an error with status also recover',()=>{
  for(const m of [{...error,stopped:false},{...full,note:'error',windows:[]}]){
    const f=fixture();f.reply(full);f.emit(m);f.advance(3001);
    assert.equal(f.sent.length,1);assert.equal(f.state.rows,1);assert.equal(f.jobs.size,0);
  }
});
test('manual refresh replaces the backoff; obsolete timer cannot resend',()=>{
  const f=fixture();f.emit(error);const [stale]=f.jobs.values();assert.ok(stale,"expected a scheduled retry");
  f.manual();stale.fn();f.advance(1);f.emit(error);f.advance(2999);
  assert.equal(f.sent.length,1);f.advance(1);assert.equal(f.sent.length,2);
  f.emit(full);assert.equal(f.jobs.size,0);assert.ok(!f.busy());
});
test('a stopped view does not restart on a manual click',()=>{
  const f=fixture();f.emit(error);f.emit(stop);f.manual();f.advance(60000);
  assert.equal(f.sent.length,0);assert.equal(f.jobs.size,0);assert.equal(f.state.hint,'stopped');
});
test('a late reply from a retired session cannot cancel a new recovery',()=>{
  const f=fixture();const old=f.active();f.emit(error);f.advance(3000);f.reconnect();
  f.emit(error);f.emit(full,old);f.emit(stop,old);f.reply(full);f.advance(3001);
  assert.equal(f.sent.length,2);assert.equal(f.state.rows,1);assert.equal(f.jobs.size,0);
});
