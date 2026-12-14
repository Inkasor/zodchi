// Offline integration test of the project work command. The gateway is faked, no real model calls.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';

const CYCLE=path.join(path.dirname(fileURLToPath(import.meta.url)),'cycle.mjs');
const SOURCE="export const greeting = 'hello';\n";
const PATCHED=SOURCE.replace("'hello'","'hi'");
const OTHER="export const unused = 'UNUSED_OTHER_MARKER';\n";
const UUID=/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const PLANNED=['expert-scope-prompt.txt','author-prompt.txt'];

// Preloaded into the CLI process: answers by role prompt name and logs every call.
function fakeGateway(){
 const cp=require('node:child_process'),fs=require('node:fs'),path=require('node:path');
 const answers={
  'expert-scope-prompt.txt':{steps:['change greeting'],files:['app/greet.js'],create:[],risk:false},
  'author-prompt.txt':{edits:[{file:'app/greet.js',old:"'hello'",new:"'hi'"}]},
  'expert-review-prompt.txt':{approved:true,findings:[]}
 };
 const real=cp.spawnSync;
 cp.spawnSync=function(command,args){
  if(command!==process.env.Z3_GATEWAY)return real.apply(this,arguments);
  const reply=(status,stdout,stderr='')=>({status,signal:null,stdout,stderr});
  // A quota refusal uses the error field on stdout, a 401 refusal uses the last stderr line.
  const refuse=kind=>kind==='quota'?reply(1,JSON.stringify({error:'quota exceeded PRIVATE_MARKER'})):reply(1,'','HTTP 401 Unauthorized PRIVATE_MARKER');
  if(args[0]!=='run')return reply(1,'');
  const prompt=args[args.indexOf('--prompt')+1],name=path.basename(prompt);
  fs.appendFileSync(process.env.FAKE_CALLS,name+'\n');
  if(name==='author-prompt.txt')fs.writeFileSync(process.env.FAKE_AUTHOR,fs.readFileSync(prompt));
  if(name==='expert-scope-prompt.txt')fs.appendFileSync(process.env.FAKE_SCOPE,fs.readFileSync(prompt,'utf8')+'\x1e');
  if(name==='expert-scope-prompt.txt'&&process.env.FAKE_PLAN_REFUSE)return refuse(process.env.FAKE_PLAN_REFUSE);
  if(name==='author-prompt.txt'&&process.env.FAKE_AUTHOR_REFUSE)return refuse(process.env.FAKE_AUTHOR_REFUSE);
  // Simulated failures, each only on the first matching call when its flag is set.
  const once=flag=>{
   const marker=path.join(process.env.FAKE_STATE,flag);
   if(process.env[flag]!=='1'||fs.existsSync(marker))return false;
   fs.writeFileSync(marker,'');
   return true;
  };
  if(name==='author-prompt.txt'&&once('FAKE_AUTHOR_BAD_ONCE'))return reply(0,JSON.stringify({edits:[{file:'app/greet.js',old:"'hello'",new:"'hey'"}]}));
  if(name==='expert-review-prompt.txt'&&once('FAKE_VETO_ONCE'))return reply(0,JSON.stringify({approved:false,findings:['VETO_FINDING_MARKER']}));
  return Object.hasOwn(answers,name)?reply(0,JSON.stringify(answers[name])):reply(1,'');
 };
 require('node:module').syncBuiltinESMExports();
}

