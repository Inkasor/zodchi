// Offline integration tests of the project profile mode. No network, providers or user Git config.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {fileURLToPath,pathToFileURL} from 'node:url';

const scripts=path.dirname(fileURLToPath(import.meta.url));
const SOURCE="export const greeting = 'hello';\nexport const city = 'Тула';\n";
const PATCHED=SOURCE.replace("'hello'","'hi'");
const OTHER='export const other = 1;\n';
const GOOD={edits:[{file:'app/greet.js',old:"'hello'",new:"'hi'"}]};
const LITERAL='a & echo pwned>pwned.txt | %PATH% $(whoami)';
const CHECKER=String.raw`import fs from 'node:fs';
import assert from 'node:assert/strict';
const [mode,extra]=process.argv.slice(2);
const source=fs.readFileSync('app/greet.js','utf8');
assert.match(source,/greeting = '(hello|hi)'/);
if(mode==='candidate'){assert.match(source,/'hi'/);assert.notEqual(fs.realpathSync('.'),extra);}
if(mode==='fail')process.exit(1);
if(mode==='hang')setTimeout(()=>{},30000);
if(mode==='literal')assert.equal(extra,${JSON.stringify(LITERAL)});
if(mode==='tamper-other')fs.appendFileSync('app/other.js','// tampered\n');
if(mode==='tamper-new')fs.writeFileSync('extra.txt','tampered\n');
if(mode==='tamper-self')fs.appendFileSync('app/greet.js','// tampered\n');
`;
const lf=text=>text.replaceAll('\r\n','\n');

function profile(mode,extra){
 const argv=['node','tools/check.mjs',mode,...(extra?[extra]:[])];
 return {version:1,name:'gateway',files:['app/greet.js'],checks:[{name:'test',argv,timeoutMs:mode==='hang'?2000:60000}]};
}

function fixture(t){
 const base=fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-project-')));
 t.after(()=>fs.rmSync(base,{recursive:true,force:true,maxRetries:5}));
 const root=path.join(base,'repo'),tmp=path.join(base,'tmp'),input=path.join(base,'input');
 const home=path.join(base,'home');
 for(const dir of [root,tmp,input,home])fs.mkdirSync(dir);
 const env=Object.fromEntries(Object.entries(process.env).filter(([key])=>!/^(Z3_|ZODCHI_|GIT_|NODE_TEST_CONTEXT|(HOME|USERPROFILE|XDG_CONFIG_HOME|TEMP|TMP|TMPDIR)$)/i.test(key)));
 const pathKey=Object.keys(env).find(key=>key.toUpperCase()==='PATH')??'PATH';
 env[pathKey]=path.dirname(process.execPath)+path.delimiter+(env[pathKey]??'');
 const homes={HOME:home,USERPROFILE:home,XDG_CONFIG_HOME:home};
 Object.assign(env,homes,{TEMP:tmp,TMP:tmp,TMPDIR:tmp,GIT_ALLOW_PROTOCOL:'file',Z3_TRUSTED_ROOT:root});
 const isolated={...homes,PATH:env[pathKey]};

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
 const commit=()=>{git('add','--','.');git('commit','-qm','fixture');};
 const patch=(name,value)=>{
  const file=path.join(input,name+'.json');
  fs.writeFileSync(file,typeof value==='string'?value:JSON.stringify(value));
  return file;
 };
 const cli=(args,overrides={})=>{
  const result=spawnSync(process.execPath,['scripts/cycle.mjs','project',...args],{cwd:root,env:{...env,...overrides},encoding:'utf8',windowsHide:true,timeout:120000});
  assert.equal(result.error,undefined);
  assert.equal(result.signal,null);
  assert.deepEqual(fs.readdirSync(tmp),[],'temporary files left behind');
  return result;
 };
 const ok=(args,overrides)=>{
  const result=cli(args,overrides);
  assert.equal(result.status,0,result.stderr+result.stdout);
  const receipt=JSON.parse(result.stdout);
  assert.equal(receipt.ok,true);
  assert.deepEqual(receipt.checks.map(({name,code})=>({name,code})),[{name:'test',code:0}]);
  assert.equal(receipt.commit,args.includes('--commit')?git('rev-parse','HEAD'):null);
  return receipt;
 };
 const snapshot=()=>({head:git('rev-parse','HEAD'),status:git('status','--porcelain','--untracked-files=all'),greet:read('app/greet.js'),other:read('app/other.js')});
 const fails=(args,overrides,phase)=>{
  const before=snapshot(),result=cli(args,overrides);
  assert.notEqual(result.status,0,args.join(' ')+'\n'+result.stdout);
  assert.deepEqual(snapshot(),before);
  if(!phase)return;
  const receipt=JSON.parse(result.stdout.split('\n')[0]);
  assert.equal(receipt.failure,phase,result.stderr+result.stdout);
  return receipt;
 };

 fs.mkdirSync(path.join(root,'scripts'));
 for(const file of fs.readdirSync(scripts))
  if(file==='cycle.mjs'||file==='tools.mjs'||/^(project|tool)-.*\.mjs$/.test(file))fs.copyFileSync(path.join(scripts,file),path.join(root,'scripts',file));
 write('app/greet.js',SOURCE);
 write('app/other.js',OTHER);
 write('tools/check.mjs',CHECKER);
 const modes={ok:undefined,candidate:root,fail:undefined,hang:undefined,literal:LITERAL,'tamper-other':undefined,'tamper-new':undefined,'tamper-self':undefined};
 for(const [mode,extra] of Object.entries(modes))write('profiles/'+mode+'.json',JSON.stringify(profile(mode,extra)));
 git('init','-q');
 git('config','core.autocrlf','false');
 git('config','commit.gpgsign','false');
 git('config','user.name','Fixture');
 git('config','user.email',['fixture','example.invalid'].join('@'));
 commit();
 return {base,root,env,isolated,read,write,git,commit,patch,cli,ok,fails,snapshot};
}

