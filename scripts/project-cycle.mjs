// Project profile cycle for trusted local clean Git repositories.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {createHash,randomUUID} from 'node:crypto';
import {spawnSync} from 'node:child_process';
import {readProfile,runChecks} from './project-profile.mjs';
import {edit} from './project-patch.mjs';
import {prepare,land,absent} from './project-git.mjs';
import {propose} from './project-author.mjs';
import {writer} from './project-role.mjs';
import {retryGoal} from './project-retry.mjs';
import {usage as modelUsage} from './project-usage.mjs';
import {classify,inspect,required,preflight} from './tool-doctor.mjs';
import {symbols} from './tool-lsp.mjs';

// Loaded only on request, so copies of the scripts without this module keep working.
const deps=process.env.Z3_PROJECT_DEPS===undefined?null:await import('./project-deps.mjs');

const usage='usage project check PROFILE | apply PROFILE PATCH [--with PATCH]... [--commit] | run PROFILE GOAL [--retry KEY] [--commit | --save-patch OUT]';
const need=(ok,message)=>{if(!ok)throw new Error(message);};
// Same keys as WORK_REASON in project-staged.mjs: only these author categories reach a silent caller.
const WORK_CATEGORIES=new Set(['auth','limits','timeout','configuration','provider','unavailable','running','oversized-prompt','schema','sources','missing-gateway','missing-roles','invalid-role']);
const sha=data=>createHash('sha256').update(data).digest('hex');
// Whole milliseconds on the monotonic clock, rounded down.
const since=start=>Math.max(0,Number((process.hrtime.bigint()-start)/1000000n));
const textHash=file=>sha(fs.readFileSync(file,'utf8').replace(/\r\n/g,'\n'));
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
const head=root=>git(root,'rev-parse','--verify','HEAD').trim();
const status=root=>git(root,'status','--porcelain=v1','-z','--untracked-files=all','--ignore-submodules=none');
const unchanged=(root,base)=>need(head(root)===base&&status(root)==='','repository changed or is not clean');

function hash(file){
 const stat=fs.lstatSync(file,{throwIfNoEntry:false});
 if(!stat)return null;
 if(stat.isSymbolicLink())return sha('link\0'+fs.readlinkSync(file));
 return stat.isFile()?sha(fs.readFileSync(file)):'directory';
}
function snapshot(root,extra){
 const files=[...git(root,'ls-files','-z').split('\0').filter(Boolean),...extra];
 return JSON.stringify([head(root),git(root,'ls-files','-s','-z'),status(root),files.map(file=>hash(path.join(root,file)))]);
}
function readText(file){
 const stat=fs.statSync(file);
 need(stat.isFile()&&stat.size<=1<<20,'input must be a regular file up to 1 MiB');
 return new TextDecoder('utf-8',{fatal:true}).decode(fs.readFileSync(file));
}
// Resolves a new patch file outside the work tree and the git directories.
function patchTarget(root,out){
 need(out&&path.isAbsolute(out)&&!/[\\/]$/.test(out),'patch output must be an absolute file path');
 let parent;
 try{parent=fs.realpathSync.native(path.dirname(out));}
 catch{throw new Error('patch output directory must exist');}
 need(!/[\x00-\x1f:]/.test(path.basename(out)),'invalid patch output name');
 const target=path.join(parent,path.basename(out));
 const dirs=[root,...['--git-dir','--git-common-dir'].map(flag=>fs.realpathSync.native(path.resolve(root,git(root,'rev-parse',flag).trim())))];
 need(dirs.every(dir=>!inside(dir,target)),'patch output must be outside the repository');
 need(!fs.lstatSync(target,{throwIfNoEntry:false}),'patch output already exists');
 return target;
}
function writePatch(target,data){
 let handle;
 try{handle=fs.openSync(target,'wx',0o600);}
 catch{throw new Error('cannot create patch output');}
 try{
  try{fs.writeFileSync(handle,data);}
  finally{fs.closeSync(handle);}
 }catch{
  fs.rmSync(target,{force:true});
  throw new Error('cannot write patch output');
 }
}
// Removes only the entries this cycle made. Anything else keeps the directory in place.
function cleanup(holder,owner){
 const now=fs.lstatSync(holder);
 need(now.isDirectory()&&now.dev===owner.dev&&now.ino===owner.ino,'temporary directory replaced');
 for(const name of ['clone','author'])fs.rmSync(path.join(holder,name),{recursive:true,force:true,maxRetries:3});
 fs.rmdirSync(holder);
}
function locked(store,action){
 const lock=path.join(store,'land.lock');
 let handle;
 try{handle=fs.openSync(lock,'wx',0o600);}
 catch{throw new Error('cannot take land.lock in the git directory, remove it only if no cycle is running');}
 try{action();}
 finally{fs.closeSync(handle);fs.unlinkSync(lock);}
}

