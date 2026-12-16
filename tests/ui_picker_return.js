{
  const scenario='__CASE__', events=[], sockets=[];
  let acks=0, block=false, delayed;
  globalThis.diag=(name,n=0)=>events.push([name,n,Math.round(performance.now())]);
  globalThis.fixtureAck=()=>diag('inputAck',++acks);
  function flush(){
    if(events.length)fetch('/diagnostics',{method:'POST',keepalive:true,
      headers:{'Content-Type':'application/json'},body:JSON.stringify(events.splice(0))}).catch(()=>{});
  }
  setInterval(flush,100);
  for(const name of ['visibilitychange','freeze','pagehide']){
    addEventListener(name,()=>{diag(document.hidden?'hidden':name);flush()},true);
  }
  const Native=WebSocket;
  globalThis.WebSocket=class extends Native{
    constructor(...args){
      super(...args);
      this.id=sockets.push(this);
      this.addEventListener('close',e=>diag('closedSocket',e.code*10+this.id));
    }
    close(...args){diag('clientClose',this.id);return super.close(...args)}
    send(data){
      const n=typeof data==='string'&&JSON.parse(data).ack;
      if(n&&block){
        block=false;
        diag('held',n);
        delayed=()=>super.send(data);
        return;
      }
      if(n&&delayed){
        if(scenario==='late')delayed();
        delayed=null;
      }
      return super.send(data);
    }
  };
  const el=id=>document.getElementById(id);
  const wait=async pred=>{
    const end=performance.now()+4000;
    while(!pred()){
      if(performance.now()>end){diag('timeout',acks);throw Error()}
      await new Promise(r=>setTimeout(r,30));
    }
  };
  function ready(channel){
    const c=document.querySelector('canvas');
    return c&&!c.hidden&&c.width&&!el('keyboard').disabled&&
      c.getContext('2d').getImageData(20,20,1,1).data[channel]>190;
  }
  function pointer(t,id,dx){
    const pad=el('pad'),r=pad.getBoundingClientRect();
    pad.setPointerCapture=()=>{};
    pad.dispatchEvent(new PointerEvent('pointer'+t,{pointerId:id,pointerType:'touch',
      clientX:r.left+r.width/2+dx,clientY:r.top+r.height/2}));
  }
  async function tap(offset=0){
    const next=acks+1;
    pointer('down',1,offset);pointer('up',1,offset);
    await wait(()=>acks===next);
  }
  (async()=>{
    await wait(()=>el('windows').querySelector('option[value=app]'));
    el('windows').value='app';el('windows').dispatchEvent(new Event('change'));
    await wait(()=>ready(0));
    el('mode').click();
    pointer('down',1,-40);pointer('down',2,40);pointer('move',2,105);
    pointer('up',1,-40);pointer('up',2,105);
    const view=()=>el('plane').style.transform+'|'+el('mode').textContent;
    const original=view();
    if(original.includes('scale(1)'))throw Error();
    let i=0;
    for(const fraction of [-.25,0,0,.25]){
      await tap();await wait(()=>ready(2));
      if(scenario==='hidden'){
        Object.defineProperty(document,'hidden',{value:true});
        document.dispatchEvent(new Event('visibilitychange'));
        await wait(()=>sockets.length===2&&sockets.every(s=>s.readyState===3));
        return;
      }
      if(['drop','late'].includes(scenario)){block=true;await wait(()=>!block)}
      const box=el('pad').getBoundingClientRect();
      await tap(fraction*Math.min(box.width,box.height*4/3));
      await wait(()=>ready(0));
      if(view()!==original||sockets.length!==2||sockets.some(s=>s.readyState!==1))throw Error();
      diag('restored',++i);
      await tap();
    }
  })().then(()=>diag('passed')).catch(()=>diag('failed',acks)).finally(flush);
}
