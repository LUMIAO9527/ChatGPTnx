// One offer and one pair of data channels per authenticated grant generation.
export function playback(video,command,display,deliver,fallback){
  let current;
  function clear(c,detach){
    c.ticket=null;
    if(c.callback!=null)video.cancelVideoFrameCallback?.(c.callback);
    c.callback=null;
    clearTimeout(c.timer);
    c.metadata.clear();
    c.shown=c.still=null;
    if(c.buffer)c.buffer.width=c.buffer.height=0;
    c.buffer=null;
    video.hidden=true;
    if(detach){
      video.classList?.remove('decoding');
      video.pause();
      video.srcObject=null;
      video.load();
    }
  }
  function close(op){
    const c=current;
    if(!c)return;
    current=null;clearTimeout(c.renew);
    clear(c,true);
    c.stream=null;c.pc.close();
    if(op)c.signal(op);
  }
  function fail(c,op='end'){
    if(current!==c)return;
    close(op);fallback();
  }
  function timeout(c,ms){
    clearTimeout(c.timer);
    c.timer=setTimeout(()=>fail(c),ms);
  }
  async function begin(m){
    close();
    const {peer,windowId,generation,epoch}=m;
    let serial=0;
    const signal=(op,data={})=>command({type:'rtc-v1',op,peer,windowId,generation,epoch,serial:++serial,...data});
    let pc;
    try{pc=new RTCPeerConnection({iceServers:m.ice,iceTransportPolicy:m.relay?'relay':'all'})}
    catch{signal('end');return}
    const ctl=pc.createDataChannel('ctl',{ordered:true});
    const move=pc.createDataChannel('move',{ordered:false,maxRetransmits:0});
    const c=current={pc,peer,ctl,move,signal,metadata:new Map(),pending:[],out:[]};
    timeout(c,12000);
    if(m.ice.some(server=>server.credential))c.renew=setTimeout(()=>fail(c,'restart'),480000);
    pc.onconnectionstatechange=()=>{
      if(['failed','disconnected','closed'].includes(pc.connectionState))fail(c);
    };
    ctl.onclose=move.onclose=()=>fail(c);
    function present(stamp){
      const meta=c.metadata.get(stamp);
      if(current!==c||!meta||stamp!==c.shown)return;
      c.metadata.delete(stamp);c.shown=null;
      c.live=true;
      timeout(c,4500);
      display(meta,c.still||video);
      c.still=null;
    }
    ctl.onmessage=e=>{
      if(c!==current)return;
      const m=JSON.parse(e.data);
      if(m.type!=='rtc-frame'){deliver(m);return}
      if(c.masked)return;
      c.metadata.set(m.rtpTimestamp,m.frame);
      if(c.metadata.size>100)c.metadata.delete(c.metadata.keys().next().value);
      present(m.rtpTimestamp);
    };
    pc.ontrack=e=>{
      if(c!==current)return;
      // Limit receiver buffering across repeated pauses in a screen stream.
      const receiver=e.receiver;
      if(receiver){
        try{if('jitterBufferTarget' in receiver)receiver.jitterBufferTarget=0}catch{}
        try{if('playoutDelayHint' in receiver)receiver.playoutDelayHint=0}catch{}
      }
      clear(c,true);
      c.stream=new MediaStream([e.track]);
      if(!c.masked){start();timeout(c,4500)}
    };
    function start(){
      const ticket=c.ticket={};
      if(video.srcObject!==c.stream){
        video.classList?.add('decoding');
        video.srcObject=c.stream;
      }
      video.play().catch(()=>{if(c.ticket===ticket)fail(c)});

      function rendered(_,meta){
        if(c!==current||c.ticket!==ticket)return;
        if(meta.rtpTimestamp==null)return fail(c);
        c.shown=meta.rtpTimestamp;
        c.still=null;
        if(!c.metadata.has(c.shown)){
          // Late control metadata must never authorize a later video image.
          const still=c.buffer??=document.createElement('canvas');
          if(still.width!==video.videoWidth)still.width=video.videoWidth;
          if(still.height!==video.videoHeight)still.height=video.videoHeight;
          still.getContext('2d').drawImage(video,0,0);
          c.still=still;
        }
        present(c.shown);
        if(c.ticket===ticket)c.callback=video.requestVideoFrameCallback(rendered);
      }
      c.callback=video.requestVideoFrameCallback(rendered);
    }
    c.start=start;
    pc.onicecandidate=({candidate})=>{
      if(!candidate||current!==c)return;
      if(c.sent)signal('trickle',{candidate});
      else c.out.push(candidate);
    };
    const trx=pc.addTransceiver('video',{direction:'recvonly'});
    const formats=RTCRtpReceiver.getCapabilities('video').codecs.filter(f=>
      f.mimeType.toLowerCase()==='video/h264'&&/packetization-mode=1/.test(f.sdpFmtpLine)
      &&/profile-level-id=42/i.test(f.sdpFmtpLine));
    if(!formats.length||!video.requestVideoFrameCallback)return fail(c);
    trx.setCodecPreferences(formats);
    await pc.setLocalDescription(await pc.createOffer());
    if(current!==c)return;
    const sdp=pc.localDescription.sdp;
    if(sdp.length>30000)return fail(c);
    const high=formats.some(f=>parseInt(f.sdpFmtpLine.match(/profile-level-id=42..(..)/i)?.[1],16)>=32);
    for(let i=0;i<sdp.length;i+=4800)signal('offer',{part:sdp.slice(i,i+4800),last:i+4800>=sdp.length,high});
    c.sent=true;
    for(const candidate of c.out)signal('trickle',{candidate});
  }
  async function receive(m){
    if(m.op==='ready')return begin(m);
    const c=current;
    if(!c||c.peer!==m.peer)return;
    if(m.op==='end')return fail(c,null);
    if(m.op==='answer'){
      await c.pc.setRemoteDescription({type:'answer',sdp:m.sdp});
      for(const candidate of c.pending)await c.pc.addIceCandidate(candidate);
    }
    if(m.op==='trickle'){
      if(!c.pc.remoteDescription)c.pending.push(m.candidate);
      else await c.pc.addIceCandidate(m.candidate);
    }
  }
  return {close,async rtt(){
    const c=current;
    if(!c?.live)return;
    try{
      const stats=await c.pc.getStats();
      if(current!==c)return;
      for(const row of stats.values())if(row.type==='transport'&&row.selectedCandidatePairId)
        return stats.get(row.selectedCandidatePairId)?.currentRoundTripTime;
    }catch{}
  },signal(m){receive(m).catch(()=>{if(current?.peer===m.peer)fail(current)})},
    send(m){
      const c=current;
      if(!c?.live)return command(m);
      const dc=m.type==='move'?c.move:c.ctl;
      if(dc.readyState!=='open'||dc.bufferedAmount>65536)return fail(c);
      dc.send(JSON.stringify(m));
    },
    mask(value,detach=true){
      const c=current;
      if(!c)return;
      c.masked=value;
      if(value)clear(c,detach);
      else{
        if(c.stream)c.start();
        timeout(c,4500);
      }
    }
  };
}
