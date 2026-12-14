// Run from the trusted project root on Windows. Use explicit tool paths.
import fs from 'node:fs';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import assert from 'node:assert/strict';
import {fileURLToPath} from 'node:url';
if(process.argv[2]==='project'){
 try{
  const names=Object.keys(process.env).filter(name=>/^GIT_CONFIG_/i.test(name));
  if(names.length){
   const raw=process.env.GIT_CONFIG_COUNT??'',count=Number(raw),refusal='unsupported GIT_CONFIG environment';
   assert(/^(0|[1-9]\d*)$/.test(raw)&&names.length===count*2+1&&names.includes('GIT_CONFIG_COUNT'),refusal);
   for(let i=0;i<count;i++)assert(names.includes('GIT_CONFIG_KEY_'+i)&&names.includes('GIT_CONFIG_VALUE_'+i)&&/^(credential|http)\../.test(process.env['GIT_CONFIG_KEY_'+i]),refusal);
   for(const name of names)delete process.env[name];
  }
  const {project}=await import('./project-cycle.mjs');
  if(process.argv[3]==='staged'||process.argv[3]==='work'){
   // Older installed launchers set these defaults only for run.
   const module=fileURLToPath(import.meta.url),scripts=path.dirname(module),root=path.dirname(scripts);
   if(process.platform==='win32'&&/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(path.basename(root)))try{
    const bin=path.join(root,'bin'),roles=path.join(root,'roles'),gateway=path.join(bin,'zodchi-gateway.exe');
    // lstat does not follow symlinks or junctions, so linked entries fail these checks.
    if([root,scripts,bin,roles].every(item=>fs.lstatSync(item).isDirectory())&&
       [module,path.join(root,'release.json'),gateway].every(item=>fs.lstatSync(item).isFile())&&
       fs.readdirSync(roles,{withFileTypes:true}).every(entry=>!entry.isSymbolicLink())){
     process.env.Z3_GATEWAY??=gateway;
     process.env.ZODCHI_ROLES??=roles;
    }
   }catch{ /* Incomplete or unreadable packages get no defaults. */ }
   const {staged}=await import('./project-staged.mjs');
   if(process.argv[3]==='work'){
    const {parseWork}=await import('./project-work.mjs');
    const raw=process.argv.slice(4);
    // Only a single flag after PROFILE GOAL is taken; anything else is left for parseWork to refuse.
    const flags=raw.flatMap((value,i)=>i>=2&&value==='--trust-here'?[i]:[]),trustHere=flags.length===1;
    const parsed=parseWork(trustHere?raw.filter((value,i)=>i!==flags[0]):raw);
    const args=[...parsed.args],{work}=parsed;
    // Trust lasts for this process only; an existing trusted root is never replaced.
    if(trustHere&&!process.env.Z3_TRUSTED_ROOT)process.env.Z3_TRUSTED_ROOT=fs.realpathSync.native('.');
    if(args[0]==='auto'){
     const {recommend}=await import('./tool-recommend.mjs');
     const choice=await recommend(process.cwd());
     if(choice?.status!=='selected'||typeof choice.selected!=='string'||!choice.selected)
      throw new Error('auto profile is not selected: run onboard and choose a tracked profile; a draft cannot be used');
     args[0]=choice.selected;
    }
    await staged(args,project,work,parsed.approval,parsed.brief===true);
   }else await staged(process.argv.slice(4),project);
  }else if(process.argv[3]==='report'){
   const {reportInput}=await import('./project-history.mjs');
   const {summary}=await import('./project-report.mjs');
   const {version}=await import('./project-guide.mjs');
   const data=reportInput(process.argv.slice(4));
   fs.writeSync(1,JSON.stringify({reportVersion:1,readerVersion:version(),os:process.platform,arch:process.arch,node:process.versions.node,...summary(data)})+'\n');
  }else if(process.argv[3]==='history'){
   const {history}=await import('./project-history.mjs');
   await history(process.argv.slice(4));
  }else if(process.argv[3]==='preset'&&process.argv.length===4){
   const {selectionInfo}=await import('./project-role.mjs');
   process.stdout.write(JSON.stringify(await selectionInfo())+'\n');
  }else if(process.argv[3]==='skills'){
   if(process.argv.length!==6||process.argv[4]!=='sync'||!['codex','claude'].includes(process.argv[5]))
    throw new Error('usage project skills sync codex|claude');
   const {syncInstalled}=await import('./project-skills.mjs');
   await syncInstalled([process.argv[5]]);
  }else if(process.argv[3]==='guide'){
   const {guide}=await import('./project-guide.mjs');
   fs.writeSync(1,JSON.stringify(guide(process.argv.slice(4)))+'\n');
  }else project(process.argv.slice(3));
 }catch(error){
  console.error(error instanceof Error?error.message:String(error));
  process.exit(1);
 }
 process.exit(process.exitCode??0);
}
const cwd=fs.realpathSync('.');
assert(process.platform==='win32'&&cwd===fs.realpathSync(path.join(path.dirname(fileURLToPath(import.meta.url)),'..')));
assert(process.env.Z3_TRUSTED_ROOT && fs.realpathSync(process.env.Z3_TRUSTED_ROOT)===cwd,'set Z3_TRUSTED_ROOT');
const args=process.argv.slice(2);
assert(['start','resume','status','retry'].includes(args[0]),'expected start <level> <goal> [attachments], resume last, retry last or status');
function call(exe,argv,env=process.env){
 const child=spawnSync(exe,argv,{env,windowsHide:true,stdio:'inherit'});
 if(child.status!==0)process.exit(child.status??2);
}
const exe='target/zodchi-controller.exe';
if(args[0]==='start'){
 for(const key of ['Z3_GATEWAY','Z3_RUSTFMT','Z3_GREP','ZODCHI_DENYLIST']){
  const value=process.env[key];assert(value&&path.isAbsolute(value)&&fs.statSync(value).isFile(),'missing '+key);
 }
 call('git',['diff','--quiet','HEAD','--']);
 call('cargo',['build','--manifest-path','engine/Cargo.toml','--target-dir','target','--locked','--offline','--bins']);
 fs.copyFileSync('target/debug/zodchi.exe',exe);
}
// Status may use the built binary before the first start. Resume and retry need the saved controller.
const program=args[0]==='status'&&!fs.existsSync(exe)?'target/debug/zodchi.exe':exe;
call(path.resolve(program),args,{...process.env,Z3_NODE:process.execPath});
