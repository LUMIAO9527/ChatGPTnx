/* Shared single-line editors. Persistence lives in app.js, never in a view. */
'use strict';
window.NXEditors = (() => {
  const {esc,icon,actionButton}=window.NXComponents;
  function row({id,label,value='',action,email='',type='text',max=400,visibleLabel=false,errorId='form-error',placeholder=null}) {
    return `<div class="inline-field" data-inline-field="${esc(id)}"><label class="${visibleLabel?'inline-field-label':'sr-only'}" for="${esc(id)}">${esc(label)}</label><input class="field field--inline" id="${esc(id)}" type="${type}" value="${esc(value)}" placeholder="${esc(placeholder??label)}" aria-label="${esc(label)}" aria-describedby="${esc(errorId)}" ${type==='text'?`maxlength="${max}" autocomplete="off"`:'min="0001-01-01" max="9999-12-31"'}>${actionButton({content:icon('check'),action,size:'small',iconOnly:true,className:'tool save-check',label:'保存'+label,title:'保存'+label,attrs:`data-email="${esc(email)}"`})}</div>`;
  }
  function account(c,a) {
    const key='meta:'+a.email,draft=c.ui.metaDrafts.get(a.email)||{};
    const body=row({id:'alias',label:'昵称',value:draft.alias??a.alias??'',action:'save-alias',email:a.email,max:window.NX_CONFIG.limits.alias*2})
      +row({id:'manual-date',label:'会员期限',type:'date',value:draft.subscription_date??a.membership_expiry??'',action:'save-expiry',email:a.email})
      +'<span id="form-error" class="field-feedback" role="alert"></span>';
    return `<div class="account-editor">${window.NXSettingsContent.disclosure(c,key,'昵称与会员期限',body,a.alias||'未设置',{className:'detail-disclosure detail-item',summaryClass:'detail-line surface-flat'})}</div>`;
  }
  return {row,account};
})();