// Canonical spelling for comparison only: never stored in a profile or a result.
const plain=value=>path.posix.normalize(String(value).replace(/\\/g,'/').normalize('NFC')).toLowerCase().normalize('NFC');
// Both take a canonical key.
const testFile=key=>/(^|\/)(test|tests|checks|cases|__tests__|specs)\//.test(key)||/(^|\/)(test-[^/]*|test_[^/]*\.py|[^/]*_test\.go|[^/]*\.(spec|test)\.[^/]*)$/.test(key);

// Joins ready patches in argument order. Edits themselves are validated by edit().
function joinParts(texts,base,profileHash){
 const exact=(value,keys)=>value!==null&&typeof value==='object'&&!Array.isArray(value)&&Object.keys(value).sort().join()===keys;
 const edits=[],taken=new Set();
 for(const [index,text] of texts.entries()){
  const label='batch part '+(index+1);
  let part;
  try{part=JSON.parse(text);}
  catch{throw new Error(label+' is not valid JSON');}
  if(part?.version===1){
   // The exact key list also rejects proof-bound approvals.
   need(exact(part,'base,hash,patch,profileHash,version'),label+' is not an accepted saved patch');
   need(part.base===base&&part.profileHash===profileHash,label+' has a changed base or profile');
   need(part.patch&&sha(JSON.stringify(part.patch))===part.hash,label+' has a hash mismatch');
   part=part.patch;
  }
  need(exact(part,'edits')&&Array.isArray(part.edits)&&part.edits.length>0,label+' expects only a nonempty edits array');
  const files=new Set(part.edits.map(item=>plain(item?.file)));
  need([...files].every(file=>!taken.has(file)),'batch parts share a file');
  for(const file of files)taken.add(file);
  for(const item of part.edits)edits.push(item);
 }
 return {edits};
}

// Narrows the editable files of a profile. Checks and tools stay as they are.
export function restrictScope(profile,scope){
 need(scope&&typeof scope==='object'&&!Array.isArray(scope),'scope must be an object');
 need(Object.keys(scope).every(name=>name==='files'||name==='create'),'scope has unknown keys');
 const {files,create=[]}=scope;
 need(Array.isArray(files)&&files.length>0,'scope files must be a nonempty list');
 need(Array.isArray(create),'scope create must be a list');
 // Only literal arguments and --flag=value paths: dependencies of a script are not inferred.
 const frozen=new Set((profile.checks??[]).flatMap(check=>check.argv??[]).flatMap(arg=>{
  const flag=/^-{1,2}[^=\s]+=(.+)$/s.exec(String(arg));
  return flag?[plain(arg),plain(flag[1])]:[plain(arg)];
 }));
 for(const [list,allowed] of [[files,profile.files??[]],[create,profile.create??[]]]){
  need(new Set(list).size===list.length,'scope has duplicates');
  for(const file of list){
   need(typeof file==='string'&&file&&allowed.includes(file),'scope expands profile');
   need(!frozen.has(plain(file))&&!testFile(plain(file)),'scope file is frozen');
  }
 }
 const {create:_create,...rest}=profile;
 return create.length>0?{...rest,files:[...files],create:[...create]}:{...rest,files:[...files]};
}

