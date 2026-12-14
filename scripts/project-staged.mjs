// Staged project cycle: plan, write, independent review and an explicit commit.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {createHash,randomUUID} from 'node:crypto';
import {spawnSync} from 'node:child_process';
import {readProfile} from './project-profile.mjs';
import {writer} from './project-role.mjs';
import {expert} from './project-expert.mjs';
import {openState} from './project-state.mjs';
import {usage as modelUsage} from './project-usage.mjs';

const usage='usage project staged PROFILE GOAL [--resume UUID] [--stop-after plan|write|review] [--commit]';
const UUID=/^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
const CHECK_NAME=/^[a-z0-9][a-z0-9-]{0,63}$/;
const ROLE=['Z3_PROVIDER','Z3_MODEL','Z3_EFFORT'];
const OVERRIDES=[...ROLE,'ZODCHI_WORKFLOW','ZODCHI_PRESET'];
// Work mode prints only these fixed texts, never an error message or a model answer.
const WORK_REASON={
 auth:'auth, check the provider login',
 limits:'limits, provider rate or usage limit reached',
 timeout:'timeout, gateway request timed out',
 configuration:'configuration, check the provider client and the role settings',
 provider:'provider, gateway request failed',
 unavailable:'unavailable, gateway could not be started',
 running:'running, gateway job is still running',
 'oversized-prompt':'oversized-prompt, prompt exceeds 1 MiB, narrow the profile files',
 schema:'schema, gateway answer violates the schema',
 sources:'sources, allowed source is not a file inside the repository',
 'missing-gateway':'missing-gateway, Z3_GATEWAY is missing or not an absolute file',
 'missing-roles':'missing-roles, ZODCHI_ROLES is missing',
 'invalid-role':'invalid-role, check the provider, model and effort of the role'
};
function workReason(error){
 const category=error?.category??error?.cause?.category;
 return typeof category==='string'&&Object.hasOwn(WORK_REASON,category)?WORK_REASON[category]:'unknown';
}
// Only messages raised here are repeated after state is open, other errors may carry secrets.
class Refusal extends Error{}
const need=(ok,message)=>{if(!ok)throw new Refusal(message);};
const sha=data=>createHash('sha256').update(data).digest('hex');
const same=(a,b)=>path.relative(a,b)==='';
const inside=(root,target)=>{
 const relative=path.relative(root,target);
 return relative!=='..'&&!relative.startsWith('..'+path.sep)&&!path.isAbsolute(relative);
};

function git(root,...args){
 const child=spawnSync('git',['-C',root,...args],{encoding:'utf8',windowsHide:true,maxBuffer:16<<20});
 need(child.status===0,'git '+args[0]+' failed');
 return child.stdout;
}
function parse(args){
 const [profilePath,goalPath,...rest]=args;
 need([profilePath,goalPath].every(value=>value&&!value.startsWith('-')),usage);
 const options={profilePath,goalPath,resume:null,stop:null,commit:false};
 while(rest.length){
  const flag=rest.shift();
  if(flag==='--commit'&&!options.commit)options.commit=true;
  else if(flag==='--resume'&&!options.resume){
   options.resume=rest.shift();
   need(UUID.test(options.resume??''),usage);
  }else if(flag==='--stop-after'&&!options.stop){
   options.stop=rest.shift();
   need(['plan','write','review'].includes(options.stop),usage);
  }else need(false,usage);
 }
 need(!(options.commit&&options.stop),usage);
 return options;
}
function tracked(root,value){
 need(!path.isAbsolute(value)&&!value.split(/[\\/]/).includes('..'),'input path must be repo-relative');
 const file=path.join(root,value);
 need(fs.lstatSync(file,{throwIfNoEntry:false})?.isFile()&&same(fs.realpathSync.native(file),file),'input must be a regular file without links');
 const name=path.relative(root,file).split(path.sep).join('/');
 need(git(root,'ls-files','-z','--',':(literal)'+name)===name+'\0','input must be tracked');
 return name;
}
function readText(file){
 need(fs.statSync(file).size<=1<<20,'input must be up to 1 MiB');
 return new TextDecoder('utf-8',{fatal:true}).decode(fs.readFileSync(file)).replace(/\r\n/g,'\n');
}
// Exposes the write role to project() only when the caller chose no model itself.
function withRole(role,action){
 if(OVERRIDES.some(name=>process.env[name]!==undefined))return action();
 Object.assign(process.env,{Z3_PROVIDER:role.provider,Z3_MODEL:role.model,Z3_EFFORT:role.effort});
 try{return action();}
 finally{for(const name of ROLE)delete process.env[name];}
}

