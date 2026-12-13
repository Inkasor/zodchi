// Offline integration tests of the staged project cycle. The gateway is faked, no real model calls.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';
import {writer} from './project-role.mjs';

const scripts=path.dirname(fileURLToPath(import.meta.url));
const SOURCE="export const greeting = 'hello';\n";
const PATCHED=SOURCE.replace("'hello'","'hi'");
const UUID=/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const CHECKER="import fs from 'node:fs';\nif(!/'(hello|hi)'/.test(fs.readFileSync('app/greet.js','utf8')))process.exit(1);\n";
const APPROVED={approved:true,findings:[]};
const REJECTED={approved:false,findings:['wrong greeting']};

// Preloaded into the CLI process: answers plan, write and review in order and counts the calls.
function fakeGateway(){
 const cp=require('node:child_process'),fs=require('node:fs');
 const real=cp.spawnSync;
 cp.spawnSync=function(command,args){
  if(command!==process.env.Z3_GATEWAY)return real.apply(this,arguments);
  const reply=(status,stdout)=>({status,signal:null,stdout,stderr:''});
  if(args[0]!=='run')return reply(1,'');
  const index=fs.readFileSync(process.env.FAKE_CALLS,'utf8').length;
  fs.appendFileSync(process.env.FAKE_CALLS,'x');
  const answers=[
   {steps:['do it']},
   {edits:[{file:'app/greet.js',old:"'hello'",new:"'hi'"}]},
   JSON.parse(process.env.FAKE_REVIEW)
  ];
  return index<answers.length?reply(0,JSON.stringify(answers[index])):reply(1,'');
 };
 require('node:module').syncBuiltinESMExports();
}

function fixture(t,review=APPROVED){
 const base=fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-staged-')));
 t.after(()=>fs.rmSync(base,{recursive:true,force:true,maxRetries:5}));
 const root=path.join(base,'repo'),tmp=path.join(base,'tmp'),input=path.join(base,'input'),home=path.join(base,'home');
 for(const dir of [root,tmp,input,home])fs.mkdirSync(dir);

 const goal=path.join(input,'goal.txt'),calls=path.join(input,'calls'),preload=path.join(input,'gateway.cjs');
 const gateway=path.join(input,'gateway.bin'),roles=path.join(input,'roles.json');
 fs.writeFileSync(goal,'change the greeting\n');
 fs.writeFileSync(calls,'');
 fs.writeFileSync(preload,`(${fakeGateway})();\n`);
 fs.writeFileSync(gateway,'');
 fs.writeFileSync(roles,'{}');

 const env=Object.fromEntries(Object.entries(process.env).filter(([key])=>!/^(Z3_|ZODCHI_|GIT_|NODE_TEST_CONTEXT|NODE_OPTIONS|(HOME|USERPROFILE|XDG_CONFIG_HOME|TEMP|TMP|TMPDIR)$)/i.test(key)));
 Object.assign(env,{
  HOME:home,USERPROFILE:home,XDG_CONFIG_HOME:home,TEMP:tmp,TMP:tmp,TMPDIR:tmp,
  GIT_ALLOW_PROTOCOL:'file',Z3_TRUSTED_ROOT:root,
  // The offline fixture only needs a native --version probe. Gateway calls are mocked above.
  ZODCHI_CLAUDE_BIN:process.execPath,
  Z3_PROVIDER:'claude',Z3_MODEL:'sonnet',Z3_EFFORT:'medium',Z3_GATEWAY:gateway,ZODCHI_ROLES:roles,
  NODE_OPTIONS:'--require '+JSON.stringify(preload),
  FAKE_CALLS:calls,FAKE_REVIEW:JSON.stringify(review)
 });

 const read=file=>fs.readFileSync(path.join(root,file),'utf8');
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

 fs.cpSync(scripts,path.join(root,'scripts'),{recursive:true,filter:source=>!path.basename(source).startsWith('test-')});
 write('app/greet.js',SOURCE);
 write('tools/check.mjs',CHECKER);
 write('profiles/ok.json',JSON.stringify({version:1,name:'gateway',files:['app/greet.js'],checks:[{name:'test',argv:['node','tools/check.mjs'],timeoutMs:60000}]}));
 git('init','-q');
 git('config','core.autocrlf','false');
 git('config','commit.gpgsign','false');
 git('config','user.name','Fixture');
 git('config','user.email',['fixture','example.invalid'].join('@'));
 git('add','--','.');
 git('commit','-qm','fixture');

 const cli=(...args)=>{
  const result=spawnSync(process.execPath,['scripts/cycle.mjs','project','staged','profiles/ok.json',goal,...args],{cwd:root,env,encoding:'utf8',windowsHide:true,timeout:120000});
  assert.equal(result.error,undefined);
  assert.equal(result.signal,null);
  return result;
 };
 const ok=(...args)=>{
  const result=cli(...args);
  assert.equal(result.status,0,result.stderr+result.stdout);
  const {key}=JSON.parse(result.stdout.trim().split('\n')[0]);
  assert.match(key,UUID);
  return key;
 };
 const snapshot=()=>({head:git('rev-parse','HEAD'),status:git('status','--porcelain','--untracked-files=all'),greet:read('app/greet.js')});
 const fails=(...args)=>{
  const before=snapshot(),result=cli(...args);
  assert.notEqual(result.status,0,result.stdout);
  assert.deepEqual(snapshot(),before);
  return result.stderr+result.stdout;
 };
 const count=()=>fs.readFileSync(calls,'utf8').length;
 const stateDir=key=>{
  const store=path.join(home,'.zodchi','project-staged');
  return path.join(store,fs.readdirSync(store)[0],'state-'+key);
 };
 // Rewinds the fake gateway so that a repeated review call would approve.
 const approveNext=()=>{
  env.FAKE_REVIEW=JSON.stringify(APPROVED);
  fs.writeFileSync(calls,'xx');
 };
 return {env,goal,read,git,ok,fails,snapshot,count,stateDir,approveNext};
}

