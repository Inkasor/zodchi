// Tracked project profile and its fixed checks. Trusted local repositories only.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {validateSlots} from './tool-slots.mjs';
import {entry as scriptEntry} from './tool-entry.mjs';

const INHERITED=['PATH','PATHEXT','SystemRoot','SystemDrive','windir','ComSpec','TEMP','TMP','TMPDIR',
 'HOME','USERPROFILE','LOCALAPPDATA','APPDATA','ProgramData','ProgramFiles','ProgramFiles(x86)',
 'NUMBER_OF_PROCESSORS','PROCESSOR_ARCHITECTURE','CARGO_HOME','RUSTUP_HOME','RUSTUP_TOOLCHAIN','INCLUDE','LIB','LIBPATH'];
const TAIL=8000;
const SLOTS=['build','format','analysis','lint','lsp','test'];

function need(ok,message){if(!ok)throw new Error(message);}
function cleanEnv(){
 return Object.fromEntries(INHERITED.filter(key=>process.env[key]!==undefined).map(key=>[key,process.env[key]]));
}
// Resolve from absolute PATH entries only, never implicitly from the repository directory.
function locate(name){
 const file=process.platform==='win32'&&!/\.exe$/i.test(name)?name+'.exe':name;
 for(const dir of (process.env.PATH??'').split(path.delimiter)){
  if(!path.isAbsolute(dir))continue;
  const full=path.join(dir,file);
  if(fs.existsSync(full)&&fs.statSync(full).isFile())return full;
 }
 throw new Error('executable not found on PATH '+name);
}
// Fixed JS entries are looked up outside the repository, everything else is located as before.
function command(root,name,args){
 const dirs=(process.env.PATH??'').split(path.delimiter).filter(dir=>{
  if(!path.isAbsolute(dir))return false;
  try{
   const rel=path.relative(root,fs.realpathSync(dir));
   return path.isAbsolute(rel)||rel==='..'||rel.startsWith('..'+path.sep);
  }catch{return false;}
 });
 const script=scriptEntry(name.toLowerCase().replace(/\.exe$/,''),dirs);
 return script?{file:script.file,args:[...script.prefix,...args]}:{file:locate(name),args};
}
function repository(root){
 need(typeof root==='string'&&path.isAbsolute(root),'root must be absolute');
 return fs.realpathSync(root);
}

// Parts hold Unicode letters, numbers, marks, "_", ".", "-" and inner spaces.
// Windows also reserves device names with superscript digits or spaces before the extension.
export function isSafePath(value){
 return typeof value==='string'&&value.length<=240&&value.split('/').every(part=>
  /^[\p{L}\p{N}\p{M}_. -]+$/u.test(part)&&!/^[ -]|[ .]$/.test(part)&&
  !/^(\.git|(con|prn|aux|nul|com[\d¹²³]|lpt[\d¹²³]) *)(\.|$)/i.test(part));
}
// Comparison only: never use the key as a real Git or file system name. Normalize after lowercasing.
export function pathKey(value){return value.toLowerCase().normalize('NFC');}
function safePath(value){
 need(isSafePath(value),'unsafe path '+String(value).slice(0,240));
}
function exact(value,keys,what){
 need(value!==null&&typeof value==='object'&&!Array.isArray(value)&&Object.keys(value).length===keys.length&&
  keys.every(key=>Object.hasOwn(value,key)),'invalid '+what+' keys');
}
function list(value,max,what){
 need(Array.isArray(value)&&value.length>0&&value.length<=max,'invalid '+what+' list');
 return value;
}
function label(value,what){need(typeof value==='string'&&/^[a-z0-9][a-z0-9-]{0,63}$/.test(value),'invalid '+what+' name');}
function unique(values,what){need(new Set(values).size===values.length,'duplicate '+what);}

const optional=(value,key)=>value!==null&&typeof value==='object'&&Object.hasOwn(value,key)?[key]:[];

