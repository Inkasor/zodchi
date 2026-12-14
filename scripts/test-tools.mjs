// Offline tests of the project tool support. Nothing is installed and no model is started.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import childProcess,{spawnSync} from 'node:child_process';
import {syncBuiltinESMExports} from 'node:module';
import {fileURLToPath} from 'node:url';
import {catalog} from './tool-catalog.mjs';
import {inspect,required,preflight,classify} from './tool-doctor.mjs';
import {install} from './tool-install.mjs';
import {validateSlots,slotIds} from './tool-slots.mjs';
import {main,findDraft} from './tools.mjs';

const scripts=path.dirname(fileURLToPath(import.meta.url));
const ABSENT='zodchi-absent-tool-5c1e8b';
process.env.PATH=path.dirname(process.execPath)+path.delimiter+(process.env.PATH??'');

const check=(name,argv,slot)=>({name,argv,timeoutMs:60000,...(slot?{slot}:{})});
const slotted=()=>({
 version:1,
 name:'slots',
 files:['src/main.rs'],
 tools:{build:'cargo',format:'rustfmt',lint:'clippy',test:'cargo',lsp:'rust-analyzer'},
 checks:[
  check('build',['cargo','build'],'build'),
  check('fmt',['cargo','fmt','--check'],'format'),
  check('clippy',['cargo','clippy'],'lint'),
  check('test',['cargo','test'],'test')
 ]
});

test('catalog entries are fixed data',()=>{
 for(const id of ['node','git','cargo','rustc','rustfmt','clippy','claude','codex','dotnet','bsl-analyzer','rust-analyzer'])assert(Object.hasOwn(catalog,id),id);
 for(const [id,entry] of Object.entries(catalog)){
  assert.equal(id,id.toLowerCase());
  assert(['core','rust','bsl','dotnet','js','provider'].includes(entry.group),id);
  assert.equal(entry.group==='provider',['claude','codex'].includes(id),id);
  assert.equal(typeof entry.exe,'string',id);
  assert.equal(typeof entry.why,'string',id);
  assert(entry.args===null||Array.isArray(entry.args),id);
  if(entry.install!=null){
   assert(Array.isArray(entry.install)&&entry.install.length>0,id);
   assert(entry.install.every(part=>typeof part==='string'),id);
  }
 }
});

test('required tools are detected from checks and provider',()=>{
 const rust={checks:[check('fmt',['cargo','fmt','--check']),check('clippy',['cargo','clippy']),check('test',['cargo','test'])]};
 assert.deepEqual([...required(rust)].sort(),['cargo','clippy','git','node','rustc','rustfmt']);
 const plain={checks:[check('test',['node','--test'])]};
 assert.deepEqual([...required(plain)].sort(),['git','node']);
 assert.deepEqual([...required(plain,'codex')].sort(),['codex','git','node']);
});

test('inspect reports a working and a missing tool',()=>{
 const [node,absent]=inspect(['node',ABSENT]);
 assert.equal(node.state,'ok');
 assert.equal(typeof node.version,'string');
 assert.equal(absent.state,'missing');
 assert.equal(absent.version,null);
 assert.equal(absent.install,null);
});

test('unknown executable is only checked for presence',t=>{
 const dir=fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-tools-'));
 const saved=process.env.PATH;
 t.after(()=>{
  process.env.PATH=saved;
  fs.rmSync(dir,{recursive:true,force:true,maxRetries:5});
 });
 const id='zodchi-inert-tool-5c1e8b';
 fs.writeFileSync(path.join(dir,id+(process.platform==='win32'?'.exe':'')),'not a program\n',{mode:0o755});
 process.env.PATH=dir+path.delimiter+saved;
 const [result]=inspect([id]);
 assert.equal(result.state,'present');
 assert.equal(result.version,null);
});

test('preflight names a missing executable',()=>{
 assert.doesNotThrow(()=>preflight({checks:[check('test',['node','--test'])]}));
 assert.throws(()=>preflight({checks:[check('test',[ABSENT])]}),error=>error instanceof Error&&error.message.includes(ABSENT));
});

test('valid slots and legacy profiles are accepted',()=>{
 const value=slotted();
 assert.equal(validateSlots(value),value);
 assert.deepEqual([...slotIds(value)].sort(),['cargo','clippy','rust-analyzer','rustfmt']);
 const legacy={version:1,name:'legacy',files:['a.js'],checks:[check('test',['node','--test'])]};
 assert.equal(validateSlots(legacy),legacy);
 assert.deepEqual(slotIds(legacy),[]);
});

test('wrong, unknown and missing slots are rejected',()=>{
 const cases={
  'wrong formatter':value=>{value.tools.format='clippy';},
  'wrong linter':value=>{value.tools.lint='rustfmt';},
  'unknown slot':value=>{value.tools.deploy='cargo';},
  'unknown tool':value=>{value.tools.lsp=ABSENT;},
  'slot without check':value=>{value.tools.analysis='cargo';},
  'removed check':value=>{value.checks.pop();},
  'unknown check slot':value=>{value.checks[0].slot='deploy';},
  'unselected check slot':value=>{delete value.tools.format;}
 };
 for(const [label,change] of Object.entries(cases)){
  const value=slotted();
  change(value);
  assert.throws(()=>validateSlots(value),Error,label);
 }
});

