import {readFileSync} from 'node:fs';
import {createHash} from 'node:crypto';
import {runInNewContext} from 'node:vm';
import {test} from 'node:test';
import assert from 'node:assert/strict';

// Evaluate only the list event handler, with local view spies. No startup,
// transport, credentials, browser, real timers or application actions.
const source=readFileSync(new URL('../src/ui/remote-mobile/app.js',import.meta.url),'utf8').replaceAll('\r\n','\n');
const start=source.indexOf('  let overflow='),end=source.indexOf('  const opened=',start);
assert.ok(start>0&&end>start);
console.log('app.js LF SHA-256',createHash('sha256').update(source).digest('hex'));
const large={type:'list',note:'error',stopped:true,windows:[]};
const ready={type:'list',supported:true,status:{},windows:[{id:'example',control:true}]};
const stop={type:'list',note:'stopped',stopped:true,windows:[]};
function view(write=true){
  let now=0;
  const state={renders:0,opens:0,rows:0,hint:'',clears:0};
  const elements=new Map();
  const $=name=>{
    if(!elements.has(name))elements.set(name,{hidden:false,classList:{add(){}},hasAttribute:key=>key==='aria-busy'&&state.refreshing});
    return elements.get(name);
  };
  const s={};
  const env={s,ws:s,$,current:()=>true,listRequests:{failed(){},reset(){}},Date:{now:()=>now},received:0,online:false,last:null,checking:false,
    stoppedSession:null,session:{write,csrf:'local-view'},route:()=>'',showRoute(){},status(){},
    note(text){if(text){state.hint=text;state.renders++}},
    win:{leave(){state.rows=0;state.clears++},bind(){},open(){state.opens++},
         message(m){state.renders++;state.hint=m.note||'';state.rows=m.windows.length}}};
  runInNewContext(source.slice(start,end),env,{timeout:500});
  return {state,emit:m=>s.onmessage({data:JSON.stringify(m)}),advance:ms=>now+=ms,
    disabled:()=>$('#permission').hidden&&state.rows===0};
}
test('first overflow recovers when a normal list arrives at the same revision',()=>{
  const v=view();v.emit(large);assert.ok(v.disabled());
  v.emit({...ready,status:undefined});assert.ok(v.disabled());
  v.emit(ready);assert.equal(v.state.rows,1);assert.equal(v.state.hint,'');
});
test('a minute of repeated failures has bounded redraws and no refresh loop',()=>{
  const v=view();
  for(let i=0;i<600;i++){v.emit(large);v.advance(100)}
  assert.equal(v.state.opens,0);assert.ok(v.state.renders<=12,String(v.state.renders));
  assert.equal(v.state.clears,1);v.emit(ready);assert.equal(v.state.rows,1);
});
test('stop survives late errors and lists',()=>{
  const v=view();v.emit(large);v.emit(stop);v.advance(10000);v.emit(ready);v.emit(large);
  assert.ok(v.disabled());assert.equal(v.state.hint,'stopped');
});
test('read-only failure preserves read-only feedback',()=>{
  const v=view(false);v.emit(ready);assert.equal(v.state.hint,'readonly');
  v.emit(large);assert.equal(v.state.hint,'readonly');assert.ok(v.disabled());
});
test('unknown permission remains unavailable without claiming read-only',()=>{
  const v=view(null);v.emit(large);v.emit(ready);assert.ok(v.disabled());assert.notEqual(v.state.hint,'readonly');
});
test('second error after recovery clears the displayed list immediately',()=>{
  const v=view();v.emit(ready);v.emit(large);v.emit(ready);v.emit(large);
  assert.ok(v.disabled());assert.equal(v.state.clears,2);
});

test('an explicit refresh receives its result without waiting for the cooldown',()=>{
  const v=view();v.emit(ready);v.emit(large);const n=v.state.renders;
  v.advance(100);v.state.refreshing=true;v.emit(large);
  assert.equal(v.state.renders,n+1);assert.equal(v.state.clears,1);
});
test('initial failure with a known read-only state keeps that explanation',()=>{
  const v=view(false);v.emit(large);assert.match(v.state.hint,/没有控制权限/);assert.ok(v.disabled());
});
test('previously populated view clears, waits for a complete list, and recovers',()=>{
  const v=view();v.emit(ready);v.emit(large);v.advance(10000);
  v.emit({...ready,status:undefined});assert.ok(v.disabled());
  v.emit(ready);assert.equal(v.state.rows,1);assert.equal(v.state.opens,0);
});
