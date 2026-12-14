// Offline integration tests of the staged project cycle. The gateway is faked, no real model calls.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';
import {writer} from './project-role.mjs';
import {openState} from './project-state.mjs';
import {gatewayKind} from './project-author.mjs';
import {expert} from './project-expert.mjs';

const scripts=path.dirname(fileURLToPath(import.meta.url));
const SOURCE="export const greeting = 'hello';\n";
const PATCHED=SOURCE.replace("'hello'","'hi'");
const UUID=/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const CHECKER="import fs from 'node:fs';\nif(!/'(hello|hi)'/.test(fs.readFileSync('app/greet.js','utf8')))process.exit(1);\n";
// Fails only on the edit of the fake author.
const REJECTOR="import fs from 'node:fs';\nif(/'hi'/.test(fs.readFileSync('app/greet.js','utf8')))process.exit(3);\n";
const APPROVED={approved:true,findings:[]};
const REJECTED={approved:false,findings:['wrong greeting']};

// Preloaded into the CLI process: answers plan, write and review in order and counts the calls.
function fakeGateway(purpose){
 const cp=require('node:child_process'),fs=require('node:fs');
 const path=require('node:path'),assert=require('node:assert/strict');
 // Role instruction of the request, by prompt file name.
 const openings={
  'author-prompt.txt':'Propose a source patch that achieves the goal.',
  'expert-plan-prompt.txt':'Plan how to achieve the goal within the allowed scope. Do not write a patch.',
  'expert-review-prompt.txt':'You are an independent reviewer. Do not trust the plan, the patch or any claim made about them.'
 };
 const real=cp.spawnSync;
 cp.spawnSync=function(command,args){
  if(command!==process.env.Z3_GATEWAY)return real.apply(this,arguments);
  const reply=(status,stdout)=>({status,signal:null,stdout,stderr:''});
  if(args[0]!=='run')return reply(1,'');
  const prompt=args[args.indexOf('--prompt')+1];
  const opening=openings[path.basename(prompt)];
  const expected=purpose===null?[opening]:['Purpose of the product: '+purpose,opening];
  assert.deepEqual(fs.readFileSync(prompt,'utf8').split('\n').slice(0,expected.length),expected);
  const index=fs.readFileSync(process.env.FAKE_CALLS,'utf8').length;
  fs.appendFileSync(process.env.FAKE_CALLS,'x');
  if(process.env.FAKE_FAILURE)return {status:2,signal:null,...JSON.parse(process.env.FAKE_FAILURE)};
  const answers=[
   {steps:['do it']},
   {edits:[{file:'app/greet.js',old:process.env.FAKE_OLD,new:"'hi'"}]},
   JSON.parse(process.env.FAKE_REVIEW)
  ];
  return index<answers.length?reply(0,JSON.stringify(answers[index])):reply(1,'');
 };
 require('node:module').syncBuiltinESMExports();
}

