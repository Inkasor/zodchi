import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {createHash,randomUUID} from 'node:crypto';
import {spawnSync} from 'node:child_process';
import {pathToFileURL,fileURLToPath} from 'node:url';

const moduleUrl=pathToFileURL(path.join(path.dirname(fileURLToPath(import.meta.url)),'project-history.mjs')).href;
const sha=data=>createHash('sha256').update(data).digest('hex');
const plain=value=>value!==null&&typeof value==='object'&&[Object.prototype,null].includes(Object.getPrototypeOf(value));
const canon=value=>JSON.stringify(value,(_,item)=>plain(item)?Object.fromEntries(Object.keys(item).sort().map(name=>[name,item[name]])):item);
const BASE='a'.repeat(40);
const plan={steps:['GOALMARKER step']};
const write={file:'FILEMARKER.json',patchHash:'b'.repeat(64),receipt:{patch:'PATCHMARKER',checks:[{name:'unit',code:0,file:'FILEMARKER.js'}]}};
const approved={approved:true,findings:[]};

function fixture(t){
 const temp=fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(),'history-')));
 t.after(()=>fs.rmSync(temp,{recursive:true,force:true}));
 const repo=path.join(temp,'repo'),home=path.join(temp,'home'),config=path.join(temp,'gitconfig');
 fs.mkdirSync(repo);
 fs.writeFileSync(config,'');
 const env=Object.fromEntries(Object.entries(process.env).filter(([name])=>!name.toUpperCase().startsWith('GIT_')));
 Object.assign(env,{ZODCHI_HOME:home,GIT_CONFIG_GLOBAL:config,GIT_CONFIG_NOSYSTEM:'1'});
 const git=(...args)=>assert.equal(spawnSync('git',args,{cwd:repo,env,windowsHide:true}).status,0);
 git('init','-q');
 git('config','user.name','test');
 git('config','user.email',['fixture','example.invalid'].join('@'));
 git('-c','commit.gpgsign=false','commit','-q','--allow-empty','-m','init');
 const store=path.join(home,'project-staged',sha(repo).slice(0,16));
 const code=`import {history} from ${JSON.stringify(moduleUrl)};try{history(JSON.parse(process.argv[1]));}catch(error){process.stderr.write(error.message);process.exit(1);}`;
 const run=(...args)=>spawnSync(process.execPath,['--input-type=module','-e',code,JSON.stringify(args)],{cwd:repo,env,encoding:'utf8',windowsHide:true});
 const read=(...args)=>{
  const child=run(...args);
  assert.equal(child.status,0,child.stderr);
  return JSON.parse(child.stdout);
 };
 return {temp,repo,home,store,env,run,read,receiptDir:path.join(repo,'.git','zodchi-project')};
}
function session(store,data,{identity={},done=true}={}){
 const key=randomUUID(),root=path.join(store,'state-'+key);
 const id={base:BASE,profilePath:'profile.json',profileHash:'c'.repeat(64),goalHash:'d'.repeat(64),...identity};
 fs.mkdirSync(path.join(root,'files'),{recursive:true});
 fs.writeFileSync(path.join(root,'state.json'),JSON.stringify({identity:id,data,checksum:sha(canon([id,data]))}));
 fs.writeFileSync(path.join(root,'lock.1'),JSON.stringify({pid:1,host:'HOSTMARKER'}));
 if(done)fs.writeFileSync(path.join(root,'lock.1.done'),'');
 return key;
}
function snapshot(dir){
 return fs.readdirSync(dir,{withFileTypes:true}).sort((a,b)=>a.name<b.name?-1:1).flatMap(item=>{
  const file=path.join(dir,item.name);
  return item.isDirectory()?[file,...snapshot(file)]:[file+' '+sha(fs.readFileSync(file))];
 });
}

test('missing store gives an empty history and creates nothing',t=>{
 const f=fixture(t);
 assert.deepEqual(f.read(),{sessions:[],receipts:{items:[],corrupt:0}});
 assert.equal(fs.existsSync(f.home),false);
});

