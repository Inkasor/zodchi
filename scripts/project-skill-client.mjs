// Thin adapter over the native plugin CLIs of Codex and Claude. Lifecycle policy belongs to the caller.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {resolveTool} from './tool-doctor.mjs';

const MARKETPLACE='zodchi-local';
const PLUGIN='zodchi@zodchi-local';
const TIMEOUT=60000;
const MAX_BUFFER=1024*1024;
const RELEASE_PLUGIN=['plugins','zodchi'];
const SKILL=['skills','zodchi-brief'];
const CODEX_CACHE=['plugins','cache',MARKETPLACE,'zodchi'];
const VERSION_SEGMENT=/^[0-9A-Za-z][0-9A-Za-z.+-]*$/;
const MAX_DEPTH=8;
const MAX_ENTRIES=1000;
const WINDOWS=process.platform==='win32';
// Only these variables reach the client, so unrelated tokens and keys stay behind.
const INHERITED=['PATH','PATHEXT','SystemRoot','SystemDrive','windir','ComSpec','TEMP','TMP','TMPDIR',
 'HOME','USERPROFILE','LOCALAPPDATA','APPDATA','ProgramData','CODEX_HOME','CLAUDE_CONFIG_DIR'];
const FIXED={DISABLE_AUTOUPDATER:'1',CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC:'1'};

const absolute=value=>typeof value==='string'&&value!==''&&!value.includes('\0')&&path.isAbsolute(value)&&
 (!WINDOWS||path.parse(value).root.length>1);
const record=value=>value!==null&&typeof value==='object'&&!Array.isArray(value);

function childEnv(){
 const env=Object.fromEntries(INHERITED.filter(key=>process.env[key]!==undefined).map(key=>[key,process.env[key]]));
 return {...env,...FIXED};
}

function list(value){
 if(!Array.isArray(value)||!value.every(record))throw new Error('Неожиданный формат списка в ответе CLI');
 return value;
}

function single(items){
 if(items.length>1)throw new Error('Неоднозначный ответ CLI, найдено несколько записей');
 return items[0]??null;
}

// The base and every segment below it must be real directories, the last one of the expected kind.
function entry(base,parts,kind){
 let target=base,stat=fs.lstatSync(target);
 for(const part of parts){
  if(stat.isSymbolicLink()||!stat.isDirectory())throw new Error('Недопустимый элемент пути плагина');
  target=path.join(target,part);
  stat=fs.lstatSync(target);
 }
 if(stat.isSymbolicLink()||!(kind==='dir'?stat.isDirectory():stat.isFile())){
  throw new Error('Недопустимый элемент пути плагина');
 }
 return target;
}

// Relative segments of every .mjs file shipped in the release skill directory.
function releaseScripts(skillDir){
 const scripts=[];
 let count=0;
 function walk(parts){
  if(parts.length>MAX_DEPTH)throw new Error('Слишком глубокий каталог навыка');
  for(const item of fs.readdirSync(path.join(skillDir,...parts),{withFileTypes:true})){
   if(++count>MAX_ENTRIES)throw new Error('Слишком много файлов в каталоге навыка');
   const next=[...parts,item.name];
   const stat=fs.lstatSync(path.join(skillDir,...next));
   if(stat.isDirectory())walk(next);
   else if(!stat.isFile())throw new Error('Недопустимый элемент пути плагина');
   else if(item.name.endsWith('.mjs'))scripts.push(next);
  }
 }
 walk([]);
 return scripts;
}

