import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';

const read = path => readFileSync(new URL('../' + path, import.meta.url), 'utf8');
const rust = read('rust/crates/nx-desktop/src/bridge.rs');
const qr = read('rust/crates/nx-desktop/src/qr_input.js');
const adapter = rust.match(/r#"\/\* \{marker\} \*\/[\s\S]*?"#,\s*qr_input/)[0]
  .slice(3).split('"#,')[0].replaceAll('{{','{').replaceAll('}}','}')
  .replace('{marker}','fixture').replace('{max_request_bytes}','1000000')
  .replace('{names}',JSON.stringify(['get_data','get_request_status','switch','authenticator_choose','authenticator_preview','mfa_choose','mfa_clipboard']).slice(1,-1))
  .replace('{qr_input}',()=>qr);

function fixture(){
  const messages=[],timers=new Map(),events=new Map();
  let next=0,hostMessage;
  const window={
    addEventListener:(name,fn)=>events.set(name,fn),
    chrome:{webview:{
      postMessage:payload=>messages.push(JSON.parse(payload)),
      addEventListener:(_name,fn)=>{hostMessage=fn;},
    }},
    jsQR:()=>null,
  };
  const createElement=tag=>tag==='canvas'?{
    getContext:()=>({drawImage(){},getImageData:()=>({data:[]})}),
  }:{
    files:[],
    click(){this.oncancel();},
  };
  const context=vm.createContext({
    window,console,queueMicrotask,document:{createElement},navigator:{clipboard:{read:async()=>[]}},
    createImageBitmap:async blob=>({width:blob.width||1,height:blob.height||1,close(){}}),
    setTimeout:(callback,delay)=>{timers.set(++next,{callback,delay});return next;},
    clearTimeout:id=>timers.delete(id),
  });
  vm.runInContext(adapter,context);
  vm.runInContext(read('src/ui/remote-mobile/notifications.js'),context);
  return {api:window.pywebview.api,messages,timers,events,context,
    reply:(id,result)=>hostMessage({data:{id,result}}),
    expire:()=>{const [id,{callback}]=timers.entries().next().value;timers.delete(id);callback();}};
}

test('lost and late read replies leave concurrent and later requests usable',async()=>{
  const {api,messages,timers,reply,expire}=fixture();
  const lost=api.get_data(),live=api.get_data();
  reply(messages[1].id,{ok:true});
  assert.equal((await live).ok,true);
  assert.equal([...timers.values()][0].delay,12000);
  const expired=assert.rejects(lost,{code:'bridge_timeout',requestId:messages[0].id});
  expire();
  await expired;
  reply(messages[0].id,{ok:false});
  const next=api.get_data();
  reply(messages[2].id,{ok:true});
  assert.equal((await next).ok,true);
  assert.equal(timers.size,0);
});

test('a lost mutation reports a request ID, can read its receipt and never resends it',async()=>{
  const {api,messages,timers,events,reply,expire}=fixture();
  const mutation=api.switch('fixture');
  assert.equal([...timers.values()][0].delay,90000);
  const rejected=assert.rejects(mutation,{code:'bridge_result_unknown',requestId:messages[0].id});
  expire();
  await rejected;
  const receipt=api.get_request_status(messages[0].id);
  assert.equal(messages[1].method,'get_request_status');
  reply(messages[0].id,{ok:true});
  reply(messages[1].id,{ok:true,operation_id:'switch-1'});
  assert.equal((await receipt).operation_id,'switch-1');
  const abandoned=assert.rejects(api.get_data(),{message:'bridge_destroyed'});
  events.get('pagehide')();
  await abandoned;
  assert.equal(timers.size,0);
});

test('local QR adapter preserves cancellation and actionable image and clipboard errors',async()=>{
  const {api,context,messages}=fixture();
  assert.equal((await api.authenticator_choose()).cancelled,true);
  const failure=context.NXNotifications.failure;
  const rejects=async (request,code,phrase)=>assert.rejects(request,error=>{
    assert.equal(error.code,code);
    assert.match(failure(error),phrase);
    return true;
  });
  await rejects(api.mfa_clipboard(),'qr_clipboard_empty',/Ctrl\+V/);
  context.navigator.clipboard.read=async()=>{throw Error('private diagnostic');};
  await rejects(api.mfa_clipboard(),'qr_clipboard_denied',/无法读取剪贴板/);
  await rejects(api.mfa_clipboard({image:{size:13*1024*1024}}),'qr_image_too_large',/裁剪/);
  await rejects(api.mfa_clipboard({image:{size:5,width:5000,height:5000}}),'qr_image_too_large',/裁剪/);
  await rejects(api.mfa_clipboard({image:{size:5}}),'qr_not_recognized',/清晰图片/);
  context.document.createElement=()=>({click(){throw Error('private path');}});
  await rejects(api.mfa_choose(),'qr_picker_failed',/无法读取图片/);
  context.document.createElement=()=>({files:Array(51).fill({}),click(){this.onchange();}});
  await rejects(api.authenticator_choose(),'qr_too_many',/50 张/);
  assert.deepEqual(messages,[]);
});