test('list and detail correlate saved data by UUID without leaking content',t=>{
 const f=fixture(t);
 const key=session(f.store,{plan,write,review:{approved:true,findings:['ERRORMARKER']},planJob:{key:randomUUID(),usage:{input:5,note:'GOALMARKER'}}});
 assert.equal(f.read().sessions[0].key,key);
 const child=f.run(key);
 assert.equal(child.status,0,child.stderr);
 assert.doesNotMatch(child.stdout,/MARKER/);
 const {session:found}=JSON.parse(child.stdout);
 assert.equal(found.base,BASE);
 assert.equal(found.profilePath,'profile.json');
 assert.deepEqual(found.review,{approved:true,findingsCount:1});
 assert.deepEqual(found.planJob.usage,{input:5});
 assert.deepEqual(found.write.checks,[{name:'unit',code:0}]);
 const missing=randomUUID();
 assert.deepEqual(f.read(missing).session,{key:missing,status:'missing'});
});

test('stage and next action follow saved data',t=>{
 const f=fixture(t);
 const cases=[
  [{},'none','plan'],
  [{plan},'plan','write'],
  [{plan,write},'write','review'],
  [{plan,write,review:{approved:false,findings:[]}},'review','rejected'],
  [{plan,write,review:approved},'review','commit (--commit)'],
  [{plan,write,review:approved,commit:'e'.repeat(40)},'commit','none']
 ];
 for(const [data,stage,next] of cases){
  const found=f.read(session(f.store,data)).session;
  assert.deepEqual([found.stage,found.nextAction],[stage,next]);
 }
});

test('work mode reports failures, cancellation and a patch that is not applied',t=>{
 const f=fixture(t),identity={work:true};
 const unit=[{name:'unit',code:1}];
 const skipped=f.read(session(f.store,{plan,write,skippedReview:true,baseline:{checks:unit}},{identity})).session;
 assert.equal(skipped.mode,'work');
 assert.equal(skipped.nextAction,'transfer');
 assert.equal(skipped.transfer,'checked patch awaiting explicit transfer, not applied');
 assert.deepEqual(skipped.baseline,{recorded:true,checks:unit});
 const failed=f.read(session(f.store,{plan,workFailure:{phase:'write',checks:unit}},{identity})).session;
 assert.equal(failed.nextAction,'fix-and-resume');
 assert.deepEqual(failed.failure,{phase:'write',checks:unit});
 const cancelled=f.read(session(f.store,{plan,write,cancelled:true},{identity})).session;
 assert.deepEqual([cancelled.status,cancelled.nextAction,cancelled.transfer],['cancelled','none',undefined]);
});

test('corrupt state is reported without failing',t=>{
 const f=fixture(t);
 const broken=session(f.store,{}),changed=session(f.store,{});
 fs.writeFileSync(path.join(f.store,'state-'+broken,'state.json'),'{ERRORMARKER');
 const file=path.join(f.store,'state-'+changed,'state.json');
 fs.writeFileSync(file,JSON.stringify({...JSON.parse(fs.readFileSync(file,'utf8')),data:{plan}}));
 for(const key of [broken,changed])assert.deepEqual(f.read(key).session,{key,status:'corrupt'});
 assert.equal(f.read().sessions.length,2);
});

test('an unreleased lock is not reported as active',t=>{
 const f=fixture(t);
 const found=f.read(session(f.store,{plan},{done:false})).session;
 assert.equal(found.lock,'unreleased');
 assert.equal(found.lockNote,'may be running or interrupted');
});

test('invalid arguments are refused',t=>{
 const f=fixture(t);
 for(const args of [['nope'],[randomUUID(),randomUUID()]]){
  const child=f.run(...args);
  assert.equal(child.status,1);
  assert.equal(child.stderr,'history: usage project history [UUID [--patch]]');
 }
});

test('links are rejected',t=>{
 const f=fixture(t),outside=path.join(f.temp,'outside'),key=session(outside,{plan});
 fs.mkdirSync(f.store,{recursive:true});
 try{
  fs.symlinkSync(path.join(outside,'state-'+key),path.join(f.store,'state-'+key),'junction');
  fs.symlinkSync(outside,f.receiptDir,'junction');
 }catch(error){
  if(error.code!=='EPERM')throw error;
  t.skip('links are not permitted');
  return;
 }
 const result=f.read(key);
 assert.deepEqual(result.session,{key,status:'rejected-link'});
 assert.equal(result.receipts.status,'rejected-link');
});