function validate(profile){
 exact(profile,['version','name','files','checks',...optional(profile,'tools'),...optional(profile,'create'),...optional(profile,'purpose')],'profile');
 // The purpose becomes one line of every model request, so it is never repaired here.
 if(Object.hasOwn(profile,'purpose'))need(typeof profile.purpose==='string'&&profile.purpose.length>0&&
  profile.purpose===profile.purpose.trim()&&!/[\p{Cc}\u2028\u2029]/u.test(profile.purpose),'invalid purpose');
 need(profile.version===1,'unsupported profile version');
 label(profile.name,'profile');
 list(profile.files,64,'files').forEach(safePath);
 if(Object.hasOwn(profile,'create'))list(profile.create,64,'create').forEach(safePath);
 unique([...profile.files,...(profile.create??[])].map(pathKey),'file');
 if(Object.hasOwn(profile,'tools'))need(profile.tools!==null&&typeof profile.tools==='object'&&!Array.isArray(profile.tools)&&
  Object.entries(profile.tools).every(([slot,id])=>SLOTS.includes(slot)&&typeof id==='string'&&id.length>0),'invalid tools');
 for(const check of list(profile.checks,16,'checks')){
  exact(check,['name','argv','timeoutMs',...optional(check,'slot')],'check');
  label(check.name,'check');
  if(Object.hasOwn(check,'slot'))need(SLOTS.includes(check.slot)&&check.slot!=='lsp'&&
   Object.hasOwn(profile.tools??{},check.slot),'invalid check slot');
  need(list(check.argv,64,'argv').every(arg=>typeof arg==='string'&&arg.length>0&&arg.length<=1000&&!arg.includes('\0')),'invalid argument');
  need(/^[\w-]+(\.exe)?$/i.test(check.argv[0]),'executable must be a bare name');
  need(Number.isInteger(check.timeoutMs)&&check.timeoutMs>=1000&&check.timeoutMs<=1800000,'invalid timeoutMs');
 }
 unique(profile.checks.map(check=>check.name),'check name');
 return validateSlots(profile);
}

// JSON.parse silently keeps the last duplicate key, so reject duplicates after syntax validation.
function parseStrict(text){
 const value=JSON.parse(text),stack=[];
 const tokens=text.match(/"(?:\\.|[^"\\])*"|[{}[\]:]/g)??[];
 tokens.forEach((token,index)=>{
  if(token==='{'||token==='[')stack.push(new Set());
  else if(token==='}'||token===']')stack.pop();
  else if(tokens[index+1]===':'){
   const key=JSON.parse(token),seen=stack.at(-1);
   need(!seen.has(key),'duplicate JSON key');
   seen.add(key);
  }
 });
 return value;
}

function git(root,args){
 const result=spawnSync(locate('git'),['-c','core.fsmonitor=false',...args],
  {cwd:root,env:cleanEnv(),encoding:'utf8',shell:false,windowsHide:true,timeout:60000,maxBuffer:32*1024*1024});
 need(!result.error&&result.status===0,'git '+args[0]+' failed '+String(result.error?.message??result.stderr).slice(-TAIL));
 return result.stdout;
}
function readIndex(root){
 need(git(root,['rev-parse','--show-prefix']).trim()==='','root must be the repository top level');
 const files=new Map(),spellings=new Map();
 for(const row of git(root,['ls-files','--stage','-z']).split('\0').filter(Boolean)){
  const tab=row.indexOf('\t'),file=row.slice(tab+1),[mode,,stage]=row.slice(0,tab).split(' ');
  files.set(file,stage==='0'&&(mode==='100644'||mode==='100755'));
  const parts=file.split('/');
  parts.forEach((_,index)=>{
   const prefix=parts.slice(0,index+1).join('/'),key=pathKey(prefix);
   spellings.set(key,(spellings.get(key)??new Set()).add(prefix));
  });
 }
 return {files,spellings};
}
export function verifyTracked(root,paths){
 const {files,spellings}=readIndex(root);
 for(const file of paths){
  need(files.get(file)===true,'not a tracked regular file '+file);
  const parts=file.split('/');
  let current=root;
  parts.forEach((part,index)=>{
   need(spellings.get(pathKey(parts.slice(0,index+1).join('/'))).size===1,'case collision '+file);
   current=path.join(current,part);
   const stat=fs.lstatSync(current);
   need(!stat.isSymbolicLink()&&(index<parts.length-1?stat.isDirectory():stat.isFile()),'symlink or wrong file type '+file);
  });
 }
}

