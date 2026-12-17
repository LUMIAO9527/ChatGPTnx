export function keyboard(send,can,note){
  const field=document.querySelector('#nativeInput'),copy=document.querySelector('#copy'),more=document.querySelector('#more');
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
  const native=document.querySelector('#native');
  native.onpointerdown=e=>e.preventDefault();
  native.onclick=()=>{
    if(document.activeElement===field){field.blur();return}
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
  const draft=document.querySelector('#draftInput'),count=document.querySelector('#draftCnt');
  const keys=['Esc','Tab','Enter','Backspace','Delete','Ctrl+C','Ctrl+V','Ctrl+Z','Ctrl+A','Ctrl+S','Alt+Tab',
    'ArrowLeft','ArrowUp','ArrowDown','ArrowRight'];
  document.querySelectorAll('.k-row button,.dpad button').forEach((b,i)=>{
    b.dataset.key=keys[i];
    if(b!==copy)b.onclick=()=>key(keys[i]);
  });
  copy.onclick=()=>note('长按发送 Ctrl+C');
  // Dictation and candidate edits belong to the system IME until explicit submission.
  let job,editing=false;
  draft.oncompositionstart=()=>{editing=true;stop()};
  draft.oncompositionend=()=>{editing=false};
  draft.oninput=()=>{
    stop();
    count.textContent=Array.from(draft.value).length+' 字';
  };
  function stop(){
    if(job){job=null;note('发送中断，草稿已保留，请核对电脑上已填入的内容')}
  }
  function submit(enter){
    if(job||editing||!can()||!draft.value)return;
    if(/[\r\n]/.test(draft.value))return note('请将换行改为空格后再填入');
    const text=draft.value,chars=Array.from(text),token=job={};
    let offset=0;
    function next(ok){
      if(job!==token)return;
      if(!ok||!can())return stop();
      if(offset<chars.length){
        const chunk=chars.slice(offset,offset+200).join('');
        offset+=200;
        if(!send('text',chunk,{receipt:next}))stop();
      }else if(enter){
        enter=false;
        if(!send('key','Enter',{receipt:next}))stop();
      }else{
        job=null;
        if(draft.value===text){draft.value='';draft.oninput()}
      }
    }
    next(true);
  }
  draft.onblur=()=>{editing=false;stop()};
  document.querySelector('.btn-draft-fill').onclick=()=>submit(false);
  document.querySelector('.btn-draft-send').onclick=()=>submit(true);
  more.onclick=()=>{if(!continued)send('text','继续',{follow:auto});continued=false};
  more.onpointerdown=()=>{continued=false;hold=setTimeout(()=>{continued=true;send('text','继续',{follow:false})},700)};
  copy.onpointerdown=()=>{hold=setTimeout(()=>key('Ctrl+C'),700)};
  const cancel=()=>clearTimeout(hold);
  addEventListener('blur',()=>{cancel();stop();field.blur()});
  for(const b of [copy,more]){
    b.onpointerup=b.onpointercancel=b.onpointerleave=cancel;
    b.oncontextmenu=e=>e.preventDefault();
  }
  return {clear(){cancel();stop();field.blur();draft.blur()},option(on){auto=on;more.textContent=auto?'继续 ↵':'继续'}};
}
