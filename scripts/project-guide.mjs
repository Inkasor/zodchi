// Read-only project guide: it runs no project commands, writes nothing, calls no models and grants no trust.
import fs from 'node:fs';
import {spawnSync} from 'node:child_process';
import {selectionInfo} from './project-role.mjs';
import {onboarding, safeTestPath} from './tool-onboard.mjs';
import {recentSessions} from './project-history.mjs';

// Control characters, absolute paths and parent references never leave the program.
const UNSAFE=/\p{Cc}|[A-Za-z]:[\\/]|(?:^|[\s"'`(=])[\\/~]|(?:^|[\s\\/])\.\.(?:[\\/\s]|$)/u;
const safe=value=>typeof value==='string'&&value.length>0&&value.length<=300&&!UNSAFE.test(value)?value:null;
const list=value=>Array.isArray(value)?value.map(safe).filter(Boolean):[];

// A draft profile is offered for review only within this narrow subset.
const PROFILE_NAME=/^[a-z][a-z0-9-]{0,63}$/;
const CHECK_NAME=/^[a-z][a-z0-9-]{0,31}$/;
const MAX_FILES=8,MAX_CHECKS=16,MAX_BYTES=8192,TIMEOUT_MIN=1000,TIMEOUT_MAX=600000;
const plain=value=>value!==null&&typeof value==='object'&&!Array.isArray(value);
const only=(value,keys)=>Object.keys(value).every(key=>keys.includes(key));
const jsPath=value=>typeof value==='string'&&value.length<=200&&safeTestPath(value)&&safe(value)!==null;
const sized=(value,max)=>Array.isArray(value)&&value.length>0&&value.length<=max;

// Rebuilds the profile from known keys only. Any deviation yields null.
function suggestedProfile(data){
 const raw=data.suggestedProfile;
 if(!data.ok||data.status!=='draft'||!plain(raw)||!only(raw,['name','version','files','checks','tools','create']))return null;
 const {name,version,files,checks,tools,create}=raw;
 if(version!==1||typeof name!=='string'||!PROFILE_NAME.test(name))return null;
 if(create!==undefined&&!(Array.isArray(create)&&create.length===0))return null;
 if(!sized(files,MAX_FILES)||!files.every(jsPath)||new Set(files).size!==files.length)return null;
 if(!plain(tools)||Object.keys(tools).length!==1||tools.build!=='node')return null;
 if(!sized(checks,MAX_CHECKS))return null;
 const names=new Set(),rebuilt=[];
 for(const check of checks){
  if(!plain(check)||!only(check,['name','argv','timeoutMs','slot']))return null;
  const {argv,timeoutMs,slot}=check;
  if(typeof check.name!=='string'||!CHECK_NAME.test(check.name)||names.has(check.name))return null;
  if(slot!==undefined&&slot!=='build')return null;
  if(!Array.isArray(argv)||argv[0]!=='node'||!(argv.length===2||(argv.length===3&&argv[1]==='--check')))return null;
  const file=argv[argv.length-1];
  if(!jsPath(file))return null;
  if(!Number.isInteger(timeoutMs)||timeoutMs<TIMEOUT_MIN||timeoutMs>TIMEOUT_MAX)return null;
  names.add(check.name);
  rebuilt.push({name:check.name,...(slot?{slot:'build'}:{}),argv:argv.length===3?['node','--check',file]:['node',file],timeoutMs});
 }
 const profile={version:1,name,files:[...files],tools:{build:'node'},checks:rebuilt};
 if(Buffer.byteLength(JSON.stringify(profile),'utf8')>MAX_BYTES)return null;
 return {profile,saveAs:'.zodchi/profiles/'+name+'.json',checks:[...names]};
}

// A recorded commit means the result has already been transferred.
const committed=item=>typeof item?.commit==='string'&&/^[0-9a-f]{7,64}$/.test(item.commit);

export function version(){
 try{
  const {version}=JSON.parse(fs.readFileSync(new URL('../plugins/zodchi/plugin.json',import.meta.url),'utf8'));
  return typeof version==='string'&&/^\d+\.\d+\.\d+$/.test(version)?version:null;
 }catch{
  return null;
 }
}

// Error text may carry paths or process output, so it is not passed on.
function preset(){
 try{
  return selectionInfo();
 }catch{
  return {source:null,roles:null,error:'preset unavailable'};
 }
}

// A short number is for project history only; an ambiguous one falls back to the full key.
const ref=item=>item.shortId??item.key;

function advice({pending,status,runnable,gaps,profilePath,valid,warning,suggested,done}) {
 if(warning)return warning;
 if(!valid)return 'Проверьте настройки ролей командой project preset.';
 const prefix=done&&status==='choose'&&!pending?'Предыдущая задача завершена локально, по ней действий не требуется. ':'';
 if(pending?.nextAction==='approve-test')return 'Повторите исходную команду с --resume '+pending.key+' без --approve-test. Прочитайте код теста, путь и SHA256. Проверьте команду в профиле. Для запуска одобренной проверки добавьте --approve-test SHA256.';
 if(pending?.nextAction==='attempt-limit')return 'Попытки исчерпаны. Изучите причину сбоя через project history '+pending.key+'. Затем с одобрения владельца создайте новый пакет.';
 if(pending){
  const action=pending.transfer?'Запросите проверенную правку через project history '+ref(pending)+' --patch. Перенос решает ведущий отдельно.':'Уточните последний шаг через project history '+ref(pending)+'.';
  return prefix+'Есть незавершённый пакет. '+action+' Для --resume нужен полный номер '+pending.key+'.';
 }
 if(status==='choose')return prefix+'Для новой работы выберите профиль из onboard.options и повторите project guide PROFILE.';
 if(status==='draft'&&suggested)return 'Профиль уже подготовлен в onboard.suggestedProfile. Покажите владельцу файлы и проверки, уточните зависимости. С его согласия сохраните профиль по пути из onboard.saveAs и добавьте в Git отдельным коммитом. Код проекта не запускался.';
 if(status==='draft')return 'Команда onboard покажет предложенные файлы и проверки. Согласуйте их и добавьте профиль в Git отдельным коммитом.';
 if(!profilePath)return 'Проверьте выбор профиля через onboard из корня проекта.';
 if(gaps)return 'Проверьте список onboard.missing. Команда onboard покажет способы установки.';
 if(!runnable)return 'Сначала проверьте профиль и добавьте его в Git отдельным коммитом.';
 return 'Опишите согласованный результат в GOAL_FILE вне проекта. Для воспроизведения ошибки выберите CHECK из onboard.checks. Убедитесь, что рабочая копия чистая и владелец разрешил запуск.';
}

function tracked(file) {
 if(!file)return false;
 const r=spawnSync('git',['--no-optional-locks','--literal-pathspecs','ls-files','--error-unmatch','--',file],
  {stdio:'ignore',windowsHide:true,timeout:10000});
 return r.status===0;
}

export function guide(args){
 if(args.length>1||(args.length&&(!args[0]||args[0].startsWith('-'))))throw new Error('usage project guide [PROFILE]');
 let data;
 try{data=onboarding(args);}catch{data={ok:false};}
 const status=data.ok?safe(data.status)??'error':'error';
 const profilePath=safe(data.work?.profilePath);
 const roles=preset();
 const missing=list(data.kit?.missing);

 const inGit=fs.lstatSync('.git',{throwIfNoEntry:false})!==undefined;
 let history=[],warning=inGit?'':'Перейдите в корень Git-проекта, чтобы увидеть историю и подготовить запуск.';
 if(inGit)try{
  history=recentSessions(5,true);
 }catch{
  warning='Нельзя прочитать историю. Проверьте корень проекта и прежние пакеты через project history.';
 }
 const pending=history.find((item,index)=>item.status==='ok'&&!committed(item)&&
  (item.transfer||(!['none','rejected'].includes(item.nextAction)&&(item.nextAction!=='attempt-limit'||index===0))));
 const target=pending??history[0];
 const gaps=missing.length>0||data.kit?.ready===false;
 const runnable=status==='selected'&&!warning&&!gaps&&!roles.error&&tracked(profilePath);
 const task=data.task&&safe(data.task.title)?{title:safe(data.task.title),why:safe(data.task.why),checks:list(data.task.checks)}:null;
 let suggested=null;
 try{suggested=suggestedProfile(data);}catch{suggested=null;}
 if(suggested&&task)task.checks=[...suggested.checks];

 return {
  version:version(),
  readOnly:true,
  benefit:'Зодчий проверяет правку в отдельной копии проекта. Ведущий получает результат и решает, переносить ли его.',
  preset:roles,
  onboard:{status,runnable,profilePath,options:list(data.options).slice(0,10),checks:suggested?suggested.checks:list(data.work?.checks),
   missing,task,...(suggested?{suggestedProfile:suggested.profile,saveAs:suggested.saveAs}:{})},
  history,
  next:advice({pending,status,runnable,gaps,profilePath,valid:!roles.error,warning,suggested,done:committed(history[0])}),
  rules:{
   goal:'Цель и приоритеты задаёт ведущий. Зодчий готовит план, сужает список файлов и выполняет проверки в копии.',
   trust:'Добавляйте --trust-here только для проекта, которому владелец уже доверяет.',
   proof:'Для --prove выбранная проверка должна сначала упасть и затем пройти. При зелёной исходной версии используйте --regression с обязательным ревью.',
   review:'При риске ревью включается автоматически. Флаг --review запрашивает его явно.',
   resume:'Сохраните исходные аргументы. Для продолжения добавьте --resume UUID вместо --stop-after. Для продолжения возьмите полный номер из history[i].key.',
   transfer:'Только по отдельной команде ведущего добавьте --commit к продолжению уже проверенного пакета. Зодчий повторит проверки без вызова моделей. Используйте полный UUID из history[i].key. Короткий номер shortId подходит для project history и project report.',
   apply:'Готовую правку проводите через project apply, без моделей. Для 2–8 готовых правок разных файлов используйте --with.',
   adaptive:'При уже падающей проверке --prove флаг --adaptive выбирает исполнителей. Для одного небольшого файла достаточно автора. Для двух или трёх добавляется ревью. Для крупной или рискованной правки нужны план, автор и ревью.',
   testFile:'--test-file PATH с --prove CHECK запрашивает новый тест. Для просмотра повторите исходную команду с --resume UUID без --approve-test. Проверьте путь, код, SHA256 и команду в файле профиля. После одобрения добавьте --approve-test SHA256.',
   brief:'--brief сокращает вывод.',
   attempts:'При исправимой ошибке доступно до 3 попыток автора. --manual отключает автоматические повторы.',
   astra:'Для GPT-6.3 Astra в личном пресете доступны max и persistent. Поддержку persistent шлюз сверяет с установленным Codex.'
  },
  commands:{
   preset:['project','preset'],
   onboard:profilePath?['onboard',profilePath]:['onboard'],
   history:['project','history'],
   report:target?['project','report',ref(target)]:null,
   detail:target?['project','history',ref(target)]:null,
   inspect:pending?.transfer?['project','history',ref(pending),'--patch']:null,
   work:runnable?data.work.templates:null,
   retry:['project','work','ORIGINAL_ARGS','--resume','UUID'],
  },
 };
}