test('receipts are bounded and filtered, and nothing is written',t=>{
 const f=fixture(t);
 session(f.store,{plan,write},{done:false});
 fs.mkdirSync(f.receiptDir);
 const save=(name,text,time)=>{
  const file=path.join(f.receiptDir,name);
  fs.writeFileSync(file,text);
  fs.utimesSync(file,time,time);
 };
 for(let index=0;index<25;index++)save('run-'+index+'.json',JSON.stringify({kind:'run',phase:'write',goal:'GOALMARKER',
  patch:'PATCHMARKER',error:'ERRORMARKER',file:'FILEMARKER.js',host:'HOSTMARKER',
  checks:[{name:'unit',code:0,output:'ERRORMARKER'}],totals:{tokens:index},usage:{input:1,note:'GOALMARKER'}}),1000+index);
 const before=[snapshot(f.home),snapshot(path.join(f.repo,'.git'))];
 const child=f.run();
 assert.equal(child.status,0,child.stderr);
 assert.doesNotMatch(child.stdout,/MARKER/);
 const {items}=JSON.parse(child.stdout).receipts;
 assert.equal(items.length,20);
 assert.deepEqual(items[0],{kind:'run',phase:'write',phases:null,checks:[{name:'unit',code:0}],totals:{tokens:24},usage:{input:1}});
 assert.deepEqual([snapshot(f.home),snapshot(path.join(f.repo,'.git'))],before);
 save('broken.json','{ERRORMARKER',2000);
 assert.equal(f.read().receipts.corrupt,1);
});

test('detail reports allowlisted work options and writer usage',t=>{
 const f=fixture(t);
 const data={plan,write:{...write,receipt:{...write.receipt,usage:{input:3,output:4,note:'GOALMARKER'}}}};
 const work={prove:'unit',review:false,regression:false,extra:'GOALMARKER',file:'FILEMARKER.js'};
 const key=session(f.store,data,{identity:{work}});
 const child=f.run(key);
 assert.equal(child.status,0,child.stderr);
 assert.doesNotMatch(child.stdout,/MARKER/);
 assert.equal(child.stdout.includes(JSON.stringify(f.temp).slice(1,-1)),false);
 const {session:found}=JSON.parse(child.stdout);
 assert.equal(found.mode,'work');
 assert.deepEqual(found.workOptions,{prove:'unit',review:false,regression:false});
 assert.deepEqual(found.write.usage,{input:3,output:4});
 assert.equal('workOptions' in f.read().sessions[0],false);
 const bare=session(f.store,{plan},{identity:{work:true}});
 assert.equal(f.read(bare).session.workOptions,null);
});

test('receipts with mode are recognised without leaking extra fields',t=>{
 const f=fixture(t);
 fs.mkdirSync(f.receiptDir);
 const save=(mode,phase,time)=>{
  const file=path.join(f.receiptDir,mode+'.json');
  fs.writeFileSync(file,JSON.stringify({mode,phase,key:randomUUID(),usage:{input:2,note:'GOALMARKER'},
   checks:[{name:'unit',code:0,output:'ERRORMARKER'}],file:'FILEMARKER.js'}));
  fs.utimesSync(file,time,time);
 };
 save('check','baseline',3000);
 save('apply','apply',2000);
 save('bogus','write',1000);
 const child=f.run();
 assert.equal(child.status,0,child.stderr);
 assert.doesNotMatch(child.stdout,/MARKER/);
 assert.equal(child.stdout.includes(JSON.stringify(f.temp).slice(1,-1)),false);
 const expected=(kind,phase)=>({kind,phase,phases:null,checks:[{name:'unit',code:0}],totals:null,usage:{input:2}});
 assert.deepEqual(JSON.parse(child.stdout).receipts.items,
  [expected('check','baseline'),expected('apply','apply'),expected(null,'write')]);
});

test('work options keep prove only as a lower-case check name',t=>{
 const f=fixture(t);
 for(const [prove,expected] of [['unit','unit'],[true,null],['Unit',null],['bad/name',null],[null,null]]){
  const key=session(f.store,{plan},{identity:{work:{prove,review:true,regression:false}}});
  assert.deepEqual(f.read(key).session.workOptions,{prove:expected,review:true,regression:false});
 }
});

test('transfer hint appears only after a decision',t=>{
 const f=fixture(t),hint='checked patch awaiting explicit transfer, not applied';
 const cases=[
  [{plan,write},false,undefined],
  [{plan,write},true,undefined],
  [{plan,write,review:{approved:false,findings:[]}},false,undefined],
  [{plan,write,review:{approved:false,findings:[]},skippedReview:true},true,undefined],
  [{plan,write,skippedReview:true},false,undefined],
  [{plan,write,skippedReview:true},true,hint],
  [{plan,write,review:approved},false,hint],
  [{plan,write,review:approved},true,hint]
 ];
 for(const [data,work,expected] of cases){
  const found=f.read(session(f.store,data,{identity:work?{work:true}:{}})).session;
  assert.equal(found.transfer,expected);
 }
 assert.equal(f.read(session(f.store,{plan,write})).session.nextAction,'review');
});