test('check runs on non-Rust sources and changes nothing',t=>{
 const f=fixture(t),before=f.snapshot();
 f.ok(['check','profiles/ok.json']);
 assert.deepEqual(f.snapshot(),before);
});

test('apply is dry by default and commits only named files with --commit',t=>{
 const f=fixture(t),file=f.patch('good',GOOD),before=f.snapshot();
 f.ok(['apply','profiles/candidate.json',file]);
 assert.deepEqual(f.snapshot(),before);
 f.ok(['apply','profiles/candidate.json',file,'--commit']);
 assert.equal(f.git('rev-parse','HEAD^'),before.head);
 assert.equal(f.git('diff','--name-only','HEAD^','HEAD'),'app/greet.js');
 assert.equal(f.git('status','--porcelain','--untracked-files=all'),'');
 assert.equal(lf(f.read('app/greet.js')),PATCHED);
 assert.equal(f.read('app/other.js'),OTHER);
});

test('LF edit matches a CRLF source',t=>{
 const f=fixture(t);
 f.write('app/greet.js',SOURCE.replaceAll('\n','\r\n'));
 f.commit();
 const edit={file:'app/greet.js',old:"'hello';\nexport const city",new:"'hi';\nexport const city"};
 f.ok(['apply','profiles/candidate.json',f.patch('crlf',{edits:[edit]}),'--commit']);
 assert.equal(lf(f.read('app/greet.js')),PATCHED);
});

test('failed or timed out check leaves the original untouched',t=>{
 const f=fixture(t),file=f.patch('good',GOOD);
 f.ok(['apply','profiles/ok.json',file]);
 for(const mode of ['fail','hang'])f.fails(['apply','profiles/'+mode+'.json',file,'--commit'],undefined,'checks');
});

test('dirty repository is rejected and local work is kept',t=>{
 const f=fixture(t),file=f.patch('good',GOOD);
 f.ok(['apply','profiles/ok.json',file]);
 f.write('app/other.js','local work\n');
 f.fails(['apply','profiles/ok.json',file,'--commit']);
 f.write('app/other.js',OTHER);
 f.write('untracked.txt','local work\n');
 f.fails(['apply','profiles/ok.json',file,'--commit']);
 assert.equal(f.read('untracked.txt'),'local work\n');
});

