// Read-only tool inventory and preflight. Only built-in catalog probes are ever executed.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {catalog} from './tool-catalog.mjs';
import {slotIds} from './tool-slots.mjs';
import {entry as scriptEntry} from './tool-entry.mjs';

const INHERITED=['PATHEXT','SystemRoot','SystemDrive','windir','ComSpec','TEMP','TMP','TMPDIR',
 'HOME','USERPROFILE','LOCALAPPDATA','APPDATA','ProgramData','ProgramFiles','ProgramFiles(x86)',
 'NUMBER_OF_PROCESSORS','PROCESSOR_ARCHITECTURE','CARGO_HOME','RUSTUP_HOME','RUSTUP_TOOLCHAIN'];
const OFFLINE={CARGO_NET_OFFLINE:'true',CARGO_TERM_COLOR:'never',RUSTUP_AUTO_INSTALL:'0',
 DOTNET_CLI_TELEMETRY_OPTOUT:'1',DOTNET_NOLOGO:'1',DOTNET_SKIP_FIRST_TIME_EXPERIENCE:'1',
 DOTNET_CLI_WORKLOAD_UPDATE_NOTIFY_DISABLE:'1',DISABLE_AUTOUPDATER:'1',
 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC:'1',NoDefaultCurrentDirectoryInExePath:'1'};
const OVERRIDES={claude:'ZODCHI_CLAUDE_BIN',codex:'ZODCHI_CODEX_BIN'};
// Explicit paths read by scriptEntry. A rejected value must not fall back to PATH.
const SCRIPT_OVERRIDES={eslint:'ZODCHI_TOOL_ESLINT','bsl-language-server':'ZODCHI_TOOL_BSL_LANGUAGE_SERVER'};
const NEVER_SPAWN=new Set(['bsl-analyzer']);
const WINDOWS=process.platform==='win32';
// Platform package and target triple of the native binary shipped by the npm package of Codex.
const CODEX_NPM={x64:['codex-win32-x64','x86_64-pc-windows-msvc'],arm64:['codex-win32-arm64','aarch64-pc-windows-msvc']};

const bare=name=>String(name).toLowerCase().replace(/\.exe$/,'');
const entryOf=id=>Object.hasOwn(catalog,id)?catalog[id]:null;
// A drive-relative Windows path such as a leading single separator is not accepted.
const absolute=value=>path.isAbsolute(value)&&(!WINDOWS||path.parse(value).root.length>1);

function real(value){
 try{return fs.realpathSync(value);}catch{return path.resolve(value);}
}
function within(parent,child){
 const rel=path.relative(parent,child);
 return rel===''||(!path.isAbsolute(rel)&&rel!=='..'&&!rel.startsWith('..'+path.sep));
}
function inProject(dir){
 const cwd=real(process.cwd()),target=real(dir);
 // Home and drive roots are not projects, so only the directory itself is skipped there.
 const broad=path.dirname(cwd)===cwd||within(cwd,real(os.homedir()));
 return broad?path.relative(cwd,target)==='':within(cwd,target);
}
function searchDirs(){
 return (process.env.PATH??'').split(path.delimiter).filter(dir=>absolute(dir)&&!inProject(dir));
}
function isFile(file,executable){
 try{
  if(!fs.statSync(file).isFile())return false;
  if(executable&&!WINDOWS)fs.accessSync(file,fs.constants.X_OK);
  return true;
 }catch{return false;}
}
function isNative(file){
 let handle=null;
 try{
  handle=fs.openSync(file,'r');
  const head=Buffer.alloc(2);
  return fs.readSync(handle,head,0,2,0)===2&&head.toString('latin1')==='MZ';
 }catch{return false;}
 finally{if(handle!==null)fs.closeSync(handle);}
}
// The native binary of an npm installation next to codex.cmd. The wrapper is neither read nor run.
function npmCodex(dir){
 if(!WINDOWS||!Object.hasOwn(CODEX_NPM,process.arch))return null;
 const [platform,triple]=CODEX_NPM[process.arch];
 const base=path.join(dir,'node_modules','@openai','codex','node_modules','@openai',platform,'vendor',triple);
 for(const folder of ['bin','codex']){
  const file=path.join(base,folder,'codex.exe');
  if(isFile(file,true)&&within(real(dir),real(file))&&!inProject(path.dirname(real(file)))&&isNative(file))return {file,native:true};
 }
 return null;
}