test('stages stop and resume, then commit without repeated model calls',t=>{
 const f=fixture(t),before=f.snapshot();
 let key=f.ok('--stop-after','plan');
 assert.equal(f.count(),1);
 assert.deepEqual(f.snapshot(),before);
 key=f.ok('--resume',key,'--stop-after','write');
 assert.equal(f.count(),2);
 assert.deepEqual(f.snapshot(),before);
 key=f.ok('--resume',key,'--stop-after','review');
 assert.equal(f.count(),3);
 assert.deepEqual(f.snapshot(),before);
 f.ok('--resume',key,'--commit');
 assert.equal(f.count(),3);
 assert.equal(f.git('rev-parse','HEAD^'),before.head);
 assert.equal(f.git('diff','--name-only','HEAD^','HEAD'),'app/greet.js');
 assert.equal(f.git('status','--porcelain','--untracked-files=all'),'');
 assert.equal(f.read('app/greet.js').replaceAll('\r\n','\n'),PATCHED);
});

test('rejected review blocks commit and cannot be resumed as approved',t=>{
 const f=fixture(t,REJECTED);
 const key=f.ok('--stop-after','write');
 assert.equal(f.count(),2);
 f.fails('--resume',key,'--commit');
 assert.equal(f.count(),3);
 f.approveNext();
 assert.match(f.fails('--resume',key,'--commit'),/review rejected/);
 assert.equal(f.count(),2);
});

test('resume with a changed goal fails before any model call',t=>{
 const f=fixture(t);
 const key=f.ok('--stop-after','plan');
 fs.writeFileSync(f.goal,'change something else\n');
 f.fails('--resume',key,'--commit');
 assert.equal(f.count(),1);
});

test('tampered saved patch is neither reviewed nor committed',t=>{
 const f=fixture(t);
 const key=f.ok('--stop-after','write');
 const files=path.join(f.stateDir(key),'files');
 const patch=fs.readdirSync(files).find(name=>name.startsWith('patch-'));
 assert.ok(patch);
 fs.appendFileSync(path.join(files,patch),' ');
 assert.match(f.fails('--resume',key,'--commit'),/saved patch changed/);
 assert.equal(f.count(),2);
});

test('resume after HEAD changed is refused',t=>{
 const f=fixture(t);
 const key=f.ok('--stop-after','review');
 f.git('commit','--allow-empty','-qm','moved');
 assert.match(f.fails('--resume',key,'--commit'),/identity changed/);
 assert.equal(f.count(),3);
});

test('corrupt state is refused',t=>{
 const f=fixture(t);
 const key=f.ok('--stop-after','plan');
 const file=path.join(f.stateDir(key),'state.json');
 const saved=JSON.parse(fs.readFileSync(file,'utf8'));
 saved.data.review=APPROVED;
 fs.writeFileSync(file,JSON.stringify(saved));
 assert.match(f.fails('--resume',key,'--commit'),/corrupt state/);
 fs.writeFileSync(file,'not json');
 assert.match(f.fails('--resume',key,'--commit'),/corrupt file/);
 assert.equal(f.count(),1);
});

test('dependency failure in write reports phase, cache hint and resume key',t=>{
 const f=fixture(t);
 const key=f.ok('--stop-after','plan');
 f.env.Z3_PROJECT_DEPS='npm';
 const output=f.fails('--resume',key,'--stop-after','write');
 assert.match(output,/staged write phase failed: project failed in dependencies phase, receipt key /);
 assert.match(output,/offline dependency cache \(Z3_NPM_CACHE for npm\)/);
 assert.ok(output.includes('resume key '+key));
 assert.equal(f.count(),1);
});

const STAGES=['plan','write','review'];

test('default roles are OpenAI roles from the defaults file',()=>{
 const defaults=JSON.parse(fs.readFileSync(path.join(scripts,'project-defaults.json'),'utf8'));
 for(const stage of STAGES){
  const role=writer({},stage);
  assert.equal(role.provider,'codex');
  assert.deepEqual(role,{provider:defaults[stage].provider,model:defaults[stage].model,effort:defaults[stage].effort});
 }
});

test('explicit role overrides defaults, partial or mixed settings are refused',()=>{
 const direct={Z3_PROVIDER:'claude',Z3_MODEL:'sonnet',Z3_EFFORT:'medium'};
 for(const stage of STAGES){
  assert.deepEqual(writer(direct,stage),{provider:'claude',model:'sonnet',effort:'medium'});
  for(const name of Object.keys(direct)){
   assert.throws(()=>writer({[name]:direct[name]},stage),/writer (provider|model|effort)/);
   assert.throws(()=>writer({...direct,[name]:undefined},stage),/writer (provider|model|effort)/);
  }
  assert.throws(()=>writer({ZODCHI_WORKFLOW:'workflow'},stage),/must be set together/);
  assert.throws(()=>writer({ZODCHI_PRESET:'preset'},stage),/must be set together/);
  assert.throws(()=>writer({...direct,ZODCHI_WORKFLOW:'workflow',ZODCHI_PRESET:'preset'},stage),/cannot be combined/);
 }
});