test('unsafe, ambiguous and disallowed patches are rejected',t=>{
 const f=fixture(t),outside=path.join(f.base,'outside.js');
 fs.writeFileSync(outside,SOURCE);
 f.ok(['apply','profiles/ok.json',f.patch('good',GOOD)]);
 const edit=GOOD.edits[0];
 const bad=[
  '{',
  {...GOOD,checks:[]},
  {edits:[{...edit,argv:['node']}]},
  {edits:[{file:'app/other.js',old:'1',new:'2'}]},
  {edits:[{...edit,file:'../outside.js'}]},
  {edits:[{...edit,file:outside}]},
  {edits:[{...edit,file:'app/new.js'}]},
  {edits:[{...edit,old:'absent'}]},
  {edits:[{...edit,old:'export const'}]}
 ];
 bad.forEach((value,index)=>{
  const receipt=f.fails(['apply','profiles/ok.json',f.patch('bad-'+index,value),'--commit'],undefined,index===0?'patch':'edit');
  if(value.edits?.[0].old==='absent')assert.match(receipt.editReason,/app\/greet\.js/);
 });
 assert.equal(fs.readFileSync(outside,'utf8'),SOURCE);
 assert(!fs.existsSync(path.join(f.root,'app/new.js')));
});

test('non UTF-8 source is not edited',t=>{
 const f=fixture(t),bytes=Buffer.from([0x61,0xff,0x0a]);
 f.write('app/latin.js',bytes);
 f.write('profiles/latin.json',JSON.stringify({...profile('ok'),files:['app/latin.js']}));
 f.commit();
 f.ok(['apply','profiles/ok.json',f.patch('good',GOOD)]);
 f.fails(['apply','profiles/latin.json',f.patch('latin',{edits:[{file:'app/latin.js',old:'a',new:'b'}]}),'--commit'],undefined,'edit');
 assert.deepEqual(fs.readFileSync(path.join(f.root,'app/latin.js')),bytes);
});

test('malformed, outside and untracked profiles are rejected',t=>{
 const f=fixture(t),good=profile('ok'),check=good.checks[0],outside=path.join(f.base,'outside.js');
 fs.writeFileSync(outside,SOURCE);
 fs.writeFileSync(path.join(f.base,'outside.json'),JSON.stringify(good));
 const bad=[
  '{',
  JSON.stringify(good).slice(0,-1)+',}',
  {...good,version:2},
  {...good,extra:true},
  {...good,files:['../outside.js']},
  {...good,files:[outside]},
  {...good,files:['app/missing.js']},
  {...good,checks:[{...check,argv:'node tools/check.mjs'}]},
  {...good,checks:[{...check,shell:true}]},
  {...good,checks:[{...check,timeoutMs:0}]}
 ];
 bad.forEach((value,index)=>f.write('profiles/bad-'+index+'.json',typeof value==='string'?value:JSON.stringify(value)));
 f.commit();
 f.ok(['check','profiles/ok.json']);
 bad.forEach((value,index)=>f.fails(['check','profiles/bad-'+index+'.json']));
 f.fails(['check','../outside.json']);
 fs.appendFileSync(path.join(f.root,'.git/info/exclude'),'\nprofiles/untracked.json\n');
 f.write('profiles/untracked.json',JSON.stringify(good));
 f.fails(['check','profiles/untracked.json']);
});

test('check arguments never pass through a shell',t=>{
 const f=fixture(t),before=f.snapshot();
 f.ok(['check','profiles/literal.json']);
 assert.deepEqual(f.snapshot(),before);
 assert(!fs.existsSync(path.join(f.root,'pwned.txt')));
});

test('checker tampering never reaches the original',t=>{
 const f=fixture(t),file=f.patch('good',GOOD);
 f.ok(['apply','profiles/ok.json',file]);
 for(const mode of ['tamper-other','tamper-new','tamper-self'])f.fails(['apply','profiles/'+mode+'.json',file,'--commit'],undefined,'checks');
 assert(!fs.existsSync(path.join(f.root,'extra.txt')));
});

test('trusted root and CLI arguments are strict',t=>{
 const f=fixture(t),args=['check','profiles/ok.json'];
 f.ok(args);
 for(const value of [undefined,'.',f.base])f.fails(args,{Z3_TRUSTED_ROOT:value});
 f.fails(['unknown','profiles/ok.json']);
 f.fails(['check']);
 f.fails([...args,'--commit']);
 f.fails(['apply','profiles/ok.json',f.patch('good',GOOD),'--force']);
});