export function project(args,{silent=false,scope=null,proof=null,feedback=null}={}){
 let retry;
 if(args[0]==='run'&&args[3]==='--retry'){
  retry=args[4];
  need(retry,usage);
  args=[...args.slice(0,3),...args.slice(5)];
 }
 const [mode,profilePath,inputPath,flag,outPath]=args;
 let commit=flag==='--commit';
 const savePatch=mode==='run'&&flag==='--save-patch';
 let inputPaths=[inputPath];
 if(mode==='apply'){
  commit=args.length>3&&args.at(-1)==='--commit';
  const rest=args.slice(2,commit?-1:undefined);
  inputPaths=rest.filter((_,index)=>index%2===0);
  need(rest.length%2===1&&rest.every((value,index)=>index%2===0?value&&!value.startsWith('-'):value==='--with'),usage);
  need(inputPaths.length<=8&&new Set(inputPaths).size===inputPaths.length,usage);
 }else need(mode==='check'?args.length===2:mode==='run'&&(args.length===3||(args.length===4&&commit)||(args.length===5&&savePatch)),usage);
 const batch=mode==='apply'&&inputPaths.length>1;
 need(args.slice(1,3).every(value=>value&&!value.startsWith('-')),usage);
 need(!batch||(proof===null&&scope===null),'batch apply does not accept a proof or scope');
 need(scope===null||(typeof scope==='object'&&!Array.isArray(scope)),'scope must be an object');
 for(const key of ['GIT_DIR','GIT_WORK_TREE','GIT_INDEX_FILE','GIT_COMMON_DIR','GIT_OBJECT_DIRECTORY','GIT_NAMESPACE'])need(!process.env[key],'unset '+key);

 const root=fs.realpathSync.native('.');
 const trusted=process.env.Z3_TRUSTED_ROOT;
 need(trusted&&path.isAbsolute(trusted)&&same(fs.realpathSync.native(trusted),root),'set Z3_TRUSTED_ROOT to the absolute cwd');
 need(same(fs.realpathSync.native(git(root,'rev-parse','--show-toplevel').trim()),root),'cwd must be the repository root');
 const base=head(root);
 unchanged(root,base);
 if(savePatch)patchTarget(root,outPath);

 need(!path.isAbsolute(profilePath)&&!profilePath.split(/[\\/]/).includes('..'),'profile path must be repo-relative');
 const profileFile=path.join(root,profilePath);
 need(fs.lstatSync(profileFile).isFile()&&same(fs.realpathSync.native(profileFile),profileFile),'profile must be a regular file without links');
 const profileName=path.relative(root,profileFile).split(path.sep).join('/');
 need(git(root,'ls-files','-z','--',':(literal)'+profileName)===profileName+'\0','profile must be tracked');
 let profile=readProfile(root,profileName);
 if(scope!==null)profile=restrictScope(profile,scope);
 const rootScope=JSON.stringify([profile.files,profile.create]);

 const store=path.join(git(root,'rev-parse','--absolute-git-dir').trim(),'zodchi-project');
 fs.mkdirSync(store,{recursive:true,mode:0o700});
 need(fs.lstatSync(store).isDirectory(),'receipt store must be a directory');
 const key=Date.now().toString(36)+'-'+randomUUID();
 const receipt={version:1,key,mode,commitRequested:commit,phase:'start',profile:profile.name,profileHash:textHash(profileFile),base,model:null,called:false,checks:[],slots:{},tools:[],files:[],commit:null,failure:null,timing:{prepareMs:null,checksMs:null,cleanupMs:null,dependenciesMs:null,elapsedMs:null}};
 const runStart=process.hrtime.bigint();
 if(mode==='apply')receipt.parts=inputPaths.length;
 const receiptFile=path.join(store,key+'.json');
 const save=()=>{
  fs.writeFileSync(receiptFile+'.tmp',JSON.stringify(receipt)+'\n',{mode:0o600});
  fs.renameSync(receiptFile+'.tmp',receiptFile);
 };
 const log=phase=>{receipt.phase=phase;save();};

 let holder,owner,failed,patchData,selection,pending=null,previous=null;
 const begin=name=>{pending={name,start:process.hrtime.bigint()};};
 const end=()=>{
  if(pending)receipt.timing[pending.name]=since(pending.start);
  pending=null;
 };
 try{
  log('input');
  let input=mode==='check'||batch?null:readText(inputPath);
  let texts;
  if(batch){
   let total=0;
   texts=inputPaths.map((file,index)=>{
    let text;
    // A file system error would carry the raw path.
    try{text=readText(file);}
    catch{throw new Error('batch part '+(index+1)+' must be a readable UTF-8 file up to 1 MiB');}
    total+=Buffer.byteLength(text,'utf8');
    need(total<=1<<20,'batch inputs exceed 1 MiB');
    return text;
   });
  }
  if(mode==='run'){
   need(input.trim(),'goal is empty');
   const unset=name=>process.env[name]===undefined;
   if(!unset('ZODCHI_WORKFLOW')||!unset('ZODCHI_PRESET')||['Z3_PROVIDER','Z3_MODEL','Z3_EFFORT'].every(unset))selection=writer();
   receipt.model=['provider','model','effort'].map(name=>{
    const value=selection?selection[name]:process.env['Z3_'+name.toUpperCase()];
    need(value&&value.length<=128&&!/[\x00-\x1f|]/.test(value),'set '+name);
    return value;
   }).join('|');
   receipt.goalHash=sha(input);
   if(retry){
    input=retryGoal(store,retry,base,receipt.profileHash,input,receipt.model);
    receipt.retryOf=retry;
   }
  }

  log('prepare');
  begin('prepareMs');
  const temp=fs.realpathSync.native(os.tmpdir());
  need(!inside(root,temp),'temporary directory must be outside the repository');
  holder=fs.mkdtempSync(path.join(temp,'zodchi-project-'));
  owner=fs.lstatSync(holder);
  const clone=path.join(holder,'clone');
  need(prepare(root,clone)===base,'HEAD changed during prepare');
  need(textHash(path.join(clone,profileName))===receipt.profileHash,'profile differs from HEAD');
  const full=readProfile(clone,profileName);
  profile=scope===null?full:restrictScope(full,scope);
  need(scope===null||JSON.stringify([profile.files,profile.create])===rootScope,'scope differs between root and clone');
  receipt.profile=profile.name;
  receipt.slots={...profile.tools};
  const create=profile.create??[];
  // Every file the profile may create stays guarded, also outside the scope.
  const guarded=[...(full.create??[]),...(proof?.create?[proof.path]:[])];
  absent(root,guarded);
  absent(clone,guarded);
  save();
  end();

  log('preflight');
  const chosen=selection?.provider??process.env.Z3_PROVIDER;
  const provider=mode==='run'&&['claude','codex'].includes(chosen)?chosen:undefined;
  receipt.tools=classify(profile,provider,inspect(required(profile,provider)));
  save();
  preflight(profile,provider,receipt.tools);

  const manager=process.env.Z3_PROJECT_DEPS;
  if(manager!==undefined){
   log('dependencies');
   begin('dependenciesMs');
   need(deps,'dependency module was not loaded');
   const before=snapshot(clone,guarded);
   receipt.dependencies=deps.restore(manager,clone);
   save();
   need(receipt.dependencies.code===0,'dependency restore failed');
   need(snapshot(clone,guarded)===before,'dependency restore altered candidate source');
   unchanged(root,base);
   end();
  }

  let names;
  if(profile.tools?.lsp){
   log('navigation');
   const before=snapshot(clone,guarded);
   const started=Date.now();
   const found=symbols(clone,profile);
   const ms=Date.now()-started;
   need(snapshot(clone,guarded)===before,'navigation altered candidate source');
   receipt.navigation={tool:found.tool,file:found.file,count:found.count,ms};
   save();
   names=found.names.slice(0,40).map(name=>String(name).slice(0,200));
  }

  let changed=[];
  if(mode!=='check'){
   let patch;
   if(mode==='run'){
    log('propose');
    const author=path.join(holder,'author');
    fs.mkdirSync(author,{mode:0o700});
    receipt.called=null;
    try{
     patch=propose(clone,profile,input,key,author,root,names,selection,feedback);
     receipt.called=true;
    }finally{
     receipt.usage=modelUsage(root,key,process.env.Z3_GATEWAY);
     if(receipt.usage?.inputTokens!==undefined)receipt.called=true;
    }
    unchanged(clone,base);
    unchanged(root,base);
    if(savePatch){
     patchData=Buffer.from(JSON.stringify({version:1,base,profileHash:receipt.profileHash,...(proof?{proofHash:proof.sha256}:{}),patch,hash:sha(JSON.stringify(patch))})+'\n');
     need(patchData.length<=1<<20,'patch exceeds 1 MiB');
    }
   }else if(batch){
    log('patch');
    patch=joinParts(texts,base,receipt.profileHash);
   }else{
    log('patch');
    patch=JSON.parse(input);
    if(patch?.version===1){
     need(patch.base===base&&patch.profileHash===receipt.profileHash,'saved patch base or profile changed');
     need(patch.proofHash===proof?.sha256,'saved patch requires the same approved test');
     need(patch.patch&&sha(JSON.stringify(patch.patch))===patch.hash,'saved patch hash mismatch');
     patch=patch.patch;
    }else need(!proof,'test requires saved patch');
   }
   if(mode==='run'&&scope&&Buffer.byteLength(JSON.stringify(patch))<=8192)previous=patch;
   log('edit');
   changed=edit(clone,profile,patch);
   need(Array.isArray(changed)&&changed.length>0&&changed.every(file=>(profile.files.includes(file)||create.includes(file))&&file!==profileName),'patch changed no files or a forbidden file');
  }
  if(proof){
   log('proof');
   proof.install(clone);
   receipt.proofHash=proof.sha256;
   if(mode!=='check')changed.push(proof.path);
  }
  if(mode!=='check'){
   receipt.files=changed.map(file=>({file,before:hash(path.join(root,file)),after:hash(path.join(clone,file))}));
  }

  log('checks');
  begin('checksMs');
  const candidate=snapshot(clone,guarded);
  try{
   runChecks(clone,profile,row=>{
    receipt.checks.push(row);
    save();
   });
  }finally{
   // Even a failing command must leave the approved source and test untouched.
   if(snapshot(clone,guarded)!==candidate){
    if(receipt.checks.some(row=>row.code!==0))receipt.phase='integrity';
    throw new Error('checks altered candidate source');
   }
  }
  end();
  log('verify');
  unchanged(root,base);

  if(mode!=='check'){
   log('land');
   locked(store,()=>{
    unchanged(root,base);
    receipt.commit=land(root,clone,base,changed,commit,proof?.create?[...create,proof.path]:create);
    if(commit){
     need(receipt.commit!==base&&receipt.commit===head(root)&&status(root)==='','landing result mismatch');
    }else{
     need(receipt.commit===null,'dry run returned a commit');
     unchanged(root,base);
    }
   });
  }
 }catch(error){
  end();
  failed=error;
  receipt.failure=receipt.phase;
  // One bounded line, so the author model can see why the edit did not apply.
  if(receipt.failure==='edit')receipt.editReason=Array.from(String(error?.message).replace(/[\s\p{Cc}\u2028\u2029]+/gu,' ').trim()).slice(0,300).join('').trim();
  if(commit){
   try{receipt.headMoved=head(root)!==base;}catch{receipt.headMoved=null;}
  }
 }

 if(holder){
  begin('cleanupMs');
  try{
   cleanup(holder,owner);
   receipt.cleanup=true;
  }catch{
   receipt.cleanup=false;
   receipt.failure??='cleanup';
   failed??=new Error('temporary directory cleanup failed');
  }
  end();
 }
 if(savePatch&&!failed){
  try{
   log('save-patch');
   unchanged(root,base);
   writePatch(patchTarget(root,outPath),patchData);
   receipt.patchHash=sha(patchData);
  }catch(error){
   failed=error;
   receipt.failure=receipt.phase;
  }
 }
 receipt.ok=!failed;
 if(!failed)receipt.phase='done';
 receipt.timing.elapsedMs=since(runStart);
 try{save();}
 catch(error){
  failed??=error;
  receipt.ok=false;
  receipt.failure??='receipt';
 }
 if(!silent)fs.writeSync(1,JSON.stringify(receipt)+'\n');
 if(failed){
  if(!silent)throw failed;
  // A silent caller gets no receipt: report values of this module and the edit reason.
  const reason=receipt.failure==='edit'?`: ${receipt.editReason}`:'';
  // A gateway failure adds only a bounded status and a known category, never its raw message.
  let gateway='';
  const code=failed?.gatewayStatus;
  if(receipt.failure==='propose'&&typeof code==='string'&&/^[\w-]{1,32}$/.test(code)){
   const category=failed.gatewayCategory;
   const known=typeof category==='string'&&/^(?:(?:codex|claude): no native client on PATH|gateway job is still running)$/.test(category);
   gateway=`: gateway failed (${code})${known?`: ${category}`:''}, monitor key ${key}`;
  }
  const hint=receipt.failure==='dependencies'?'; check the offline dependency cache (Z3_NPM_CACHE for npm)':'';
  // Only the allowlisted category and the receipt key, which is also the gateway key.
  const category=failed?.category;
  const forwarded=receipt.failure==='propose'&&typeof category==='string'&&WORK_CATEGORIES.has(category)?{category,gatewayKey:key}:{};
  const checks=receipt.checks.map(({name,code})=>({name,code}));
  const failedChecks=receipt.checks.filter(({code})=>code!==0).map(({name,code})=>({name:String(name).replace(/[\p{Cc}\u2028\u2029]+/gu,' ').slice(0,100),code:Number.isInteger(code)?code:null}));
  throw Object.assign(new Error(`project failed in ${receipt.failure} phase${reason}${gateway}, receipt key ${key}${hint}`),{safeDiagnostic:true,failure:receipt.failure,checks,failedChecks,receiptKey:key,...forwarded,attempt:{timing:{...receipt.timing},usage:receipt.usage??null,cleanup:receipt.cleanup===true,mode,key,model:receipt.model??null,called:receipt.called,previous}});
 }
 return receipt;
}
