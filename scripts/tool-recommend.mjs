// Read-only profile recommendation. Runs git only, never project commands, models or writes.
import fs from 'node:fs';
import path from 'node:path';
import {createHash} from 'node:crypto';
import {spawnSync} from 'node:child_process';
import {readProfile} from './project-profile.mjs';
import {drafts as draftProfiles} from './tool-drafts.mjs';

const INHERITED=['PATH','PATHEXT','SystemRoot','SystemDrive','windir','ComSpec','TEMP','TMP','TMPDIR',
 'HOME','USERPROFILE','LOCALAPPDATA','APPDATA','ProgramData','ProgramFiles','ProgramFiles(x86)'];
const PROFILE=/^(config|\.zodchi|\.zodchi\/profiles)\/[^/]+\.json$/;
const SECRET=/(^|\/)(\.env[^/]*|id_rsa[^/]*|secrets?\.[^/]*|[^/]*\.(pem|key|pfx|p12))$/i;
const ARTIFACT=/(^|\/)(\.zodchi|node_modules|dist|obj|target)\//i;

function result(status,notes,extra={}){
 return {status,selected:null,candidates:[],drafts:[],...extra,notes};
}
function findGit(){
 const name=process.platform==='win32'?'git.exe':'git';
 for(const dir of (process.env.PATH??'').split(path.delimiter)){
  if(!path.isAbsolute(dir))continue;
  const full=path.join(dir,name);
  if(fs.existsSync(full)&&fs.statSync(full).isFile())return full;
 }
 return null;
}
function inside(base,file){
 const rel=path.relative(base,file);
 return !(path.isAbsolute(rel)||rel==='..'||rel.startsWith('..'+path.sep));
}
function runGit(exe,cwd,args){
 const env=Object.fromEntries(INHERITED.filter(key=>process.env[key]!==undefined).map(key=>[key,process.env[key]]));
 Object.assign(env,{GIT_OPTIONAL_LOCKS:'0',GIT_NO_LAZY_FETCH:'1',GIT_TERMINAL_PROMPT:'0'});
 return spawnSync(exe,['--no-optional-locks','-c','core.fsmonitor=false',...args],
  {cwd,env,encoding:'utf8',shell:false,windowsHide:true,timeout:60000,maxBuffer:32*1024*1024});
}
function output(exe,cwd,args){
 const run=runGit(exe,cwd,args);
 if(run.error||run.status!==0)throw new Error('git '+args[0]+' failed');
 return run.stdout.split('\0').filter(Boolean);
}
function safe(file){
 return file.length<=240&&/^[\w.-]+(\/[\w.-]+)*$/.test(file)&&
  file.split('/').every(part=>!part.endsWith('.')&&!/^(\.git|con|prn|aux|nul|com\d|lpt\d)(\.|$)/i.test(part));
}
function regular(base,file){
 const parts=file.split('/');
 let current=base;
 try{
  return parts.every((part,index)=>{
   current=path.join(current,part);
   const stat=fs.lstatSync(current);
   return !stat.isSymbolicLink()&&(index<parts.length-1?stat.isDirectory():stat.isFile());
  });
 }catch{return false;}
}
// Tracked, safe, regular, not ignored and free of case collisions. Submodules and symlinks are dropped by mode.
function trackedFiles(exe,base){
 const entries=new Map(),spellings=new Map();
 for(const row of output(exe,base,['ls-files','--stage','-z'])){
  const tab=row.indexOf('\t'),file=row.slice(tab+1),[mode,oid,stage]=row.slice(0,tab).split(' ');
  const parts=file.split('/');
  parts.forEach((_,index)=>{
   const prefix=parts.slice(0,index+1).join('/'),key=prefix.toLowerCase();
   spellings.set(key,(spellings.get(key)??new Set()).add(prefix));
  });
  if(stage==='0'&&(mode==='100644'||mode==='100755'))entries.set(file,oid);
 }
 const ignored=new Set(output(exe,base,['ls-files','-z','--cached','--ignored','--exclude-standard']));
 let skipped=0;
 for(const file of [...entries.keys()]){
  const parts=file.split('/');
  const keep=!ignored.has(file)&&!SECRET.test(file)&&safe(file)&&
   parts.every((_,index)=>spellings.get(parts.slice(0,index+1).join('/').toLowerCase()).size===1)&&
   regular(base,file);
  if(!keep){entries.delete(file);skipped++;}
 }
 return {entries,skipped};
}
// Cheap shape test so that ordinary JSON in config is not reported as a broken profile.
function looksLikeProfile(file){
 try{
  if(fs.statSync(file).size>65536)return false;
  const value=JSON.parse(fs.readFileSync(file,'utf8'));
  return value?.version===1&&Array.isArray(value.files)&&Array.isArray(value.checks);
 }catch{return false;}
}
// Compares raw blob hashes so that no repository filter is ever run. CRLF checkouts are accepted.
function unchanged(file,oid){
 const data=fs.readFileSync(file);
 const hash=buffer=>createHash(oid.length===64?'sha256':'sha1')
  .update(`blob ${buffer.length}\0`).update(buffer).digest('hex');
 return hash(data)===oid||hash(Buffer.from(data.toString('latin1').replace(/\r\n/g,'\n'),'latin1'))===oid;
}

