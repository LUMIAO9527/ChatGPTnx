/* Shared history semantics survive the move from a separate page to settings. */
'use strict';
window.NXResumeDisplay=(()=>{
  const valid=id=>typeof id==='string'&&/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(id);
  const target=item=>valid(item.open_target)?item.open_target:null;
  return {target,reason:item=>item.note||''};
})();

/* Pure view: state in, HTML out. */
'use strict';
window.NXViews ??= {};
window.NXViews.resume = context => {
  const {data,ui,esc,icon,name,now} = context;
  function resumeContent() {
    const sessions=[...(ui.resumeDetails||[])].sort((a,b)=>b.updated_at-a.updated_at);
    if(!sessions.length)return '<div class="empty surface-card"><h3>暂无接续记录</h3></div>';
    const day=new Date();day.setHours(0,0,0,0);
    const activePhases=['switching','resuming','queued','waiting_account'];
    const groups=[['进行中',sessions.filter(s=>activePhases.includes(s.phase))],
      ['今天',sessions.filter(s=>!activePhases.includes(s.phase)&&s.updated_at*1000>=day.getTime())],
      ['近 7 天',sessions.filter(s=>!activePhases.includes(s.phase)&&s.updated_at*1000<day.getTime())]];
    const row=s=>{
      const {done,failed,blocked:skipped,delegated=0,waiting:pending}=s;
      const active=activePhases.includes(s.phase);
      const expanded=ui.resumeExpanded.has(s.id);
      const account=data.accounts.find(a=>a.email===(s.target||s.origin));
      const scheduled=Number.isFinite(s.scheduled_at)?new Date(s.scheduled_at*1000):null;
      const time=s.phase==='waiting_account'
        ? scheduled && s.scheduled_at>now()
          ? `预计 ${scheduled.toLocaleString('zh-CN',{month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit'})}`
          : scheduled?'正在核验额度':'等待额度刷新'
        : new Date(s.updated_at*1000).toLocaleString('zh-CN',s.updated_at*1000<day.getTime()?{month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit'}:{hour:'2-digit',minute:'2-digit'});
      const progressMarkup=(progress,failed=false)=>progress==='0/1'&&failed?'<span class="resume-zero">0</span>/1':esc(progress);
      const rows=expanded?window.NXComponents.pagedList(context,'resume:'+s.id,s.items,i=>window.NXSettingsContent.resumeRecord(context,s,i,true),{label:'接续任务'}):'';
      const progress=delegated===s.items.length?'原生接续':`${done}/${s.items.length-delegated}`;
      const counts=`成功 ${done}${delegated?' · 原生接续 '+delegated:''} · 未发送 ${skipped} · 需查看 ${failed}${pending?' · 待处理 '+pending:''}`;
      const hint=`${account?name(account):'账号接力'} · ${time} · 已接续 ${progress} · ${counts}`;
      const explanation=s.items.some(i=>i.is_subagent===true)?'<p class="resume-subagent-note">后台子任务，当前版本不单独接续；可点击的记录打开所属主任务。原处理结果保留如下。</p>':'';
      return `<section class="resume-session control-container" data-disclosure="resume:${esc(s.id)}"><button class="resume-summary control-header" data-action="resume-toggle" data-value="${esc(s.id)}" aria-expanded="${expanded}" title="${esc(counts)}" aria-label="${esc(hint)}"><span title="${esc(account?name(account):'账号接力')} · ${esc(time)}">${esc(account?name(account):'账号接力')} · ${esc(time)}</span><strong class="resume-progress mono">${progressMarkup(progress,failed>0)}</strong>${icon('chevron')}</button>${expanded?`<div class="resume-tasks">${explanation}${rows}</div>`:''}</section>`;
    };
    return groups.filter(([,items])=>items.length).map(([label,items])=>`<section class="resume-group"><div class="resume-group-head"><strong>${label}</strong><span>${items.length} 次</span></div>${items.map(row).join('')}</section>`).join('');
  }
  return resumeContent();
};
