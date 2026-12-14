// Attempt records contain only counters. The short author feedback stays private.
export const LIMIT=3;
export function retry(error){
 if(!error?.attempt?.cleanup||error.attempt.called!==true)return null;
 const checks=(error.checks??[]).filter(row=>row.code!==0).map(({name,code})=>({name,code}));
 const repairable=error.failure==='checks'&&checks.length===1&&Number.isInteger(checks[0].code)
  &&checks[0].code>0&&checks[0].code<126;
 if(!repairable&&error.failure!=='edit')return null;
 return {phase:error.failure,checks,...(error.attempt.previous?{previous:error.attempt.previous}:{})};
}
export function track(kind,action,record){
 const started=performance.now();
 const local=['check','baseline','apply'].includes(kind);
 let result,error;
 try{
  result=action();
  return result;
 }catch(caught){
  error=caught;
  throw caught;
 }finally{
  const run=result??error?.attempt;
  record({kind,ok:!error,called:local?false:run?.called??null,
   failure:error?.failure??null,usage:run?.usage??null,timing:run?.timing??null,
   ms:Math.round(performance.now()-started)});
 }
}