// Legacy calls stay synchronous; work mode loads its modules on demand and returns a promise.
export function staged(args,project,work=null){
 return work?stagedWork(args,project,work):run(args,project,null,null);
}
async function stagedWork(args,project,work){
 need(typeof work==='object'&&(work.prove===null||(typeof work.prove==='string'&&CHECK_NAME.test(work.prove)))&&
  typeof work.regression==='boolean'&&typeof work.review==='boolean'&&!(work.prove!==null&&work.regression),'invalid work options');
 // Without a named proof or a regression goal, calls would be spent on whatever happens to fail.
 need(work.prove!==null||work.regression,'work mode requires --prove NAME for a failing check or --regression for a regression goal');
 let tools;
 try{
  const [{baselineFor,needsReview,isWorkRefusal},{restrictScope}]=await Promise.all([import('./project-work.mjs'),import('./project-cycle.mjs')]);
  tools={baselineFor,needsReview,isWorkRefusal,restrictScope};
 }catch{
  throw new Error('staged work mode is unavailable');
 }
 return run(args,project,{prove:work.prove,regression:work.regression,review:work.review},tools);
}

function run(args,project,work,tools){
 const {profilePath,goalPath,resume,stop,commit}=parse(args);
 need(!work||!commit||resume!==null,'work mode commit requires --resume');
 // A work-mode commit only transfers a saved result and never calls a model.
 const transfer=Boolean(work&&commit);
 for(const name of ['GIT_DIR','GIT_WORK_TREE','GIT_INDEX_FILE','GIT_COMMON_DIR','GIT_OBJECT_DIRECTORY','GIT_NAMESPACE'])need(!process.env[name],'unset '+name);
 const root=fs.realpathSync.native('.');
 const trusted=process.env.Z3_TRUSTED_ROOT;
 need(trusted&&path.isAbsolute(trusted)&&same(fs.realpathSync.native(trusted),root),'set Z3_TRUSTED_ROOT to the absolute cwd');
 need(same(fs.realpathSync.native(git(root,'rev-parse','--show-toplevel').trim()),root),'cwd must be the repository root');
 const base=git(root,'rev-parse','--verify','HEAD').trim();
 const unchanged=()=>need(git(root,'rev-parse','--verify','HEAD').trim()===base&&
  git(root,'status','--porcelain=v1','-z','--untracked-files=all','--ignore-submodules=none')==='','repository changed or is not clean');
 unchanged();

 const profileName=tracked(root,profilePath);
 need(fs.lstatSync(goalPath).isFile(),'goal must be a regular file');
 const goal=readText(goalPath);
 need(goal.trim(),'goal is empty');
 const profile=readProfile(root,profileName);
 const profileHash=sha(readText(path.join(root,profileName)));
 const roles=Object.fromEntries(['plan','write','review'].map(stage=>[stage,writer(process.env,stage)]));
 const identity={base,profilePath:profileName,profileHash,goalHash:sha(goal),roles,...(work?{work}:{})};

 const key=resume??randomUUID();
 const store=path.join(process.env.ZODCHI_HOME||path.join(os.homedir(),'.zodchi'),'project-staged',sha(root).slice(0,16));
 need(!inside(root,store),'state directory must be outside the repository');
 let phase='state',state,data,summary;
 const summarize=()=>({key,phase,roles,plan:data.plan,write:data.write?.receipt??null,review:data.review??null,commit:data.commit??null,
  planJob:data.planJob??null,reviewJob:data.reviewJob??null,applyChecks:data.applyChecks??null,
  ...(work?{work,baseline:data.baseline??null,skippedReview:data.skippedReview===true}:{})});
 try{
  fs.mkdirSync(store,{recursive:true,mode:0o700});
  state=openState(store,key,identity,resume!==null);
  data={...state.data};
  const persist=next=>{
   data={...data,...next};
   state.save(data);
  };
  persist({});
  fs.writeSync(2,'staged key '+key+'\n');
  const ask=(stage,extra,kind=stage)=>{
   const field=stage+'Job',job=randomUUID();
   persist({[field]:{key:job,usage:null}});
   try{return expert(kind,root,profile,goal,job,fs.mkdtempSync(path.join(state.dir,stage+'-')),roles[stage],extra);}
   catch(error){
    if(work)throw new Refusal(stage+' request failed: '+workReason(error)+'; gateway key '+job);
    // Only short gateway messages are repeated, anything else may carry secrets.
    // A failure with a reason is one line of up to 400 characters without control characters.
    const reason=/^gateway [\w (),-]{1,160}$/.test(error.message)||
     /^(?=.{1,400}$)gateway failed \([\w-]+\): [^\p{Cc}\u2028\u2029]+, monitor key [\w-]+$/u.test(error.message)?error.message:'expert call failed';
    throw new Refusal(reason+'; gateway key '+job);
   }finally{
    persist({[field]:{key:job,usage:modelUsage(root,job,process.env.Z3_GATEWAY)}});
   }
  };
  const patchFile=()=>path.join(state.dir,path.basename(data.write.file));
  // Verifies the saved patch against the state and the base before every use.
  const load=()=>{
   const bytes=fs.readFileSync(patchFile());
   need(sha(bytes)===data.write.patchHash,'saved patch changed');
   const envelope=JSON.parse(bytes.toString('utf8'));
   need(envelope.version===1&&envelope.base===base&&envelope.profileHash===profileHash&&envelope.patch&&
    sha(JSON.stringify(envelope.patch))===envelope.hash,'saved patch does not match its base, profile or hash');
   return envelope;
  };

  flow:{
   phase='plan';
   unchanged();
   // A rejected work attempt is discarded and planned again with the findings as feedback.
   if(work&&!commit&&data.review?.approved===false){
    persist({workFailure:{phase:'review',findings:data.review.findings},plan:null,write:null,review:null,skippedReview:null});
   }
   if(work&&!data.baseline){
    need(!transfer,'work commit requires a saved write');
    let baseline;
    try{baseline=tools.baselineFor(project,profileName,profile,work);}
    catch(error){
     // Work refusals hold only fixed text, check names and codes; other errors stay hidden.
     if(tools.isWorkRefusal(error))throw new Refusal(error.message);
     throw error;
    }
    unchanged();
    persist({baseline});
   }
   if(!data.plan){
    need(!transfer,'work commit requires a saved write');
    const result=work?ask('plan',{baseline:data.baseline,feedback:data.workFailure??null},'scope'):ask('plan',{});
    need(Array.isArray(result?.steps)&&result.steps.length>0&&result.steps.every(step=>typeof step==='string'),'invalid plan');
    if(work){
     const subset=(list,allowed)=>Array.isArray(list)&&list.every(item=>allowed.includes(item))&&new Set(list).size===list.length;
     need(subset(result.files,profile.files)&&result.files.length>0&&subset(result.create,profile.create??[])&&
      typeof result.risk==='boolean','invalid plan');
    }
    unchanged();
    persist(work?{plan:{steps:result.steps,files:result.files,create:result.create,risk:result.risk},workFailure:null}:
     {plan:{steps:result.steps}});
   }
   if(stop==='plan')break flow;

   phase='write';
   if(!data.write){
    need(!transfer,'work commit requires a saved write');
    const scope=work?{files:data.plan.files,create:data.plan.create}:null;
    if(work){
     try{tools.restrictScope(profile,scope);}
     catch(error){
      if(tools.isWorkRefusal(error))throw new Refusal(error.message);
      throw new Refusal('frozen plan scope is invalid for the profile');
     }
    }
    persist({writeFailure:null});
    const goalFile=path.join(state.dir,'goal-'+randomUUID()+'.txt');
    const steps=data.plan.steps.map((step,index)=>(index+1)+'. '+step).join('\n');
    fs.writeFileSync(goalFile,goal+'\n\nImplementation plan:\n'+steps+'\n',{flag:'wx',mode:0o600});
    const file='patch-'+randomUUID()+'.json';
    let receipt;
    try{receipt=withRole(roles.write,()=>project(['run',profileName,goalFile,'--save-patch',path.join(state.dir,file)],work?{silent:true,scope}:{silent:true}));}
    catch(error){
     // Work state keeps only check names and codes, never their output.
     const brief=list=>work?list.map(({name,code})=>({name,code})):list;
     if(error.failure==='checks')persist({writeFailure:{checks:brief(error.checks.filter(check=>check.code!==0))}});
     // The next explicit --resume plans again; there is no automatic retry.
     if(work&&(error.failure==='edit'||error.failure==='checks'))persist({workFailure:{phase:error.failure,checks:brief(error.checks??[])},plan:null});
     if(work){
      const refused=[error,error?.cause].find(item=>item&&typeof item.category==='string'&&Object.hasOwn(WORK_REASON,item.category));
      if(refused){
       const id=refused.gatewayKey;
       throw new Refusal('author request failed: '+workReason(refused)+(typeof id==='string'&&/^[\w-]{1,80}$/.test(id)?'; gateway key '+id:''));
      }
     }
     throw error;
    }
    need(receipt?.patchHash,'writer returned no patch');
    unchanged();
    persist({write:{file,patchHash:receipt.patchHash,receipt}});
   }
   load();
   if(stop==='write')break flow;

   phase='review';
   if(!data.review&&!data.skippedReview){
    need(!transfer,'work commit requires a saved review decision');
    if(work&&!tools.needsReview(work,data.plan))persist({skippedReview:true});
    else{
     const envelope=load();
     const result=ask('review',{plan:data.plan,patch:envelope.patch,checks:data.write.receipt.checks});
     need(typeof result?.approved==='boolean'&&Array.isArray(result.findings)&&result.findings.every(item=>typeof item==='string'),'invalid review');
     unchanged();
     load();
     persist({review:{approved:result.approved,findings:result.findings}});
    }
   }
   if(!commit)break flow;

   phase='commit';
   need(work?data.review?.approved===true||(data.skippedReview===true&&!data.review):data.review.approved===true,
    'review rejected, commit blocked');
   unchanged();
   load();
   const applied=project(['apply',profileName,patchFile(),'--commit'],
    work?{silent:true,scope:{files:data.plan.files,create:data.plan.create}}:{silent:true});
   need(applied?.commit,'no commit was made');
   persist({commit:applied.commit,applyChecks:applied.checks});
  }
  summary=summarize();
 }catch(error){
  if(phase==='commit'&&data.review?.approved===false)fs.writeSync(1,JSON.stringify(summarize())+'\n');
  const safe=error instanceof Refusal||phase==='state'||((phase==='write'||phase==='commit')&&error.safeDiagnostic===true);
  // System errors of the state store name local paths, work mode prints only their code.
  const storage=Boolean(work)&&phase==='state'&&!(error instanceof Refusal)&&typeof error.code==='string';
  const reason=storage?'state storage failed ('+error.code+')':safe?error.message:'step failed';
  const failedChecks=phase==='write'&&data.writeFailure?.checks.length
   ?'; failed checks: '+data.writeFailure.checks.map(check=>`${check.name} (${check.code})`).join(', '):'';
  throw new Error(`staged ${phase} phase failed: ${reason}${failedChecks}; resume key ${key}`);
 }finally{
  state?.close();
 }
 fs.writeSync(1,JSON.stringify(summary)+'\n');
 return summary;
}
