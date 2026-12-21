/* One feedback vocabulary. Control feedback never participates in layout.
   Tickets prevent an old completion/timer from clearing a newer action. */
'use strict';
window.NXFeedback = (() => {
  const {esc, icon} = window.NXComponents;
  const tones = new Set(['neutral', 'progress', 'success', 'warning', 'error']);
  function status({text, tone='neutral', action='', attrs='', className='', symbol=''}={}) {
    tone=tones.has(tone)?tone:'neutral';
    if(tone==='progress'&&!String(text??'').trim())text='正在处理…';
    const tag=action?'button':'div';
    const glyph=symbol||({progress:'refresh',success:'check',warning:'info',error:'info'}[tone]||'info');
    return `<${tag} class="notice status-bar ${tone} ${className}" ${action?`data-action="${esc(action)}"`:''} ${attrs} title="${esc(text)}">${icon(glyph,tone==='progress'?'spinner':'')}<span class="status-text">${esc(text)}</span></${tag}>`;
  }
  function controlKey(node) {
    if(!node?.dataset?.action)return null;
    return JSON.stringify(['action','email','key','value','session'].map(k=>node.dataset[k]||''));
  }
  function create({root, changed=()=>{}, announce=()=>{}, clock=globalThis}={}) {
    const entries=new Map(), originals=new WeakMap();
    let revision=0;
    function restore(node) {
      const old=originals.get(node);if(!old)return;
      node.querySelector(':scope > .control-feedback')?.remove();
      node.classList.remove('has-feedback','feedback-icon-only');
      delete node.dataset.feedbackTone;
      for(const attr of ['aria-busy','aria-label','disabled']) {
        const value=old[attr];value===null?node.removeAttribute(attr):node.setAttribute(attr,value);
      }
      originals.delete(node);
    }
    function paint() {
      for(const node of root.querySelectorAll('button[data-action]')) {
        restore(node);
        const entry=entries.get(controlKey(node));if(!entry)continue;
        originals.set(node,Object.fromEntries(['aria-busy','aria-label','disabled'].map(k=>[k,node.getAttribute(k)])));
        const iconOnly=node.matches('.tool,.switch,.control--small,.control--icon');
        node.classList.add('has-feedback');node.classList.toggle('feedback-icon-only',iconOnly);
        node.dataset.feedbackTone=entry.tone;
        node.setAttribute('aria-busy',String(entry.tone==='progress'));
        const label=node.getAttribute('aria-label')||node.textContent.trim();
        node.setAttribute('aria-label',`${label}，${entry.text}`);
        if(entry.tone==='progress')node.disabled=true;
        const overlay=document.createElement('span');overlay.className='control-feedback';overlay.setAttribute('aria-hidden','true');
        overlay.innerHTML=icon(entry.tone==='progress'?'refresh':entry.tone==='error'?'info':'check',entry.tone==='progress'?'spinner':'')+(iconOnly?'':`<span>${esc(entry.text)}</span>`);
        node.append(overlay);
      }
    }
    function begin(node,text='处理中…') {
      const key=controlKey(node);const token={key,id:++revision};
      if(key){const old=entries.get(key);if(old?.timer)clock.clearTimeout(old.timer);entries.set(key,{id:token.id,tone:'progress',text});paint();}
      announce(text);return token;
    }
    function finish(token,{text='',tone='success',duration=1200}={}) {
      if(!token?.key)return;
      const current=entries.get(token.key);if(!current||current.id!==token.id)return;
      if(!text){entries.delete(token.key);paint();return;}
      const entry={id:token.id,text,tone};entries.set(token.key,entry);paint();announce(text);
      entry.timer=clock.setTimeout(()=>{
        if(entries.get(token.key)?.id!==token.id)return;
        entries.delete(token.key);paint();changed();
      },duration);
    }
    function clear() {for(const entry of entries.values())clock.clearTimeout(entry.timer);entries.clear();paint();}
    return {begin,finish,paint,clear};
  }
  function createDock() {
    const host=document.createElement('div');
    host.className='status-region status-dock';host.hidden=true;
    host.setAttribute('role','region');host.setAttribute('aria-label','状态提示');
    let surface,rail,frame,bottom;
    const schedule=()=>{frame??=requestAnimationFrame(()=>{frame=null;layout();});};
    const resize=new ResizeObserver(schedule);
    const changes=new MutationObserver(schedule);
    function layout(){
      if(!surface?.isConnected||!surface.offsetHeight)return;
      const next=surface.querySelector('[data-action-rail]');
      if(next!==rail){
        if(rail)resize.unobserve(rail);
        rail=next;
        changes.disconnect();
        changes.observe(surface,{childList:true,attributes:true,attributeFilter:['class','hidden','style']});
        if(rail){
          resize.observe(rail,{box:'border-box'});
          changes.observe(rail,{attributes:true,attributeFilter:['class','hidden','style']});
        }
      }
      const css=getComputedStyle(surface),bounds=surface.getBoundingClientRect();
      const rect=rail?.getBoundingClientRect();
      const visible=rect?.height>0&&rect.width>0&&rail.checkVisibility({visibilityProperty:true});
      const offset=visible
        ? (bounds.bottom-rect.top)/(bounds.height/surface.offsetHeight)-parseFloat(css.borderBottomWidth)
          +parseFloat(css.getPropertyValue('--toast-gap-above-actions'))
        : parseFloat(css.getPropertyValue('--toast-bottom-overlay'));
      if(Number.isFinite(offset)&&(bottom==null||Math.abs(offset-bottom)>.5)){
        bottom=offset;
        host.style.setProperty('--status-dock-bottom',offset+'px');
      }
    }
    function paint(next,html=''){
      if(!next)return;
      if(surface!==next){
        resize.disconnect();changes.disconnect();rail=undefined;
        surface=next;
        resize.observe(surface);
      }
      if(host.parentElement!==surface)surface.append(host);
      window.NXDisclosure.popup(host,html);
      layout();
      schedule();
    }
    window.addEventListener('resize',schedule);
    return {paint,refresh:schedule,host};
  }
  return {status,controlKey,create,createDock};
})();
