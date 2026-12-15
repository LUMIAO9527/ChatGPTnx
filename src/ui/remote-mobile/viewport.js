const $=s=>document.querySelector(s);
const clamp=(v,limit)=>Math.max(0,Math.min(limit,v));
export function viewport(send){
  const area=$('#pad'),plane=$('#plane'),cursor=$('#pointer'),mode=$('#mode');
  let direct=false,controlled=false,zoom=1,x=0,y=0,hold,start,multi,moved,meta,px=.5,py=.5,lastMove=0;
  const fingers=new Map();
  function bounds(){
    const a=area.getBoundingClientRect(),[w,h]=meta?.size||[16,9];
    const k=Math.min(a.width/w,a.height/h);
    return {cx:a.left+a.width/2,cy:a.top+a.height/2,w:w*k,h:h*k};
  }
  function visibility(){
    // SVG does not reflect the HTML hidden property. Only replace an omitted OS cursor.
    cursor.toggleAttribute('hidden',!controlled||direct||meta?.overlay!==true);
  }
  function draw(){
    const b=bounds();
    const maxX=Math.max(0,(b.w*zoom-area.clientWidth)/2),maxY=Math.max(0,(b.h*zoom-area.clientHeight)/2);
    x=clamp(x+maxX,2*maxX)-maxX;y=clamp(y+maxY,2*maxY)-maxY;
    Object.assign(plane.style,{width:b.w+'px',height:b.h+'px',
      transform:'translate(-50%,-50%) translate('+x+'px,'+y+'px) scale('+zoom+')'});
    if(meta){
      const [l,t,w,h]=meta.client||[0,0,...meta.size];
      cursor.style.left=((l+px*w)/meta.size[0]*100)+'%';
      cursor.style.top=((t+py*h)/meta.size[1]*100)+'%';
      cursor.style.transform='scale('+(1/zoom)+')';
    }
  }
  function point(e){
    if(!meta)return;
    const b=bounds(),[w,h]=meta.size,[l,t,cw,ch]=meta.client||[0,0,w,h];
    const u=((e.clientX-b.cx-x)/(zoom*b.w)+.5)*w;
    const v=((e.clientY-b.cy-y)/(zoom*b.h)+.5)*h;
    if(u<l||v<t||u>=l+cw||v>=t+ch)return;
    return {x:(u-l)/cw,y:(v-t)/ch};
  }
  function tap(button){
    const pos=direct?point(start):{x:px,y:py};
    if(pos)send('tap',button,pos);
  }
  function pair(){
    const [a,b=a]=fingers.values();
    return [(a.clientX+b.clientX)/2,(a.clientY+b.clientY)/2,Math.hypot(a.clientX-b.clientX,a.clientY-b.clientY)];
  }
  function clear(){fingers.clear();clearTimeout(hold)}
  const views=new Map();
  function remember(){
    if(!meta?.viewId)return;
    const b=bounds();
    views.set(meta.viewId,{zoom,direct,x:x/(b.w||1),y:y/(b.h||1),px,py,depth:meta.depth});
    meta=null;clear();
  }
  function reset(){views.clear();clear();zoom=1;x=y=0;meta=null;px=py=.5;lastMove=0;visibility();draw()}
  mode.onclick=()=>{clear();direct=!direct;mode.textContent=direct?'点按':'触控板';visibility()};
  area.oncontextmenu=e=>e.preventDefault();
  area.onpointerdown=e=>{
    if(!meta||e.clientX<10||e.clientX>innerWidth-10)return;
    area.setPointerCapture(e.pointerId);fingers.set(e.pointerId,e);clearTimeout(hold);
    if(fingers.size>1){multi=true;return}
    start=e;moved=multi=false;
    hold=setTimeout(()=>{moved=true;tap('right')},500);
  };
  area.onpointermove=e=>{
    if(!fingers.has(e.pointerId))return;
    const [a,b,d]=pair(),old=fingers.get(e.pointerId);
    fingers.set(e.pointerId,e);
    const [c,f,r]=pair(),dx=c-a,dy=f-b;
    if(multi&&fingers.size<2)return;
    if(Math.hypot(e.clientX-start.clientX,e.clientY-start.clientY)>=5){moved=true;clearTimeout(hold)}
    if(multi||direct&&moved){
      const box=bounds(),z=d?Math.max(1,Math.min(6,zoom*r/d)):zoom;
      x+=dx+(a-box.cx-x)*(1-z/zoom);
      y+=dy+(b-box.cy-y)*(1-z/zoom);
      zoom=z;draw();
    }else if(moved){
      const velocity=Math.hypot(dx,dy)/Math.max(4,e.timeStamp-old.timeStamp);
      const gain=(.55+1.55*velocity/(.65+velocity))/zoom;
      const [,,w,h]=meta.client||[0,0,...meta.size];
      px=clamp(px+dx*gain/area.clientWidth,1);
      py=clamp(py+dy*gain*w/(area.clientWidth*h),1);
      lastMove=performance.now();draw();
      send('move',null,{x:px,y:py});
    }
  };
  area.onpointerup=e=>{
    if(!fingers.delete(e.pointerId))return;
    clearTimeout(hold);
    if(!multi&&!moved&&e.timeStamp-start.timeStamp<350)tap('left');
  };
  area.onpointercancel=clear;
  addEventListener('blur',clear);
  new ResizeObserver(()=>{clear();draw()}).observe(area);
  return {clear,reset,remember,control(value){controlled=value;visibility()},frame(m){
    if(m.viewId&&m.viewId!==meta?.viewId){
      remember();
      const saved=views.get(m.viewId);
      for(const [id,v] of views)if(v.depth>=m.depth)views.delete(id);
      meta=m;lastMove=0;clear();
      const b=bounds();
      zoom=saved?.zoom??1;x=(saved?.x??0)*b.w;y=(saved?.y??0)*b.h;
      px=saved?.px??.5;py=saved?.py??.5;
      if(saved&&saved.direct!==direct)mode.onclick();
    }
    meta=m;
    if(m.cursor&&performance.now()-lastMove>350)[px,py]=m.cursor;
    visibility();
    draw();
  }};
}

