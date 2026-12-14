// Run the real project cycle twice in a disposable repository. No provider or user project.
import {spawnSync} from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {fileURLToPath} from 'node:url';

const cli=fileURLToPath(new URL('./cycle.mjs',import.meta.url));

function demo(json){
 let dir;
 try{
  dir=fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-demo-'));
  dir=fs.realpathSync(dir);
  const cwd=path.join(dir,'shop');
  const env=Object.fromEntries(Object.entries(process.env).filter(([k])=>
   !/^(GIT_|Z3_|ZODCHI_|NODE_OPTIONS$|NODE_TEST_CONTEXT$|PATH$)/i.test(k)));
  Object.assign(env,{HOME:dir,USERPROFILE:dir,XDG_CONFIG_HOME:dir,
   GIT_ALLOW_PROTOCOL:'file',Z3_TRUSTED_ROOT:cwd,PATH:path.dirname(process.execPath)+path.delimiter+process.env.PATH});
  const run=(cmd,args)=>{
   const r=spawnSync(cmd,args,{cwd,env,windowsHide:true,encoding:'utf8',timeout:60000});
   const command=[cmd,...args].join(' ');
   if(r.error)throw new Error(`${command}: ${r.error.message}`);
   if(r.status===null)throw new Error(`${command}: процесс прерван сигналом ${r.signal}`);
   return r;
  };
  const git=(...args)=>{
   const r=run('git',args);
   if(r.status!==0)throw new Error(`git ${args.join(' ')}: код ${r.status}: ${r.stderr.trim()}`);
   return r.stdout.trim();
  };

  fs.mkdirSync(cwd);
  const write=(name,text)=>fs.writeFileSync(path.join(cwd,name),text);
  write('price.mjs','export const delivery = total => total >= 6000 ? 0 : 300;\n');
  write('check.mjs',`const {delivery}=await import(process.argv[2]);
const got=[4999,5000,5001].map(delivery);
if([300,0,0].some((want,i)=>got[i]!==want)){
 console.error('delivery: '+JSON.stringify(got));
 process.exit(1);
}
`);
  write('profile.json',JSON.stringify({version:1,name:'shop',files:['price.mjs'],
   checks:[{name:'delivery',argv:['node','check.mjs','./price.mjs'],timeoutMs:10000}]}));
  git('init','-q');
  git('add','--','price.mjs','check.mjs','profile.json');
  git('-c','user.name=Demo','-c',['user.email=demo','example.invalid'].join('@'),'commit','-qm','Demo');
  const base=git('rev-parse','HEAD');
  if(!json)console.log('Бесплатная доставка от 5000. Проверяем суммы 4999, 5000 и 5001.');

  const runs=[];
  for(const op of ['>','>=']){
   const patch=path.join(dir,'patch.json');
   fs.writeFileSync(patch,JSON.stringify({edits:[{file:'price.mjs',old:'total >= 6000',new:'total '+op+' 5000'}]}));
   const r=run(process.execPath,[cli,'project','apply','profile.json',patch]);
   if(r.status!==0&&r.status!==1)throw new Error(`project apply: код ${r.status}: ${r.stderr.trim()}`);
   let receipt;
   try{
    receipt=JSON.parse(r.stdout);
   }catch{
    throw new Error(`project apply: квитанция не разобрана, код ${r.status}: ${r.stderr.trim()}`);
   }
   const head=git('rev-parse','HEAD');
   const clean=git('status','--porcelain')==='';
   runs.push({op,status:r.status,receipt,head,clean});
  }

  if(json){
   console.log(JSON.stringify({base,runs}));
   return;
  }
  for(const {op,status,receipt} of runs){
   const verdict=receipt.ok===true&&status===0
    ?'проверка пройдена'
    :`правка отклонена (причина: ${receipt.failure??'не указана'}, код проверки: ${receipt.checks?.[0]?.code??'нет данных'})`;
   console.log(`Сумма ${op} 5000 — ${verdict}.`);
  }
  const count=test=>`${runs.filter(test).length} из ${runs.length}`;
  console.log(`HEAD совпадает с исходным: ${count(x=>x.head===base)}. `+
   `Рабочее дерево чистое: ${count(x=>x.clean)}. `+
   `Квитанций с вызовом модели: ${count(x=>x.receipt.model!==null)}. `+
   `Очистка подтверждена: ${count(x=>x.receipt.cleanup===true)}.`);
 }catch(error){
  console.error(error.message);
  process.exitCode=1;
 }finally{
  if(dir)fs.rmSync(dir,{recursive:true,force:true,maxRetries:3});
 }
}

const args=process.argv.slice(2);
const json=args.length===1&&args[0]==='--json';
if(args.length===0||json){
 demo(json);
}else{
 console.error(`Неизвестные аргументы: ${args.join(' ')}. Допустим только --json или запуск без аргументов.`);
 process.exitCode=2;
}
