import {readFileSync} from 'node:fs';
import {runInNewContext} from 'node:vm';
import {test} from 'node:test';
import assert from 'node:assert/strict';

const source=readFileSync(new URL('../src/ui/remote-mobile/window.js',import.meta.url),'utf8');
function cut(start,end){
  const a=source.indexOf(start),b=source.indexOf(end,a);
  assert.ok(a>=0&&b>a);
  return source.slice(a,b);
}

function fixture(){
  const sent=[],updates=[],opened=[];
  const element={classList:{contains:()=>false},click(){},animate(){}};
  return runInNewContext(`
    let active='a',activeTitle='A',selected='a',selection,selectionTimer,
      mediaEpoch=1,nextMediaEpoch=1,captureEpoch=11,frames={},acquireTimeouts=0,
      recoveryView=false,requested=false,frame={},attempt,control,rendered,fragments,viewportReport,
      viewOnly=false,draftSession='';
    const syncCapsules=()=>{};
    const versioned=true,choices=[{id:'a',label:'A'},{id:'b',label:'B'},{id:'c',label:'C'}];
    function resetBinding(){captureEpoch=0;frame=null}
    function retireMedia(){frames=null;resetBinding()}
    function open(){opened.push(selected)}
    ${cut('  function selectVersioned(', '  function present(')}
    ${cut('  function select(id)', '  refresh.onclick')}
    function reply(m){
      ${cut("    if(m.type==='targetSelected')", '    if(versioned&&m.targetGone')}
    }
    ({select,reply,sent,updates,opened,state:()=>[active,mediaEpoch,captureEpoch,frame===null],
      removeFromCatalog(){choices.splice(1,1)}})
  `, {
    sent,updates,opened,
    $:()=>element,page:element,crypto:{randomUUID:()=>String(sent.length)},command:m=>sent.push(m),
    catalog:{update:(_,id,title)=>updates.push([id,title])},
    keyboardUI:{targetDraft(){}},
    setTimeout(){},clearTimeout(){},setLease(){},takeMove(){},clearFocusNotice(){},
    frameReady:()=>false,note(){},requestList(){},stopRecovery(){},close(){}
  });
}

test('a newer failed selection adopts the committed target despite an older pending receipt',()=>{
  const f=fixture();
  f.select('b');f.select('c');
  const [b,c]=f.sent;
  const late={...b,type:'targetSelected',epoch:12};
  f.reply(late);
  assert.equal(f.state()[0],'a');
  f.removeFromCatalog();
  f.reply({...c,type:'targetSelected',error:'target_gone',binding:{
    windowId:'b',title:'Authoritative B',media_epoch:b.media_epoch,epoch:12
  }});
  f.reply(late);
  assert.deepEqual([...f.state()],['b',2,12,true]);
  assert.deepEqual([...f.updates.at(-1)],['b','Authoritative B']);
  f.select('a');
  assert.deepEqual(f.sent.map(m=>m.windowId),['b','c','a']);
  assert.equal(f.sent.at(-1).media_epoch,4);
});

test('an empty authoritative binding clears the stale target so it can be opened again',()=>{
  const f=fixture();
  f.select('c');
  f.reply({...f.sent[0],type:'targetSelected',error:'capture_unavailable',binding:null});
  assert.equal(f.state()[0],'');
  f.select('a');
  assert.deepEqual(f.opened,['a']);
});