export function localClient(name,root){
 if(name!=='codex'&&name!=='claude')throw new Error('Неизвестный клиент, допустимы codex и claude');
 if(!absolute(root))throw new Error('Корень пакета должен быть абсолютным путём');
 const found=resolveTool(name,name);
 if(found?.native!==true||found.invalid||found.prefix||!absolute(found.file)||/\.(cmd|bat)$/i.test(found.file)){
  throw new Error('Не найден native исполняемый файл клиента '+name);
 }
 const file=found.file,codex=name==='codex';
 // Claude reports the installed cache location; it is remembered from the last read.
 let installPath=null;

 function pluginRoot(version){
  if(typeof version!=='string'||!VERSION_SEGMENT.test(version))throw new Error('Недопустимая версия плагина');
  const base=codex?process.env.CODEX_HOME||path.join(os.homedir(),'.codex'):installPath;
  if(!absolute(base))throw new Error('Каталог установленного плагина неизвестен');
  return codex?path.join(base,...CODEX_CACHE,version):base;
 }

 // Raw output and system error messages are never copied into thrown errors.
 function run(operation,args){
  const result=spawnSync(file,['plugin',...args],{cwd:root,env:childEnv(),encoding:'utf8',shell:false,
   windowsHide:true,stdio:['ignore','pipe','pipe'],timeout:TIMEOUT,killSignal:'SIGKILL',maxBuffer:MAX_BUFFER});
  if(result.error||result.status!==0){
   const code=result.error?.code;
   const reason=code==='ETIMEDOUT'?'превышено время ожидания':
    code==='ENOBUFS'?'превышен объём вывода':
    result.error?'не удалось выполнить запуск':
    Number.isInteger(result.status)?'код выхода '+result.status:'процесс прерван';
   throw new Error('Команда клиента '+name+' ('+operation+') завершилась ошибкой: '+reason);
  }
  return String(result.stdout??'');
 }

 function json(operation,args){
  const output=run(operation,args);
  try{return JSON.parse(output.trim());}
  catch{throw new Error('Некорректный JSON от клиента '+name+' ('+operation+')');}
 }

 function readSource(){
  const data=json('marketplace list',['marketplace','list','--json']);
  const entries=list(codex?data?.marketplaces:data);
  const match=single(entries.filter(item=>item.name===MARKETPLACE));
  if(!match)return null;
  if(!codex&&match.source!=='directory')throw new Error('Источник '+MARKETPLACE+' не является локальным каталогом');
  const source=codex?match.root:match.path;
  if(!absolute(source))throw new Error('Путь источника '+MARKETPLACE+' не является абсолютным');
  return source;
 }

 function readPlugin(){
  installPath=null;
  const data=json('list',codex?['list','--marketplace',MARKETPLACE,'--json']:['list','--json']);
  const entries=list(codex?data?.installed:data);
  const match=single(entries.filter(item=>codex?item.pluginId===PLUGIN:item.id===PLUGIN&&item.scope==='user'));
  if(!match)return null;
  const {version,enabled}=match;
  if(typeof version!=='string'||version===''||typeof enabled!=='boolean'){
   throw new Error('Неожиданное описание плагина в ответе CLI');
  }
  if(!codex){
   if(!absolute(match.installPath))throw new Error('Путь установки плагина не является абсолютным');
   installPath=match.installPath;
  }
  return {version,enabled};
 }

 return {
  read(){
   installPath=null;
   const source=readSource();
   return {source,plugin:source===null?null:readPlugin()};
  },
  addSource(sourcePath){
   if(!absolute(sourcePath))throw new Error('Источник должен быть абсолютным локальным путём');
   run('marketplace add',['marketplace','add',sourcePath]);
  },
  removeSource(){
   if(!codex)throw new Error('Удаление источника поддерживается только для codex');
   run('marketplace remove',['marketplace','remove',MARKETPLACE,'--json']);
  },
  install(){
   run('install',codex?['add',PLUGIN,'--json']:['install',PLUGIN,'--scope','user','--json']);
  },
  update(){
   run('update',codex?['add',PLUGIN,'--json']:['update',PLUGIN,'--scope','user','--json']);
  },
  // Only reads files; any problem means false, so no paths or system messages escape.
  matches(version){
   try{
    const releaseRoot=path.join(root,...RELEASE_PLUGIN);
    const cacheRoot=pluginRoot(version);
    const releaseSkill=entry(releaseRoot,SKILL,'dir');
    entry(cacheRoot,SKILL,'dir');
    const bytes=(base,parts)=>fs.readFileSync(entry(base,[...SKILL,...parts],'file'));
    // latin1 keeps every byte distinct, only CRLF is normalized.
    const text=base=>bytes(base,['SKILL.md']).toString('latin1').replace(/\r\n/g,'\n');
    if(text(releaseRoot)!==text(cacheRoot))return false;
    return releaseScripts(releaseSkill).every(parts=>bytes(releaseRoot,parts).equals(bytes(cacheRoot,parts)));
   }catch{
    return false;
   }
  }
 };
}