const edits=[{file:'a.js',old:'one',new:'two'}];
const create=[{file:'b.js',content:'three'}];
function patchSession(f,{identity={},envelope={},patch={edits,create},text,change=()=>{}}={}){
 const value={version:1,base:BASE,profileHash:'c'.repeat(64),patch,hash:sha(JSON.stringify(patch)),
  goal:'GOALMARKER',secret:'SECRETMARKER',...envelope};
 const bytes=Buffer.from(text??JSON.stringify(value));
 const name='patch-'+randomUUID()+'.json';
 const data={plan,review:{...approved},write:{file:name,patchHash:sha(bytes),
  receipt:{ok:true,checks:[{name:'unit',code:0}],error:'ERRORMARKER'}}};
 change(data);
 const key=session(f.store,data,{identity});
 const file=path.join(f.store,'state-'+key,'files',name);
 fs.writeFileSync(file,bytes);
 return {key,file};
}
function refused(f,key,reason){
 const child=f.run(key,'--patch');
 assert.deepEqual([child.status,child.stdout,child.stderr],[1,'','history: patch unavailable: '+reason]);
}
const skip=data=>{delete data.review;data.skippedReview=true;};

test('explicit --patch shows only the checked edits and writes nothing',t=>{
 const f=fixture(t);
 fs.mkdirSync(f.receiptDir);
 const staged=patchSession(f,{patch:{edits,create,note:'SECRETMARKER'}});
 const skipped=patchSession(f,{identity:{work:{prove:'unit',review:false,regression:false}},change:skip});
 const bare=patchSession(f,{patch:{edits}});
 const before=[snapshot(f.home),snapshot(path.join(f.repo,'.git'))];
 for(const [key,expected] of [[staged.key,{edits,create}],[skipped.key,{edits,create}],[bare.key,{edits}]]){
  const child=f.run(key,'--patch');
  assert.equal(child.status,0,child.stderr);
  assert.doesNotMatch(child.stdout,/MARKER/);
  assert.equal(child.stdout.includes(JSON.stringify(f.temp).slice(1,-1)),false);
  const result=JSON.parse(child.stdout);
  assert.deepEqual(Object.keys(result).sort(),['patch','session']);
  assert.equal(result.session.key,key);
  assert.deepEqual(result.patch,expected);
 }
 assert.equal('patch' in f.read(staged.key),false);
 assert.deepEqual([snapshot(f.home),snapshot(path.join(f.repo,'.git'))],before);
});

test('--patch refuses unready sessions and untrusted patch files',t=>{
 const f=fixture(t);
 refused(f,randomUUID(),'session not found');
 const unready=[
  {change:data=>{data.write.receipt.ok=false;}},
  {change:data=>{delete data.write.receipt.ok;}},
  {change:data=>{data.cancelled=true;}},
  {change:data=>{data.review.approved=false;}},
  {change:data=>{delete data.review;}},
  {change:skip},
  {identity:{work:true},change:data=>{data.review.approved=false;data.skippedReview=true;}}
 ];
 for(const options of unready)refused(f,patchSession(f,options).key,'not ready');
 const invalid=[
  {change:data=>{data.write.file='FILEMARKER.json';}},
  {change:data=>{data.write.file='../'+data.write.file;}},
  {envelope:{pad:'x'.repeat(1<<20)}}
 ];
 for(const options of invalid)refused(f,patchSession(f,options).key,'file invalid');
 const missing=patchSession(f);
 fs.rmSync(missing.file);
 refused(f,missing.key,'file invalid');
 const changed=patchSession(f);
 fs.appendFileSync(changed.file,' ');
 refused(f,changed.key,'hash mismatch');
 const mismatched=[
  {envelope:{hash:'e'.repeat(64)}},
  {envelope:{base:'f'.repeat(40)}},
  {envelope:{profileHash:'f'.repeat(64)}},
  {envelope:{version:2}},
  {patch:{edits:'SECRETMARKER'}},
  {text:'{ERRORMARKER'}
 ];
 for(const options of mismatched)refused(f,patchSession(f,options).key,'envelope mismatch');
 const broken=patchSession(f);
 fs.writeFileSync(path.join(f.store,'state-'+broken.key,'state.json'),'{ERRORMARKER');
 refused(f,broken.key,'session not found');
 for(const args of [['--patch'],[broken.key,'--PATCH'],[broken.key,'--patch','x']]){
  const child=f.run(...args);
  assert.equal(child.status,1);
  assert.equal(child.stderr,'history: usage project history [UUID [--patch]]');
 }
});