function fixture(t,review=APPROVED,checks=[],purpose){
 const base=fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-staged-')));
 t.after(()=>fs.rmSync(base,{recursive:true,force:true,maxRetries:5}));
 const root=path.join(base,'repo'),tmp=path.join(base,'tmp'),input=path.join(base,'input'),home=path.join(base,'home');
 for(const dir of [root,tmp,input,home])fs.mkdirSync(dir);

 const goal=path.join(input,'goal.txt'),calls=path.join(input,'calls'),preload=path.join(input,'gateway.cjs');
 const gateway=path.join(input,'gateway.bin'),roles=path.join(input,'roles.json');
 fs.writeFileSync(goal,'change the greeting\n');
 fs.writeFileSync(calls,'');
 fs.writeFileSync(preload,`(${fakeGateway})(${JSON.stringify(purpose??null)});\n`);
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
  FAKE_CALLS:calls,FAKE_REVIEW:JSON.stringify(review),FAKE_FAILURE:'',FAKE_OLD:"'hello'"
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
 write('tools/reject.mjs',REJECTOR);
 write('profiles/ok.json',JSON.stringify({version:1,name:'gateway',files:['app/greet.js'],checks:[{name:'test',argv:['node','tools/check.mjs'],timeoutMs:60000},...checks],purpose}));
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
 // Reads the saved data through the state module with the identity of the saved run.
 const saved=key=>{
  const dir=stateDir(key);
  const {identity}=JSON.parse(fs.readFileSync(path.join(dir,'state.json'),'utf8'));
  const state=openState(path.dirname(dir),key,identity,true);
  try{return state.data;}
  finally{state.close();}
 };
 return {env,goal,read,git,ok,fails,snapshot,count,stateDir,approveNext,saved};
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

test('all requests open with the profile purpose, or with their role line without one',t=>{
 for(const purpose of ['Fixture product: greets people.',undefined]){
  const f=fixture(t,APPROVED,[],purpose);
  f.ok('--stop-after','review');
  assert.equal(f.count(),3);
 }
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

test('edit that does not apply in write reports its reason and resume key',t=>{
 const f=fixture(t);
 const key=f.ok('--stop-after','plan');
 f.env.FAKE_OLD='absent text';
 const output=f.fails('--resume',key,'--stop-after','write');
 const line=output.split(/\r?\n/).find(text=>text.startsWith('staged write phase failed: '));
 assert.ok(line?.startsWith('staged write phase failed: project failed in edit phase: '),output);
 assert.match(line,/cannot find old text in app\/greet\.js, receipt key [0-9a-z-]+; resume key /);
 assert.ok(line.endsWith('; resume key '+key),output);
 assert.equal(f.count(),2);
});

test('failed checks in write are saved and reported, then cleared by the next attempt',t=>{
 const f=fixture(t,APPROVED,[{name:'greeting',argv:['node','tools/reject.mjs'],timeoutMs:60000}]);
 const key=f.ok('--stop-after','plan');
 const output=f.fails('--resume',key,'--stop-after','write');
 const line=output.split(/\r?\n/).find(text=>text.startsWith('staged write phase failed: '));
 const receipt=/receipt key ([0-9a-z-]+);/.exec(line??'')?.[1];
 assert.ok(receipt,output);
 assert.equal(line,'staged write phase failed: project failed in checks phase, receipt key '+receipt+'; failed checks: greeting (3); resume key '+key);
 assert.deepEqual(f.saved(key).writeFailure,{checks:[{name:'greeting',code:3}]});
 assert.equal(f.count(),2);
 f.env.Z3_PROJECT_DEPS='npm';
 const next=f.fails('--resume',key,'--stop-after','write');
 assert.match(next,/staged write phase failed: project failed in dependencies phase, receipt key /);
 assert.doesNotMatch(next,/failed checks:/);
 assert.equal(f.saved(key).writeFailure,null);
 assert.equal(f.count(),2);
});

// Fails the plan call of the fake gateway and checks the whole refusal line.
function planFailure(f,stdout,stderr,expected,...args){
 f.env.FAKE_FAILURE=JSON.stringify({stdout,stderr});
 const output=f.fails(...args,'--stop-after','plan');
 const key=/^staged key (\S+)\r?$/m.exec(output)?.[1];
 const line=output.split(/\r?\n/).find(text=>text.startsWith('staged plan phase failed: '));
 const job=/; gateway key ([^;\s]+);/.exec(line??'')?.[1];
 assert.match(key??'',UUID,output);
 assert.match(job??'',UUID,output);
 assert.equal(line,'staged plan phase failed: gateway failed (2)'+(expected?': '+expected:'')+', monitor key '+job+'; gateway key '+job+'; resume key '+key);
 return key;
}
const failed=error=>JSON.stringify({status:'failed',error});

test('gateway refusal reports its reason in the plan phase',t=>{
 const f=fixture(t);
 planFailure(f,failed('codex: no native client on PATH'),'','codex: no native client on PATH');
 assert.equal(f.count(),1);
});

test('gateway reason is one bounded line from the error field or stderr',t=>{
 const f=fixture(t);
 const key=planFailure(f,'not json','first\rlast reason\r\r','last reason');
 const next=(stdout,stderr,expected)=>planFailure(f,stdout,stderr,expected,'--resume',key);
 next(failed('from stdout'),'from stderr','from stdout');
 next(failed('  '),'first\nfallback\n\n','fallback');
 next(failed('one\ntwo\u0007three'),'','one two three');
 next(failed('a'.repeat(299)+'\u{1F600}tail'),'','a'.repeat(299)+'\u{1F600}');
 next(JSON.stringify({status:'failed',error:7,answer:'private'}),'','');
});

const STAGES=['plan','write','review'];

test('codex accepts max effort and still refuses unknown efforts',()=>{
 const direct={Z3_PROVIDER:'codex',Z3_MODEL:'gpt-6.3-astra',Z3_EFFORT:'max'};
 for(const stage of STAGES){
  assert.deepEqual(writer(direct,stage),{provider:'codex',model:'gpt-6.3-astra',effort:'max'});
  assert.throws(()=>writer({...direct,Z3_EFFORT:'ultra-plus'},stage),/writer effort/);
 }
});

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

test('gateway kind is a fixed category and never repeats the reason',()=>{
 const kinds=['running','timeout','auth','limits','configuration','unavailable','provider'];
 const token='sk-'+'x'.repeat(20);
 const hostile=token+' goal: change the greeting /'+'home/'+'fixture/secret \u0007\r\n\u2028';
 for(const status of ['2','3','ETIMEDOUT','ENOENT']){
  for(const reason of [hostile,hostile+' 401 Unauthorized',hostile+' quota']){
   const kind=gatewayKind(reason,status);
   assert.ok(kinds.includes(kind),kind);
  }
 }
 assert.equal(gatewayKind('codex: no native client on PATH','2'),'configuration');
 assert.equal(gatewayKind('429 Too Many Requests','2'),'limits');
 assert.equal(gatewayKind('401 Unauthorized','2'),'auth');
 assert.equal(gatewayKind('','ETIMEDOUT'),'timeout');
 assert.equal(gatewayKind('','3'),'running');
 assert.equal(gatewayKind(hostile,'2'),'provider');
});

test('expert refusals before the gateway call carry a fixed category',t=>{
 const base=fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-kind-')));
 const before=['Z3_GATEWAY','ZODCHI_ROLES'].map(name=>[name,process.env[name]]);
 t.after(()=>{
  for(const [name,value] of before){
   if(value===undefined)delete process.env[name];
   else process.env[name]=value;
  }
  fs.rmSync(base,{recursive:true,force:true,maxRetries:5});
 });
 const gateway=path.join(base,'gateway.bin'),roles=path.join(base,'roles.json'),dir=path.join(base,'private');
 fs.mkdirSync(dir);
 fs.writeFileSync(gateway,'');
 fs.writeFileSync(roles,'{}');
 fs.writeFileSync(path.join(base,'big.txt'),'a'.repeat((1<<20)+1));
 Object.assign(process.env,{Z3_GATEWAY:gateway,ZODCHI_ROLES:roles});
 const call=()=>expert('plan',base,{files:['big.txt'],checks:[]},'goal','fixture-key',dir,{provider:'claude',model:'sonnet',effort:'medium'});
 assert.throws(call,{category:'oversized-prompt'});
 assert.deepEqual(fs.readdirSync(dir),[]);
 delete process.env.Z3_GATEWAY;
 assert.throws(call,{category:'missing-gateway'});
 process.env.Z3_GATEWAY=gateway;
 delete process.env.ZODCHI_ROLES;
 assert.throws(call,{category:'missing-roles'});
});
