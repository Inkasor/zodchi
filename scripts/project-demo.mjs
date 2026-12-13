// Run the real project cycle twice in a disposable repository. No provider or user project.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {fileURLToPath} from 'node:url';

const cli=fileURLToPath(new URL('./cycle.mjs',import.meta.url));
const dir=fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-demo-')));
const cwd=path.join(dir,'shop');
const env=Object.fromEntries(Object.entries(process.env).filter(([k])=>
 !/^(GIT_|Z3_|ZODCHI_|NODE_OPTIONS$|NODE_TEST_CONTEXT$|PATH$)/i.test(k)));
Object.assign(env,{HOME:dir,USERPROFILE:dir,XDG_CONFIG_HOME:dir,
 GIT_ALLOW_PROTOCOL:'file',Z3_TRUSTED_ROOT:cwd,PATH:path.dirname(process.execPath)+path.delimiter+process.env.PATH});
const run=(cmd,args)=>spawnSync(cmd,args,{cwd,env,windowsHide:true,encoding:'utf8',timeout:60000});
function git(...args){
 const r=run('git',args);
 assert.equal(r.status,0,r.error?.message||r.stderr);
 return r.stdout.trim();
}
try{
 fs.mkdirSync(cwd);
 const write=(name,text)=>fs.writeFileSync(path.join(cwd,name),text);
 write('price.mjs','export const delivery = total => total >= 6000 ? 0 : 300;\n');
 write('check.mjs',`import assert from 'node:assert/strict';
const {delivery}=await import(process.argv[2]);
assert.deepEqual([4999,5000,5001].map(delivery), [300,0,0]);
`);
 write('profile.json',JSON.stringify({version:1,name:'shop',files:['price.mjs'],
  checks:[{name:'delivery',argv:['node','check.mjs','./price.mjs'],timeoutMs:10000}]}));
 git('init','-q');
 git('add','--','price.mjs','check.mjs','profile.json');
 git('-c','user.name=Demo','-c',['user.email=demo','example.invalid'].join('@'),'commit','-qm','Demo');
 const base=git('rev-parse','HEAD');
 console.log('Бесплатная доставка от 5000. Проверяем суммы 4999, 5000 и 5001.');
 for(const [op,ok] of [['>',false],['>=',true]]){
  const patch=path.join(dir,'patch.json');
  fs.writeFileSync(patch,JSON.stringify({edits:[{file:'price.mjs',old:'total >= 6000',new:'total '+op+' 5000'}]}));
  const r=run(process.execPath,[cli,'project','apply','profile.json',patch]);
  if(!r.stdout)throw new Error(r.error?.message||r.stderr);
  const receipt=JSON.parse(r.stdout);
  assert.equal(r.status,ok?0:1,r.stderr);
  assert.equal(receipt.base,base,r.stderr);
  assert.equal(receipt.ok,ok,r.stderr);
  assert.equal(receipt.failure,ok?null:'checks',r.stderr);
  assert.equal(receipt.checks[0]?.code,ok?0:1,r.stderr);
  assert.equal(receipt.model,null);
  assert.equal(receipt.commit,null);
  assert.equal(receipt.cleanup,true);
  assert.equal(git('rev-parse','HEAD'),base);
  assert.equal(git('status','--porcelain'),'');
  console.log(`Сумма ${op} 5000 — ${ok?'проверка пройдена':'правка отклонена, при сумме ровно 5000 доставка всё ещё платная'}.`);
 }
 console.log('Оба варианта проверены на одной версии. Исходник сохранён без изменений. Вызовов моделей — 0.');
}finally{
 fs.rmSync(dir,{recursive:true,force:true,maxRetries:3});
}
