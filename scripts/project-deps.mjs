// Offline dependency restore for the trusted temporary clone of a project cycle.
import fs from 'node:fs';
import path from 'node:path';
import {spawnSync} from 'node:child_process';

const TIMEOUT=600000;
const INHERITED=['PATHEXT','SystemRoot','SystemDrive','windir','ComSpec','TEMP','TMP','TMPDIR',
 'HOME','USERPROFILE','LOCALAPPDATA','APPDATA','ProgramData','PNPM_HOME','XDG_DATA_HOME','XDG_CACHE_HOME',
 'NUMBER_OF_PROCESSORS','PROCESSOR_ARCHITECTURE'];
const LOCKS=['package-lock.json','npm-shrinkwrap.json','pnpm-lock.yaml','yarn.lock','bun.lock','bun.lockb'];
const MANAGERS={
 npm:{
  locks:['package-lock.json','npm-shrinkwrap.json'],
  cli:['npm','bin','npm-cli.js'],
  args:['ci','--ignore-scripts','--offline','--no-audit','--no-fund','--no-update-notifier']
 },
 pnpm:{
  locks:['pnpm-lock.yaml'],
  cli:['pnpm','bin','pnpm.cjs'],
  args:['install','--frozen-lockfile','--ignore-scripts','--offline','--ignore-pnpmfile',
   '--package-import-method=copy','--config.manage-package-manager-versions=false',
   '--config.package-manager-strict=false','--config.pm-on-fail=ignore','--config.update-notifier=false']
 }
};

const need=(ok,message)=>{if(!ok)throw new Error(message);};
const lstat=file=>fs.lstatSync(file,{throwIfNoEntry:false});
const git=(root,args)=>spawnSync('git',['-C',root,...args],{encoding:'utf8',windowsHide:true,timeout:60000,maxBuffer:16<<20});

const PIN=/^pnpm@((?:0|[1-9]\d{0,5})(?:\.(?:0|[1-9]\d{0,5})){2})(?:\+sha512\.([0-9a-f]{128}))?$/;
const manifest=file=>JSON.parse(fs.readFileSync(file,'utf8').replace(/^\uFEFF/,''));
const inside=(base,file)=>{
 const rel=path.relative(base,file);
 return rel!=='..'&&!rel.startsWith('..'+path.sep)&&!path.isAbsolute(rel);
};

// Reads an existing Corepack cache entry. Corepack itself never runs and nothing is fetched.
function cached(root){
 const field=manifest(path.join(root,'package.json'))?.packageManager;
 const pin=typeof field==='string'?PIN.exec(field):null;
 need(pin,'pnpm CLI not found next to node and package.json has no exact pnpm@x.y.z pin');
 const [,version,hash]=pin;
 const local=process.env.LOCALAPPDATA??'';
 need(path.isAbsolute(local),'pnpm CLI not found next to node and LOCALAPPDATA is not an absolute path');
 const parts=['node','corepack','v1','pnpm',version];
 const clone=fs.realpathSync.native(root);
 const trusted=(...names)=>{
  const full=path.join(local,...parts,...names);
  need(lstat(full)?.isFile(),'pnpm CLI not found next to node and pinned pnpm@'+version+' is incomplete in the Corepack cache');
  const real=fs.realpathSync.native(full);
  const expected=path.join(fs.realpathSync.native(local),...parts,...names);
  need(path.relative(expected,real)===''&&!inside(clone,real),'Corepack cache path is not trusted');
  return real;
 };
 const info=manifest(trusted('package.json'));
 need(info?.name==='pnpm'&&info.version===version,'Corepack cache version does not match the pin');
 need(!hash||manifest(trusted('.corepack'))?.hash==='sha512.'+hash,'Corepack cache hash does not match the pin');
 return trusted('bin','pnpm.cjs');
}

// Package directories of the running Node installation, built from its canonical executable.
function nodeRoots(){
 const dir=path.dirname(fs.realpathSync.native(process.execPath));
 const roots=[path.join(dir,'node_modules')];
 const prefix=path.dirname(dir);
 if(path.basename(dir)==='bin'&&path.dirname(prefix)!==prefix)roots.push(path.join(prefix,'lib','node_modules'));
 if(dir==='/usr/bin')roots.push('/usr/share/nodejs');
 return roots;
}