// Native executables win over .cmd wrappers across the whole PATH.
export function resolveTool(id,name){
 const key=Object.hasOwn(OVERRIDES,id)?OVERRIDES[id]:null;
 const explicit=key?process.env[key]:undefined;
 if(explicit){
  const valid=absolute(explicit)&&(!WINDOWS||/\.exe$/i.test(explicit))&&isFile(explicit,true);
  return valid?{file:explicit,native:true}:{invalid:key};
 }
 if(!/^[\w.-]+$/.test(name))return null;
 const extensions=!WINDOWS||/\.(exe|cmd)$/i.test(name)?['']:['.exe','.cmd'];
 const dirs=searchDirs();
 // Provider launchers keep their own resolution.
 const script=key?null:scriptEntry(id,dirs);
 if(script)return {...script,native:true};
 const variable=Object.hasOwn(SCRIPT_OVERRIDES,id)?SCRIPT_OVERRIDES[id]:null;
 if(variable&&process.env[variable]!==undefined)return {invalid:variable};
 for(const extension of extensions){
  for(const dir of dirs){
   const file=path.join(dir,name+extension);
   if(isFile(file,true)&&!inProject(path.dirname(real(file)))){
    const vendored=id==='codex'&&/\.cmd$/i.test(file)?npmCodex(dir):null;
    return vendored??{file,native:!/\.(cmd|bat)$/i.test(file)};
   }
  }
 }
 return null;
}

function probeEnv(){
 const env=Object.fromEntries(INHERITED.filter(key=>process.env[key]!==undefined).map(key=>[key,process.env[key]]));
 return {...env,PATH:searchDirs().join(path.delimiter),...OFFLINE};
}

function inspectOne(id,workdir){
 const entry=entryOf(id),name=entry?.exe??id;
 const row=(state,version=null,note=null)=>({
  id,state,version,
  why:entry?.why??'Исполняемый файл из профиля проекта',
  hint:[note,entry?.hint].filter(Boolean).join('. ')||null,
  install:entry?.install?[...entry.install]:null
 });
 const found=resolveTool(id,name);
 if(found?.invalid){
  const expected=found.invalid===SCRIPT_OVERRIDES.eslint?'доверенному файлу eslint/bin/eslint.js':'существующему native исполняемому файлу';
  return row('broken',null,'Переменная '+found.invalid+' должна содержать абсолютный путь к '+expected);
 }
 if(!found)return row('missing',null,'Установите инструмент и добавьте его каталог в PATH абсолютным путём');
 if(!found.native)return row('present',null,'Найден только .cmd, для запуска проверок он не подходит');
 // A fixed JS entry can answer --version even without a catalog probe.
 const probe=entry?.args??(found.file===process.execPath&&found.prefix?.length?['--version']:null);
 if(!entry||probe===null||NEVER_SPAWN.has(id)||NEVER_SPAWN.has(bare(name))){
  return row('present',null,'Проверено только наличие файла, работоспособность не проверялась');
 }
 const result=spawnSync(found.file,[...(found.prefix??[]),...probe],{cwd:workdir(),env:probeEnv(),encoding:'utf8',shell:false,
  windowsHide:true,stdio:['ignore','pipe','pipe'],timeout:15000,killSignal:'SIGKILL',maxBuffer:65536});
 const output=String(result.stdout??'')+'\n'+String(result.stderr??'');
 if(result.error||result.status!==0){
  if(!result.error&&/is not installed|no such (sub)?command|unrecognized subcommand/i.test(output)){
   return row('missing',null,'Компонент не установлен для активного набора инструментов');
  }
  return row('broken',null,'Запрос версии завершился ошибкой или превысил ограничения, переустановите инструмент');
 }
 const version=output.match(/(?<![\d.])\d+\.\d+(?:\.\d+)?(?:-[0-9A-Za-z.]+)?/)?.[0]??null;
 const minimum=entry.minMajor;
 if(version===null){
  return minimum===undefined?row('present',null,'Версию распознать не удалось'):
   row('broken',null,'Версию распознать не удалось, нужна основная версия не ниже '+minimum);
 }
 if(minimum!==undefined&&Number(version.split('.')[0])<minimum){
  return row('old',version,'Обновите инструмент до основной версии '+minimum+' или новее');
 }
 return row('ok',version);
}

