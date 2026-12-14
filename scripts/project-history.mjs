// Read-only history of staged sessions and run/apply receipts: no model, no locks, no writes.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {createHash} from 'node:crypto';
import {spawnSync} from 'node:child_process';
import {LIMIT as AUTHOR_LIMIT} from './project-attempt.mjs';

// args[0] is an optional session UUID, args[1] may only be --patch to show its checked edits.
const usage='usage project history [UUID [--patch]]';
const UUID=/^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
const SHORT=/^[0-9a-f]{8}$/i;
const STATE=/^state-([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})$/i;
const HEX=/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/;
const NAME=/^\w[\w .:()+-]{0,79}$/;
const KEY=/^[A-Za-z][\w-]{0,40}$/;
const PATCH_FILE=/^patch-[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\.json$/i;
const LIMIT={bytes:1<<20,sessions:50,receipts:20,checks:50};

class Refusal extends Error{}
const need=(ok,message)=>{if(!ok)throw new Refusal(message);};
const sha=data=>createHash('sha256').update(data).digest('hex');
const same=(a,b)=>path.relative(a,b)==='';
const plain=value=>value!==null&&typeof value==='object'&&[Object.prototype,null].includes(Object.getPrototypeOf(value));
// Must match the checksum of project-state.mjs.
const canon=value=>JSON.stringify(value,(_,item)=>plain(item)?Object.fromEntries(Object.keys(item).sort().map(name=>[name,item[name]])):item);
const checksum=(identity,data)=>sha(canon([identity,data]));

function git(root,...args){
 const child=spawnSync('git',['-C',root,...args],{encoding:'utf8',windowsHide:true,maxBuffer:16<<20});
 need(child.status===0,'git '+args[0]+' failed');
 return child.stdout;
}

// Projections keep only values of an expected shape, everything else is dropped.
const hex=value=>typeof value==='string'&&HEX.test(value)?value:null;
const label=value=>typeof value==='string'&&NAME.test(value)?value:null;
const checks=value=>Array.isArray(value)?value.slice(0,LIMIT.checks).filter(plain)
 .map(check=>({name:label(check.name),code:Number.isInteger(check.code)?check.code:null})):null;
function numbers(value,depth=0){
 if(typeof value==='number')return Number.isFinite(value)?value:null;
 if(depth>3||!plain(value))return null;
 const entries=Object.entries(value).slice(0,40)
  .map(([name,item])=>[name,KEY.test(name)?numbers(item,depth+1):null]).filter(([,item])=>item!==null);
 return entries.length?Object.fromEntries(entries):null;
}
const job=value=>plain(value)?{key:typeof value.key==='string'&&UUID.test(value.key)?value.key:null,usage:numbers(value.usage)}:null;
const relativeName=value=>typeof value==='string'&&value.length<=300&&!/\p{Cc}/u.test(value)&&
 !path.isAbsolute(value)&&!value.split(/[\\/]/).includes('..')?value:null;

function entry(file,type){
 const stat=fs.lstatSync(file,{throwIfNoEntry:false});
 if(!stat)return 'missing';
 return stat[type]()?'ok':'link';
}
// The parent of dir must already be a resolved path.
function directory(dir){
 const found=entry(dir,'isDirectory');
 return found==='ok'&&!same(fs.realpathSync.native(dir),dir)?'link':found;
}
function locate(root){
 let dir=path.resolve(process.env.ZODCHI_HOME||path.join(os.homedir(),'.zodchi'));
 let found=entry(dir,'isDirectory');
 if(found!=='ok')return {found};
 dir=fs.realpathSync.native(dir);
 for(const part of ['project-staged',sha(root).slice(0,16)]){
  dir=path.join(dir,part);
  found=directory(dir);
  if(found!=='ok')return {found};
 }
 return {found,dir};
}

// Only lock file names are looked at. A missing .done does not prove that a run is alive.
function lockState(root){
 const names=fs.readdirSync(root);
 const last=names.reduce((max,name)=>Math.max(max,Number(/^lock\.([1-9]\d*)$/.exec(name)?.[1]??0)),0);
 if(!last)return {lock:'none'};
 return names.includes('lock.'+last+'.done')?{lock:'released'}:{lock:'unreleased',lockNote:'may be running or interrupted'};
}

const isWork=identity=>identity.work!==undefined&&identity.work!==null&&identity.work!==false;
const bool=value=>typeof value==='boolean'?value:null;
// prove names a check, it is not a flag.
const checkName=value=>typeof value==='string'&&/^[a-z0-9][a-z0-9-]{0,63}$/.test(value)?value:null;

function describe(key,identity,data,lock){
 const work=isWork(identity);
 const workOptions=plain(identity.work)?{prove:checkName(identity.work.prove),
  review:bool(identity.work.review),regression:bool(identity.work.regression)}:null;
 const cancelled=Boolean(data.cancelled);
 const skippedReview=Boolean(data.skippedReview);
 const commit=hex(data.commit);
 const write=plain(data.write)?{patchHash:hex(data.write.patchHash),checks:checks(data.write.receipt?.checks),
  usage:numbers(data.write.receipt?.usage)}:null;
 const review=plain(data.review)?{approved:typeof data.review.approved==='boolean'?data.review.approved:null,
  findingsCount:Array.isArray(data.review.findings)?data.review.findings.length:null}:null;
 const plan=Array.isArray(data.plan?.steps)?{steps:data.plan.steps.length}:null;
 const failed=plain(data.workFailure)?data.workFailure:plain(data.writeFailure)?{phase:'write',checks:data.writeFailure.checks}:null;
 const failure=failed?{phase:label(failed.phase),checks:checks(failed.checks)}:null;

 let stage='none',nextAction='plan';
 if(plan){stage='plan';nextAction='write';}
 const test=plain(data.test)&&hex(data.test.sha256)?{sha256:hex(data.test.sha256),approved:data.test.sha256===data.approved}:null;
 const attempts=Number.isSafeInteger(data.attempts)&&data.attempts>=0?data.attempts:null;
 if(write){stage='write';nextAction=skippedReview?'transfer':'review';}
 else if(failure)nextAction='fix-and-resume';
 if(test&&!test.approved){stage='approval';nextAction='approve-test';}
 if(!write&&!identity.work?.manual&&attempts>=AUTHOR_LIMIT)nextAction='attempt-limit';
 if(review?.approved===false){stage='review';nextAction='rejected';}
 else if(review?.approved===true){stage='review';nextAction=work?'transfer':'commit (--commit)';}
 if(commit){stage='commit';nextAction='none';}
 if(cancelled)nextAction='none';

 const result={key,status:cancelled?'cancelled':'ok',mode:work?'work':'staged',workOptions,stage,nextAction,
  base:hex(identity.base),profilePath:relativeName(identity.profilePath),profileHash:hex(identity.profileHash),goalHash:hex(identity.goalHash),
  plan,write,review,commit,applyChecks:checks(data.applyChecks),planJob:job(data.planJob),reviewJob:job(data.reviewJob),
  baseline:data.baseline===undefined||data.baseline===null?null:{recorded:true,checks:checks(data.baseline.checks??data.baseline)},
  failure,skippedReview,cancelled,...(test?{test}:{}),...(attempts!==null?{attempts}:{}),...lock};
 const decided=review?.approved===true||(work&&skippedReview&&!data.review);
 if(write&&!commit&&!cancelled&&decided)result.transfer='checked patch awaiting explicit transfer, not applied';
 return result;
}

// Returns a status when the saved state cannot be trusted.
function load(store,key){
 const root=path.join(store,'state-'+key);
 const found=directory(root);
 if(found!=='ok')return {status:found==='missing'?'missing':'rejected-link'};
 if(directory(path.join(root,'files'))==='link')return {status:'rejected-link'};
 const file=path.join(root,'state.json');
 const stat=fs.lstatSync(file,{throwIfNoEntry:false});
 if(!stat)return {status:'corrupt'};
 if(!stat.isFile()||stat.nlink!==1)return {status:'rejected-link'};
 try{
  need(stat.size<=LIMIT.bytes,'state too large');
  const saved=JSON.parse(fs.readFileSync(file,'utf8'));
  need(plain(saved?.identity)&&plain(saved.data)&&saved.checksum===checksum(saved.identity,saved.data),'corrupt state');
  return {root,identity:saved.identity,data:saved.data};
 }catch{
  return {status:'corrupt'};
 }
}
function session(store,key){
 const {status,root,identity,data}=load(store,key);
 if(status)return {key,status};
 try{
  return describe(key,identity,data,lockState(root));
 }catch{
  return {key,status:'corrupt'};
 }
}

// The only output with saved content: the edits of a checked and decided patch, on explicit request.
function patchOf(store,key){
 const saved=store?load(store,key):{status:'missing'};
 need(!saved.status,'patch unavailable: session not found');
 const {root,identity,data}=saved;
 const decided=data.review?.approved===true||(isWork(identity)&&data.skippedReview===true&&!data.review);
 need(plain(data.write)&&plain(data.write.receipt)&&data.write.receipt.ok===true&&!data.cancelled&&decided,'patch unavailable: not ready');
 const invalid='patch unavailable: file invalid';
 const name=data.write.file;
 need(typeof name==='string'&&PATCH_FILE.test(name),invalid);
 const files=path.join(root,'files');
 need(directory(files)==='ok',invalid);
 const file=path.join(files,name);
 const stat=fs.lstatSync(file,{throwIfNoEntry:false});
 need(stat?.isFile()&&stat.nlink===1&&stat.size<=LIMIT.bytes,invalid);
 const bytes=fs.readFileSync(file);
 need(bytes.length<=LIMIT.bytes,invalid);
 need(sha(bytes)===data.write.patchHash,'patch unavailable: hash mismatch');
 let envelope=null;
 try{envelope=JSON.parse(bytes.toString('utf8'));}catch{}
 need(plain(envelope)&&envelope.version===1&&
  hex(identity.base)!==null&&envelope.base===identity.base&&
  hex(identity.profileHash)!==null&&envelope.profileHash===identity.profileHash&&
  envelope.proofHash===data.test?.sha256&&(!data.test||data.approved===data.test.sha256)&&
  plain(envelope.patch)&&Array.isArray(envelope.patch.edits)&&
  envelope.hash===sha(JSON.stringify(envelope.patch)),'patch unavailable: envelope mismatch');
 const {edits,create}=envelope.patch;
 return {session:describe(key,identity,data,lockState(root)),...(data.test?{test:data.test}:{}),patch:{edits,...(create===undefined?{}:{create})}};
}

function brief({key,status,mode,stage,nextAction,base,profilePath,review,commit,lock,transfer}){
 return {key,status,mode,stage,nextAction,base,profilePath,review,commit,lock,transfer};
}
const tally=value=>Array.isArray(value)?{passed:value.filter(check=>check.code===0).length,total:value.length}:null;
// The guide gets counts and decisions only, never check names, goals or saved content.
function guide({key,status,mode,stage,nextAction,transfer,profilePath,commit,review,skippedReview,write,applyChecks}){
 return {key,status,mode,stage,nextAction:nextAction?.replace(' (--commit)',''),transfer,
  profilePath:profilePath??null,commit:commit??null,reviewApproved:review?.approved??null,
  skippedReview:skippedReview===true,checks:tally(commit?applyChecks:write?.checks)};
}
// Every state name counts, whatever its saved content or the list limit.
const stateKeys=store=>fs.readdirSync(store).filter(name=>STATE.test(name)).map(name=>STATE.exec(name)[1]);
const shortOf=key=>key.slice(0,8).toLowerCase();
function resolveShort(store,ref){
 const found=stateKeys(store).filter(key=>shortOf(key)===ref.toLowerCase());
 need(found.length>0,'session not found: short id matches no session');
 need(found.length===1,'session ambiguous: short id matches several sessions');
 return found[0];
}
function list(store,project=brief,withShort=false){
 const time=name=>{
  const root=path.join(store,name);
  const own=fs.lstatSync(root).mtimeMs;
  if(directory(root)!=='ok')return own;
  return fs.lstatSync(path.join(root,'state.json'),{throwIfNoEntry:false})?.mtimeMs??own;
 };
 const states=fs.readdirSync(store).filter(name=>STATE.test(name)).map(name=>({key:STATE.exec(name)[1],time:time(name)}));
 const counts=new Map();
 if(withShort)for(const {key} of states)counts.set(shortOf(key),(counts.get(shortOf(key))??0)+1);
 const item=key=>{
  const result=project(session(store,key));
  return withShort?{...result,shortId:counts.get(shortOf(key))===1?key.slice(0,8):null}:result;
 };
 return states.sort((a,b)=>b.time-a.time).slice(0,LIMIT.sessions).map(({key})=>item(key));
}

// Receipts in .git/zodchi-project carry mode (check|run|apply), phase, key, usage and checks; older ones used
// kind/command. Only allowlisted keys of a matching type are read, mode/kind/command map to kind.
function singleKey(key){
 return typeof key==='string'&&/^[a-z0-9]{1,20}-/.test(key)&&UUID.test(key.slice(key.indexOf('-')+1));
}
function receipt(value,file){
 const kind=['check','run','apply'].find(item=>item===value.mode)??
  [value.kind,value.command].find(item=>item==='run'||item==='apply')??null;
 const phases=Array.isArray(value.phases)?value.phases.slice(0,LIMIT.checks).map(item=>label(item?.name??item)):null;
 const id=singleKey(value.key)&&path.basename(file)===value.key+'.json'&&['check','run','apply'].includes(value.mode)
  ?{key:value.key}:{};
 return {...id,kind,phase:label(value.phase),phases,checks:checks(value.checks),totals:numbers(value.totals),usage:numbers(value.usage)};
}
function receipts(root){
 const dotGit=path.join(root,'.git');
 if(directory(dotGit)!=='ok')return null;
 const dir=path.join(dotGit,'zodchi-project');
 const found=directory(dir);
 const result={items:[],corrupt:0};
 if(found==='link')result.status='rejected-link';
 if(found!=='ok')return result;
 const files=fs.readdirSync(dir).filter(name=>name.endsWith('.json'))
  .map(name=>({file:path.join(dir,name),stat:fs.lstatSync(path.join(dir,name),{throwIfNoEntry:false})}))
  .filter(({stat})=>stat?.isFile()&&stat.nlink===1&&stat.size<=LIMIT.bytes)
  .sort((a,b)=>b.stat.mtimeMs-a.stat.mtimeMs).slice(0,LIMIT.receipts);
 for(const {file} of files){
  try{
   const value=JSON.parse(fs.readFileSync(file,'utf8'));
   need(plain(value),'corrupt receipt');
   result.items.push(receipt(value,file));
  }catch{result.corrupt++;}
 }
 return result;
}

function projectRoot(){
 for(const name of ['GIT_DIR','GIT_WORK_TREE','GIT_INDEX_FILE','GIT_COMMON_DIR','GIT_OBJECT_DIRECTORY','GIT_NAMESPACE'])need(!process.env[name],'unset '+name);
 const root=fs.realpathSync.native('.');
 need(same(fs.realpathSync.native(git(root,'rev-parse','--show-toplevel').trim()),root),'cwd must be the repository root');
 return root;
}
function collect(args,project=brief,{withShort=false}={}){
 need(Array.isArray(args)&&args.length<=2&&(!args.length||UUID.test(args[0])||SHORT.test(args[0]))&&(args.length<2||args[1]==='--patch'),usage);
 const root=projectRoot();
 const store=locate(root);
 const rejected=store.found==='link';
 let [key,option]=args;
 if(key&&SHORT.test(key)){
  need(store.dir,'session not found: short id matches no session');
  key=resolveShort(store.dir,key);
 }
 if(option)return patchOf(store.dir,key);
 let result;
 if(key)result={session:store.dir?session(store.dir,key):{key,status:rejected?'rejected-link':'missing'}};
 else result={sessions:store.dir?list(store.dir,project,withShort):[],...(rejected?{store:'rejected-link'}:{})};
 return {...result,receipts:receipts(root)};
}

// Safe projection for the project guide. It takes no UUID, so it can never return a patch or saved content.
export function recentSessions(limit=5,withShort=false){
 try{
  const result=collect([],guide,{withShort});
  need(!result.store,'store rejected-link');
  return result.sessions.slice(0,limit);
 }catch(error){
  throw new Error('history: '+(error instanceof Refusal?error.message:'read failed'));
 }
}

export function history(args){
 try{
  const result=collect(args);
  fs.writeSync(1,JSON.stringify(result)+'\n');
  return result;
 }catch(error){
  // Other errors may carry paths or secrets.
  throw new Error('history: '+(error instanceof Refusal?error.message:'read failed'));
 }
}

// Only one selected session or direct receipt. Never collect neighbouring jobs.
export function reportInput(args){
 const [ref]=args;
 const bad='usage project report SESSION_OR_RECEIPT';
 if(args.length!==1||typeof ref!=='string')throw new Error(bad);
 const single=singleKey(ref);
 if(!single&&!SHORT.test(ref)&&!UUID.test(ref))throw new Error(bad);
 // Internal input of the report only: summary() allowlists every value again.
 const attempt=value=>{
  const event=plain(value)?value:{};
  return {ms:Number.isSafeInteger(event.ms)&&event.ms>=0?event.ms:null,kind:typeof event.kind==='string'?event.kind:null,called:bool(event.called),ok:event.ok===true,
   timing:numbers(event.timing),usage:numbers(event.usage),failure:typeof event.failure==='string'?event.failure:null};
 };
 const directAttempt=saved=>{
  const run=saved.mode==='run';
  const called=run?bool(saved.called)??(saved.usage?true:null):false;
  return {events:[attempt({kind:run?'write':saved.mode,called,ok:saved.ok,ms:saved.timing.elapsedMs,timing:saved.timing,usage:run?saved.usage:null})],
   accepted:saved.ok===true,transferred:Boolean(saved.commit)};
 };
 try{
  const root=projectRoot();
  if(single){
   const gitDir=path.join(root,'.git'),dir=path.join(gitDir,'zodchi-project');
   need(directory(gitDir)==='ok'&&directory(dir)==='ok','receipt unavailable');
   const file=path.join(dir,ref+'.json');
   const stat=fs.lstatSync(file);
   need(stat.isFile()&&stat.nlink===1&&stat.size<=LIMIT.bytes,'receipt unavailable');
   const saved=JSON.parse(fs.readFileSync(file,'utf8'));
   need(saved?.key===ref&&['check','run','apply'].includes(saved.mode),'receipt unavailable');
   const [provider,model,effort]=typeof saved.model==='string'?saved.model.split('|'):[];
   return {mode:saved.mode,stage:saved.ok===true?'done':'failed',checks:saved.checks,
    review:'none',roles:{write:{provider,model,effort}},usage:saved.mode==='run'?{write:saved.usage??null}:{},
    ...(plain(saved.timing)?directAttempt(saved):{})};
  }
  const store=locate(root);
  need(store.found==='ok','session unavailable');
  const id=SHORT.test(ref)?resolveShort(store.dir,ref):ref;
  const saved=load(store.dir,id);
  need(!saved.status,'session unavailable');
  const {data,identity}=saved;
  const result=describe(id,identity,data,lockState(saved.root));
  const usage={};
  if(data.planJob||data.plan)usage.plan=data.planJob?.usage??null;
  if(data.write||data.writeFailure)usage.write=data.write?.receipt?.usage??null;
  if(!data.skippedReview&&(data.reviewJob||data.review))usage.review=data.reviewJob?.usage??null;
  const review=data.skippedReview?'skipped':result.review?.approved===true?'approved':result.review?.approved===false?'rejected':'pending';
  const written=data.write?.receipt?.checks;
  const accepted=!result.cancelled&&data.write?.receipt?.ok!==false&&
   Array.isArray(written)&&written.length>0&&written.every(check=>check?.code===0)&&
   data.review?.approved!==false&&(data.skippedReview===true||data.review?.approved===true);
  // Recorded events replace the snapshot usage, so no call is counted twice.
  return {mode:result.mode,stage:result.cancelled?'cancelled':result.failure?'failed':result.stage,
   checks:result.applyChecks??result.write?.checks??result.failure?.checks,review,roles:identity.roles,usage,
   ...(Array.isArray(data.events)?{usage:{},events:data.events.map(attempt),accepted,transferred:Boolean(result.commit)}:{})};
 }catch{throw new Error('report: no readable record for this choice in the current project');}
}