// Tentative guess from root entry names only. Reads no file content and drafts no commands.
function markerKinds(base){
 const entries=fs.readdirSync(base,{withFileTypes:true});
 const files=entries.filter(item=>item.isFile()).map(item=>item.name);
 const dirs=new Set(entries.filter(item=>item.isDirectory()).map(item=>item.name));
 const unity=dirs.has('Assets')&&dirs.has('ProjectSettings');
 const typescript=files.includes('tsconfig.json');
 return [
  ['unity','Unity',unity],
  ['typescript','TypeScript',typescript],
  ['javascript','JavaScript',!typescript&&files.includes('package.json')],
  ['rust','Rust',files.includes('Cargo.toml')],
  ['dotnet','.NET',!unity&&files.some(name=>/\.(sln|slnx|csproj|fsproj|vbproj)$/i.test(name))],
  ['bsl','1C',files.includes('Configuration.xml')],
 ].filter(([,,found])=>found);
}

export function recommend(root){
 if(typeof root!=='string'||!path.isAbsolute(root))throw new Error('root must be absolute');
 const base=fs.realpathSync(root);
 if(!fs.existsSync(path.join(base,'.git'))){
  let dir=base,nested=false;
  while(!nested&&path.dirname(dir)!==dir){
   dir=path.dirname(dir);
   nested=fs.existsSync(path.join(dir,'.git'));
  }
  return result('unknown',[nested?'Запустите команду из корня репозитория':
   'Git-репозиторий не найден. Выполните git init и сделайте первый коммит']);
 }
 const exe=findGit();
 if(!exe)return result('unknown',['Git не найден в PATH']);
 if(inside(base,exe)||inside(base,fs.realpathSync(exe)))
  return result('unknown',['Git из PATH находится внутри проекта и не будет запущен']);
 const prefix=runGit(exe,base,['rev-parse','--show-prefix']);
 if(prefix.error||prefix.status!==0)return result('unknown',['Git не смог прочитать репозиторий']);
 if(prefix.stdout.trim()!=='')return result('unknown',['Запустите команду из корня репозитория']);
 const head=runGit(exe,base,['rev-parse','--verify','--quiet','HEAD^{commit}']);
 if(head.error||head.status!==0){
  const found=markerKinds(base),notes=['В репозитории нет доступного коммита. Сделайте первый коммит'];
  if(found.length)notes.push('Предварительный тип проекта по именам в корне '+found.map(([,label])=>label).join(', '));
  return result('unknown',notes,{tentativeKinds:found.map(([kind])=>kind)});
 }

 const {entries,skipped}=trackedFiles(exe,base);
 const committed=new Map(output(exe,base,['ls-tree','-r','-z','HEAD','--','config','.zodchi']).map(row=>{
  const tab=row.indexOf('\t');
  return [row.slice(tab+1),row.slice(0,tab).split(' ')[2]];
 }));
 const notes=[],candidates=[];
 if(skipped)notes.push('Пропущено небезопасных, игнорируемых или недоступных файлов '+skipped);
 for(const file of [...entries.keys()].filter(item=>PROFILE.test(item)).sort()){
  const full=path.join(base,file);
  if(!looksLikeProfile(full)){
   if(file.startsWith('.zodchi/'))notes.push('Файл не распознан как профиль '+file);
   continue;
  }
  let profile;
  try{profile=readProfile(base,file);}
  catch{
   notes.push('Пропущен недопустимый профиль '+file);
   continue;
  }
  const oid=entries.get(file);
  const clean=committed.get(file)===oid&&unchanged(full,oid);
  if(!clean)notes.push('Профиль изменён после последнего коммита '+file);
  candidates.push({path:file,name:profile.name,score:clean?1:0});
 }

 if(candidates.length===1&&candidates[0].score===1)
  return result('selected',notes,{selected:candidates[0].path,candidates});
 if(candidates.length){
  notes.push('Выберите профиль вручную');
  return result('choose',notes,{candidates});
 }
 const inputs=[...entries.keys()].filter(file=>!ARTIFACT.test(file)).sort();
 const proposed=draftProfiles(inputs);
 const js=proposed.find(d=>d.profile.name==='javascript-root');
 if(js){
  const hint=directTests(base,entries);
  if(hint){
   const focused=draftProfiles(['package.json',hint.file]).find(d=>d.profile.name===js.profile.name);
   if(focused){js.profile=focused.profile;js.testHint=hint;}
  }
 }
 if(proposed.length){
  notes.push('Черновики не сохранены и не выполнялись. Проверьте их перед использованием');
  return result('draft',notes,{drafts:proposed});
 }
 notes.push('Тип проекта не определён');
 return result('unknown',notes);
}