function fixture(t,flags={}){
 const base=fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-work-')));
 t.after(()=>fs.rmSync(base,{recursive:true,force:true,maxRetries:5}));
 const root=path.join(base,'repo'),tmp=path.join(base,'tmp'),input=path.join(base,'input'),home=path.join(base,'home');
 for(const dir of [root,tmp,input,home])fs.mkdirSync(dir);

 const goal=path.join(input,'goal.txt'),callLog=path.join(input,'calls'),authorLog=path.join(input,'author');
 const preload=path.join(input,'gateway.cjs'),gateway=path.join(input,'gateway.bin');
 const roles=path.join(input,'roles.json'),checkLog=path.join(input,'checks.log');
 fs.writeFileSync(goal,'change the greeting\n');
 for(const file of [callLog,authorLog,gateway,checkLog])fs.writeFileSync(file,'');
 fs.writeFileSync(preload,`(${fakeGateway})();\n`);
 fs.writeFileSync(roles,'{}');
 const scopeLog=path.join(input,'scope'),state=path.join(input,'state');
 fs.writeFileSync(scopeLog,'');
 fs.mkdirSync(state);

 const env=Object.fromEntries(Object.entries(process.env).filter(([key])=>!/^(Z3_|ZODCHI_|GIT_|FAKE_|NODE_TEST_CONTEXT|NODE_OPTIONS|(HOME|USERPROFILE|XDG_CONFIG_HOME|TEMP|TMP|TMPDIR)$)/i.test(key)));
 Object.assign(env,{
  HOME:home,USERPROFILE:home,XDG_CONFIG_HOME:home,TEMP:tmp,TMP:tmp,TMPDIR:tmp,
  GIT_ALLOW_PROTOCOL:'file',Z3_TRUSTED_ROOT:root,
  // The offline fixture only needs a native --version probe. Gateway calls are mocked above.
  ZODCHI_CLAUDE_BIN:process.execPath,
  Z3_PROVIDER:'claude',Z3_MODEL:'sonnet',Z3_EFFORT:'medium',Z3_GATEWAY:gateway,ZODCHI_ROLES:roles,
  NODE_OPTIONS:'--require '+JSON.stringify(preload),
  FAKE_CALLS:callLog,FAKE_AUTHOR:authorLog,FAKE_SCOPE:scopeLog,FAKE_STATE:state
 });
 Object.assign(env,flags);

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

 write('app/greet.js',SOURCE);
 write('app/other.js',OTHER);
 // Trusted check, outside the profile files: fails until the greeting is changed.
 write('tools/check.mjs',`// TRUSTED_CHECK_MARKER\nimport fs from 'node:fs';\nfs.appendFileSync(${JSON.stringify(checkLog)},'run\\n');\nif(!/'hi'/.test(fs.readFileSync('app/greet.js','utf8')))process.exit(1);\n`);
 write('profiles/ok.json',JSON.stringify({version:1,name:'work',files:['app/greet.js','app/other.js'],checks:[{name:'greeting',argv:['node','tools/check.mjs'],timeoutMs:60000}]}));
 git('init','-q');
 git('config','core.autocrlf','false');
 git('config','commit.gpgsign','false');
 git('config','user.name','Fixture');
 git('config','user.email',['fixture','example.invalid'].join('@'));
 git('add','--','.');
 git('commit','-qm','fixture');

 const cli=(...args)=>{
  const result=spawnSync(process.execPath,[CYCLE,'project','work','profiles/ok.json',goal,...args],{cwd:root,env,encoding:'utf8',windowsHide:true,timeout:120000});
  assert.equal(result.error,undefined);
  assert.equal(result.signal,null);
  return result;
 };
 const ok=(...args)=>{
  const result=cli('--prove','greeting',...args);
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
 };
 const calls=()=>fs.readFileSync(callLog,'utf8').split('\n').filter(Boolean);
 const author=()=>fs.readFileSync(authorLog,'utf8');
 const checkRuns=()=>fs.readFileSync(checkLog,'utf8').split('\n').filter(Boolean).length;
 const scope=()=>fs.readFileSync(scopeLog,'utf8').split('\x1e').filter(Boolean);
 const parse=result=>JSON.parse(result.stdout.trim().split('\n')[0]);
 return {read,git,ok,fails,snapshot,calls,author,checkRuns,cli,scope,parse};
}

// Planner and author refusals: the provider text holds a private marker and must never be repeated.
const MARKER='PRIVATE_MARKER';
const REFUSALS=[['quota','limits, provider rate or usage limit reached'],['401','auth, check the provider login']];
function refusedRun(f){
 const before=f.snapshot(),result=f.cli('--prove','greeting');
 assert.notEqual(result.status,0,result.stdout);
 assert.deepEqual(f.snapshot(),before);
 const out=result.stdout+result.stderr;
 for(const raw of [MARKER,'quota exceeded','Unauthorized','HTTP 401','monitor key',os.tmpdir()])assert.ok(!out.includes(raw),'leaked: '+raw);
 assert.doesNotMatch(out,/\n\s+at /);
 return out;
}

test('work reports planner refusal category and key without leaking provider text',t=>{
 for(const [kind,reason] of REFUSALS){
  const f=fixture(t,{FAKE_PLAN_REFUSE:kind});
  const out=refusedRun(f);
  assert.deepEqual(f.calls(),['expert-scope-prompt.txt']);
  assert.match(out,new RegExp('staged plan phase failed: plan request failed: '+reason+'; gateway key [0-9a-f-]{36}; resume key [0-9a-f-]{36}'));
 }
});

test('work reports author refusal category and key without leaking provider text',t=>{
 for(const [kind,reason] of REFUSALS){
  const f=fixture(t,{FAKE_AUTHOR_REFUSE:kind});
  const out=refusedRun(f);
  assert.deepEqual(f.calls(),PLANNED);
  const match=out.match(new RegExp('staged write phase failed: author request failed: '+reason+'; gateway key ([a-z0-9-]+); resume key [0-9a-f-]{36}'));
  assert.ok(match,out);
  assert.ok(!out.includes('unknown'),out);
  // The reported gateway key is the key of the failed author receipt.
  const file=path.join(f.git('rev-parse','--absolute-git-dir'),'zodchi-project',match[1]+'.json');
  const receipt=JSON.parse(fs.readFileSync(file,'utf8'));
  assert.equal(receipt.failure,'propose');
  assert.equal(receipt.ok,false);
 }
});

