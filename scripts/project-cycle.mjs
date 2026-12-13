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

const usage='usage project check PROFILE | apply PROFILE PATCH [--commit] | run PROFILE GOAL [--retry KEY] [--commit | --save-patch OUT]';
const need=(ok,message)=>{if(!ok)throw new Error(message);};
const sha=data=>createHash('sha256').update(data).digest('hex');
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

export function project(args,{silent=false}={}){
 let retry;
 if(args[0]==='run'&&args[3]==='--retry'){
  retry=args[4];
  need(retry,usage);
  args=[...args.slice(0,3),...args.slice(5)];
 }
 const [mode,profilePath,inputPath,flag,outPath]=args;
 const commit=flag==='--commit';
 const savePatch=mode==='run'&&flag==='--save-patch';
 need(mode==='check'?args.length===2:(mode==='apply'||mode==='run')&&(args.length===3||(args.length===4&&commit)||(args.length===5&&savePatch)),usage);
 need(args.slice(1,3).every(value=>value&&!value.startsWith('-')),usage);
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

 const store=path.join(git(root,'rev-parse','--absolute-git-dir').trim(),'zodchi-project');
 fs.mkdirSync(store,{recursive:true,mode:0o700});
 need(fs.lstatSync(store).isDirectory(),'receipt store must be a directory');
 const key=Date.now().toString(36)+'-'+randomUUID();
 const receipt={version:1,key,mode,commitRequested:commit,phase:'start',profile:profile.name,profileHash:textHash(profileFile),base,model:null,checks:[],slots:{},tools:[],files:[],commit:null,failure:null};
 const receiptFile=path.join(store,key+'.json');
 const save=()=>{
  fs.writeFileSync(receiptFile+'.tmp',JSON.stringify(receipt)+'\n',{mode:0o600});
  fs.renameSync(receiptFile+'.tmp',receiptFile);
 };
 const log=phase=>{receipt.phase=phase;save();};

 let holder,owner,failed,patchData,selection;
 try{
  log('input');
  let input=mode==='check'?null:readText(inputPath);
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
  const temp=fs.realpathSync.native(os.tmpdir());
  need(!inside(root,temp),'temporary directory must be outside the repository');
  holder=fs.mkdtempSync(path.join(temp,'zodchi-project-'));
  owner=fs.lstatSync(holder);
  const clone=path.join(holder,'clone');
  need(prepare(root,clone)===base,'HEAD changed during prepare');
  need(textHash(path.join(clone,profileName))===receipt.profileHash,'profile differs from HEAD');
  profile=readProfile(clone,profileName);
  receipt.profile=profile.name;
  receipt.slots={...profile.tools};
  const create=profile.create??[];
  absent(root,create);
  absent(clone,create);
  save();

  log('preflight');
  const chosen=selection?.provider??process.env.Z3_PROVIDER;
  const provider=mode==='run'&&['claude','codex'].includes(chosen)?chosen:undefined;
  receipt.tools=classify(profile,provider,inspect(required(profile,provider)));
  save();
  preflight(profile,provider,receipt.tools);

  const manager=process.env.Z3_PROJECT_DEPS;
  if(manager!==undefined){
   log('dependencies');
   need(deps,'dependency module was not loaded');
   const before=snapshot(clone,create);
   receipt.dependencies=deps.restore(manager,clone);
   save();
   need(receipt.dependencies.code===0,'dependency restore failed');
   need(snapshot(clone,create)===before,'dependency restore altered candidate source');
   unchanged(root,base);
  }

  let names;
  if(profile.tools?.lsp){
   log('navigation');
   const before=snapshot(clone,create);
   const started=Date.now();
   const found=symbols(clone,profile);
   const ms=Date.now()-started;
   need(snapshot(clone,create)===before,'navigation altered candidate source');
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
    patch=propose(clone,profile,input,key,author,root,names,selection);
    receipt.usage=modelUsage(root,key,process.env.Z3_GATEWAY);
    unchanged(clone,base);
    unchanged(root,base);
    if(savePatch){
     patchData=Buffer.from(JSON.stringify({version:1,base,profileHash:receipt.profileHash,patch,hash:sha(JSON.stringify(patch))})+'\n');
     need(patchData.length<=1<<20,'patch exceeds 1 MiB');
    }
   }else{
    log('patch');
    patch=JSON.parse(input);
    if(patch?.version===1){
     need(patch.base===base&&patch.profileHash===receipt.profileHash,'saved patch base or profile changed');
     need(patch.patch&&sha(JSON.stringify(patch.patch))===patch.hash,'saved patch hash mismatch');
     patch=patch.patch;
    }
   }
   log('edit');
   changed=edit(clone,profile,patch);
   need(Array.isArray(changed)&&changed.length>0&&changed.every(file=>(profile.files.includes(file)||create.includes(file))&&file!==profileName),'patch changed no files or a forbidden file');
   receipt.files=changed.map(file=>({file,before:hash(path.join(root,file)),after:hash(path.join(clone,file))}));
  }

  log('checks');
  const candidate=snapshot(clone,create);
  runChecks(clone,profile,row=>{
   receipt.checks.push(row);
   save();
  });
  need(snapshot(clone,create)===candidate,'checks altered candidate source');
  log('verify');
  unchanged(root,base);

  if(mode!=='check'){
   log('land');
   locked(store,()=>{
    unchanged(root,base);
    receipt.commit=land(root,clone,base,changed,commit,create);
    if(commit){
     need(receipt.commit!==base&&receipt.commit===head(root)&&status(root)==='','landing result mismatch');
    }else{
     need(receipt.commit===null,'dry run returned a commit');
     unchanged(root,base);
    }
   });
  }
 }catch(error){
  failed=error;
  receipt.failure=receipt.phase;
  if(commit){
   try{receipt.headMoved=head(root)!==base;}catch{receipt.headMoved=null;}
  }
 }

 if(holder){
  try{
   cleanup(holder,owner);
   receipt.cleanup=true;
  }catch{
   receipt.cleanup=false;
   receipt.failure??='cleanup';
   failed??=new Error('temporary directory cleanup failed');
  }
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
 try{save();}
 catch(error){
  failed??=error;
  receipt.ok=false;
  receipt.failure??='receipt';
 }
 if(!silent)fs.writeSync(1,JSON.stringify(receipt)+'\n');
 if(failed){
  if(!silent)throw failed;
  // A silent caller gets no receipt, so report only values produced by this module.
  const hint=receipt.failure==='dependencies'?'; check the offline dependency cache (Z3_NPM_CACHE for npm)':'';
  throw Object.assign(new Error(`project failed in ${receipt.failure} phase, receipt key ${key}${hint}`),{safeDiagnostic:true});
 }
 return receipt;
}
