import {el,button} from './control.js?v=__NXV__';
export function keyboard(send,can,note,refreshKeys){
  const draft=document.querySelector('#draftInput');
  let auto=false,height,width,shrank;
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
  const $=id=>document.getElementById(id);
  const storage='chatgptnx.remote.shortcuts.v1';
  const keys=['Esc','Ctrl+C','Ctrl+V','Tab','Enter','Backspace','Delete','Ctrl+Z','Ctrl+Y','Ctrl+X','Ctrl+A','Ctrl+S','Alt+Tab',
    'PageUp','PageDown','Home','End','ArrowLeft','ArrowUp','ArrowDown','ArrowRight'];
  const chord=label=>label.split('+').map(k=>k==='Esc'?'Escape':k==='Ctrl'?'Control':k.length===1?k.toLowerCase():k);
  const entry=(label,kind='keys')=>({id:crypto.getRandomValues(new Uint32Array(3)).join('-'),label,kind,
    ...(kind==='keys'?{keys:chord(label)}:{text:label})});
  const defaults=()=>[...keys.slice(0,4).map(k=>entry(k)),entry('继续','text')];
  const valid=item=>typeof item?.id==='string'&&typeof item.label==='string'&&item.label.trim()&&
    item.label.length<=100&&!/[\x00-\x1f]/.test(item.label)&&
    (item.kind==='text'?item.text===item.label:item.kind==='keys'&&keys.includes(item.label)&&
      JSON.stringify(item.keys)===JSON.stringify(chord(item.label)));
  let entries=defaults();
  try{
    const saved=JSON.parse(localStorage.getItem(storage));
    if(saved?.version===1&&Array.isArray(saved.items)&&saved.items.length<=40&&saved.items.every(valid))entries=saved.items;
  }catch{}
  function draw(save=true){
    if(save)try{localStorage.setItem(storage,JSON.stringify({version:1,items:entries}))}
    catch{note('浏览器未保存快捷键')}
    $('items').replaceChildren();$('keys').replaceChildren();
    entries.forEach((item,i)=>{
      const cap=button('',item.label,()=>{
        if(!can())return;
        if(item.kind==='keys')send('key',item.label);
        else send('text',item.text,{follow:item.text==='继续'&&auto});
      });
      if(item.kind==='keys')cap.dataset.key=item.label;
      $('keys').append(cap);
      const row=el('shortcut-row');
      row.append(el('',item.label,'span'));
      for(const [label,delta] of [['↑',-1],['↓',1],['删除',0]]){
        const action=button('',label,()=>{
          entries.splice(i,1);
          if(delta)entries.splice(i+delta,0,item);
          draw();
        });
        action.disabled=i+delta<0||i+delta>=entries.length;
        row.append(action);
      }
      $('items').append(row);
    });
    if(save)refreshKeys();
  }
  for(const k of keys)$('combo').append(new Option(k,k));
  $('kind').onchange=()=>{
    $('phrase').hidden=$('kind').value!=='text';
    $('combo').hidden=!$('phrase').hidden;
  };
  $('restore').onclick=()=>{entries=defaults();draw()};
  $('addShortcut').onsubmit=e=>{
    e.preventDefault();
    const item=entry($('phrase').hidden?$('combo').value:$('phrase').value,$('kind').value);
    if(!valid(item)||entries.length>=40)return note('请输入有效快捷项，最多 40 项');
    entries.push(item);draw();$('phrase').value='';
    $('items').scrollTop=$('items').scrollHeight;
  };
  draw(false);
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
  addEventListener('blur',()=>{stop();cancelVoice();draft.blur()});
  return {dictate,cancelVoice,stopVoice,listening:()=>voice.getAttribute('aria-pressed')==='true',
    clear(){cancelVoice();stop();draft.blur()},option(on){auto=on}};
}