test('installer accepts only catalog ids and plans without --yes',()=>{
 for(const id of [ABSENT,'constructor']){
  assert.throws(()=>install(id),Error);
  assert.throws(()=>install(id,true),Error);
 }
 for(const [id,entry] of Object.entries(catalog)){
  if(!entry.install)continue;
  const result=install(id);
  assert.equal(result.id,id);
  assert(['ready','planned'].includes(result.state),id);
  if(result.state==='planned')assert.deepEqual(result.command,entry.install);
 }
});

test('dry plan for rustfmt with an empty PATH runs no command',t=>{
 const dir=fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-plan-'));
 const saved=process.env.PATH;
 const calls=[];
 const mocks=['spawn','spawnSync','exec','execSync','execFile','execFileSync','fork'].map(name=>t.mock.method(childProcess,name,(...args)=>{
  calls.push([name,args[0]]);
  throw new Error('unexpected command');
 }));
 t.after(()=>{
  for(const mocked of mocks)mocked.mock.restore();
  syncBuiltinESMExports();
  process.env.PATH=saved;
  fs.rmSync(dir,{recursive:true,force:true,maxRetries:5});
 });
 syncBuiltinESMExports();
 process.env.PATH=dir;
 const result=install('rustfmt');
 assert.equal(result.id,'rustfmt');
 assert.equal(result.state,'planned');
 assert.deepEqual(result.command,catalog.rustfmt.install);
 assert.deepEqual(calls,[]);
});

test('Windows codex from npm resolves the vendored native binary',{skip:process.platform!=='win32'||!['x64','arm64'].includes(process.arch)},t=>{
 const dir=fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-codex-'));
 const savedPath=process.env.PATH,savedBin=process.env.ZODCHI_CODEX_BIN;
 const calls=[];
 const mocks=['spawn','spawnSync','exec','execSync','execFile','execFileSync','fork'].map(name=>t.mock.method(childProcess,name,(...args)=>{
  calls.push([name,args[0]]);
  throw new Error('unexpected command');
 }));
 t.after(()=>{
  for(const mocked of mocks)mocked.mock.restore();
  syncBuiltinESMExports();
  process.env.PATH=savedPath;
  if(savedBin===undefined)delete process.env.ZODCHI_CODEX_BIN;
  else process.env.ZODCHI_CODEX_BIN=savedBin;
  fs.rmSync(dir,{recursive:true,force:true,maxRetries:5});
 });
 syncBuiltinESMExports();
 delete process.env.ZODCHI_CODEX_BIN;
 const wrapped=path.join(dir,'npm'),direct=path.join(dir,'native');
 fs.mkdirSync(wrapped);
 fs.mkdirSync(direct);
 fs.writeFileSync(path.join(wrapped,'codex.cmd'),'@exit /b 1\r\n');
 process.env.PATH=wrapped;
 const targets={x64:['codex-win32-x64','x86_64-pc-windows-msvc'],arm64:['codex-win32-arm64','aarch64-pc-windows-msvc']};
 const vendor=arch=>path.join(wrapped,'node_modules','@openai','codex','node_modules','@openai',targets[arch][0],'vendor',targets[arch][1]);
 const place=(arch,folder,content)=>{
  fs.rmSync(path.join(wrapped,'node_modules'),{recursive:true,force:true,maxRetries:5});
  fs.mkdirSync(path.join(vendor(arch),folder),{recursive:true});
  fs.writeFileSync(path.join(vendor(arch),folder,'codex.exe'),content);
 };
 const row={id:'codex',state:'present',version:null,hint:null,install:null};
 const classified=()=>classify({checks:[]},'codex',[row])[0];
 assert.equal(classified().state,'broken');
 for(const folder of ['bin','codex']){
  place(process.arch,folder,'MZ fixture');
  assert.deepEqual(classified(),row,folder);
 }
 place(process.arch,'bin','not a program');
 assert.equal(classified().state,'broken');
 place(process.arch==='x64'?'arm64':'x64','bin','MZ fixture');
 assert.equal(classified().state,'broken');
 fs.writeFileSync(path.join(direct,'codex.exe'),'MZ fixture');
 process.env.PATH=direct+path.delimiter+wrapped;
 assert.deepEqual(classified(),row);
 assert.deepEqual(calls,[]);
});

