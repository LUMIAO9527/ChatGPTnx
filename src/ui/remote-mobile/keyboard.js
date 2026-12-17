export function keyboard(send,can,note){
  const draft=document.querySelector('#draftInput'),copy=document.querySelector('#copy'),more=document.querySelector('#more');
  let hold,auto=false,continued=false,height,width,shrank;
  const key=k=>send('key',k);
  const voice=document.querySelector('#voice'),placeholder=draft.placeholder;
  let recognition,finishing;
  function indicator(active){
    voice.setAttribute('aria-pressed',String(active));
    voice.querySelector('span').textContent=active?'聆听中':'语音';
  }
  function cancelVoice(){
    const current=recognition;
    recognition=null;
    clearTimeout(finishing);
    indicator(false);
    draft.placeholder=placeholder;
    try{current?.abort()}catch{}
  }
  function stopVoice(){
    const current=recognition;
    if(!current)return;
    indicator(false);
    // Allow the final transcript, but never let a late result overwrite an edit.
    finishing=setTimeout(cancelVoice,1500);
    try{current.stop()}catch{cancelVoice();note('语音已停止，草稿已保留')}
  }
  function dictate(){
    if(!can()||job)return;
    const SR=window.SpeechRecognition||window.webkitSpeechRecognition;
    if(!window.isSecureContext||!SR){
      draft.placeholder='点键盘麦克风语音输入…';
      document.querySelector('#keyboard').classList.add('active');
      draft.focus({preventScroll:true});
      return;
    }
    const prefix=draft.value;
    try{
      const current=recognition=new SR();
      current.lang='zh-CN';
      current.interimResults=true;
      current.continuous=true;
      current.onresult=e=>{
        if(current!==recognition)return;
        // Each event contains all final segments and the replaceable interim tail.
        const text=Array.from(e.results,r=>r[0].transcript).join('');
        if(!text)return;
        draft.value=prefix+text;
        draft.scrollLeft=draft.scrollWidth;
      };
      current.onerror=e=>{
        if(current!==recognition)return;
        cancelVoice();
        note(({'not-allowed':'请允许使用麦克风','service-not-allowed':'语音服务不可用',
          'no-speech':'未听到语音','aborted':'已取消语音输入','audio-capture':'麦克风不可用'})[e.error]
          ||'语音已中断，草稿已保留');
      };
      current.onend=()=>{
        if(current!==recognition)return;
        recognition=null;
        cancelVoice();
      };
      indicator(true);
      current.start();
    }catch{cancelVoice();note('无法启动语音，请使用键盘听写')}
  }
  draft.onfocus=()=>{
    if(recognition)cancelVoice();
    height=window.visualViewport?.height;
    width=window.visualViewport?.width;
    shrank=false;
    document.body.classList.add('typing');
  };
  // Android can dismiss the IME while the textarea still has focus.
  // Only blur after a real shrink and return, not a toolbar adjustment.
  window.visualViewport?.addEventListener('resize',()=>{
    if(document.activeElement!==draft)return;
    const v=window.visualViewport;
    if(Math.abs(v.width-width)>48){height=v.height;width=v.width;shrank=false;document.body.classList.remove('ime-open');return}
    if(v.height<height-80){shrank=true;document.body.classList.add("ime-open")};
    if(shrank&&v.height>=height-40)draft.blur();
  });
  const keys=['Esc','Tab','Enter','Backspace','Delete','Ctrl+C','Ctrl+V','Ctrl+Z','Ctrl+A','Ctrl+S','Alt+Tab',
    'ArrowLeft','ArrowUp','ArrowDown','ArrowRight'];
  document.querySelectorAll('.k-row button,.dpad-k').forEach((b,i)=>{
    b.dataset.key=keys[i];
    if(b!==copy)b.onclick=()=>key(keys[i]);
  });
  copy.onclick=()=>note('长按发送 Ctrl+C');
  // Dictation and candidate edits belong to the system IME until explicit submission.
  let job,editing=false;
  draft.oncompositionstart=()=>{editing=true;stop()};
  draft.oncompositionend=()=>{editing=false};
  draft.oninput=()=>{if(recognition)cancelVoice();stop()};
  draft.onkeydown=e=>{
    if(e.key==='Enter'&&!editing&&!e.isComposing&&e.keyCode!==229){e.preventDefault();submit(true)}
  };
  function stop(){
    if(job){job=null;note('发送中断，草稿已保留，请核对电脑上已填入的内容')}
  }
  function submit(enter){
    cancelVoice();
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
  draft.onblur=()=>{document.body.classList.remove('typing','ime-open');editing=false;stop()};
  for(const b of document.querySelectorAll('.draft-actions button'))b.onmousedown=e=>e.preventDefault();
  document.querySelector('.btn-draft-fill').onclick=()=>submit(false);
  document.querySelector('.btn-draft-send').onclick=()=>submit(true);
  more.onclick=()=>{if(!continued)send('text','继续',{follow:auto});continued=false};
  more.onpointerdown=()=>{continued=false;hold=setTimeout(()=>{continued=true;send('text','继续',{follow:false})},700)};
  copy.onpointerdown=()=>{hold=setTimeout(()=>key('Ctrl+C'),700)};
  const cancel=()=>clearTimeout(hold);
  addEventListener('blur',()=>{cancel();stop();cancelVoice();draft.blur()});
  for(const b of [copy,more]){
    b.onpointerup=b.onpointercancel=b.onpointerleave=cancel;
    b.oncontextmenu=e=>e.preventDefault();
  }
  return {dictate,cancelVoice,stopVoice,listening:()=>voice.getAttribute('aria-pressed')==='true',
    clear(){cancelVoice();cancel();stop();draft.blur()},option(on){auto=on;more.textContent=auto?'继续 ↵':'继续'}};
}