test('--patch rejects a hard-linked patch file',t=>{
 const f=fixture(t),{key,file}=patchSession(f);
 try{
  fs.linkSync(file,path.join(f.temp,'second'));
 }catch(error){
  if(error.code!=='EPERM')throw error;
  t.skip('links are not permitted');
  return;
 }
 refused(f,key,'file invalid');
});

test('--patch rejects a linked files directory',t=>{
 const f=fixture(t),{key,file}=patchSession(f);
 const files=path.dirname(file),outside=path.join(f.temp,'outside');
 fs.renameSync(files,outside);
 try{
  fs.symlinkSync(outside,files,'junction');
 }catch(error){
  if(error.code!=='EPERM')throw error;
  t.skip('links are not permitted');
  return;
 }
 refused(f,key,'session not found');
});

function recent(f,...args){
 const code=`import {recentSessions} from ${JSON.stringify(moduleUrl)};process.stdout.write(JSON.stringify(recentSessions(...JSON.parse(process.argv[1]))));`;
 const child=spawnSync(process.execPath,['--input-type=module','-e',code,JSON.stringify(args)],{cwd:f.repo,env:f.env,encoding:'utf8',windowsHide:true});
 assert.equal(child.status,0,child.stderr);
 return {stdout:child.stdout,items:JSON.parse(child.stdout)};
}
const HINT='checked patch awaiting explicit transfer, not applied';

test('recentSessions reports profile, commit, review decision and check counts',t=>{
 const f=fixture(t),commit='e'.repeat(40);
 const passed={name:'unit',code:0};
 const mixed={...write,receipt:{checks:[passed,{name:'lint',code:1}]}};
 const staged=session(f.store,{plan,write:mixed,review:approved});
 const committed=session(f.store,{plan,write,review:approved,commit,applyChecks:[passed,passed,passed]});
 const skipped=session(f.store,{plan,write,skippedReview:true},{identity:{work:true}});
 const rejected=session(f.store,{plan,write,review:{approved:false,findings:[]}});
 const planned=session(f.store,{plan});
 const {items}=recent(f);
 assert.equal(items.length,5);
 const common=key=>({key,status:'ok',mode:'staged',profilePath:'profile.json',commit:null,reviewApproved:null,skippedReview:false,checks:{passed:1,total:1}});
 const expected=[
  {...common(staged),stage:'review',nextAction:'commit',transfer:HINT,reviewApproved:true,checks:{passed:1,total:2}},
  {...common(committed),stage:'commit',nextAction:'none',commit,reviewApproved:true,checks:{passed:3,total:3}},
  {...common(skipped),mode:'work',stage:'write',nextAction:'transfer',transfer:HINT,skippedReview:true},
  {...common(rejected),stage:'review',nextAction:'rejected',reviewApproved:false},
  {...common(planned),stage:'plan',nextAction:'write',checks:null}
 ];
 for(const item of expected)assert.deepEqual(items.find(found=>found.key===item.key),item);
});

test('recentSessions drops untrusted values and saved content',t=>{
 const f=fixture(t);
 const noisy={name:'unit',code:0,output:'ERRORMARKER',file:'FILEMARKER.js'};
 const unsafe={...write,receipt:{output:'ERRORMARKER',checks:[noisy,{name:'lint',code:null}]}};
 const absolute=session(f.store,{plan,write:unsafe,review:{approved:true,findings:['ERRORMARKER']},commit:'COMMITMARKER'},
  {identity:{profilePath:path.join(f.temp,'PROFILEMARKER.json')}});
 const parent=session(f.store,{plan,write,commit:'e'.repeat(40),applyChecks:[noisy]},{identity:{profilePath:'../PROFILEMARKER'}});
 const broken=session(f.store,{});
 fs.writeFileSync(path.join(f.store,'state-'+broken,'state.json'),'{ERRORMARKER');
 const {stdout,items}=recent(f);
 assert.doesNotMatch(stdout,/MARKER/);
 assert.doesNotMatch(stdout,/--commit/);
 assert.equal(stdout.includes(JSON.stringify(f.temp).slice(1,-1)),false);
 const find=key=>items.find(item=>item.key===key);
 assert.deepEqual([find(absolute).profilePath,find(absolute).commit,find(absolute).checks],[null,null,{passed:1,total:2}]);
 assert.deepEqual([find(parent).profilePath,find(parent).checks],[null,{passed:1,total:1}]);
 assert.deepEqual(find(broken),{key:broken,status:'corrupt',profilePath:null,commit:null,reviewApproved:null,skippedReview:false,checks:null});
 const keys=['checks','commit','key','mode','nextAction','profilePath','reviewApproved','skippedReview','stage','status'];
 for(const key of [absolute,parent])assert.deepEqual(Object.keys(find(key)).filter(name=>name!=='transfer').sort(),keys);
 for(const item of items)assert.equal(Object.values(item).some(Array.isArray),false);
});

