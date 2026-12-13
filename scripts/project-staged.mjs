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
const ROLE=['Z3_PROVIDER','Z3_MODEL','Z3_EFFORT'];
const OVERRIDES=[...ROLE,'ZODCHI_WORKFLOW','ZODCHI_PRESET'];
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

export function staged(args,project){
 const {profilePath,goalPath,resume,stop,commit}=parse(args);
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
 const identity={base,profilePath:profileName,profileHash,goalHash:sha(goal),roles};

 const key=resume??randomUUID();
 const store=path.join(process.env.ZODCHI_HOME||path.join(os.homedir(),'.zodchi'),'project-staged',sha(root).slice(0,16));
 need(!inside(root,store),'state directory must be outside the repository');
 let phase='state',state,data,summary;
 const summarize=()=>({key,phase,roles,plan:data.plan,write:data.write?.receipt??null,review:data.review??null,commit:data.commit??null,
  planJob:data.planJob??null,reviewJob:data.reviewJob??null,applyChecks:data.applyChecks??null});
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
  const ask=(stage,extra)=>{
   const field=stage+'Job',job=randomUUID();
   persist({[field]:{key:job,usage:null}});
   try{return expert(stage,root,profile,goal,job,fs.mkdtempSync(path.join(state.dir,stage+'-')),roles[stage],extra);}
   catch(error){
    // Only short gateway messages are repeated, anything else may carry secrets.
    const reason=/^gateway [\w (),-]{1,160}$/.test(error.message)?error.message:'expert call failed';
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
   if(!data.plan){
    const result=ask('plan',{});
    need(Array.isArray(result?.steps)&&result.steps.length>0&&result.steps.every(step=>typeof step==='string'),'invalid plan');
    unchanged();
    persist({plan:{steps:result.steps}});
   }
   if(stop==='plan')break flow;

   phase='write';
   if(!data.write){
    const goalFile=path.join(state.dir,'goal-'+randomUUID()+'.txt');
    const steps=data.plan.steps.map((step,index)=>(index+1)+'. '+step).join('\n');
    fs.writeFileSync(goalFile,goal+'\n\nImplementation plan:\n'+steps+'\n',{flag:'wx',mode:0o600});
    const file='patch-'+randomUUID()+'.json';
    const receipt=withRole(roles.write,()=>project(['run',profileName,goalFile,'--save-patch',path.join(state.dir,file)],{silent:true}));
    need(receipt?.patchHash,'writer returned no patch');
    unchanged();
    persist({write:{file,patchHash:receipt.patchHash,receipt}});
   }
   load();
   if(stop==='write')break flow;

   phase='review';
   if(!data.review){
    const envelope=load();
    const result=ask('review',{plan:data.plan,patch:envelope.patch,checks:data.write.receipt.checks});
    need(typeof result?.approved==='boolean'&&Array.isArray(result.findings)&&result.findings.every(item=>typeof item==='string'),'invalid review');
    unchanged();
    load();
    persist({review:{approved:result.approved,findings:result.findings}});
   }
   if(!commit)break flow;

   phase='commit';
   need(data.review.approved===true,'review rejected, commit blocked');
   unchanged();
   load();
   const applied=project(['apply',profileName,patchFile(),'--commit'],{silent:true});
   need(applied?.commit,'no commit was made');
   persist({commit:applied.commit,applyChecks:applied.checks});
  }
  summary=summarize();
 }catch(error){
  if(phase==='commit'&&data.review?.approved===false)fs.writeSync(1,JSON.stringify(summarize())+'\n');
  const safe=error instanceof Refusal||phase==='state'||((phase==='write'||phase==='commit')&&error.safeDiagnostic===true);
  const reason=safe?error.message:'step failed';
  throw new Error(`staged ${phase} phase failed: ${reason}; resume key ${key}`);
 }finally{
  state?.close();
 }
 fs.writeSync(1,JSON.stringify(summary)+'\n');
 return summary;
}