// Roots stay unresolved below the canonical prefix, so a redirected root cannot widen the trust.
function installed(manager,root){
 const roots=nodeRoots();
 const candidate=roots.map(base=>path.join(base,...MANAGERS[manager].cli)).find(file=>lstat(file));
 if(!candidate)return;
 const real=fs.realpathSync.native(candidate);
 need(fs.statSync(real).isFile()&&roots.some(base=>inside(base,real))&&!inside(fs.realpathSync.native(root),real),
  manager+' CLI path is not trusted');
 return real;
}

function verify(root,spec){
 const listed=git(root,['ls-files','--stage','-z']);
 need(listed.status===0,'git ls-files failed');
 const tracked=new Map(listed.stdout.split('\0').filter(Boolean).map(row=>{
  const tab=row.indexOf('\t');
  return [row.slice(tab+1),row.slice(0,tab)];
 }));
 const regular=file=>/^100(644|755) \S+ 0$/.test(tracked.get(file)??'')&&lstat(path.join(root,file))?.isFile()===true;
 need(regular('package.json'),'package.json must be a tracked regular file');
 const locks=LOCKS.filter(file=>tracked.has(file)||lstat(path.join(root,file)));
 need(locks.length===1&&spec.locks.includes(locks[0])&&regular(locks[0]),'need exactly one matching tracked root lockfile');
 need(!lstat(path.join(root,'.npmrc'))&&![...tracked.keys()].some(file=>file.split('/').at(-1).toLowerCase()==='.npmrc'),'project .npmrc is not allowed');
 need(!lstat(path.join(root,'node_modules')),'node_modules already exists');
 need(git(root,['check-ignore','-q','--','node_modules/probe']).status===0,'node_modules must be ignored');
 if(spec===MANAGERS.pnpm){
  const workspace=path.join(root,'pnpm-workspace.yaml');
  const entry=lstat(workspace);
  need(!entry||entry.isFile()&&!fs.readFileSync(workspace,'utf8').includes('configDependencies'),'pnpm config dependencies are not allowed');
  need(manifest(path.join(root,'package.json'))?.pnpm?.configDependencies===undefined,'pnpm config dependencies are not allowed');
 }
}

// Only listed variables reach the manager. The absent config files hide user and global npmrc.
function environment(root){
 const env=Object.fromEntries(INHERITED.filter(key=>process.env[key]!==undefined).map(key=>[key,process.env[key]]));
 const holder=path.dirname(root);
 const cache=process.env.Z3_NPM_CACHE;
 if(cache!==undefined)need(path.isAbsolute(cache)&&fs.statSync(cache).isDirectory(),'Z3_NPM_CACHE must be an absolute cache directory');
 return {...env,
  ...(cache?{npm_config_cache:cache}:{}),
  PATH:(process.env.PATH??'').split(path.delimiter).filter(dir=>path.isAbsolute(dir)).join(path.delimiter),
  CI:'true',
  GIT_ALLOW_PROTOCOL:'file',
  GIT_TERMINAL_PROMPT:'0',
  npm_config_userconfig:path.join(holder,'absent-user-npmrc'),
  npm_config_globalconfig:path.join(holder,'absent-global-npmrc'),
  npm_config_manage_package_manager_versions:'false',
  pnpm_config_manage_package_manager_versions:'false',
  pnpm_config_pm_on_fail:'ignore'
 };
}

export function restore(manager,root){
 need(Object.hasOwn(MANAGERS,manager),'Z3_PROJECT_DEPS must be npm or pnpm');
 const spec=MANAGERS[manager];
 verify(root,spec);
 const found=installed(manager,root);
 need(found||manager==='pnpm',manager+' CLI not found next to node');
 const cli=found??cached(root);
 const started=Date.now();
 const child=spawnSync(process.execPath,[cli,...spec.args],
  {cwd:root,env:environment(root),shell:false,windowsHide:true,stdio:'ignore',timeout:TIMEOUT,killSignal:'SIGKILL'});
 return {manager,ms:Date.now()-started,code:child.error?null:child.status};
}
