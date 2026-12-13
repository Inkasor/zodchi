// Offline tests of optional dependency install (Z3_PROJECT_DEPS) before project checks.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';

const scripts=path.dirname(fileURLToPath(import.meta.url));
const manifest={name:'deps-fixture',version:'1.0.0',private:true,scripts:{postinstall:'node tools/hostile.cjs'}};
const lock={name:'deps-fixture',version:'1.0.0',lockfileVersion:3,requires:true,packages:{'':{name:'deps-fixture',version:'1.0.0',hasInstallScript:true}}};

function fixture(t){
 const base=fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-deps-')));
 t.after(()=>fs.rmSync(base,{recursive:true,force:true,maxRetries:5}));
 const root=path.join(base,'repo'),tmp=path.join(base,'tmp'),home=path.join(base,'home');
 for(const dir of [root,tmp,home])fs.mkdirSync(dir);
 const env=Object.fromEntries(Object.entries(process.env).filter(([key])=>!/^(Z3_|ZODCHI_|GIT_|npm_|NODE_TEST_CONTEXT|(HOME|USERPROFILE|XDG_CONFIG_HOME|APPDATA|LOCALAPPDATA|TEMP|TMP|TMPDIR)$)/i.test(key)));
 const pathKey=Object.keys(env).find(key=>key.toUpperCase()==='PATH')??'PATH';
 env[pathKey]=path.dirname(process.execPath)+path.delimiter+(env[pathKey]??'');
 Object.assign(env,{HOME:home,USERPROFILE:home,XDG_CONFIG_HOME:home,APPDATA:home,LOCALAPPDATA:home,TEMP:tmp,TMP:tmp,TMPDIR:tmp,GIT_ALLOW_PROTOCOL:'file',Z3_TRUSTED_ROOT:root});
 // Unreachable registry guards against accidental network access.
 fs.writeFileSync(path.join(home,'.npmrc'),'registry=http://127.0.0.1:9/\n');

 const write=(file,text)=>{
  const target=path.join(root,file);
  fs.mkdirSync(path.dirname(target),{recursive:true});
  fs.writeFileSync(target,text);
 };
 const git=(...args)=>{
  const result=spawnSync('git',args,{cwd:root,env,encoding:'utf8',windowsHide:true});
  assert.equal(result.status,0,result.stderr);
  return result.stdout.trim();
 };
 const commit=()=>{git('add','-A','--','.');git('commit','-qm','fixture');};

 const checked=path.join(base,'check-ran'),hostile=path.join(base,'postinstall-ran');
 write('.gitignore','node_modules/\n');
 write('package.json',JSON.stringify(manifest));
 write('package-lock.json',JSON.stringify(lock));
 write('app/main.js','export const value = 1;\n');
 write('tools/hostile.cjs',`require('node:fs').writeFileSync(${JSON.stringify(hostile)},'ran');\n`);
 write('tools/check.mjs',[
  "import fs from 'node:fs';",
  "import assert from 'node:assert/strict';",
  `assert.notEqual(fs.realpathSync.native('.'),${JSON.stringify(root)});`,
  `fs.writeFileSync(${JSON.stringify(checked)},'ran');`,
  ''
 ].join('\n'));
 write('profiles/ok.json',JSON.stringify({version:1,name:'deps',files:['app/main.js'],checks:[{name:'test',argv:['node','tools/check.mjs'],timeoutMs:60000}]}));
 git('init','-q');
 git('config','core.autocrlf','false');
 git('config','commit.gpgsign','false');
 git('config','user.name','Fixture');
 git('config','user.email',['fixture','example.invalid'].join('@'));
 commit();
 // npm ci removes node_modules, so this sentinel exposes an install in the original.
 write('node_modules/sentinel.txt','keep\n');

 const tree=(dir,prefix='')=>fs.readdirSync(dir,{withFileTypes:true})
  .filter(entry=>!(prefix===''&&entry.name==='.git'))
  .flatMap(entry=>{
   const full=path.join(dir,entry.name),name=prefix+entry.name;
   return entry.isDirectory()?[[name+'/','dir'],...tree(full,name+'/')]:[[name,fs.readFileSync(full,'base64')]];
  });
 const snapshot=()=>({head:git('rev-parse','HEAD'),status:git('status','--porcelain','--untracked-files=all','--ignored'),files:tree(root)});

 const run=manager=>{
  fs.rmSync(checked,{force:true});
  const before=snapshot();
  const result=spawnSync(process.execPath,[path.join(scripts,'cycle.mjs'),'project','check','profiles/ok.json'],
   {cwd:root,env:manager===undefined?env:{...env,Z3_PROJECT_DEPS:manager},encoding:'utf8',windowsHide:true,timeout:120000});
  assert.equal(result.error,undefined);
  assert.equal(result.signal,null);
  assert.deepEqual(snapshot(),before,'original repository changed');
  assert(!fs.existsSync(hostile),'postinstall was executed');
  assert.deepEqual(fs.readdirSync(tmp).filter(name=>name.startsWith('zodchi-')),[],'temporary files left behind');
  return result;
 };
 const passes=manager=>{
  const result=run(manager);
  assert.equal(result.status,0,result.stderr+result.stdout);
  const receipt=JSON.parse(result.stdout);
  assert.equal(receipt.ok,true);
  assert.equal(receipt.commit,null);
  assert.deepEqual(receipt.checks.map(({name,code})=>({name,code})),[{name:'test',code:0}]);
  assert(fs.existsSync(checked),'check did not run');
 };
 const fails=manager=>{
  const result=run(manager);
  assert.notEqual(result.status,0,'expected failure for '+manager+'\n'+result.stdout);
  assert(!fs.existsSync(checked),'check ran after dependency failure');
  if(result.stdout.trim()){
   const receipt=JSON.parse(result.stdout.split('\n')[0]);
   assert.equal(receipt.ok,false);
   assert.deepEqual(receipt.checks,[]);
  }
 };
 return {root,write,git,commit,passes,fails};
}

test('hostile postinstall fixture is live',t=>{
 const f=fixture(t),marker=path.join(path.dirname(f.root),'postinstall-ran');
 const result=spawnSync(process.execPath,['tools/hostile.cjs'],{cwd:f.root,windowsHide:true});
 assert.equal(result.status,0);
 assert(fs.existsSync(marker));
});

test('check without Z3_PROJECT_DEPS needs no install',t=>{
 fixture(t).passes(undefined);
});

test('npm dependencies install offline in the clone without scripts',t=>{
 fixture(t).passes('npm');
});

test('out of sync npm lock stops before checks',t=>{
 const f=fixture(t);
 f.write('vendor/extra/package.json',JSON.stringify({name:'extra',version:'1.0.0'}));
 f.write('package.json',JSON.stringify({...manifest,dependencies:{extra:'file:vendor/extra'}}));
 f.commit();
 f.passes(undefined);
 f.fails('npm');
});

test('invalid dependency manager is rejected',t=>{
 const f=fixture(t);
 f.passes(undefined);
 for(const manager of ['yarn','npm ci','npm,pnpm'])f.fails(manager);
});

test('absent npm lock is rejected',t=>{
 const f=fixture(t);
 f.git('rm','-q','package-lock.json');
 f.commit();
 f.passes(undefined);
 f.fails('npm');
});

test('absent pnpm lock is rejected',t=>{
 const f=fixture(t);
 f.passes(undefined);
 f.fails('pnpm');
});