test('run without an absolute gateway fails offline',t=>{
 const f=fixture(t);
 f.ok(['check','profiles/ok.json']);
 const goal=path.join(f.base,'input','goal.txt');
 fs.writeFileSync(goal,'change the greeting\n');
 const model={Z3_PROVIDER:'fixture',Z3_MODEL:'fixture',Z3_EFFORT:'low'};
 for(const gateway of [undefined,'gateway'])f.fails(['run','profiles/ok.json',goal,'--commit'],{...model,Z3_GATEWAY:gateway},'propose');
});

test('missing check executable stops run before the gateway starts',t=>{
 const f=fixture(t),missing='zodchi-absent-tool-5c1e8b';
 const value=profile('ok');
 value.checks[0].argv=[missing];
 f.write('profiles/missing-tool.json',JSON.stringify(value));
 f.commit();
 const goal=path.join(f.base,'input','goal.txt');
 fs.writeFileSync(goal,'change the greeting\n');
 const marker=path.join(f.base,'gateway-started'),spy=path.join(f.base,'spy.cjs');
 fs.writeFileSync(spy,`if(!String(process.argv[1]).endsWith('cycle.mjs'))require('node:fs').writeFileSync(${JSON.stringify(marker)},'started');\n`);
 const nodeOptions='--require '+JSON.stringify(spy);
 spawnSync(process.execPath,['gateway-probe'],{cwd:f.base,env:{...process.env,NODE_OPTIONS:nodeOptions},windowsHide:true});
 assert(fs.existsSync(marker),'gateway spy does not work');
 fs.rmSync(marker);
 const before=f.snapshot();
 const result=f.cli(['run','profiles/missing-tool.json',goal,'--commit'],{Z3_PROVIDER:'codex',Z3_MODEL:'fixture',Z3_EFFORT:'low',Z3_GATEWAY:process.execPath,NODE_OPTIONS:nodeOptions});
 assert.notEqual(result.status,0,result.stdout);
 assert((result.stderr+result.stdout).includes(missing),result.stderr+result.stdout);
 assert(!fs.existsSync(marker),'gateway was started');
 assert.deepEqual(f.snapshot(),before);
 if(result.stdout.trim()){
  const receipt=JSON.parse(result.stdout.split('\n')[0]);
  assert.equal(receipt.ok,false);
  assert.equal(receipt.commit,null);
  assert.deepEqual(receipt.files,[]);
  assert.deepEqual(receipt.checks,[]);
 }
});

test('profile reader enforces tool slot bindings',async t=>{
 const f=fixture(t),good=profile('ok');
 good.checks[0].argv=['node','--test','tools/slot.test.mjs'];
 good.checks[0].slot='test';
 f.write('tools/slot.test.mjs',"import test from 'node:test';test('slot',()=>{});");
 f.write('profiles/slot-good.json',JSON.stringify({...good,tools:{test:'node'}}));
 f.write('profiles/slot-bad.json',JSON.stringify({...good,tools:{test:'cargo'}}));
 f.commit();
 const saved=Object.keys(f.isolated).map(key=>[key,process.env[key]]);
 t.after(()=>{
  for(const [key,value] of saved)
   if(value===undefined)delete process.env[key];
   else process.env[key]=value;
 });
 Object.assign(process.env,f.isolated);
 const {readProfile}=await import(pathToFileURL(path.join(scripts,'project-profile.mjs')));
 assert.equal(readProfile(f.root,'profiles/slot-good.json').tools.test,'node');
 assert.throws(()=>readProfile(f.root,'profiles/slot-bad.json'),Error);
});

test('profile reader accepts a one-line purpose and refuses anything else',async t=>{
 const f=fixture(t),purpose='Fixture product: greets people.';
 const bad=['',' ',' padded','padded ',7,null,['text'],'two\nlines','two\rlines','a\tb','a\u0000b','a\u007fb','a\u0085b','a\u2028b','a\u2029b'];
 f.write('profiles/purpose.json',JSON.stringify({...profile('ok'),purpose}));
 bad.forEach((value,index)=>f.write('profiles/purpose-'+index+'.json',JSON.stringify({...profile('ok'),purpose:value})));
 f.commit();
 const saved=Object.keys(f.isolated).map(key=>[key,process.env[key]]);
 t.after(()=>{
  for(const [key,value] of saved)
   if(value===undefined)delete process.env[key];
   else process.env[key]=value;
 });
 Object.assign(process.env,f.isolated);
 const {readProfile}=await import(pathToFileURL(path.join(scripts,'project-profile.mjs')));
 assert.equal(readProfile(f.root,'profiles/purpose.json').purpose,purpose);
 bad.forEach((value,index)=>assert.throws(()=>readProfile(f.root,'profiles/purpose-'+index+'.json'),{message:'invalid purpose'},JSON.stringify(value)));
});

