// Keep #pad on the image. viewport uses its rect for both hit testing and
// zoom, and captures the pointer there for the entire gesture.
export function surface(){
  const $=id=>document.getElementById(id);
  const page=$('screen'), pad=$('pad'), track=$('trackpad'), mode=$('mode');
  const padLabel=mode.textContent;
  const fullscreen=()=>document.fullscreenElement===page||page.classList.contains('immersive');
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

  // Untransformed dimensions reflect source aspect even when zoomed, for
  // canvas and cropped RTC alike. Never resize the stage to a zoomed rect.
  new ResizeObserver(([entry])=>{
    const {width,height}=entry.contentRect;
    if(width&&height){
      const ratio=(width/height).toFixed(3);
      if(page.style.getPropertyValue('--source')!==ratio)page.style.setProperty('--source',ratio);
    }
  }).observe($('plane'));

  // The first contact chooses the surface. Ignore simultaneous contacts
  // on the other surface rather than mixing them into a pinch.
  const contacts=new Set();
  let origin;
  function begin(e){
    if(fullscreen())return;
    if(contacts.size&&origin!==e.currentTarget){e.stopImmediatePropagation();return}
    origin=e.currentTarget;
    contacts.add(e.pointerId);
    const direct=origin===pad;
    if((mode.textContent!==padLabel)!==direct)mode.click();
    if(!direct)pad.onpointerdown(e);
  }
  pad.addEventListener('pointerdown',begin,true);
  track.addEventListener('pointerdown',begin);
  track.oncontextmenu=e=>e.preventDefault();
  for(const type of ['pointerup','pointercancel','lostpointercapture'])
    document.addEventListener(type,e=>contacts.delete(e.pointerId),true);
  addEventListener('blur',()=>contacts.clear());

  // Reuse the native select and its change handler as the single entry
  // point for switching. List labels come from the computer.
  const select=$('windows'), choices=$('choices');
  // Only an explicit stop or a new selection starts over. A permission
  // pause, reconnect or nested picker never dispatches these DOM events.
  function defaultPad(){
    contacts.clear();
    if(mode.textContent!==padLabel)mode.click();
  }
  $('control').addEventListener('click',defaultPad);
  select.addEventListener('change',defaultPad);
  new MutationObserver(()=>{
    const buttons=Array.from(select.options).filter(o=>o.value).map(o=>{
      const b=document.createElement('button');
      b.textContent=o.text;
      b.onclick=()=>{
        if(!select.contains(o)||page.hidden||!$('control').disabled)return;
        select.value=o.value;
        select.dispatchEvent(new Event('change',{bubbles:true}));
      };
      return b;
    });
    choices.replaceChildren(...buttons);
  }).observe(select,{childList:true});
}