export function inspect(ids){
 let directory=null;
 // Probes run in an empty private directory, away from project files.
 const workdir=()=>directory??=fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-probe-'));
 try{
  return ids.map(id=>inspectOne(id,workdir));
 }finally{
  if(directory){
   try{fs.rmSync(directory,{recursive:true,force:true,maxRetries:5,retryDelay:200});}catch{}
  }
 }
}

function cargoCommand(args){
 const valued=new Set(['--color','--config','-Z','-C']);
 for(let index=0;index<args.length;index++){
  const arg=args[index];
  if(valued.has(arg))index++;
  else if(!arg.startsWith('-')&&!arg.startsWith('+'))return arg;
 }
 return null;
}

export function required(profile,provider){
 if(provider!==undefined&&provider!==null&&!Object.hasOwn(OVERRIDES,provider)){
  throw new Error('Неизвестный провайдер, допустимы claude и codex');
 }
 const ids=new Set(['git','node']);
 for(const {argv:[exe,...args]} of profile.checks){
  const id=bare(exe);
  ids.add(id);
  if(id!=='cargo')continue;
  ids.add('rustc');
  const command=cargoCommand(args);
  if(command==='fmt')ids.add('rustfmt');
  if(command==='clippy')ids.add('clippy');
 }
 for(const id of slotIds(profile))ids.add(id);
 if(provider)ids.add(provider);
 return [...ids];
}

const UNAVAILABLE=['missing','broken','old'];

// Shared by doctor profile and preflight so both report the same state.
export function classify(profile,provider,rows){
 // These are started directly without a shell, so a .cmd wrapper is not enough.
 const direct=new Set(['git',...profile.checks.map(check=>bare(check.argv[0]))]);
 if(profile.tools?.lsp)direct.add(profile.tools.lsp);
 if(provider)direct.add(provider);
 return rows.map(row=>{
  if(!direct.has(row.id)||UNAVAILABLE.includes(row.state))return row;
  if(resolveTool(row.id,entryOf(row.id)?.exe??row.id)?.native)return row;
  const override=Object.hasOwn(OVERRIDES,row.id)?' или укажите его в '+OVERRIDES[row.id]:'';
  return {...row,state:'broken',hint:'Нужен native исполняемый файл. Добавьте его в PATH'+override,install:null};
 });
}

export function preflight(profile,provider,inspected=[]){
 const ids=required(profile,provider);
 const known=new Map(inspected.map(row=>[row.id,row]));
 for(const row of inspect(ids.filter(id=>!known.has(id))))known.set(row.id,row);
 const rows=classify(profile,provider,ids.map(id=>known.get(id)));
 const problems=rows.filter(row=>UNAVAILABLE.includes(row.state));
 if(problems.length){
  const lines=problems.map(row=>'- '+row.id+' ('+row.state+'). '+(row.hint??'Проверьте установку инструмента')+
   (row.install?'. Установка только явной командой node scripts/tools.mjs install '+row.id+' --yes':''));
  throw new Error(['Инструменты не готовы, работа автора не начата. Исправьте перечисленное и повторите запуск',...lines].join('\n'));
 }
 return rows;
}