test('profile exports are synchronous and throw Error',async t=>{
 const f=fixture(t);
 const saved=Object.keys(f.isolated).map(key=>[key,process.env[key]]);
 t.after(()=>{
  for(const [key,value] of saved)
   if(value===undefined)delete process.env[key];
   else process.env[key]=value;
 });
 Object.assign(process.env,f.isolated);
 const {readProfile,runChecks}=await import(pathToFileURL(path.join(scripts,'project-profile.mjs')));
 const parsed=readProfile(f.root,'profiles/ok.json');
 assert.equal(parsed.version,1);
 const results=runChecks(f.root,parsed);
 assert.equal(results.length,1);
 assert.equal(results[0].name,'test');
 assert.equal(results[0].code,0);
 assert.equal(typeof results[0].ms,'number');
 assert.throws(()=>readProfile(f.root,'profiles/absent.json'),Error);
 assert.throws(()=>runChecks(f.root,readProfile(f.root,'profiles/fail.json')),Error);
});

function recommendCli(f,cwd,...args){
 const result=spawnSync(process.execPath,[path.join(f.root,'scripts','tools.mjs'),'recommend',...args],{cwd,env:{...f.env,Z3_TRUSTED_ROOT:undefined},encoding:'utf8',windowsHide:true,timeout:120000});
 assert.equal(result.error,undefined);
 assert.equal(result.signal,null);
 assert.deepEqual(fs.readdirSync(path.join(f.base,'tmp')),[],'temporary files left behind');
 return result;
}

function recommended(f,cwd){
 const result=recommendCli(f,cwd);
 assert.equal(result.status,0,result.stderr+result.stdout);
 const value=JSON.parse(result.stdout);
 assert.equal(value.ok,true);
 assert(['selected','choose','draft','unknown'].includes(value.status),result.stdout);
 return value;
}

test('recommend selects only a single tracked profile and runs nothing',t=>{
 const f=fixture(t),value=profile('ok');
 value.checks[0].argv=['node','tools/marker.mjs'];
 f.write('tools/marker.mjs',"import fs from 'node:fs';fs.writeFileSync('executed.txt','yes');\n");
 f.write('config/app.json',JSON.stringify(value));
 f.commit();
 const before=f.snapshot();
 const single=recommended(f,f.root);
 assert.equal(single.status,'selected');
 assert.equal(single.selected,'config/app.json');
 assert.deepEqual(f.snapshot(),before);
 f.write('.zodchi/profiles/second.json',JSON.stringify({...value,name:'second'}));
 f.commit();
 const after=f.snapshot();
 const several=recommended(f,f.root);
 assert.equal(several.status,'choose');
 assert.equal(several.selected,null);
 assert.deepEqual(several.candidates.map(item=>item.path).sort(),['.zodchi/profiles/second.json','config/app.json']);
 assert.equal(recommendCli(f,f.root,'--yes').status,2);
 assert.deepEqual(f.snapshot(),after);
 assert(!fs.existsSync(path.join(f.root,'executed.txt')));
});

test('recommend reports missing Git and first commit without changes',t=>{
 const f=fixture(t),plain=path.join(f.base,'input'),fresh=path.join(f.base,'fresh');
 fs.mkdirSync(fresh);
 const init=spawnSync('git',['init','-q'],{cwd:fresh,env:f.env,encoding:'utf8',windowsHide:true});
 assert.equal(init.status,0,init.stderr);
 fs.writeFileSync(path.join(fresh,'main.js'),SOURCE);
 for(const dir of [plain,fresh]){
  const before=fs.readdirSync(dir).sort();
  const value=recommended(f,dir);
  assert.notEqual(value.status,'selected');
  assert.equal(value.selected,null);
  assert(value.notes.length>0);
  assert.deepEqual(fs.readdirSync(dir).sort(),before);
 }
});