// A private Git repository with a PATH that holds only the directories of node and git.
function draftRepo(t,files){
 const root=fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-draft-'));
 t.after(()=>fs.rmSync(root,{recursive:true,force:true,maxRetries:5}));
 const dir=path.join(root,'repo');
 fs.mkdirSync(dir);
 const config=path.join(root,'gitconfig');
 fs.writeFileSync(config,'');
 const gitName=process.platform==='win32'?'git.exe':'git';
 const gitDir=(process.env.PATH??'').split(path.delimiter).find(item=>path.isAbsolute(item)&&fs.existsSync(path.join(item,gitName)));
 assert(gitDir,'git is required');
 const env=Object.fromEntries(Object.entries(process.env).filter(([key])=>!/^(path$|git_|zodchi_)/i.test(key)));
 Object.assign(env,{PATH:path.dirname(process.execPath)+path.delimiter+gitDir,GIT_CONFIG_NOSYSTEM:'1',GIT_CONFIG_GLOBAL:config});
 const run=(exe,args)=>{
  const result=spawnSync(exe,args,{cwd:dir,env,encoding:'utf8',windowsHide:true,timeout:120000});
  assert.equal(result.error,undefined);
  return result;
 };
 const git=(...args)=>{
  const result=run(path.join(gitDir,gitName),args);
  assert.equal(result.status,0,result.stderr);
  return result.stdout;
 };
 const commit=()=>{
  git('add','-A');
  git('-c','user.name=test','-c','user.email=test@localhost','-c','commit.gpgsign=false','commit','-q','-m','fixture');
 };
 const cli=(...args)=>{
  const result=run(process.execPath,[path.join(scripts,'tools.mjs'),...args]);
  return {status:result.status,value:JSON.parse(result.stdout)};
 };
 for(const [file,text] of Object.entries(files))fs.writeFileSync(path.join(dir,file),text);
 git('init','-q','--template=');
 commit();
 return {dir,git,commit,cli};
}

test('draft lookup needs exactly one matching profile name',()=>{
 const first={profile:{name:'a'}},second={profile:{name:'b'}};
 assert.equal(findDraft([first,second],'b'),second);
 assert.equal(findDraft([first,second],'c'),null);
 assert.equal(findDraft([first,{profile:{name:'a'}}],'a'),null);
 assert.equal(findDraft([],'a'),null);
});

test('doctor draft matches doctor profile without running or writing anything',t=>{
 const repo=draftRepo(t,{'index.js':"require('node:fs').writeFileSync('executed.txt','');\n"});
 const status=()=>repo.git('status','--porcelain','--untracked-files=all','--ignored');
 const recommended=repo.cli('recommend');
 assert.equal(recommended.value.status,'draft');
 assert.equal(recommended.value.requirements,undefined);
 assert.equal(recommended.value.tools,undefined);
 const draft=repo.cli('doctor','draft','javascript-root');
 assert.equal(draft.status,0);
 assert.equal(draft.value.ok,true);
 assert.equal(draft.value.source,'draft');
 assert.equal(draft.value.profile,'javascript-root');
 assert.equal(status(),'');

 fs.mkdirSync(path.join(repo.dir,'config'));
 fs.writeFileSync(path.join(repo.dir,'config','draft.json'),JSON.stringify(recommended.value.drafts[0].profile));
 repo.commit();
 const saved=repo.cli('doctor','profile','config/draft.json');
 assert.equal(saved.status,draft.status);
 for(const key of ['ok','requirements','tools','slots'])assert.deepEqual(draft.value[key],saved.value[key],key);

 const tracked=repo.cli('doctor','draft','javascript-root');
 assert.equal(tracked.status,1);
 assert.equal(tracked.value.error,'draft');
});

test('doctor draft reports missing tools and rejects other names',t=>{
 const repo=draftRepo(t,{'Module.bsl':'// fixture\n'});
 const missing=repo.cli('doctor','draft','bsl-root');
 assert.equal(missing.status,1);
 assert.equal(missing.value.ok,false);
 const row=missing.value.tools.find(item=>item.id==='bsl-analyzer');
 assert.equal(row.state,'missing');
 assert.equal(typeof row.hint,'string');
 assert.deepEqual(row.install,catalog['bsl-analyzer'].install??null);
 assert.equal(missing.value.slots.analysis.state,'missing');
 const provided=repo.cli('doctor','draft','bsl-root','--provider','codex');
 assert.equal(provided.value.provider,'codex');
 assert(provided.value.requirements.includes('codex'));
 for(const name of ['bsl','BSL-ROOT','nosuchdraft']){
  const result=repo.cli('doctor','draft',name);
  assert.equal(result.status,1,name);
  assert.equal(result.value.error,'draft',name);
  assert.equal(result.value.requirements,undefined,name);
 }
 for(const args of [['doctor','draft'],['doctor','draft','--provider'],['doctor','draft','bsl-root','extra']]){
  assert.equal(repo.cli(...args).status,2,args.join(' '));
 }
 assert.equal(repo.git('status','--porcelain','--untracked-files=all','--ignored'),'');
});

test('CLI rejects unknown groups, tools and commands',()=>{
 assert.equal(typeof main,'function');
 for(const args of [['doctor','nosuchgroup'],['install',ABSENT,'--yes'],['shell','node']]){
  const result=spawnSync(process.execPath,[path.join(scripts,'tools.mjs'),...args],{encoding:'utf8',windowsHide:true,timeout:120000});
  assert.equal(result.error,undefined);
  assert.notEqual(result.status,0,args.join(' '));
 }
});
