// Pure policy helpers for project work: arguments, baseline evidence and the need for review.
const usage='usage project work PROFILE GOAL [--trust-here] (--prove NAME | --regression) [--review] [--stop-after plan|write|review] [--resume UUID [--commit]] (use auto in place of PROFILE for one tracked profile)';
const UUID=/^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
const NAME=/^[a-z0-9][a-z0-9-]{0,63}$/;
const STAGES=['plan','write','review'];
const SENSITIVE=/gateway|release|install|update|credential|auth(?!or(?!i[sz]))|secret|security|profile|config|workflow/;
const LOCKFILE=/^(package-lock\.json|npm-shrinkwrap\.json|pnpm-lock\.yaml|bun\.lockb|go\.sum)$|\.lock$/;
const MIGRATION=/^(migrations?|migrate)(\.|$)/;
// Messages are fixed text plus validated check names and integer codes, never logs.
class WorkRefusal extends Error{}
export const isWorkRefusal=error=>error instanceof WorkRefusal;
const need=(ok,message)=>{if(!ok)throw new WorkRefusal(message);};
const isName=value=>typeof value==='string'&&NAME.test(value);

export function parseWork(args){
 need(Array.isArray(args)&&args.every(value=>typeof value==='string'),usage);
 const [profilePath,goalPath,...rest]=args;
 need([profilePath,goalPath].every(value=>value&&!value.startsWith('-')),usage);
 const seen=new Set();
 let prove=null,regression=false,review=false,resume=null,stop=null,commit=false;
 while(rest.length){
  const flag=rest.shift();
  need(!seen.has(flag),usage);
  seen.add(flag);
  if(flag==='--prove'){
   prove=rest.shift()??'';
   need(isName(prove),usage);
  }else if(flag==='--regression')regression=true;
  else if(flag==='--review')review=true;
  else if(flag==='--resume'){
   resume=rest.shift()??'';
   need(UUID.test(resume),usage);
  }else if(flag==='--stop-after'){
   stop=rest.shift()??'';
   need(STAGES.includes(stop),usage);
  }else if(flag==='--commit')commit=true;
  else need(false,usage);
 }
 need(!(prove!==null&&regression),usage);
 need(!commit||(resume!==null&&stop===null),usage);
 const staged=[profilePath,goalPath,...(resume?['--resume',resume]:[]),...(stop?['--stop-after',stop]:[]),...(commit?['--commit']:[])];
 return Object.freeze({args:Object.freeze(staged),work:Object.freeze({prove,regression,review})});
}

// Keeps only names and codes, so logs never leave the check report.
function normalize(list){
 need(Array.isArray(list),'invalid check report');
 return Object.freeze(list.map(item=>{
  const name=item?.name,code=item?.code;
  need(isName(name)&&(code===null||Number.isInteger(code)),'invalid check report');
  return Object.freeze({name,code});
 }));
}
const record=(kind,check,checks)=>Object.freeze({kind,check,checks});

export function baselineFor(project,profileName,profile,work){
 need(typeof project==='function','invalid project function');
 need(typeof profileName==='string'&&profileName.length>0,'invalid profile name');
 need(Array.isArray(profile?.checks)&&profile.checks.length>0&&profile.checks.every(check=>isName(check?.name)),'invalid profile checks');
 need((work?.prove===null||isName(work?.prove))&&typeof work.regression==='boolean'&&
  !(work.prove!==null&&work.regression),'invalid work options');
 const {prove,regression}=work;
 need(prove===null||profile.checks.some(check=>check.name===prove),'unknown check '+prove);

 let result,error,failed=false;
 try{result=project(['check',profileName],{silent:true});}
 catch(thrown){
  failed=true;
  error=thrown;
 }
 if(!failed){
  need(regression,'baseline checks pass; nothing to prove, use --regression for a regression goal');
  return record('regression',null,normalize(result?.checks));
 }
 need(!regression,'baseline checks fail; regression mode requires a passing baseline');
 need(error?.failure==='checks'&&Array.isArray(error.checks),'baseline failed outside checks');
 const checks=normalize(error.checks);
 const first=checks.find(check=>check.code!==0);
 need(first,'baseline failure has no failed check');
 const {name,code}=first;
 need(prove===null||name===prove,'first failed check is '+name+', not '+prove);
 // Refuses only clear non-runs: null (timeout, signal, spawn error), 126/127 (not run), 128..255 (shell signal or fatal exit); any 1..125, even from a broken runner, is evidence.
 need(Number.isInteger(code)&&code>0&&code<126,'check '+name+' failed abnormally ('+code+')');
 return record('red',name,checks);
}

function sensitive(value){
 const parts=value.replace(/\\/g,'/').toLowerCase().split('/');
 return parts.some(part=>part==='.github'||SENSITIVE.test(part)||MIGRATION.test(part))||LOCKFILE.test(parts.at(-1));
}

// Only declared paths, created files and risk are read; commands supplied by a model are ignored.
export function needsReview(work,plan){
 if(work?.review===true||work?.regression===true)return true;
 const risk=plan?.risk;
 if(Array.isArray(risk)?risk.length>0:Boolean(risk))return true;
 return [plan?.paths,plan?.files,plan?.create].some(list=>list!==undefined&&
  (!Array.isArray(list)||list.some(item=>typeof item!=='string'||sensitive(item))));
}
