/* Synthetic backup and uninstall adapter for the offline explorer. */
'use strict';
window.NXDataDemo=(()=>{
  let state=null,context=null,flow='';
  const copy=value=>JSON.parse(JSON.stringify(value));
  const archivedAccounts=[{email:'archived@example.com',alias:'归档账号',archived:true}];
  const credentials=[
    {email:'travel@example.com',source:'travel.json'},
    {email:'study@example.com',source:'study.json'}
  ];
  const credentialIssues=[{source:'invalid.json',problem:'这个文件缺少登录凭据'}];
  const imported=credentials.map(item=>item.email);
  const fillSample=['work-02@example.com----DemoPass2026----JBSWY3DPEHPK3PXP',
    'backup@example.com----BackupPass2026----JBSWY3DPEHPK3PXP',
    'studio@example.com----StudioPass2026----JBSWY3DPEHPK3PXP',
    'travel@example.com----TravelPass2026'].join('\n');
  const sampleLine=email=>`${email}----DemoPass2026----JBSWY3DPEHPK3PXP`;
  function accountFile(payload,suffix){
    const email=String(payload?.email||'account');
    return `ChatGPTnx-${email.replace(/[^A-Za-z0-9._-]+/g,'-')}-${new Date().toLocaleDateString('sv-SE')}.${suffix}`;
  }
  function accountState(email){
    const account=(context?.data.accounts||[]).find(item=>item.email===email);
    const entry=(context?.data.vault||[]).find(item=>String(item.email||'').toLowerCase()===String(email||'').toLowerCase());
    return {account,entry};
  }
  const filename=()=>`ChatGPTnx-${new Date().toLocaleDateString('sv-SE')}.nxbackup`;
  function fixture(c){
    if(state.loadedAccounts)return state.loadedAccounts;
    const existing=c.data.accounts.slice(0,2).map(a=>({...copy(a),duplicate:true}));
    const names=[['travel@example.com','出行'],['study@example.com','研究'],['team@example.com','协作']];
    const template=c.data.accounts[0]||{plan:'plus',windows:[],fetched_at:Math.floor(Date.now()/1000)-3600};
    return state.loadedAccounts=[...existing,...names.map(([email,alias],i)=>({...copy(template),email,alias,identity_key:'email:'+email,
      duplicate:false,needsLogin:i===2,archived:false}))];
  }
  function init(params,c,model){
    state=model;context=c;state.archivedAccounts=archivedAccounts;
    flow=params.get('flow')||'';
    if(flow.startsWith('export-'))state.exportStage=flow.slice(7);
    if(flow==='export-ready'){state.exportStage='edit';state.password=state.confirm='nx-demo-2026';}
    if(flow==='export-mismatch'){state.exportStage='edit';state.password='nx-demo-2026';state.confirm='different';state.error='两次输入的密码不一致。';}
    if(flow==='export-long'){state.openAccounts=true;c.ui.disclosures.add('transfer-accounts');}
    if(flow==='export-done')state.exportCount=state.selected.size;
    if(flow.startsWith('import-')){
      state.file=filename();state.importStage=flow.slice(7);
      if(flow==='import-long'){
        const sample=fixture(c),template=sample.at(-1);
        state.loadedAccounts=sample.concat(Array.from({length:9},(_,i)=>({...copy(template),email:`import-${i+1}@example.com`,alias:`备份账号 ${i+6}`,identity_key:`import-${i+1}`,duplicate:false})));
        state.importStage='review';
      }
      state.importSelected=new Set(fixture(c).map(a=>a.email));
      if(flow==='import-wrong'){state.importStage='unlock';state.error='密码不正确，请重新输入。';}
      if(flow==='import-invalid'){state.importStage='choose';state.error='这个文件不是 NX 备份，请重新选择。';}
      if(flow==='import-damaged'){state.importStage='choose';state.error='备份文件不完整，请重新导出后再试。';}
    }
    if(flow==='uninstall-delete')state.keep=false;
    if(flow==='uninstall-busy')state.blocked=true;
    if(flow==='uninstall-working')state.uninstallStage='working';
    if(flow==='uninstall-done')state.uninstallStage='done';
    if(flow==='credential-done'||flow==='credential-done-complete'){
      const entry=flow==='credential-done-complete'?{has_password:true,has_secret:true,code:'482913',remain:23,last_result:'ok'}:null;
      for(const address of imported){
        window.NXDemo.importAccount({email:address,identity_key:'email:'+address,plan:'unknown',
          ok:false,error_code:'reauth_required',windows:[]},entry);
        // The panel data of this render was read before the import; keep it in step.
        if(!c.data.vault.some(item=>String(item.email||'').toLowerCase()===address.toLowerCase()))
          c.data.vault.push({email:address,has_password:false,has_secret:false,last_result:'',...entry});
      }
      state.credential={accounts:null,issues:[],working:'',error:'',added:imported.length,emails:imported};
    }
    if(flow.startsWith('fill-')||flow==='fill')
      state.fill={stage:'input',text:fillSample,rows:[],errors:[],totals:null,replace:false,working:'',error:'',result:null};
    if(flow.startsWith('account-fill-')){
      state.account={stage:'input',text:'',working:'',error:'',notice:'',password:false,secret:false};
      if(flow==='account-fill-sample')state.account.text=sampleLine('work-02@example.com');
      if(flow==='account-fill-error'){state.account.text='other@example.com----DemoPass2026';state.account.error='邮箱与当前账号不一致';}
      if(flow==='account-fill-done')state.account={stage:'done',text:'',working:'',error:'',notice:'',password:true,secret:true};
    }
    if(flow==='account-notice')state.account={stage:'input',text:'',working:'',error:'',notice:'已复制账密与 2FA',password:false,secret:false};
  }
  const handles=method=>['backup_info','backup_choose','backup_unlock','backup_clear','backup_export','backup_import','uninstall_app',
    'credential_import_choose','credential_import_save','credential_import_clear','read_account_clipboard',
    'account_export_credential','account_copy_login','account_save_login','account_import_login','account_import_credential'].includes(method);
  async function call(method,...args){
    const c=context;
    if(method==='backup_clear')return {ok:true};
    if(method==='backup_info')return {ok:true,archived_count:archivedAccounts.length,archived_accounts:archivedAccounts};
    if(method==='backup_choose')return {ok:true,filename:filename()};
    if(method==='backup_unlock')return args[0]==='nx-demo-2026'?{ok:true,accounts:fixture(c),usage:true,preferences:true}:{ok:false,error:'密码不正确，请重新输入。'};
    if(method==='credential_import_clear')return {ok:true};
    if(method==='credential_import_choose'){
      if(flow==='credential-reading')return new Promise(()=>{});
      if(flow==='credential-error')return {ok:false,error:'无法读取所选的 JSON 文件，请重新选择。'};
      return {ok:true,accounts:flow==='credential-empty'?[]:copy(credentials),issues:copy(credentialIssues)};
    }
    if(method==='credential_import_save'){
      if(flow==='credential-saving')return new Promise(()=>{});
      for(const {email} of credentials)window.NXDemo.importAccount({email,identity_key:'email:'+email,
        plan:'unknown',ok:false,error_code:'reauth_required',windows:[]});
      return {ok:true,added:credentials.length,emails:imported,issues:[]};
    }
    await new Promise(resolve=>setTimeout(resolve,1000));
    if(method==='read_account_clipboard')return sampleLine((c.ui.email||(c.data.accounts[0]||{}).email)||'work-02@example.com');
    if(method==='account_export_credential'){
      const {account}=accountState(args[0]?.email);
      if(!account)return {ok:false,error:'这个账号已不在列表中'};
      if(!account.credential_ready)return {ok:false,error:'这个账号缺少可导出的登录凭据'};
      return {ok:true,filename:accountFile(args[0],'json')};
    }
    if(method==='account_copy_login')return {ok:true};
    if(method==='account_save_login')return {ok:true,filename:accountFile(args[0],'txt')};
    if(method==='account_import_credential'){
      const payload=args[0]||{};
      if(flow==='account-import-mismatch')return {ok:false,error:'所选凭据与当前账号不一致'};
      window.NXDemo.setCredential(payload.email,true);
      return {ok:true,email:payload.email};
    }
    if(method==='account_import_login'){
      const payload=args[0]||{},line=String(payload.text||'').split(/\r?\n/).find(item=>item.trim())||'';
      const values=line.split(/-{4,}|\||\t+/).map(item=>item.trim());
      const named=!!values[0]&&values[0].includes('@');
      if(named&&values[0].toLowerCase()!==String(payload.email).toLowerCase())return {ok:false,error:'邮箱与当前账号不一致'};
      const password=named?values[1]||'':values[0]||'',secret=named?values[2]||'':values[1]||'';
      if(!password&&!secret)return {ok:false,error:'请填写密码或 2FA'};
      const entry={};
      if(password)entry.has_password=true;
      if(secret){entry.has_secret=true;entry.code='482913';entry.remain=23;entry.demo_code_offset=0;}
      window.NXDemo.importAccount({email:payload.email},entry);
      return {ok:true,password:!!password,secret:!!secret};
    }
    if(method==='backup_export')return {ok:true,filename:filename(),count:args[0].accounts.length+args[0].archived.length};
    if(method==='uninstall_app')return {ok:true};
    if(method==='backup_import'){
      const options=args[0],rows=fixture(c).filter(a=>options.accounts.includes(a.email));
      for(const a of rows){
        if(a.duplicate)continue;
        const entry=copy(a);delete entry.duplicate;delete entry.needsLogin;
        if(a.needsLogin){entry.ok=false;entry.error_code='reauth_required';entry.windows=[];entry.err='请重新登录';}
        window.NXDemo.importAccount(entry);
      }
      return {ok:true,added:rows.filter(a=>!a.duplicate).length,merged:options.merge==='merge'?rows.filter(a=>a.duplicate).length:0,needs_login:rows.filter(a=>a.needsLogin).length};
    }
  }
  return {init,handles,call};
})();