// New files must be absent from disk and index, nonignored, under existing real directories.
export function verifyAbsent(root,paths){
 const {files,spellings}=readIndex(root);
 for(const file of paths){
  safePath(file);
  const parts=file.split('/');
  let current=root;
  parts.forEach((part,index)=>{
   const last=index===parts.length-1,prefix=parts.slice(0,index+1).join('/');
   const known=[...spellings.get(pathKey(prefix))??[]];
   need(last?!known.length:known.length===1&&!files.has(prefix)&&known[0]===prefix,'missing tracked parent or index collision '+file);
   const same=fs.readdirSync(current).filter(name=>pathKey(name)===pathKey(part));
   need(last?!same.length:same.length===1&&same[0]===part,'existing file or missing or aliased parent '+file);
   current=path.join(current,part);
   if(last)return;
   const stat=fs.lstatSync(current);
   need(!stat.isSymbolicLink()&&stat.isDirectory()&&!fs.existsSync(path.join(current,'.git')),'unsafe parent '+file);
  });
  // safePath above excludes pathspec magic and globs, so git takes the name literally.
  const ignored=spawnSync(locate('git'),['-c','core.fsmonitor=false','check-ignore','-q','--',file],
   {cwd:root,env:cleanEnv(),shell:false,windowsHide:true,timeout:60000});
  need(!ignored.error&&ignored.status===1,'ignored or unverifiable new file '+file);
 }
}

export function readProfile(root,relativePath){
 const base=repository(root);
 safePath(relativePath);
 verifyTracked(base,[relativePath]);
 const file=path.join(base,relativePath);
 need(fs.statSync(file).size<=65536,'profile too large');
 const text=new TextDecoder('utf-8',{fatal:true,ignoreBOM:true}).decode(fs.readFileSync(file));
 const profile=validate(parseStrict(text));
 need(![...profile.files,...(profile.create??[])].some(item=>pathKey(item)===pathKey(relativePath)),'profile cannot be editable');
 verifyTracked(base,profile.files);
 if(profile.create){
  const {files}=readIndex(base);
  // A used creation slot never grants permission to read or edit that file.
  verifyTracked(base,profile.create.filter(file=>files.has(file)));
  profile.create=profile.create.filter(file=>!files.has(file));
  if(profile.create.length)verifyAbsent(base,profile.create);
  else delete profile.create;
 }
 return profile;
}

export function runChecks(root,profile,onCheck){
 const cwd=repository(root);
 validate(profile);
 const target=fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-target-'));
 const env={...cleanEnv(),CARGO_TARGET_DIR:target,CARGO_TERM_COLOR:'never',CARGO_NET_OFFLINE:'true'};
 try{
  return profile.checks.map(({name,slot,argv:[exe,...args],timeoutMs})=>{
   const started=Date.now();
   const report=code=>{
    const row={name,...(slot?{slot}:{}),ms:Date.now()-started,code};
    onCheck?.({...row});
    return row;
   };
   let result;
   try{
    const run=command(cwd,exe,args);
    result=spawnSync(run.file,run.args,{cwd,env,shell:false,windowsHide:true,stdio:['ignore','pipe','pipe'],
     timeout:timeoutMs,killSignal:'SIGKILL',maxBuffer:16*1024*1024});
   }catch(error){
    report(null);
    throw error;
   }
   if(result.error||result.status!==0){
    report(result.error?null:result.status);
    const reason=result.error?.code??result.signal??'exit '+result.status;
    const output=[result.stdout,result.stderr].map(stream=>String(stream??'').slice(-TAIL/2)).join('\n');
    throw new Error(`check ${name} failed (${reason})\n${output}`);
   }
   return report(0);
  });
 }finally{
  // A locked temporary file must not replace the result of the checks.
  try{fs.rmSync(target,{recursive:true,force:true,maxRetries:5,retryDelay:200});}catch{}
 }
}