test('recentSessions is bounded and writes nothing',t=>{
 const f=fixture(t);
 assert.deepEqual(recent(f).items,[]);
 assert.equal(fs.existsSync(f.home),false);
 for(let index=0;index<7;index++)session(f.store,{plan,write},{done:false});
 const before=[snapshot(f.home),snapshot(path.join(f.repo,'.git'))];
 assert.equal(recent(f,2).items.length,2);
 assert.equal(recent(f).items.length,5);
 assert.deepEqual([snapshot(f.home),snapshot(path.join(f.repo,'.git'))],before);
});

test('history list keeps its fields next to the guide projection',t=>{
 const f=fixture(t);
 session(f.store,{plan,write,review:approved});
 const [found]=f.read().sessions;
 assert.deepEqual(Object.keys(found).sort(),['base','commit','key','lock','mode','nextAction','profilePath','review','stage','status','transfer']);
 assert.equal(found.nextAction,'commit (--commit)');
});

function getGuide(f){
  const script=fileURLToPath(new URL('./cycle.mjs',import.meta.url));
  const env={...f.env,HOME:f.home,USERPROFILE:f.home,XDG_CONFIG_HOME:f.home};
  delete env.GIT_CONFIG_GLOBAL;
  delete env.GIT_CONFIG_NOSYSTEM;
  const child=spawnSync(process.execPath,[script,'project','guide'],{cwd:f.repo,env,encoding:'utf8',windowsHide:true});
  assert.equal(child.status,0,child.stderr);
  assert.doesNotMatch(child.stdout,/MARKER/);
  return JSON.parse(child.stdout);
}

test('unique short history references resolve locally for reading only',t=>{
 const f=fixture(t),{key}=patchSession(f,{identity:{work:{prove:'unit',review:false,regression:false}},change:skip});
 const short=key.slice(0,8);
 const before=snapshot(f.home);
 assert.deepEqual(f.read(short.toUpperCase()),f.read(key));
 const patch=f.read(key,'--patch');
 assert.deepEqual(f.read(short,'--patch'),patch);
 const guide=getGuide(f);
 assert.equal(guide.history[0].key,key);
 assert.equal(guide.history[0].shortId,short);
 assert.deepEqual(guide.commands.detail,['project','history',short]);
 assert.deepEqual(guide.commands.inspect,['project','history',short,'--patch']);
 assert.ok(guide.next.includes(short));
 assert.deepEqual(snapshot(f.home),before);
 const other=short+randomUUID().slice(8);
 fs.mkdirSync(path.join(f.store,'state-'+other));
 for(const ref of [short,short.toUpperCase(),short.slice(0,7),short+'0','../../..',short==='ffffffff'?'00000000':'ffffffff']){
  for(const extra of [[],['--patch']]){
   const result=f.run(ref,...extra);
   assert.equal(result.status,1);
   assert.equal(result.stdout,'');
   assert.doesNotMatch(result.stderr,/MARKER/);
  }
 }
 assert.deepEqual(f.read(key,'--patch'),patch);
 const ambiguous=getGuide(f);
 assert.ok(!ambiguous.history.find(item=>item.key===key).shortId);
 assert.deepEqual(ambiguous.commands.inspect,['project','history',key,'--patch']);
});

test('completed work only offers its history, with no new patch action',t=>{
 const f=fixture(t);
 const key=session(f.store,{plan,write,review:approved,commit:'d'.repeat(40)});
 const info=getGuide(f);
 assert.equal(info.history[0].nextAction,'none');
 assert.deepEqual(info.commands.detail,['project','history',key.slice(0,8)]);
 assert.equal(info.commands.inspect,null);
 assert.doesNotMatch(info.next,/--patch|--commit/);
});