// Only report evidence. Never promote commands from package.json into executable checks.
function directTests(base,entries){
 const read=file=>{
  if(!entries.has(file)||/secret|credential|passw|api[_-]?key|private[_-]?key/i.test(file))return '';
  const full=path.join(base,file);
  return fs.statSync(full).size<=65536?fs.readFileSync(full,'utf8'):'';
 };
 try{
  const test=JSON.parse(read('package.json')).scripts?.test;
  if(typeof test!=='string')return;
  const tests=new Set(test.split('&&').map(s=>s.trim().match(/^node ((?:checks|tests?)\/[\w-]+\.[cm]?js)$/)?.[1]).filter(Boolean));
  const hits=new Map(),bindings=new Map();
  for(const file of [...tests].slice(0,24)){
   const body=read(file);
   if(!/from\s+['"]node:(?:assert|test)\b/.test(body))continue;
   for(const [,names,src] of body.matchAll(/^[ \t]*import[ \t]+([^;'"/\n]+?)[ \t]+from[ \t]+['"]\.\.\/(src\/[\w-]+\.[cm]?js)['"]/gm)){
    if(!entries.has(src))continue;
    if(!hits.has(src))hits.set(src,new Set());
    if(!hits.get(src).has(file))bindings.set(src,(bindings.get(src)||0)+names.split(',').length);
    hits.get(src).add(file);
   }
  }
  const best=[...hits].sort((a,b)=>b[1].size-a[1].size||bindings.get(b[0])-bindings.get(a[0]))[0];
  if(!best)return;
  return {file:best[0],tests:[...best[1]],executed:false};
 }catch{return;}
}
