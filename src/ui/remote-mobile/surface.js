export function surface(){
  const $=id=>document.getElementById(id);
  const page=$('screen');
  const fullscreen=()=>document.fullscreenElement===page||page.classList.contains('immersive');
  // Mirror only the two in-page layers in history. A normal page has
  // no guard entry. Never traverse history that belongs to another page.
  let depth=0,cleanup,exiting=false;
  function layers(){
    cancelAnimationFrame(cleanup);
    if(!fullscreen()){
      exiting=false;
      if(page.classList.contains('choosing'))page.classList.remove('choosing');
    }
    if(exiting)return;
    const next=fullscreen()?(page.classList.contains('choosing')?2:1):0;
    // A concurrent browser Back may already be traversing the history.
    // Retire only one owned entry, then reconcile at the next popstate.
    if(next<depth){
      cleanup=requestAnimationFrame(()=>{
        if(history.state?.nxLayer===depth)history.back();
      });
    }
    while(depth<next)history.pushState({nxLayer:++depth},'');
  }
  addEventListener('popstate',()=>{
    const next=history.state?.nxLayer||0;
    if(next>=depth)return;
    cancelAnimationFrame(cleanup);
    depth=next;
    if(page.classList.contains('choosing'))page.classList.remove('choosing');
    if(!depth){
      page.classList.remove('immersive');
      if(document.fullscreenElement===page){
        // Until fullscreenchange the browser still reports :fullscreen.
        exiting=true;
        document.exitFullscreen().catch(()=>{exiting=false;layers()});
      }
    }
    layers();
  });
  document.addEventListener('fullscreenchange',layers);
  new MutationObserver(layers).observe(page,{attributeFilter:['class']});
  function resize(){
    const v=window.visualViewport;
    document.body.style.height=(v?.height||innerHeight)+'px';
    document.body.style.top=(v?.offsetTop||0)+'px';
    page.style.setProperty('--visible-height',document.body.style.height);
    page.style.setProperty('--offset',document.body.style.top);
    $('full').setAttribute('aria-label',fullscreen()?'退出全屏':'全屏');
    $('full').querySelector('span').textContent=fullscreen()?'退出':'全屏';
  }
  window.visualViewport?.addEventListener('resize',resize);
  window.visualViewport?.addEventListener('scroll',resize);
  addEventListener('resize',resize);
  document.addEventListener('fullscreenchange',resize);
  resize();
  new MutationObserver(()=>{
    $('keys').setAttribute('aria-expanded',page.classList.contains('keys'));
    resize();
  }).observe(page,{attributeFilter:['class']});

  // Reuse the native select and its change handler as the single entry
  // point for switching. List labels come from the computer.
  const select=$('windows'), choices=$('choices');
  // Returning from the console must not silently reacquire input. The
  // server may rotate ids on hideWindows. Never match a reused title.
  let previous;
  $('home').addEventListener('click',()=>{
    if(select.value)previous=select.value;
    choices.replaceChildren();
  });
  function forget(){previous=null}
  $('control').addEventListener('click',forget);
  select.addEventListener('change',forget);
  addEventListener('pagehide',forget);
  document.addEventListener('visibilitychange',()=>{if(document.hidden)forget()});
  new MutationObserver(()=>{
    const options=Array.from(select.options).filter(o=>o.value);
    const buttons=options.map(o=>{
      const b=document.createElement('button');
      b.textContent=o.text;
      b.onclick=()=>{
        if(!select.contains(o)||page.hidden||!$('control').disabled)return;
        select.value=o.value;
        select.dispatchEvent(new Event('change',{bubbles:true}));
      };
      return b;
    });
    const index=options.findIndex(o=>o.value===previous);
    if(index>=0){
      const b=buttons[index];
      b.textContent='上次 · '+b.textContent;
      buttons.splice(index,1);
      buttons.unshift(b);
    }
    choices.replaceChildren(...buttons);
  }).observe(select,{childList:true});
}