const ADDED='export const added = 1;\n';
const CREATE={file:'app/added.js',old:'',new:ADDED};

function createFixture(t,create=['app/added.js'],mode='ok'){
 const f=fixture(t);
 f.write('profiles/create.json',JSON.stringify({...profile(mode,mode==='candidate'?f.root:undefined),create}));
 f.commit();
 const added=path.join(f.root,'app/added.js');
 const apply=(edits,...flags)=>['apply','profiles/create.json',f.patch('create',{edits}),...flags];
 return {...f,added,apply};
}

test('create is dry by default and commits together with an edit',t=>{
 const f=createFixture(t,['app/added.js'],'candidate'),before=f.snapshot();
 const edits=[...GOOD.edits,CREATE];
 f.ok(f.apply(edits));
 assert.deepEqual(f.snapshot(),before);
 assert(!fs.existsSync(f.added));
 f.ok(f.apply(edits,'--commit'));
 assert.equal(f.git('rev-parse','HEAD^'),before.head);
 assert.deepEqual(f.git('diff','--name-only','HEAD^','HEAD').split('\n').sort(),['app/added.js','app/greet.js']);
 assert.equal(f.git('status','--porcelain','--untracked-files=all'),'');
 assert.equal(lf(f.read('app/added.js')),ADDED);
 assert.equal(lf(f.read('app/greet.js')),PATCHED);
 f.ok(['check','profiles/create.json']);
 f.fails(f.apply([{file:CREATE.file,old:'1',new:'2'}]));
});

test('create rejects unauthorized paths and empty content',t=>{
 const f=createFixture(t);
 f.ok(f.apply([CREATE]));
 const bad=[
  {...CREATE,file:'app/rogue.js'},
  {...CREATE,file:'../outside.js'},
  {...CREATE,file:f.added},
  {...CREATE,file:'app/greet.js'},
  {...CREATE,new:''}
 ];
 for(const edit of bad)f.fails(f.apply([edit],'--commit'));
 assert(!fs.existsSync(f.added));
 assert(!fs.existsSync(path.join(f.root,'app/rogue.js')));
 assert(!fs.existsSync(path.join(f.base,'outside.js')));
});

test('create rejects ignored paths and missing parents',t=>{
 for(const file of ['app/ignored.js','missing/added.js']){
  const f=createFixture(t,[file]);
  f.write('.gitignore','app/ignored.js\n');
  f.commit();
  f.fails(f.apply([{...CREATE,file}],'--commit'));
  assert(!fs.existsSync(path.join(f.root,file)));
 }
});

test('failed check leaves no created file',t=>{
 const f=createFixture(t,['app/added.js'],'fail');
 f.fails(f.apply([...GOOD.edits,CREATE],'--commit'));
 assert(!fs.existsSync(f.added));
});

test('create never overwrites a tracked file',t=>{
 const f=createFixture(t,['app/other.js']);
 f.fails(f.apply([{...CREATE,file:'app/other.js'}],'--commit'));
 assert.equal(f.read('app/other.js'),OTHER);
});

test('check tampering with the added file is rejected',t=>{
 const f=createFixture(t);
 f.ok(f.apply([CREATE]));
 f.write('tools/tamper-added.mjs',"import fs from 'node:fs';fs.appendFileSync('app/added.js','// tampered\\n');\n");
 const value={...profile('ok'),create:['app/added.js']};
 value.checks[0].argv=['node','tools/tamper-added.mjs'];
 f.write('profiles/create.json',JSON.stringify(value));
 f.commit();
 f.fails(f.apply([CREATE],'--commit'));
 assert(!fs.existsSync(f.added));
});