test('work keeps the tree by default, then commits on resume without model calls',t=>{
 const f=fixture(t),before=f.snapshot();
 const key=f.ok();
 assert.deepEqual(f.calls(),PLANNED);
 assert.deepEqual(f.snapshot(),before);
 assert.ok(f.author().includes(SOURCE.trim()));
 assert.ok(!f.author().includes('UNUSED_OTHER_MARKER'));
 assert.ok(!f.author().includes('TRUSTED_CHECK_MARKER'));
 const runs=f.checkRuns();
 assert.ok(runs>=1);

 f.ok('--resume',key,'--commit');
 assert.deepEqual(f.calls(),PLANNED);
 assert.ok(f.checkRuns()>runs);
 assert.equal(f.git('rev-parse','HEAD^'),before.head);
 assert.equal(f.git('diff','--name-only','HEAD^','HEAD'),'app/greet.js');
 assert.equal(f.git('status','--porcelain','--untracked-files=all'),'');
 assert.equal(f.read('app/greet.js').replaceAll('\r\n','\n'),PATCHED);
 assert.equal(f.read('app/other.js'),OTHER);
});

test('requested review runs after the author and does not commit',t=>{
 const f=fixture(t),before=f.snapshot();
 f.ok('--review');
 assert.deepEqual(f.calls(),[...PLANNED,'expert-review-prompt.txt']);
 assert.deepEqual(f.snapshot(),before);
});

test('wrong or missing proof is refused before any model call',t=>{
 const f=fixture(t);
 f.fails('--prove','absent');
 f.fails();
 assert.deepEqual(f.calls(),[]);
 assert.equal(f.checkRuns(),0);
});

test('resume after a failed check plans again on pristine files without committing',t=>{
 const f=fixture(t,{FAKE_AUTHOR_BAD_ONCE:'1'}),before=f.snapshot();
 const failed=f.cli('--prove','greeting');
 assert.notEqual(failed.status,0,failed.stdout);
 const key=failed.stderr.match(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/i)?.[0];
 assert.ok(key,failed.stderr);
 assert.deepEqual(f.snapshot(),before);
 assert.deepEqual(f.calls(),PLANNED);
 assert.ok(f.checkRuns()>=1);

 const resumed=f.ok('--resume',key);
 assert.deepEqual(f.calls(),[...PLANNED,...PLANNED]);
 // The feedback wording is not pinned here: ignoring run keys, the new plan prompt must still differ.
 const [first,second]=f.scope().map(text=>text.replace(/[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}/gi,'KEY'));
 assert.notEqual(second,first);
 assert.match(second,/"feedback":\{"phase":"checks","checks":\[\{"name":"greeting","code":1\}\]/);
 assert.ok(f.author().includes(SOURCE.trim()));
 assert.ok(!f.author().includes(SOURCE.trim().replace("'hello'","'hey'")));
 assert.deepEqual(f.snapshot(),before);

 f.ok('--resume',resumed,'--commit');
 assert.deepEqual(f.calls(),[...PLANNED,...PLANNED]);
 assert.equal(f.git('rev-parse','HEAD^'),before.head);
 assert.equal(f.git('diff','--name-only','HEAD^','HEAD'),'app/greet.js');
 assert.equal(f.git('status','--porcelain','--untracked-files=all'),'');
 assert.equal(f.read('app/greet.js').replaceAll('\r\n','\n'),PATCHED);
 assert.equal(f.read('app/other.js'),OTHER);
});

test('reviewer veto blocks commit and resume plans again with the findings',t=>{
 const f=fixture(t,{FAKE_VETO_ONCE:'1'}),before=f.snapshot();
 const denied=f.cli('--prove','greeting','--review');
 assert.equal(denied.status,0,denied.stderr);
 const summary=f.parse(denied);
 assert.equal(summary.review.approved,false);
 assert.match(summary.key,UUID);
 f.fails('--prove','greeting','--review','--resume',summary.key,'--commit');
 assert.deepEqual(f.snapshot(),before);
 const reviewed=[...PLANNED,'expert-review-prompt.txt'];
 assert.deepEqual(f.calls(),reviewed);

 const resumed=f.ok('--resume',summary.key,'--review');
 assert.deepEqual(f.calls(),[...reviewed,...reviewed]);
 const [first,second]=f.scope();
 assert.ok(!first.includes('VETO_FINDING_MARKER'));
 assert.ok(second.includes('VETO_FINDING_MARKER'));
 assert.ok(f.author().includes(SOURCE.trim()));
 assert.ok(!f.author().includes(PATCHED.trim()));
 assert.deepEqual(f.snapshot(),before);

 f.fails('--prove','greeting','--resume',resumed,'--commit');
 f.ok('--review','--resume',resumed,'--commit');
 assert.deepEqual(f.calls(),[...reviewed,...reviewed]);
 assert.equal(f.git('rev-parse','HEAD^'),before.head);
 assert.equal(f.git('diff','--name-only','HEAD^','HEAD'),'app/greet.js');
 assert.equal(f.git('status','--porcelain','--untracked-files=all'),'');
 assert.equal(f.read('app/greet.js').replaceAll('\r\n','\n'),PATCHED);
 assert.equal(f.read('app/other.js'),OTHER);
});
