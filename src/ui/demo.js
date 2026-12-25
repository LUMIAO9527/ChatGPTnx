/* Offline demonstration only. This file is NEVER linked into production panel.html. */
'use strict';
window.NXDemo = (() => {
  const clone=v=>JSON.parse(JSON.stringify(v));
  const recordedPasswords=new Map();
  const privateAdapters=[
    {id:'tailscale',name:'Tailscale',ip:'100.78.140.18',network:'100.78.140.18/32'},
    {id:'private',name:'虚拟网卡',ip:'10.8.0.6',network:'10.8.0.0/24'}
  ];
  let remote = {enabled:true,reason:'ready',desktop:'connected',pairingReady:true,deviceManagementReady:true,
    preferred_mode:'wifi',auto_path:true,private:null,relay_url:'',registration:'',
    routes:{relay:'relay_empty',tailscale:'unavailable',wifi:'ready'},
    devices:[{id:'pad',name:'iPhone 16 Pro · Safari',lastActive:'2 分钟前',mode:'relay'},
             {id:'phone',name:'iPad Air · 浏览器',lastActive:'昨天',mode:'tailscale'}],pair:null};
  let holdExpiredPair = false;
  let state, usages, archives=[], resumeDetails=[], serial=0, failNext=false, previous=null, generation=0;
  const sec=()=>Math.floor(Date.now()/1000);
  function defaultMembershipExpiry(createdAt) {
    const day = new Date(createdAt * 1000);
    day.setDate(day.getDate() + 30);
    return [day.getFullYear(), day.getMonth() + 1, day.getDate()]
      .map((value, index) => String(value).padStart(index ? 2 : 4, '0')).join('-');
  }
  function memberDate(account, manual) {
    account.manual_subscription_date = manual || null;
    account.membership_expiry = account.manual_subscription_date || defaultMembershipExpiry(account.created_at);
  }
  function demoAgentUsage(days) {
    const {aggregate}=window.NXMath, end=Date.now();
    const config={
      antigravity:['本机订阅账号',26000,['gemini-3.1-flash-lite','claude-sonnet-4-6'],'USD'],
      dsh:['本机账号',17000,['deepseek-v4-pro','deepseek-v4-flash'],'CNY'],
      zcode:['本机用量',21300,['glm-5','glm-4.7'],'USD'],
      opencode:['本机用量',13300,['gpt-5.4','claude-sonnet-4-6'],'USD'],
      copilot:['本机用量',9100,['gpt-5.4','gpt-5.3-codex'],'USD'],
      gemini:['本机用量',8400,['gemini-3.1-flash-lite','gemini-3-pro'],'USD'],
      claude:['本机账号',11500,['claude-sonnet-4-6','claude-haiku-4-5'],'USD'],
    };
    const format=(tokens,models,currency)=>{
      const cached=Math.floor(tokens*.55), input=Math.floor(tokens*.38);
      return {tokens:String(tokens),input:String(input),cached:String(cached), output:String(tokens-input-cached),
        models:models.map((name,i)=>({name,tokens:String(i?Math.floor(tokens*.22):tokens-Math.floor(tokens*.22))})),
        costs:[{currency,amount:(tokens*(currency==='CNY'?2.4:1.1)/1e6).toFixed(2),unpriced_models:[]}]};
    };
    const rows=Object.entries(config).map(([id,[name,level,models,currency]],j)=>{
      const history=Array.from({length:44},(_,i)=>{
        const d=new Date(end);
        d.setDate(d.getDate()-43+i);
        const date=[d.getFullYear(),String(d.getMonth()+1).padStart(2,'0'),String(d.getDate()).padStart(2,'0')].join('-');
        return {date,complete:true,tokens:String(Math.round(level*(.15+Math.abs(Math.sin(i*.65+j))*1.8)))};
      });
      const daily=history.slice(days==='all'?0:-days),total=xs=>xs.reduce((n,d)=>n+Number(d.tokens),0);
      return {id,name,platform:id,daily,lifetime_tokens:String(total(history)),...format(total(daily),models,currency)};
    });
    const bucket=(window,remaining_fraction,offset)=>({window,remaining_fraction,reset_time:offset?new Date(end+offset*3600000).toISOString():null});
    rows[0].quota={updated_at:Math.floor(end/60000)*60,groups:[
      {name:'Gemini',buckets:[bucket('5h',.84,2),bucket('weekly',.07,71)]},
      {name:'Claude & GPT',buckets:[bucket('5h',1,0),bucket('weekly',.62,84)]},
    ]};
    const device_usage=rows.shift();
    const {quota}=device_usage;
    delete device_usage.quota;
    rows.unshift(...['river***@example.com','sky***@example.com'].map((name,i)=>({
      name,id:'antigravity:'+i,platform:'antigravity',active:!i,quota:i?{
        updated_at:sec()-3600,stale:true,groups:[
          {name:'Gemini',buckets:[bucket('5h',.68,3),bucket('weekly',.51,54)]},
          {name:'Claude & GPT',buckets:[bucket('5h',.39,1),bucket('weekly',.74,62)]},
        ]}:quota,
      tokens:null,daily:[],costs:[],models:[],
    })));
    Object.assign(rows.find(r=>r.platform==='dsh'),{route:'tsinghua',wallet_status:'ready',wallet_at:sec(),
      wallets:[{kind:'normal',currency:'CNY',amount:'12.80'},{kind:'bonus',currency:'CNY',amount:'2.00'}]});
    Object.assign(rows.find(r=>r.platform==='zcode'),{

      quota:{updated_at:sec(),groups:[{name:'',buckets:[bucket('5h',.73,2),bucket('weekly',.46,71),bucket('mcp',.88,100)]}]}
    });
    const dshCost=rows.find(r=>r.platform==='dsh').costs[0];
    dshCost.amount_max=dshCost.amount;
    dshCost.amount_min=(Number(dshCost.amount)/2).toFixed(2);
    const codex_accounts={};
    for(const a of state.accounts){
      const item=aggregate([a],usages,days);
      const tokens=Number(days==='all'?item.total_tokens:item.period.recorded_tokens);
      if(tokens)codex_accounts[a.identity_key]=format(tokens,['gpt-5.4','gpt-5.3-codex'],'USD');
    }
    const entries=Object.values(codex_accounts),total=entries.reduce((sum,a)=>sum+Number(a.tokens),0);
    const codex=format(total,['gpt-5.4','gpt-5.3-codex'],'USD');
    const costs=['USD','CNY'].map(currency=>({currency,unpriced_models:[],
      amount:[...rows,device_usage,codex].flatMap(r=>r.costs).filter(c=>c.currency===currency).reduce((n,c)=>n+Number(c.amount),0).toFixed(2)}));
    costs[1].amount_min=dshCost.amount_min;
    return {rows,device_usage,available:{codex:true,...Object.fromEntries(Object.keys(config).map(k=>[k,true]))},stats:{codex,codex_accounts},costs};
  }
  function demoCode(moment,offset=0) {
    const remain=30-moment%30;
    return {code:String(100000+(Math.floor(moment/30)+offset)%900000),remain,code_expires_at:moment+remain};
  }
  const nextVersion=()=>{const parts=window.NX_CONFIG.version.split('.').map(Number);parts[2]=(parts[2]||0)+1;return parts.join('.');};
  function isolated(kind,email,phase='waiting',message='等待登录'){
    state.login={mode:'isolated',kind,email,phase};
    state.login_progress={status:phase,message};
  }
  function openLogin(kind,email,useExisting=false,download=false,desktopFallback=false){
    if(state.codex_missing){
      if(download)state.codex_missing=false;
      else if(!desktopFallback)return {ok:true,accepted:false,codex_missing:true};
      else return operation(kind+'_start',email,()=>{
        previous=state.current;
        state.current=null;
        state.login_use_existing=useExisting;
        if(kind==='add'){
          state.adding=true;
          state.add_state={target:email,previous,phase:'login'};
        }else state.reauth={email,previous,phase:'login'};
      });
    }
    state.login_use_existing=useExisting===true;
    const result=operation(kind+'_start',email,()=>isolated(kind,email));
    if(result.accepted)isolated(kind,email,'starting','正在打开登录窗口');
    return result;
  }
  function finishLogin(){
    const {kind,email}=state.login;
    const id=state.accounts.length+1,who=email||`new-${id}@example.com`;
    let account=state.accounts.find(a=>a.email===who);
    const created=!account;
    if(created){
      account={...clone(state.accounts[0]||{}),email:who,identity_key:`new-${id}`,alias:`新账号 ${id}`,plan:'plus',bucket:'codex',windows:[]};
      state.accounts.push(account);
    }
    Object.assign(account,{ok:true,error_code:null,err:null,fetched_at:sec()});
    state.login_result={id:'demo-login-'+(++serial),kind,email:who,created,updated:!created,
      message:kind==='add'?(created?'账号已添加':'账号已更新'):'登录已验证并保存',quota_ok:true};
    state.login=state.login_progress=null;state.login_use_existing=false;
  }
  function demoRelayOrder() {
    const usable=a=>window.NXComponents.planLabel(a.plan)!=='Free'&&Number.isFinite(a.fetched_at)&&a.fetched_at>=0&&a.fetched_at<=sec()+60&&window.NXComponents.displayWindows(a).length>0&&window.NXComponents.displayWindows(a).every(w=>w.used<100&&w.resets_at>sec());
    const rank=a=>{
      const five=a.windows.find(w=>w.duration_mins===300),week=a.windows.find(w=>w.duration_mins===10080);
      const floor=Math.min(...a.windows.map(w=>100-w.used));
      const tier=five?(floor>=50?5:floor>=20?4:floor>=5?2:1):(floor>=20?3:floor>=5?2:1);
      const limiting=a.windows.filter(w=>100-w.used===floor&&Number.isFinite(w.resets_at));
      return [tier,floor,!!five,limiting.length?-Math.min(...limiting.map(w=>w.resets_at)):-Infinity,
        five?100-five.used:-1,week?100-week.used:-1];
    };
    const compare=(a,b)=>{const x=rank(a),y=rank(b);for(let i=0;i<x.length;i++)if(x[i]!==y[i])return y[i]-x[i];return 0;};
    return state.accounts.filter(usable).sort(compare).map(a=>a.email);
  }
  function seed(){
    window.NXDemoQR.reset();
    recordedPasswords.clear();
    generation++;
    holdExpiredPair = false;
    const n=sec(), day=86400;
    const defs=[['work-01@example.com','工作 01','plus',58,92],['work-02@example.com','工作 02','plus',17,29],
      ['studio@example.com','长任务','prolite',null,36],['backup@example.com','备用','plus',44,77],['remote@example.com','远程','plus',23,48]];
    const accounts=defs.map(([email,alias,plan,h,w],i)=>({email,alias,plan,identity_key:'email:'+email,ok:i!==4,credential_ready:true,
      err:i===4?'Codex 查询服务暂时出错，请稍后重试':null,error_code:i===4?-32603:null,bucket:'codex',fetched_at:n-60,
      windows:[...(h===null?[]:[{label:'5h',duration_mins:300,used:h,resets_at:n+3600+i*1200}]),{label:'周',duration_mins:10080,used:w,resets_at:n+(2+i)*day+13200}],
      credits:i===2?'12.50':null,snapshot_at:n-day*(i+1),created_at:n-day*(i+1),
      membership_expiry:defaultMembershipExpiry(n-day*(i+1)),
      banked_resets:i===0?{available_count:2,items:[
        {id:'fixture-reset-1',title:'完整额度重置',description:'可重置 5 小时与周额度',status:'available',reset_type:'codexRateLimits',granted_at:n-day,expires_at:n+8*day,expires_known:true},
        {id:'fixture-reset-2',title:'完整额度重置',description:null,status:'available',reset_type:'codexRateLimits',granted_at:n-day,expires_at:n+20*day,expires_known:true}
      ]}:i===1?{available_count:0,items:[]}:null,
      membership:{status:i===0?'cached_hint':'not_provided',date:i===0?n+12*day:null,date_kind:i===0?'entitlement_hint':null,
        source:i===0?'credential_claim':'not_available',verified:false,checked_at:null,observed_at:n-day,account_checked_online:false}}));
    state={version:window.NX_CONFIG.version,accounts,current:accounts[0].email,updated:n-60,switching:null,operation:null,adding:false,reauth:null,resume:null,
      last_error:null,last_result:null,recent_results:[],chatgpt_running:true,pending:null,location:null,relay_wait:null,
      update:{status:'idle',current:window.NX_CONFIG.version,installable:true,message:'检查是否有新版本',progress:0},
      hotkeys:accounts.map((a,i)=>({email:a.email,shortcut:`ctrl+alt+${i+1}`,registered:true})),
      settings:{appearance:'system',window_material:'glass',autostart:false,auto_relay:false,auto_relay_excluded:[],
        early_anchor:false,early_anchor_accounts:accounts.filter(a=>a.plan==='plus').map(a=>a.email),
        task_continuation:true,resume_message:'继续',notify_credential:true,
        notify_low:false,notify_reset_expiry:true,relay_pick:null},
      vault:[
        {email:accounts[0].email,has_password:true,has_secret:true,code:'482913',remain:23,last_result:'ok'},
        {email:accounts[1].email,has_password:true,has_secret:true,code:'731044',remain:11,last_result:'phone'},
        {email:accounts[3].email,has_password:false,has_secret:true,code:'265908',remain:27,last_result:'email_code'}
      ]};
    state.mfa_pending=[];state.vault_error='';
    usages={};const totals=[18420680,26480300,60241200,9421800,5483200];
    accounts.forEach((a,i)=>{
      if(i===4){usages[a.email]={ok:false,err:'该账号暂时无法查询用量',attempted_at:n,identity_key:a.identity_key};return;}
      const today=new Date(n*1000);
      const end=Date.UTC(today.getFullYear(),today.getMonth(),today.getDate());
      const buckets=Array.from({length:90},(_,j)=>({startDate:new Date(end-(89-j)*day*1000).toISOString().slice(0,10),tokens:Math.round((Math.sin(j*.41+i)+1.2)*(i+1)*55000+(j%8)*13000)})).filter((_,j)=>!(i===0&&j===72));
      usages[a.email]={ok:true,source:'account/usage/read',scope:'chatgpt_account_activity',fetched_at:n-60,identity_key:a.identity_key,
        summary:{lifetimeTokens:totals[i],peakDailyTokens:Math.max(...buckets.map(b=>b.tokens)),currentStreakDays:[8,12,6,3][i],longestStreakDays:[24,31,18,9][i],longestRunningTurnSec:[720,1080,2160,480][i]},dailyUsageBuckets:buckets};
    });
    archives=[];resumeDetails=[];failNext=false;previous=null;
  }
  function operation(kind,target,job){
    if(state.operation)return {ok:false,error:'当前操作尚未完成'};
    if(state.adding&&!['add_cancel','add_finish'].includes(kind))return {ok:false,error:'请先完成或取消添加'};
    const ticket=generation, id='demo-'+(++serial);state.last_error=null;state.last_result=null;
    state.operation={id,kind,target,phase:kind==='switch'?'保存当前快照 · 正在接力':kind==='usage'?'读取用量…':kind==='subscription'?'自动读取会员信息':kind==='refresh'?'准备中':'正在处理…',started_at:sec()};
    if(kind==='switch')state.switching=target;
    setTimeout(()=>{
      if(ticket!==generation)return;
      try{job();state.last_result={id,kind,target,ok:true,message:state.operation.message};}
      catch(e){state.last_result={id,kind,target,ok:false};state.last_error={id,kind,target,message:e.message};}
      state.recent_results=(state.recent_results.concat([state.last_result])).slice(-8);
      state.operation=null;state.switching=null;
    },kind==='switch'?1500:550);
    return {ok:true,accepted:true,operation_id:id};
  }
  function commitSwitch(email){
    state.current=email;
    if(state.settings.relay_pick===email)state.settings.relay_pick=null;
    if(state.relay_wait?.email===email)state.relay_wait=null;
    else if(state.relay_wait)state.relay_wait.origin=email;
  }
  async function call(method,...args){
    if(window.NXDataDemo?.handles(method))return window.NXDataDemo.call(method,...args);
    const [email,force]=args;
    switch(method){
      case 'remote_connection':{
        if(email==='toggle'||(email==='enter'&&!remote.enabled)){
          remote.enabled=!remote.enabled;
          remote.pair=null;
        }
        if(email==='auto-path')remote.auto_path=force.enabled;
        if(email==='interfaces')return {interfaces:clone(privateAdapters)};
        if(email==='test-relay')return force.relay_url?{steps:['公网连接正常','证书有效','WSS 正常','电脑待登记']}:{error:'请先配置自建中继地址'};
        if(email==='test-private'||email==='configure-private'){
          const valid=privateAdapters.some(row=>row.id===force.id)&&/^\d+$/.test(force.port)&&+force.port>0&&+force.port<=65535;
          if((email==='test-private'||force.id)&&!valid)return {error:'invalid_or_unavailable_private_route'};
          if(email==='test-private')return {steps:['网卡、端口与网段已验证']};
          remote.private=force.id?clone(force):null;
          if(remote.pair?.mode==='tailscale')remote.pair=null;
        }
        if(email==='configure-relay'){
          remote.relay_url=force.relay_url;
          remote.registration=remote.relay_url?'demo':'';
          remote.pair=null;
        }
        Object.assign(remote,{pairingReady:remote.enabled,reason:remote.enabled?'ready':'paused',
          desktop:remote.enabled?'connected':'paused',private_direct:remote.enabled&&remote.auto_path&&!remote.private,
          routes:{relay:!remote.relay_url?'relay_empty':remote.enabled?'ready':'relay_offline',
            tailscale:remote.enabled&&remote.private?'ready':'unavailable',wifi:remote.enabled?'ready':'unavailable'}});
        if (email==='pair') {
          if(remote.routes[force.mode]!=='ready')return {...clone(remote),error:'线路未就绪'};
          holdExpiredPair=false;
          const relaySite=force.mode==='relay'?remote.relay_url.replace(/\/+$/,'')+'/h/demo-host/demo-slot/':'';
          const privateSite=force.mode==='tailscale'
            ? 'http://'+(remote.private.host||privateAdapters.find(row=>row.id===remote.private.id).ip)+':'+remote.private.port+'/' : '';
          const staticPrivate={'http://100.78.140.18:8767/':'remote:tailscale','http://10.8.0.6:8767/':'remote:private'};
          // The offline preview has QR images for its sample origins.
          const image=staticPrivate[privateSite]||(relaySite==='https://relay.example.com/h/demo-host/demo-slot/'?'remote:relay':'remote:pair');
          const site=staticPrivate[privateSite]?privateSite:relaySite||'https://remote.example.invalid/';
          remote.pair={url:site+'#pair=demo-pair-ticket&k=demo-slot-key',qr:window.NX_DEMO_IMAGES[image],expiresAt:sec()+120,mode:force.mode};
        }
        if((email==='clear'||email==='pair')&&!force.automatic)remote.preferred_mode=force.mode;
        if (email==='close' || email==='clear' || (!holdExpiredPair && remote.pair?.expiresAt<=sec())) remote.pair=null;
        if (email==='rename') remote.devices=remote.devices.map(device=>device.id===force.deviceId?{...device,name:force.name}:device);
        if (email==='revoke') remote.devices=remote.devices.filter(device=>device.id!==force.deviceId);
        return clone(remote);
      }
      case 'check_update':state.update={...state.update,status:'checking',message:'正在检查更新…'};setTimeout(()=>{state.update={...state.update,status:'available',available:true,version:nextVersion(),message:'发现新版本',notes:'改善登录体验与版本更新。'};},500);return {ok:true,accepted:true};
      case 'download_update': {
        const downloading={...state.update,status:'downloading',failure_stage:null,progress:50,message:'正在下载更新…'};
        state.update=downloading;
        setTimeout(()=>{
          if(state.update===downloading)state.update={...downloading,status:'ready',progress:100,message:'下载已校验，点击重启并更新'};
        },600);
        return {ok:true,accepted:true};
      }
      case 'cancel_update_download':state.update={...state.update,status:'error',failure_stage:'download',progress:null,message:'下载已取消，可重新下载'};return {ok:true};
      case 'install_update':if(state.adding||state.reauth||state.operation)return {ok:false,error:'请完成当前操作后再更新'};state.update={...state.update,status:'installing',message:'正在重启并更新…'};return {ok:true};
      case 'get_diagnostics':return {ok:true,text:JSON.stringify({version:window.NX_CONFIG.version,monitor:{state:'ok'},accounts:[{account:1,ok:true,paused:false}]},null,2)};
      case 'export_diagnostics':return {ok:true,opened:true};
      case 'retry_query':return operation('refresh',email,()=>{const a=state.accounts.find(a=>a.email===email);if(a){a.ok=true;a.error_code=null;a.paused=false;a.retry_at=null;delete a.query_warning;a.fetched_at=sec();}});
      case 'codex_capability':return state.codex_missing?{state:'missing',source:null}:{state:'available',source:'system'};
      case 'get_data':{
        if(state.demo_connection_error)throw new Error('演示：本地服务暂时不可用');
        const moment=sec();
        for(const [index,entry] of state.vault.entries())if(entry.has_secret)Object.assign(entry,demoCode(moment,entry.demo_code_offset??index*15371));
        for(const entry of state.mfa_pending)Object.assign(entry,demoCode(moment));
        const known=new Map(state.hotkeys.map(item=>[item.email,item]));
        state.hotkeys=state.accounts.map((a,i)=>known.get(a.email)||{email:a.email,shortcut:i<9?`ctrl+alt+${i+1}`:null,registered:i<9});
        state.relay_order=demoRelayOrder();
        if(state.accounts.some(a=>a.email===state.settings.relay_pick&&window.NXComponents.planLabel(a.plan)==='Free'))state.settings.relay_pick=null;
        const picked=state.settings.relay_pick;
        state.relay_email=(picked&&picked!==state.current&&state.accounts.some(a=>a.email===picked)?picked:null)
          ||state.relay_order.find(email=>email!==state.current&&!state.settings.auto_relay_excluded.includes(email))||null;
        state.auto_relay_email=state.settings.auto_relay_excluded.includes(state.current)?null:picked?
          (state.relay_order.includes(picked)&&!state.settings.auto_relay_excluded.includes(picked)?picked:null):
          state.relay_order.find(email=>email!==state.current&&!state.settings.auto_relay_excluded.includes(email))||null;
        if(state.relay_wait&&(state.relay_wait.email===state.current||!state.accounts.some(a=>a.email===state.relay_wait.email)))state.relay_wait=null;
        if(state.relay_wait&&!state.operation&&!state.adding&&!state.reauth&&state.chatgpt_running&&state.relay_order.includes(state.relay_wait.email)){
          const target=state.relay_wait.email;
          operation('switch',target,()=>commitSwitch(target));
          state.operation.source='recovery';
        }
        await window.NXDemoQR.refresh(state.vault,state.mfa_pending);
        return email?{...clone(state),agent_usage:demoAgentUsage(30)}:clone(state);}
      case 'vault_secret':{
        const payload=email&&typeof email==='object'?email:{},entry=state.vault.find(v=>v.email===payload.email);
        if(!entry)return {ok:false,error:'没有保存这项资料'};
        const password=entry.has_password?(recordedPasswords.get(entry.email.toLowerCase())??'demo-password'):'';
        const values={password,exchange_code:'demo-redemption',exchange_url:'https://example.com/redeem',recovery_codes:'DEMO-RECOVERY'};
        return values[payload.field]?{ok:true,value:values[payload.field]}:{ok:false,error:'没有保存这项资料'};
      }
      case 'vault_open_exchange':return {ok:true};
      case 'vault_import':{
        const payload=email&&typeof email==='object'?email:{};
        const lines=String(payload.text||'').split(/\r?\n/).filter(line=>line.trim());
        let added=0;
        for(const line of lines){
          const parts=line.split(/\s*-{4,}\s*|\s*\|\s*|\t+/).map(part=>part.trim());
          if(parts.length<2||!parts[0].includes('@'))continue;
          if(parts[1])recordedPasswords.set(parts[0].toLowerCase(),parts[1]);
          else recordedPasswords.delete(parts[0].toLowerCase());
          state.vault=state.vault.filter(v=>v.email.toLowerCase()!==parts[0].toLowerCase());
          state.vault.push({email:parts[0],has_password:!!parts[1],has_secret:!!parts[2],
            code:String(Math.floor(Math.random()*900000)+100000),remain:30,last_result:'ok'});
          added++;
        }
        return {ok:true,added,skipped:lines.length-added,lines:[]};
      }
      case 'vault_fill_preview':
      case 'vault_fill_apply':{
        const payload=email&&typeof email==='object'?email:{};
        const lines=String(payload.text||'').split(/\r?\n/).map(line=>line.trim()).filter(Boolean);
        const rows=[],errors=[],writes=[],seen=new Set();
        for(const [index,line] of lines.entries()){
          const parts=line.split(/\s*-{4,}\s*|\s*\|\s*|\t+/).map(part=>part.trim());
          const address=parts[0]||'';
          if(parts.length<2||!address.includes('@')){errors.push({line:index+1,problem:'未识别账号资料的分隔符'});continue;}
          if(seen.has(address.toLowerCase())){errors.push({line:index+1,email:address,problem:'同一邮箱重复，保留第一行'});continue;}
          seen.add(address.toLowerCase());
          const account=state.accounts.find(item=>item.email.toLowerCase()===address.toLowerCase());
          if(!account){rows.push({line:index+1,email:address,account:false,fills:[],kept:[],problem:'没有这个账号',has_password:false,has_secret:false});continue;}
          const entry=state.vault.find(item=>item.email.toLowerCase()===address.toLowerCase());
          const has_password=!!entry?.has_password,has_secret=!!entry?.has_secret;
          const material=parts[2]||'',is_secret=window.NXDemoQR.isPairingKey(material);
          const fills=[],kept=[];
          if(parts[1])(has_password&&!payload.replace?kept:fills).push('password');
          if(is_secret)(has_secret&&!payload.replace?kept:fills).push('secret');
          rows.push({line:index+1,email:account.email,account:true,fills,kept,
            problem:material&&!is_secret&&!has_secret?'第 3 项不是 2FA 密钥':'',has_password,has_secret});
          if(fills.length)writes.push({email:account.email,password:fills.includes('password')?parts[1]:'',
            secret:fills.includes('secret')?material:''});
        }
        const totals={matched:rows.filter(row=>row.account).length,unmatched:rows.filter(row=>!row.account).length,
          filling:rows.filter(row=>row.fills.length).length,complete:rows.filter(row=>row.account&&!row.fills.length).length,
          password:rows.filter(row=>row.fills.includes('password')).length,secret:rows.filter(row=>row.fills.includes('secret')).length};
        if(method==='vault_fill_preview')return clone({ok:true,rows,errors,replace:!!payload.replace,written:0,...totals});
        if(!writes.length)return {ok:false,error:'没有可以补全的资料'};
        for(const write of writes){
          let entry=state.vault.find(item=>item.email.toLowerCase()===write.email.toLowerCase());
          if(!entry){entry={email:write.email,has_password:false,has_secret:false,last_result:''};state.vault.push(entry);}
          if(write.password){recordedPasswords.set(write.email.toLowerCase(),write.password);entry.has_password=true;}
          if(write.secret){entry.has_secret=true;Object.assign(entry,demoCode(sec(),0));}
        }
        return clone({ok:true,rows,errors,replace:!!payload.replace,written:writes.length,...totals});
      }
      case 'vault_save':{
        const p=email||{};if(!p.email?.includes('@'))return {ok:false,error:'邮箱格式不正确'};
        const hasSecret=window.NXDemoQR.isPairingKey(p.material);
        let entry=state.vault.find(v=>v.email.toLowerCase()===p.email.toLowerCase());
        if(p.create_only){
          if(state.accounts.some(a=>a.email.toLowerCase()===p.email.trim().toLowerCase()))return {ok:false,error:'这个账号已在列表中'};
          if(entry)return {ok:false,existing:true};
          if(p.material && !hasSecret)return {ok:false,error:'请填写验证器密钥，或将此项留空'};
        }
        if(!entry){entry={email:p.email,has_password:false,has_secret:false,last_result:''};state.vault.push(entry);}
        if(p.password){
          recordedPasswords.set(p.email.toLowerCase(),p.password);
          entry.has_password=true;
        }
        if(p.material){
          entry.has_secret=hasSecret;
          entry.has_exchange=!entry.has_secret;
          if(entry.has_secret){entry.code='482913';entry.remain=23;}
        }
        if(p.exchange_url)entry.has_exchange=true;
        if(p.recovery_codes)entry.has_recovery=true;
        return {ok:true};}
      case 'authenticator_choose':{
        try {
          const accounts = await NXDemoQR.choose();
          return accounts ? NXDemoQR.batch(accounts, state.accounts, state.vault) : {ok:true,cancelled:true};
        } catch (error) { return {ok:false,error:error.message||'二维码读取未完成'}; }
      }
      case 'authenticator_commit':{
        try {
          const exists = target => state.accounts.some(account => account.email === target);
          const records = await NXDemoQR.commitBatch(email || {}, exists);
          for (const record of records) {
            let entry = state.vault.find(item => item.email.toLowerCase() === record.email.toLowerCase());
            if (!entry) { entry = {}; state.vault.push(entry); }
            Object.assign(entry, record, {has_secret:true,secret_source:'imported',migrated_at:0});
          }
          return {ok:true,imported:records.length};
        } catch (error) { return {ok:false,error:error.message||'保存未完成'}; }
      }
      case 'authenticator_cancel':NXDemoQR.cancel(email);return {ok:true};
      case 'mfa_clipboard':
      case 'mfa_choose':{
        try{
          if(!state.accounts.some(account=>account.email===email?.email))return {ok:false,error:'请先登录并保存该账号'};
          const accounts=method==='mfa_choose'?await NXDemoQR.choose():await NXDemoQR.clipboard(email?.image);
          if(!accounts)return {ok:true,cancelled:true};
          const item=await NXDemoQR.single(accounts,email?.email);state.mfa_pending=[item];return item;
        }catch(error){return {ok:false,error:error.message||'二维码读取未完成'};}}
      case 'mfa_commit':{
        const p=email||{},item=state.mfa_pending.find(v=>v.token===p.token&&v.email===p.email);
        if(!state.accounts.some(account=>account.email===p.email))return {ok:false,error:'请先登录并保存该账号'};
        if(!item||!p.confirmed)return {ok:false,error:'请先完成验证码确认'};
        try{NXDemoQR.commitSingle(p);}catch(error){return {ok:false,error:error.message};}
        let entry=state.vault.find(v=>v.email===p.email);
        if(!entry){entry={email:p.email};state.vault.push(entry);}
        Object.assign(entry,{has_secret:true,secret_source:item.source,migrated_at:item.source==='enrolled'?sec():0,code:item.code,remain:item.remain,demo_code_offset:0});
        state.mfa_pending=[];return {ok:true};}
      case 'mfa_cancel':NXDemoQR.cancel(email?.token);state.mfa_pending=state.mfa_pending.filter(v=>v.email!==email?.email||email?.token&&v.token!==email.token);return {ok:true};
      case 'vault_forget':{
        const payload=email&&typeof email==='object'?email:{};
        const before=state.vault.length;
        state.vault=state.vault.filter(v=>v.email!==payload.email);
        if(state.vault.length!==before)recordedPasswords.delete(payload.email.toLowerCase());
        return {ok:true,removed:before-state.vault.length};
      }
      case 'dismiss_error':if(state.last_error?.id===email)state.last_error=null;return {ok:true};
      case 'clear_resume_history':resumeDetails=resumeDetails.filter(s=>['switching','resuming','queued','waiting_account'].includes(s.phase));if(state.resume&&!['switching','resuming','queued','waiting_account'].includes(state.resume.phase))state.resume=null;return {ok:true};
      case 'get_resume_details':return clone(resumeDetails).map(s=>{
        for(const i of s.items){
          i.revision=s.id+'-'+i.thread_id+'-'+i.state;
          i.open_target=i.is_subagent?i.parent_thread_id:i.thread_id;
          i.retry_action??=null;
        }
        s.done=s.items.filter(i=>i.state==='done').length;
        s.failed=s.items.filter(i=>i.state==='failed').length;
        s.blocked=s.items.filter(i=>i.state==='blocked').length;
        s.waiting=s.items.length-s.done-s.failed-s.blocked;
        return s;
      });
      case 'mark_resume_seen':if(state.resume?.id===email&&!['switching','resuming','queued','waiting_account'].includes(state.resume.phase))state.resume=null;return {ok:true};
      case 'open_resume_task':return {ok:true};
      case 'retry_resume_task':{
        const session=resumeDetails.find(s=>s.items.some(i=>s.id+'-'+i.thread_id+'-'+i.state===email));
        const item=session?.items.find(i=>i.thread_id===args[1]);
        if(args[2]===true&&item?.can_ack){
          Object.assign(item,{can_ack:false,state:'blocked',note:'已人工核对未发送',retry_action:'retry'});
          return {ok:true};
        }
        if(!item?.retry_action)return {ok:false,error:'该任务不能重试'};
        Object.assign(item,{state:'queued',note:'等待接续',retry_action:null});session.phase='resuming';
        state.resume={id:session.id,phase:'resuming',done:0,failed:0,total:session.items.length};
        return {ok:true};}
      case 'read_usage_all':if(state.demo_usage_loading)return null;return window.NXMath.aggregate([...state.accounts,...archives.map(x=>({...x.account,archived:true}))],usages,args[0]||30);
      case 'read_agent_usage':return demoAgentUsage(args[0]||30);
      case 'provider_bind':{
        const {provider,account,region}=args[0];
        const id='demo-provider-'+(++serial);
        (state.provider_accounts??=[]).push({id,provider,account,region,status:'pending'});
        return {ok:true,id};
      }
      case 'provider_refresh':{
        const row=state.provider_accounts?.find(row=>row.id===args[0]);
        if(!row)return {ok:false};
        row.status='fresh';
        row.snapshot={captured_at:sec(),wallets:[]};
        if(row.provider==='copilot'){
          const start=new Date();start.setUTCDate(1);
          const end=new Date(start);end.setUTCMonth(end.getUTCMonth()+1);
          row.snapshot.billing={start:start.toISOString().slice(0,10),end:end.toISOString().slice(0,10),
            current_period:true,net_amount:{currency:'USD',amount:'3.18'},net_credits:'318'};
        }else row.snapshot.wallets=[{available:{currency:row.provider==='moonshot'&&row.region==='intl'?'USD':'CNY',amount:'48.20'}}];
        return {ok:true};
      }
      case 'provider_unbind':
        state.provider_accounts=(state.provider_accounts||[]).filter(row=>row.id!==args[0]);
        return {ok:true};
      case 'read_usage':return clone(usages[email]||null);
      case 'refresh_usage_scope':return call(email?'get_usage':'get_usage_all',...(email?[email,true]:[true]));
      case 'get_usage_all':
        if(!args[0])return {ok:true,accepted:false};
        return operation('usage',null,()=>state.accounts.forEach(a=>{if(usages[a.email]?.ok)usages[a.email].fetched_at=sec();}));
      case 'get_usage':
        if(!force&&usages[email])return clone(usages[email]);
        return operation('usage',email,()=>{if(usages[email]?.ok)usages[email].fetched_at=sec();});
      case 'get_subscription':{
        const a=state.accounts.find(a=>a.email===email);if(!a)return {ok:false,error:'账号不存在'};
        if(!force&&a.membership.checked_at)return {ok:true,accepted:false};
        return operation('subscription',email,()=>{a.membership.checked_at=sec();a.membership.account_read_ok=a.ok;a.membership.error=a.ok?null:'网络或凭据暂不可用';});}
      case 'refresh':return operation('refresh',null,()=>{state.updated=sec();state.accounts.forEach(a=>{if(a.ok){a.fetched_at=sec();a.windows.forEach(w=>{if(w.resets_at<=sec())w.resets_at=sec()+600;});}});});
      case 'refresh_one':return operation('refresh',email,()=>{const a=state.accounts.find(a=>a.email===email);if(a?.ok)a.fetched_at=sec();});
      case 'switch':
        if(state.current===email)return {ok:true,already_current:true};
        return operation('switch',email,()=>{if(failNext){failNext=false;throw new Error('模拟：凭据文件被占用，仍保留原账号。');}commitSwitch(email);});
      case 'relay':
        if(state.current===email)return {ok:true,already_current:true};
        return operation('switch',email,()=>{if(failNext){failNext=false;throw new Error('模拟：凭据文件被占用，仍保留原账号。');}commitSwitch(email);});
      case 'remove':return operation('remove',email,()=>{if(email===state.current)throw new Error('请先切换，再归档当前账号');const a=state.accounts.find(a=>a.email===email);if(!a)throw new Error('账号不存在');archives.push({key:'archived-'+serial,email,archived_at:sec(),account:a});state.accounts=state.accounts.filter(a=>a.email!==email);});
      case 'get_archives':return clone(archives);
      case 'restore':return operation('restore',null,()=>{const a=archives.find(a=>a.key===email);if(a){state.accounts.push(a.account);archives=archives.filter(x=>x.key!==email);}});
      case 'add_start':
        if(email&&state.current&&String(email).toLowerCase()===state.current.toLowerCase())
          return {ok:false,error:'这是当前账号，请使用重新登录'};
        return openLogin('add',email,args[1]===true,args[2]===true,args[3]===true);
      case 'adopt_current':{
        if(!state.pending)return {ok:false,error:'桌面端尚未登录；请先在 ChatGPT 桌面端完成登录'};
        const who=state.pending;return operation('adopt',null,()=>{state.pending=null;
          const a={email:who,alias:'',identity_key:who.split('@')[0],plan:'plus',ok:true,bucket:'codex',
            windows:[{label:'5h',used:0,resets_at:sec()+18000,duration_mins:300},{label:'周',used:0,resets_at:sec()+604800,duration_mins:10080}],
            fetched_at:sec(),created_at:sec(),membership_expiry:defaultMembershipExpiry(sec()),
            membership:{status:'not_provided',date:null,verified:false}};
          state.accounts.push(a);state.settings.early_anchor_accounts.push(a.email);state.current=who;});}
      case 'choose_program_folder':return {ok:true,path:'D:\\Apps\\ChatGPTnx'};
      case 'keep_current_location':state.location=null;return {ok:true};
      case 'install_location':if(!state.location)return {ok:false,error:'程序文件夹已确认'};state.location=null;state.last_error=null;return {ok:true,accepted:true};
      case 'reauth_start':return openLogin('reauth',email,args[1]===true,args[2]===true,args[3]===true);
      case 'add_cancel':case 'reauth_cancel':return operation(method,null,()=>{
        if(state.reauth||state.adding)state.current=previous;
        state.adding=false;state.add_state=null;
        state.login=state.reauth=state.login_progress=null;
        state.login_use_existing=false;
      });
      case 'add_finish':case 'reauth_finish':return operation(method,null,()=>{
        if(state.reauth){state.current=previous;isolated('reauth',previous);state.reauth=null;}
        finishLogin();
      });
      case 'set_preferences':{
        const update={...args[0]};
        if(state.demo_preference_error)return {ok:false,error:'设置写入失败，请重试'};
        if(state.demo_hold_preference)return new Promise(()=>{});
        if(Object.hasOwn(update,'resume_message')){
          const message=String(update.resume_message).trim();
          if(!message||Array.from(message).length>200||/[\r\n]/.test(message))return {ok:false,error:'接续消息须为 1–200 个字符的单行文本'};
          update.resume_message=message;
        }
        Object.assign(state.settings,update);return {ok:true};}

      case 'set_auto_relay_account':{
        if(!state.accounts.some(a=>a.email===email))return {ok:false,error:'账号不存在'};
        const excluded=new Set(state.settings.auto_relay_excluded);
        if(args[1])excluded.delete(email);else excluded.add(email);
        state.settings.auto_relay_excluded=[...excluded];return {ok:true};}
      case 'set_early_anchor_account':{
        if(!state.accounts.some(a=>a.email===email&&a.plan==='plus'))return {ok:false,error:'请选择 Plus 账号'};
        const selected=new Set(state.settings.early_anchor_accounts||[]);
        if(args[1])selected.add(email);else selected.delete(email);
        state.settings.early_anchor_accounts=[...selected];return {ok:true};}
      case 'set_relay_pick':{
        const a=state.accounts.find(a=>a.email===email);
        if(email&&(!a||email===state.current||window.NXComponents.planLabel(a.plan)==='Free'))return {ok:false,error:'这个账号不能设为下一棒'};
        if(email&&(state.operation||state.adding||state.reauth))return {ok:false,error:'请先完成当前操作'};
        const exhausted=a?.ok&&a.windows?.some(w=>Number.isFinite(w.used)&&w.used>=100);
        if(exhausted){
          state.relay_wait={id:(++serial).toString(16).padStart(32,'0'),email,origin:state.current};
          if(state.settings.relay_pick===email)state.settings.relay_pick=null;
        }else{
          state.settings.relay_pick=email||null;
          if(!email||state.relay_wait?.email===email)state.relay_wait=null;
        }
        const mode=exhausted?'waiting':email?'picked':'cancelled';
        return {ok:true,mode,message:{waiting:'已安排，额度恢复后自动接力',picked:'已设为下一棒',cancelled:'已取消'}[mode]};}
      case 'cancel_relay_pick':
        if(state.settings.relay_pick===email)state.settings.relay_pick=null;
        if(state.relay_wait?.email===email)state.relay_wait=null;
        return {ok:true,message:'已取消'};
      case 'consume_reset':{
        const a=state.accounts.find(a=>a.email===email),credit=a?.banked_resets?.items?.find(r=>r.id===args[1]&&r.status==='available');
        if(!credit)return {ok:false,error:'这次重置已不可用'};
        return operation('reset',email,()=>{
          a.banked_resets.items=a.banked_resets.items.filter(r=>r.id!==credit.id);
          a.banked_resets.available_count=Math.max(0,a.banked_resets.available_count-1);
          a.windows.forEach(w=>{w.used=0;});a.fetched_at=sec();
          state.operation.message='额度已重置';
        });}
      case 'launch_chatgpt':{
        const ticket=generation;
        if(state.demo_hold_launch)return new Promise(()=>{}); // Catalog-only fixed pending sample.
        await new Promise(resolve=>setTimeout(resolve,650));
        if(ticket!==generation)return {ok:false,error:'演示场景已更换'};
        if(state.demo_launch_error)return {ok:false,error:'未能打开 ChatGPT，请检查桌面端是否可用'};
        state.chatgpt_running=true;return {ok:true};}
      case 'chatgpt_status':return {running:state.chatgpt_running};
      case 'set_account_hotkey':{
        const item=state.hotkeys.find(item=>item.email===email);if(!item)return {ok:false,error:'账号不存在'};
        if(args[1]&&state.hotkeys.some(other=>other.email!==email&&other.shortcut===args[1]))return {ok:false,error:'这个快捷键已分配给其他账号'};
        item.shortcut=args[1]||null;item.registered=!!item.shortcut;return {ok:true};}
      case 'update_account_meta':{
        if(state.demo_save_error)return {ok:false,error:'保存失败，文件暂时被占用'};
        if(state.demo_hold_save)return new Promise(()=>{});
        const a=state.accounts.find(a=>a.email===email),p=args[1];
        if(!a)return {ok:false,error:'账号不存在'};
        if(Object.hasOwn(p,'alias'))a.alias=p.alias;
        if(Object.hasOwn(p,'subscription_date'))memberDate(a,p.subscription_date);
        return {ok:true,meta:{alias:a.alias,subscription_date:a.manual_subscription_date??null,membership_expiry:a.membership_expiry}};}
      case 'set_account_meta':{
        if(state.demo_save_error)return {ok:false,error:'保存失败，文件暂时被占用'};
        if(state.demo_hold_save)return new Promise(()=>{});
        const a=state.accounts.find(a=>a.email===email);if(a){a.alias=args[1];memberDate(a,args[2]);}return {ok:true};}
      case 'open_github':
        window.open('https://github.com/luirai/ChatGPTnx','_blank','noopener,noreferrer');
        return {ok:true};
      case 'resize_panel':case 'hide':case 'quit':return {ok:true};
      default:throw new Error('演示适配器不支持 '+method);
    }
  }
  function scenario(which){
    seed();
    if(which==='provider-accounts')state.provider_accounts=[
      {id:'demo-deepseek',provider:'deepseek',account:'日常调用',region:'intl',status:'fresh',
        snapshot:{captured_at:sec(),wallets:[{available:{currency:'CNY',amount:'128.64'}}]}},
      {id:'demo-moonshot',provider:'moonshot',account:'研究工作区',region:'cn',status:'fresh',
        snapshot:{captured_at:sec(),wallets:[{available:{currency:'CNY',amount:'48.20'}}]}}
    ];
    if(which==='codex-missing')state.codex_missing=true;
    if(which==='codex-downloading'){
      state.login={mode:'isolated',kind:'add',email:null,phase:'downloading'};
      state.login_progress={status:'downloading',message:'正在下载官方登录组件…'};
    }
    if(which.startsWith('update-')){
      const updates={
        'update-checking':{status:'checking',message:'正在检查更新…'},
        'update-current':{status:'current',version:window.NX_CONFIG.version,message:'当前已是最新版本'},
        'update-available':{status:'available',available:true,version:nextVersion(),message:'发现新版本',notes:'改善账号保存与版本更新体验。'},
        'update-downloading':{status:'downloading',available:true,version:nextVersion(),progress:63,message:'正在下载更新…'},
        'update-ready':{status:'ready',available:true,version:nextVersion(),progress:100,message:'下载已校验，点击重启并更新'},
        'update-error':{status:'error',message:'连接 GitHub 失败或下载中断，请检查网络后重试。'},
        'update-blocked':{status:'ready',available:true,version:nextVersion(),progress:100,message:'下载已校验，点击重启并更新'},
        'update-source':{status:'available',available:true,version:nextVersion(),installable:false,message:'发现新版本'},
        'update-notes':{status:'available',available:true,version:nextVersion(),notes:'改善登录完成提示。\n统一联系与支持排版。\n支持内置版本更新。\n'.repeat(8),message:'发现新版本'}
      };
      if(updates[which])Object.assign(state.update,updates[which]);
      if(which==='update-blocked')state.reauth={email:state.accounts[4].email,previous:state.current,phase:'login'};
    }
    if(which==='launch-pending')state.demo_hold_launch=true;
    if(which==='launch-failed')state.demo_launch_error=true;
    if(which==='first-launch-pending'||which==='first-launch-failed'){
      state.accounts=[];state.current=null;state.pending=null;
      state.demo_hold_launch=which==='first-launch-pending';state.demo_launch_error=which==='first-launch-failed';
    }
    if(which==='save-failed')state.demo_save_error=true;
    if(which==='save-pending')state.demo_hold_save=true;
    if(which==='preference-failed')state.demo_preference_error=true;
    if(which==='preference-pending')state.demo_hold_preference=true;
    if(which==='week-exhausted-auto-off'){state.accounts[0].windows[0].used=90;state.accounts[0].windows[1].used=100;}
    if(['relay-exhausted','relay-waiting','relay-exhausted-both'].includes(which)){
      state.accounts[1].windows[0].used=100;
      if(which==='relay-exhausted-both')state.accounts[1].windows[1].used=100;
      if(which==='relay-waiting')state.relay_wait={id:'00000000000000000000000000000001',email:state.accounts[1].email,origin:state.current};
    }
    if(which==='resume-progress'||which==='resume-failed'){
      const failed=which==='resume-failed';
      state.resume={id:'demo-resume',phase:failed?'failed':'resuming',done:failed?1:1,failed:failed?1:0,total:3};
      resumeDetails=[{id:'demo-resume',target:state.accounts[1].email,phase:state.resume.phase,updated_at:sec(),items:[
        {thread_id:'67cc833f-6330-5bae-a638-9232b5ddfa21',title:'研究任务 A',state:'done',note:'已在原任务启动新回合'},
        {thread_id:'ea10a953-d3a4-53b9-b010-6361794c2a22',title:'研究任务 B',state:failed?'failed':'acting',note:failed?'无法确认原任务页面':''},
        {thread_id:'c6145efd-1ac7-5980-869c-909481558def',title:'研究任务 C',state:'waiting',reason:''}
      ]}];
    }
    if(which==='resume-waiting'){
      const origin=state.accounts[0].email;
      state.settings.auto_relay=true;
      for(const account of state.accounts)for(const w of account.windows||[])w.used=100;
      state.resume={id:'waiting:'+origin,phase:'waiting_account',done:0,failed:0,total:2};
      resumeDetails=[{id:state.resume.id,origin,target:null,phase:'waiting_account',updated_at:sec(),scheduled_at:sec()+5*3600,items:[
        {thread_id:'67cc833f-6330-5bae-a638-9232b5ddfa21',title:'等待账号的任务 A',state:'waiting',reason:''},
        {thread_id:'ea10a953-d3a4-53b9-b010-6361794c2a22',title:'等待账号的任务 B',state:'waiting',reason:''}
      ]}];
    }
    if(which==='resume-history'||which==='resume-history-many'){
      const item=(thread_id,title,state,reason)=>({thread_id,title,state,note:reason});
      resumeDetails=[
        {id:'history-today',target:state.accounts[1].email,phase:'done',updated_at:sec(),items:[
          item('67cc833f-6330-5bae-a638-9232b5ddfa21','今天的任务','done','已在原任务启动新回合'),
          item('10000000-0000-4000-8000-000000000001','继续整理资料','done','已在原任务启动新回合')]},
        {id:'history-old',target:state.accounts[2].email,phase:'failed',updated_at:sec()-2*86400,items:[
          item('ea10a953-d3a4-53b9-b010-6361794c2a22','较早的任务','failed','账号切换未完成'),
          item('10000000-0000-4000-8000-000000000002','补充实验记录','done','已在原任务启动新回合')]},
        {id:'history-draft',target:state.accounts[1].email,phase:'failed',updated_at:sec()-86400,items:[
          item('c6145efd-1ac7-5980-869c-909481558def','桥接不可用的任务','failed','等待桌面连接恢复'),
          item('10000000-0000-4000-8000-000000000003','检查未完成部分','done','已在原任务启动新回合'),
          item('10000000-0000-4000-8000-000000000004','归纳当前结果','done','已在原任务启动新回合')]}
      ];
      if(which==='resume-history-many')resumeDetails=Array.from({length:57},(_,index)=>{
        const failed=index%8===2;
        return {id:`history-many-${index}`,target:state.accounts[1].email,phase:failed?'failed':'done',updated_at:sec()-index*1800,
          items:[item(`20000000-0000-4000-8000-${String(index+1).padStart(12,'0')}`,index%5===0?`核对实验数据并整理本周所有任务的接续结果 ${index+1}`:`任务记录 ${index+1}`,failed?'failed':'done',failed?'等待桌面连接恢复':'已在原任务启动新回合')]};
      });
    }
    if(which==='resume-terminal-channels'){
      const item=(thread_id,title,state,reason)=>({thread_id,title,state,note:reason});
      resumeDetails=[
        {id:'terminal-today',target:state.accounts[1].email,phase:'done',updated_at:sec(),items:[
          item('67cc833f-6330-5bae-a638-9232b5ddfa21','在终端里继续的任务','failed','已调用 CLI，请核对原任务'),
          item('10000000-0000-4000-8000-000000000021','外部工具自行选号的任务','skipped','外部工具正在自行选号，已避让'),
          item('10000000-0000-4000-8000-000000000022','系统凭据被占用时的任务','skipped','外部工具正在使用系统凭据，自动接续已暂缓')]},
        {id:'terminal-yesterday',target:state.accounts[1].email,phase:'done',updated_at:sec()-86400,items:[
          item('10000000-0000-4000-8000-000000000023','原生续跑接管的任务','skipped','此会话由 Orca 负责接续'),
          item('10000000-0000-4000-8000-000000000024','跨账号历史不可解的任务','failed','原会话含跨账号不可解密的历史，请回原账号继续')]}
      ];
    }
    if(which==='stale')state.accounts.forEach(a=>a.fetched_at=sec()-3600);
    if(which==='expired')state.accounts[0].windows[1].resets_at=sec()-1;
    if(which==='fail-switch')failNext=true;
    if(which==='empty'){state.accounts=[];state.current=null;usages={};state.pending='fresh-login@example.com';}
    if(which==='adding-home')isolated('add',null);
    if(which==='adding-ready')isolated('add',null,'retry','验证未完成，请重试');
    if(which==='isolated-waiting')isolated('reauth',state.accounts[1].email);
    if(which==='add-complete-no-current')state.current=null;
    if(which==='relay-week-priority'){
      state.current=state.accounts[0].email;
      state.accounts[1]={...state.accounts[1],alias:'上方账号',ok:true,windows:[{label:'5h',duration_mins:300,used:0,resets_at:sec()+18000},{label:'周',duration_mins:10080,used:88,resets_at:sec()+604800}]};
      state.accounts[2]={...state.accounts[2],alias:'下方账号',ok:true,plan:'plus',windows:[{label:'5h',duration_mins:300,used:54,resets_at:sec()+18000},{label:'周',duration_mins:10080,used:8,resets_at:sec()+604800}]};
      state.accounts=state.accounts.slice(0,3);
    }
    if(which==='relay-continuity'){
      const n=sec(),window=(label,duration,remaining,reset)=>({label,duration_mins:duration,used:100-remaining,resets_at:n+reset});
      state.accounts=[
        {...state.accounts[2],email:'current@example.com',alias:'当前 Pro',plan:'prolite',ok:true,windows:[window('周',10080,47,360000)]},
        {...state.accounts[1],email:'ample@example.com',alias:'充足账号',plan:'plus',ok:true,windows:[window('5h',300,100,18000),window('周',10080,53,500000)]},
        {...state.accounts[1],email:'emergency@example.com',alias:'应急账号',plan:'plus',ok:true,windows:[window('5h',300,1,10000),window('周',10080,53,580000)]},
        {...state.accounts[1],email:'stable-49@example.com',alias:'稳定 49',plan:'plus',ok:true,windows:[window('5h',300,100,18000),window('周',10080,49,400000)]},
        {...state.accounts[1],email:'stable-37@example.com',alias:'稳定 37',plan:'plus',ok:true,windows:[window('5h',300,100,18000),window('周',10080,37,300000)]},
        {...state.accounts[1],email:'empty@example.com',alias:'不可用账号',plan:'plus',ok:true,windows:[window('5h',300,100,18000),window('周',10080,0,80000)]},
      ];
      state.current=state.accounts[0].email;
      state.hotkeys=[];
    }
    if(which==='error-home'){
      state.accounts.push({...clone(state.accounts[1]),email:'sixth@example.com',alias:'第六个账号',identity_key:'sixth'});
      state.last_error={id:'demo-error',kind:'refresh',target:null,message:'操作失败；原数据未被主动删除，请重试'};
    }
    if(which==='first-run'){state.accounts=[];state.current=null;state.pending=null;state.chatgpt_running=false;usages={};}
    if(which==='long-names')state.accounts.forEach((a,i)=>a.alias=`业务自动化研发与技术支持账号 ${i+1} · 很长的账号名称用于布局回归`);
    if(which==='no-relay')state.accounts.forEach(a=>a.windows.forEach(w=>w.used=100));
    if(which==='resume-transitioning'||which==='resume-auto-sending'){
      const waiting=which==='resume-transitioning',reason=waiting?'desktop_transitioning':'';
      state.resume={id:'auto-current',phase:'resuming',done:0,failed:0,total:1};
      resumeDetails=[{id:'auto-current',target:state.current,phase:'resuming',updated_at:sec(),items:[
        {thread_id:'67cc833f-6330-5bae-a638-9232b5ddfa21',title:'核对尚未完成的步骤',state:waiting?'queued':'sending',note:reason}]}];
    }
    if(which==='resume-auto-blocked'){
      state.resume={id:'automatic-blocked',phase:'failed',done:0,failed:1,attention:0,total:1};
      resumeDetails=[{id:'automatic-blocked',target:state.current,phase:'failed',updated_at:sec(),items:[
        {thread_id:'67cc833f-6330-5bae-a638-9232b5ddfa21',title:'等待自动接续的任务',state:'blocked',note:'桌面连接已恢复',retry_action:'retry'}]}];
    }
    if(which==='archived'||which==='archived-history'){
      const account={...clone(state.accounts[1]),email:'archived@example.com',identity_key:'archived-demo'};
      archives=[{key:'demo-archive',email:account.email,archived_at:sec()-86400,account}];
      usages[account.email]={...clone(usages[state.accounts[1].email]),identity_key:account.identity_key};
      if(which==='archived-history'){
        account.alias='旧工作账号';
        account.fetched_at=sec()-60*86400;
        const old=usages[account.email];
        old.fetched_at-=86400*60;
        old.dailyUsageBuckets=old.dailyUsageBuckets.map(b=>({...b,startDate:new Date(Date.parse(b.startDate)-86400000*60).toISOString().slice(0,10)}));
      }
    }
    if(which==='usage-empty')usages={};
    if(which==='usage-loading')state.demo_usage_loading=true;
    if(which==='usage-duplicate'){state.accounts[2].identity_key=state.accounts[1].identity_key;usages[state.accounts[2].email].identity_key=state.accounts[1].identity_key;}
    if(which==='usage-identity-changed')usages[state.accounts[0].email].identity_key='another-member';
    if(which==='chatgpt-off')state.chatgpt_running=false;
    if(which==='member-none')state.accounts.forEach(a=>a.membership={status:'not_provided',date:null,verified:false,account_checked_online:false});
    if(which==='banked-partial')state.accounts[0].banked_resets={available_count:2,items:state.accounts[0].banked_resets.items.slice(0,1)};
    if(which==='banked-unknown')state.accounts[0].banked_resets=null;
    if(which==='detail-dense')state.accounts[0].credits='12.50';
    if(which==='detail-dense-other'){state.accounts[0].credits='12.50';state.current=state.accounts[2].email;}
    if(which==='reauth'){const a=state.accounts.at(-1);a.ok=false;a.error_code='reauth_required';a.err='登录状态需要恢复';state.current=state.accounts[0].email;}
    // A re-login target whose password and 2FA are already saved.
    if(which==='reauth-saved'){const a=state.accounts[1];a.ok=false;a.error_code='reauth_required';a.err='登录状态需要恢复';state.current=state.accounts[0].email;}
    if(which==='complete'){
      const a=state.accounts[4];a.ok=true;a.err=null;
      usages[a.email]={...clone(usages[state.accounts[0].email]),identity_key:a.identity_key,summary:{lifetimeTokens:5483200,currentStreakDays:3,longestStreakDays:10,peakDailyTokens:210000},dailyUsageBuckets:usages[state.accounts[0].email].dailyUsageBuckets.map(b=>({...b,tokens:Math.round(b.tokens*.3)}))};
    }
    if(which==='first-location'||which==='first-location-single'){state.accounts=[];state.current=null;state.pending=null;state.location={current:'C:\\Users\\demo\\Downloads\\ChatGPTnx',recommended:'D:\\ChatGPTnx',can_relocate:which==='first-location'};usages={};}
    if(which==='first-waiting'){state.accounts=[];state.current=null;state.pending=null;state.chatgpt_running=true;usages={};}
    if(which==='first-saving'){state.accounts=[];state.current=null;state.pending='first-account@example.com';state.operation={kind:'adopt',phase:'正在保存账号快照'};usages={};}
    if(which==='first-failed'){state.accounts=[];state.current=null;state.pending='first-account@example.com';state.last_error={id:'first-save-error',message:'演示：保存失败。',code:(new URLSearchParams(window.NX_PREVIEW_QUERY??location.search).get('failure')||'write')};usages={};}
    if(which==='connection-error')state.demo_connection_error=true;
    if(which==='refreshing')state.operation={kind:'refresh',phase:'正在读取额度 2/5'};
    if(which==='switching'){state.operation={kind:'switch',target:state.accounts[1].email,phase:'正在恢复目标账号快照'};state.switching=state.accounts[1].email;}
    if(which==='credits-zero')state.accounts[0].credits='0.00';
    if(which==='credits-unlimited')state.accounts[0].credit_info={status:'unlimited',balance:null};
    if(which==='credits-invalid')state.accounts[0].credit_info={status:'invalid',balance:null};
    if(which==='credits-precise')state.accounts[0].credits='123456789012345.6789';
    if(which==='membership-manual')memberDate(state.accounts[0],'2027-01-18');
    if(which==='banked-zero')state.accounts[0].banked_resets={available_count:0,items:[]};
    if(['banked-three','banked-five','banked-six'].includes(which)){
      const count={'banked-three':3,'banked-five':5,'banked-six':6}[which],a=state.accounts[0];
      a.banked_resets={available_count:count,items:Array.from({length:count},(_,i)=>({...a.banked_resets.items[0],id:`fixture-reset-${i+1}`,expires_at:sec()+(i+1)*86400,status:'available'}))};
    }
    if(which==='banked-many'){const a=state.accounts[0];a.banked_resets={available_count:8,items:Array.from({length:8},(_,i)=>({...a.banked_resets.items[0],id:`fixture-reset-${i+1}`,expires_at:sec()+(i+1)*86400,status:i===1?'redeeming':'available'}))};}
    if(which==='single-account')state.accounts=state.accounts.slice(0,1);
    if(which==='three-accounts')state.accounts=state.accounts.slice(0,3);
    if(which==='four-accounts')state.accounts=state.accounts.slice(0,4);
    if(which==='plan-types'){const plans=['pro','plus','free','go','business','enterprise','edu','unknown'];state.accounts=plans.map((plan,i)=>({...clone(state.accounts[i%4]),email:`plan-${i}@example.com`,alias:`${plan} 账号`,plan}));state.current=state.accounts[0].email;}
    if(which==='excluded-some')state.settings.auto_relay_excluded=[state.accounts[1].email,state.accounts[3].email];
    if(which==='excluded-all')state.settings.auto_relay_excluded=state.accounts.map(a=>a.email);
    if(which==='automation-on'){state.settings.auto_relay=true;state.settings.task_continuation=true;}
    if(which==='automation-off'){state.settings.auto_relay=false;state.settings.task_continuation=false;}
    if(which==='terminal-avoided'){state.settings.auto_relay=true;state.terminal_relay={notice:'检测到外部工具正在自行选号，自动接力已避让'};}
    if(which==='notify-low')state.settings.notify_low=true;
    if(which==='hotkey-conflict')state.hotkeys[0].registered=false;
    if(which.startsWith('adding-')||which.startsWith('reauth-')&&['login','saving','cancelling'].includes(which.split('-')[1])){
      const kind=which.startsWith('adding-')?'add':'reauth';
      const step=which.split('-')[1];
      const message={opening:'正在打开登录窗口',saving:'正在验证…',cancelling:'正在取消…'}[step];
      if(message){
        isolated(kind,kind==='add'?null:'remote@example.com',step==='opening'?'starting':'checking',message);
        state.operation={kind:kind+'_'+({opening:'start',saving:'finish',cancelling:'cancel'}[step]),phase:message};
      }else if(step==='login')isolated(kind,'remote@example.com');
      else if(step==='existing')isolated(kind,'work-02@example.com');
      else if(step==='credentials'){
        const email='new@example.com';
        call('vault_save',{email,password:'Demo password',material:'JBSWY3DPEHPK3PXP',create_only:true});
        isolated(kind,email);
      }
      else if(step==='unchanged')isolated(kind,null,'retry','验证未完成，请重试');
    }
    if(which==='detail-timeout'){state.accounts[0].ok=false;state.accounts[0].error_code='timeout';}
    if(which==='detail-timeout-empty'){state.accounts[0].ok=false;state.accounts[0].error_code='timeout';state.accounts[0].windows=[];}
    if(which==='query-forbidden'){state.accounts[0].ok=false;state.accounts[0].error_code=403;state.accounts[0].paused=true;}
    if(which==='reset-forbidden')state.accounts[0].query_warning={scope:'reset_credits',paused:true,error_code:403};
    if(which==='query-cooling'){state.accounts[0].ok=false;state.accounts[0].error_code=429;state.accounts[0].retry_at=sec()+600;}
    if(which==='monitor-degraded')state.monitor_health={state:'degraded',failures:3,retry_at:sec()+60};
    if(which==='detail-missing'){state.accounts[0].ok=false;state.accounts[0].error_code='missing_snapshot';}
    if(which==='detail-schema'){state.accounts[0].ok=false;state.accounts[0].error_code=-32601;}
    if(which==='usage-zero')Object.values(usages).forEach(u=>{if(u.ok){Object.keys(u.summary).forEach(k=>u.summary[k]=0);u.dailyUsageBuckets.forEach(b=>b.tokens=0);}});
    if(which==='usage-refreshing')state.operation={kind:'usage',phase:'正在更新个人用量'};
    const specialResume={
      'resume-unknown':['结果未确认；已停止自动接续，请查看原任务','failed'],
      'resume-bridge-unavailable':['等待桌面连接恢复','failed'],
      'resume-bridge-ambiguous':['存在多个桌面桥接，未发送消息','failed'],
      'resume-native-missing':['未找到原生继续按钮','failed'],
      'resume-no-window':['桌面端未运行，未执行接续','failed'],
      'resume-ambiguous':['多个任务入口冲突，无法确定窗口','failed'],
      'resume-success':['已在原任务启动新回合','done'],
      'resume-skipped':['任务已在运行','skipped'],
      'resume-switching':['','waiting']
    };
    if(specialResume[which]){
      const [reason,status]=specialResume[which],phase=which==='resume-switching'?'switching':status==='failed'?'failed':'done';
      resumeDetails=[{id:'single-resume',target:state.accounts[1].email,phase,updated_at:sec(),items:[{thread_id:'67cc833f-6330-5bae-a638-9232b5ddfa21',title:'继续处理项目中的任务',state:status,note:reason,can_ack:which==='resume-unknown'}]}];
      state.resume={id:'single-resume',phase,done:status==='done'?1:0,failed:status==='failed'?1:0,attention:0,total:1};
    }
    if(which==='resume-delegated'){
      state.resume={id:'mixed',phase:'done',done:1,delegated:1,failed:0,blocked:0,waiting:0,total:1};
      resumeDetails=[{...state.resume,total:2,target:state.current,updated_at:sec(),items:[
        {thread_id:'67cc833f-6330-5bae-a638-9232b5ddfa21',title:'后台资料核对',state:'delegated',note:'已换号，等待 Orca 原生自动继续'},
        {thread_id:'67cc833f-6330-5bae-a638-9232b5ddfa22',title:'整理研究资料',state:'done',note:'已在原任务启动新回合'}
      ]}];
    }
    if(which==='resume-subagent-history'){
      const parents=['67cc833f-6330-5bae-a638-9232b5ddfa21','ea10a953-d3a4-53b9-b010-6361794c2a22'];
      const child=(suffix,label,state,reason,parent=parents[0])=>({thread_id:`10000000-0000-4000-8000-0000${suffix}`,title:'后台子任务：'+label,is_subagent:true,parent_thread_id:parent,parent_title:parent?'整理研究资料':null,state,note:reason});
      resumeDetails=[{id:'subagent-history',target:state.accounts[1].email,phase:'failed',updated_at:sec(),items:[
        child('00000001','资料核对','skipped','该回合已处理，未重复操作'),
        child('00000002','规则检查','skipped','该回合已处理，未重复操作'),
        child('00000003','来源复核','skipped','该回合已处理，未重复操作',null),
        child('00000004','历史检查','failed','结果未确认；已停止自动接续，请查看原任务'),
        {thread_id:parents[0],title:'整理研究资料',state:'done',note:'已在原任务启动新回合'},
        {thread_id:parents[1],title:'检查桌面应用',state:'done',note:'已在原任务启动新回合'}
      ]}];
      state.resume={id:'subagent-history',phase:'failed',done:2,failed:1,total:6};
    }
    if(which==='archives-many')archives=Array.from({length:12},(_,i)=>{const email=`archived-${i+1}@example.com`;return {key:`archived-demo-${i+1}`,email,archived_at:sec()-i*86400,account:{...clone(state.accounts[1]),email,alias:`归档账号 ${i+1}`,identity_key:`archived-${i+1}`}};});
    if(which==='account-no-credential')state.accounts[0].credential_ready=false;
    if(which==='many')for(let i=5;i<14;i++)state.accounts.push({...clone(state.accounts[1]),email:`extra-${i}@example.com`,alias:`账号 ${i+1}`,identity_key:`extra-${i}`});
  }
  function simulate(event) {
    if(event==='authenticator-example'){
      const batch=document.querySelector('#sheet [data-disclosure="authenticator-import"] > summary[aria-expanded="true"] + .disclosure-body [data-action="authenticator-choose"]:not(:disabled)');
      const button=batch||document.querySelector('#sheet [data-action="binding-file"]:not(:disabled)');
      if(!button||!NXDemoQR.example(batch?'batch:phone':'new:'+button.dataset.email))return;
      button.click();
    }else if(event==='login'){
      state.chatgpt_running=true;
      if(state.login)call(state.login.kind+'_finish');
      else if(state.reauth){state.reauth.demo_login_complete=true;call('reauth_finish',state.reauth.email);}
      else if(!state.accounts.length)state.pending='first-account@example.com';
    }else if(event==='complete-resume'){
      for(const session of resumeDetails){session.phase='done';for(const item of session.items){item.state='done';item.note='已接续';item.retry_action=null;item.can_ack=false;}}
      if(state.resume)Object.assign(state.resume,{phase:'done',done:state.resume.total,failed:0,waiting_reason:null});
    }else if(event==='start-resume'){
      resumeDetails=[{id:'dynamic-resume',target:state.accounts[1]?.email,phase:'resuming',updated_at:sec(),items:[{thread_id:'67cc833f-6330-5bae-a638-9232b5ddfa21',title:'继续检查当前任务',state:'waiting',reason:''}]}];
      state.resume={id:'dynamic-resume',phase:'resuming',done:0,failed:0,total:1};
    }else if(event==='clear-status'){state.resume=null;state.last_error=null;}
    else if(event==='expire-pair'){
      // Hold the stale ticket so the phone shows its own expired state, the way
      // a real host answers until the countdown actually reaches zero.
      if(remote.pair){remote.pair={...remote.pair,expiresAt:sec()-1};holdExpiredPair=true;}
    }
    else if(event==='drop-pair'){holdExpiredPair=false;remote.pair=null;}
    else if(event==='recover-service')state.demo_connection_error=false;
    else if(event==='disconnect-service')state.demo_connection_error=true;
    else if(event==='restore-quota'){
      state.accounts.forEach(a=>{a.ok=true;a.err=null;a.error_code=null;a.fetched_at=sec();a.windows.forEach(w=>{w.used=20;w.resets_at=sec()+3600;});});
    }else throw new Error('未知演示事件');
  }
  seed();
  const params=new URLSearchParams(window.NX_PREVIEW_QUERY??location.search),requested=params.get('scenario');
  if(params.get('private')==='manual')
    remote.private={id:'tailscale',port:8767,host:'',cidr:'100.64.0.0/10'};
  if(requested)scenario(requested);
  if(['light','dark'].includes(params.get('appearance')))state.settings.appearance=params.get('appearance');
  if(['glass','solid'].includes(params.get('material')))state.settings.window_material=params.get('material');
  window.NX_SETUP=state.location||null;
  return {call,scenario,simulate,importAccount:(account,entry=null)=>{
    if(!state.accounts.some(a=>a.email===account.email))state.accounts.push(clone(account));
    // A JSON credential never carries the login password or a 2FA seed.
    let row=state.vault.find(v=>String(v.email||'').toLowerCase()===String(account.email||'').toLowerCase());
    if(!row){row={email:account.email,has_password:false,has_secret:false,last_result:''};state.vault.push(row);}
    if(entry)Object.assign(row,entry);
  },setCredential:(email,ready=true)=>{const a=state.accounts.find(item=>item.email===email);if(a)a.credential_ready=!!ready;},
  appearance:value=>{if(['light','dark'].includes(value))state.settings.appearance=value;},state:()=>clone(state)};
})();