export function tools(){
  const stage=$('#screen'),bar=$('#bar'),grip=$('#grip'),full=$('#full'),keys=$('#keys');
  let idle,drag;
  function show(){
    clearTimeout(idle);bar.classList.remove('fold');
    idle=setTimeout(()=>{if(!drag&&!stage.classList.contains('keys'))bar.classList.add('fold')},3000);
  }
  grip.onpointerdown=e=>{
    grip.setPointerCapture(e.pointerId);
    drag=[e.clientX,e.clientY,bar.offsetLeft,bar.offsetTop];show();
  };
  grip.onpointermove=e=>{
    if(!drag)return;
    const [x,y,l,t]=drag;
    bar.style.left=(32+clamp(l+e.clientX-x-32,stage.clientWidth-bar.offsetWidth-64))+'px';
    bar.style.top=clamp(t+e.clientY-y,stage.clientHeight-bar.offsetHeight)+'px';
    bar.style.bottom='auto';
  };
  grip.onpointerup=grip.onpointercancel=()=>{drag=null;show()};
  bar.onpointerdown=show;
  keys.onclick=()=>{stage.classList.toggle('keys');show()};
  $('#pick').onclick=()=>{
    stage.classList.toggle('choosing');show();
  };
  full.onclick=async()=>{
    if(document.fullscreenElement){await document.exitFullscreen();return}
    if(stage.classList.contains('immersive')){stage.classList.remove('immersive');return}
    try{await stage.requestFullscreen();try{await screen.orientation.lock('landscape')}catch{}}
    catch{stage.classList.add('immersive')}
    show();
  };
  new ResizeObserver(()=>{bar.removeAttribute('style');show()}).observe(stage);
  return show;
}