test('run retries the same rejected goal explicitly, exports only verified work and binds it to base',t=>{
 const f=fixture(t);
 f.write('scripts/project-author.mjs',`export function propose(root,profile,goal){
  return goal.includes('Previous attempt key:')?${JSON.stringify(GOOD)}:{edits:[{file:'app/greet.js',old:"'hello'",new:"'wrong'"}]};
 }`);
 f.commit();
 const model={Z3_PROVIDER:'fixture',Z3_MODEL:'test',Z3_EFFORT:'low'};
 const goal=f.patch('goal','change greeting'),out=path.join(f.base,'saved.json');
 const run=['run','profiles/candidate.json',goal],save=['--save-patch',out];
 const result=f.cli([...run,...save],model);
 const rejected=JSON.parse(result.stdout);
 assert.equal(rejected.failure,'checks');
 assert(!fs.existsSync(out));
 const retry=['--retry',rejected.key];
 f.fails([...run.slice(0,2),f.patch('another','different'),...retry],model,'input');
 const passed=f.ok([...run,...retry,...save],model);
 assert.equal(passed.retryOf,rejected.key);
 assert.deepEqual(JSON.parse(fs.readFileSync(out)).patch,GOOD);
 f.fails([...run,...retry,...save],model);
 f.ok(['apply',run[1],out]);
 f.write('new.txt','different base');
 f.commit();
 f.fails(['apply',run[1],out,'--commit'],{},'patch');
});

const MODULE='CommonModules/ОбменЭДО/Ext/Module.bsl';
const REPORT='Документы и отчёты/Реализация Товаров.bsl';

test('path rule accepts Unicode names and rejects unsafe ones',async()=>{
 const {isSafePath}=await import(pathToFileURL(path.join(scripts,'project-profile.mjs')));
 const good=[MODULE,REPORT,'И\u0306/файл ².txt','.zodchi/profile.json','a'.repeat(240)];
 for(const value of good)assert.equal(isSafePath(value),true,JSON.stringify(value));
 const bad=['a/../b','a\\b','con.txt','com1.txt','-x','a/ b','a /b','a:b','a/./b','COM¹.txt','LPT².bsl','a/com³',
  'con .txt','a/-b','a//b','/a','a/','a.','a\tb','a\nb','a\0b','.git/config','a'.repeat(241),undefined];
 for(const value of bad)assert.equal(isSafePath(value),false,JSON.stringify(value));
});

test('rejected profile path is named in the error',t=>{
 const f=fixture(t);
 f.write('profiles/unsafe.json',JSON.stringify({...profile('ok'),files:['a:b']}));
 f.commit();
 const result=f.cli(['check','profiles/unsafe.json']);
 assert.notEqual(result.status,0,result.stdout);
 assert((result.stderr+result.stdout).includes('unsafe path a:b'),result.stderr+result.stdout);
});

test('Unicode paths with spaces pass from profile check to commit',t=>{
 const f=fixture(t),source='Процедура Обмен()\n Версия = 1;\nКонецПроцедуры\n',report='// Реализация\n';
 const patched=source.replace('1;','2;');
 f.write(MODULE,source);
 f.write(REPORT,report);
 f.write('tools/check-bsl.mjs',`import fs from 'node:fs';\nconst [code,other]=${JSON.stringify([MODULE,REPORT])}.map(file=>fs.readFileSync(file,'utf8'));\nif(!/Версия = [12];/.test(code)||!other.includes('Реализация'))process.exit(1);\n`);
 const value={...profile('ok'),files:[MODULE,REPORT]};
 value.checks[0].argv=['node','tools/check-bsl.mjs'];
 f.write('profiles/unicode.json',JSON.stringify(value));
 const edits={edits:[{file:MODULE,old:'Версия = 1;',new:'Версия = 2;'}]};
 f.write('scripts/project-author.mjs',`export function propose(){return ${JSON.stringify(edits)};}\n`);
 f.commit();
 const before=f.snapshot();
 f.ok(['check','profiles/unicode.json']);
 assert.deepEqual(f.snapshot(),before);
 const goal=f.patch('goal','change version');
 const receipt=f.ok(['run','profiles/unicode.json',goal,'--commit'],{Z3_PROVIDER:'fixture',Z3_MODEL:'test',Z3_EFFORT:'low'});
 assert.deepEqual(receipt.files.map(item=>item.file),[MODULE]);
 assert.equal(f.git('rev-parse','HEAD^'),before.head);
 assert.equal(f.git('diff','--name-only','-z','HEAD^','HEAD'),MODULE+'\0');
 assert.equal(f.git('show','HEAD:'+MODULE),patched.trim());
 assert.equal(lf(f.read(MODULE)),patched);
 assert.equal(f.read(REPORT),report);
 assert.equal(f.git('status','--porcelain','--untracked-files=all'),'');
});
