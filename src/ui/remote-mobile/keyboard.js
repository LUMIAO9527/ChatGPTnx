export function keyboard(send,can){
  const field=document.querySelector('textarea'),copy=document.querySelector('#copy'),more=document.querySelector('#more');
  let candidate=0,composing=false,pending=false,cycle=0,timer,hold,lastEnter=0,auto=false,continued=false;
  const reset=()=>{field.value='\u200b';field.select()};
  function flush(){
    if(composing||!pending||document.activeElement!==field)return;
    const value=field.value.replace(/[\u200b\r\n]/g,'');
    pending=false;
    if(value)send('text',value);
    reset();
  }
  function key(k){
    if(composing)return;
    flush();
    if(k==='Enter'){
      if(Date.now()-lastEnter<100)return;
      lastEnter=Date.now();
    }
    send('key',k);
  }
  field.oncompositionstart=()=>{cycle++;composing=true;pending=false};
  field.oncompositionend=e=>{
    composing=false;candidate=Date.now();
    const id=cycle;
    if(e.data===''){pending=false;reset();return}
    clearTimeout(timer);
    timer=setTimeout(()=>{if(id===cycle)flush()},0);
  };
  field.oninput=e=>{
    if(document.activeElement!==field)return;
    if(!composing&&e.inputType==='deleteContentBackward'){key('Backspace');reset();return}
    pending=true;
    if(!composing&&!e.isComposing)flush();
  };
  field.onkeydown=e=>{
    if(e.key==='Enter'){
      e.preventDefault();
      if(composing||e.isComposing||e.keyCode===229)candidate=Date.now();
      else key('Enter');
    }
  };
  field.onbeforeinput=e=>{
    if(['insertParagraph','insertLineBreak'].includes(e.inputType)){
      e.preventDefault();
      if(!composing&&!e.isComposing&&Date.now()-candidate>100)key('Enter');
    }
  };
  // Android can dismiss the IME while the textarea still has focus.
  // Only blur after a real shrink and return, not a toolbar adjustment.
  let height,width,shrank;
  window.visualViewport?.addEventListener('resize',()=>{
    if(document.activeElement!==field)return;
    const v=window.visualViewport;
    if(Math.abs(v.width-width)>48){field.blur();return}
    if(v.height<height-80)shrank=true;
    if(shrank&&v.height>=height-40)field.blur();
  });
  field.disabled=true;
  field.onblur=()=>{
    field.disabled=true;
    cycle++;clearTimeout(timer);pending=composing=false;field.value='';
    document.body.classList.remove('typing');
  };
  document.querySelector('#keyboard').onclick=()=>{
    if(!can())return;
    const y=scrollY;
    if(document.activeElement!==field){
      height=window.visualViewport?.height;
      width=window.visualViewport?.width;
      shrank=false;
    }
    field.disabled=false;
    field.focus({preventScroll:true});reset();scrollTo(0,y);document.body.classList.add('typing');
  };
  for(const b of document.querySelectorAll('[data-key]'))b.onclick=()=>key(b.dataset.key);
  more.onclick=()=>{if(!continued)send('text','继续',{follow:auto});continued=false};
  more.onpointerdown=()=>{continued=false;hold=setTimeout(()=>{continued=true;send('text','继续',{follow:false})},700)};
  copy.onpointerdown=()=>{hold=setTimeout(()=>key('Ctrl+C'),700)};
  const cancel=()=>clearTimeout(hold);
  addEventListener('blur',cancel);
  for(const b of [copy,more]){
    b.onpointerup=b.onpointercancel=b.onpointerleave=cancel;
    b.oncontextmenu=e=>e.preventDefault();
  }
  return {clear(){cancel();field.blur()},option(on){auto=on;more.textContent=auto?'继续 + 回车':'输入 继续'}};
}
