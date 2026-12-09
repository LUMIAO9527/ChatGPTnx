"""Real browser checks with synthetic data; no desktop account operations."""
import argparse
from pathlib import Path
from ui_final_checks import CASES, add, main

CASES.clear()
add('resume/active-first-and-exclusive-history-disclosure', 'open=resume&scenario=resume-progress', """
const call=NXDemo.call, base=await call('get_resume_details');
const fixture=(id,phase,updated_at)=>({...base[0],id,phase,updated_at,
  items:[{...base[0].items[0],title:id}]});
const mixed=[fixture('old','failed',base[0].updated_at-172800),
  fixture('today','done',base[0].updated_at+1),fixture('active','resuming',base[0].updated_at)];
NXDemo.call=(m,...args)=>m==='get_resume_details'?structuredClone(mixed):call(m,...args);
const titles=()=>$$('[data-disclosure=resume-history] .resume-inline-title').map(n=>n.textContent).join(',');
const summary=key=>$('[data-disclosure="'+key+'"] > summary');
for(const key of ['notifications','resume-history','archives','resume-history']){
  summary(key).click();
  await NXPreview.refresh();
  if($$('.settings-disclosure[open]').map(n=>n.dataset.disclosure).join()!==key)return false;
  if(key==='resume-history'&&titles()!=='active,today,old')return false;
}
summary('resume-history').click();
return !summary('resume-history').parentElement.open;
""")
add('error/no-separate-page', 'open=error', "return NXPreview.info().page==='home'&&!document.body.textContent.includes('操作需要查看');")
add('error/inline-message', '', """
const call=NXDemo.call;
NXDemo.call=async(m,...args)=>{const result=await call(m,...args);
  if(m==='get_data')result.last_error={id:'synthetic-error',message:'无法确定接续目标窗口'};
  return result;};
await NXPreview.refresh();
return NXPreview.info().page==='home'&&document.body.textContent.includes('无法确定接续目标窗口')&&!$('[data-action=error]');
""")

if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('--browser',required=True,type=Path)
    parser.add_argument('--output',required=True,type=Path)
    args=parser.parse_args()
    raise SystemExit(main(args.browser,args.output))
