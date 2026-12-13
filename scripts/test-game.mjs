// Offline black box tests of tools.mjs doctor game. Nothing is installed and no model is started.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';

const scripts=path.dirname(fileURLToPath(import.meta.url));
// Running any project script or source file leaves a visible marker.
const TRAP="require('node:fs').writeFileSync('executed.txt','');\n";
const PACKAGE=JSON.stringify({scripts:Object.fromEntries(
 ['preinstall','install','postinstall','prepare','build','test','lint'].map(name=>[name,'node trap.cjs'])
)})+'\n';

const JAVASCRIPT={'package.json':PACKAGE,'trap.cjs':TRAP,'src/index.js':TRAP};
const TYPESCRIPT={
 'package.json':PACKAGE,
 'trap.cjs':TRAP,
 'api/tsconfig.json':'{}\n',
 'api/src/index.ts':'// fixture\n',
 'web/tsconfig.json':'{}\n',
 'web/src/index.ts':'// fixture\n'
};
const UNITY={
 'Assets/Game.cs':'// fixture\n',
 'Packages/manifest.json':'{}\n',
 'ProjectSettings/ProjectVersion.txt':'// fixture\n',
 'Game.sln':'// fixture\n',
 'Assembly-CSharp.csproj':'// fixture\n'
};

// A private Git repository with a PATH that holds only the directories of node and git.
function repository(t,files,{committed=true}={}){
 const root=fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-game-'));
 t.after(()=>fs.rmSync(root,{recursive:true,force:true,maxRetries:5}));
 const dir=path.join(root,'repo');
 fs.mkdirSync(dir);
 const config=path.join(root,'gitconfig');
 fs.writeFileSync(config,'');
 const gitName=process.platform==='win32'?'git.exe':'git';
 const gitDir=(process.env.PATH??'').split(path.delimiter).find(item=>path.isAbsolute(item)&&fs.existsSync(path.join(item,gitName)));
 assert(gitDir,'git is required');
 const env=Object.fromEntries(Object.entries(process.env).filter(([key])=>!/^(path$|git_|zodchi_)/i.test(key)));
 Object.assign(env,{
  PATH:path.dirname(process.execPath)+path.delimiter+gitDir,
  GIT_CEILING_DIRECTORIES:root,
  GIT_CONFIG_NOSYSTEM:'1',
  GIT_CONFIG_GLOBAL:config
 });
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
 const write=(file,text)=>{
  const full=path.join(dir,file);
  fs.mkdirSync(path.dirname(full),{recursive:true});
  fs.writeFileSync(full,text);
 };
 const commit=()=>{
  git('add','-A');
  git('-c','user.name=test','-c','user.email=test@localhost','-c','commit.gpgsign=false','commit','-q','-m','fixture');
 };
 const cli=(...args)=>{
  const result=run(process.execPath,[path.join(scripts,'tools.mjs'),...args]);
  assert([0,1].includes(result.status),`${args.join(' ')} ${result.stdout} ${result.stderr}`);
  return {status:result.status,value:JSON.parse(result.stdout)};
 };
 const snapshot=()=>({
  files:fs.readdirSync(dir,{recursive:true}).map(String)
   .filter(file=>file!=='.git'&&!file.startsWith(`.git${path.sep}`))
   .sort()
   .map(file=>{
    const full=path.join(dir,file);
    return [file,fs.statSync(full).isFile()?fs.readFileSync(full,'base64'):null];
   }),
  index:git('ls-files','--stage'),
  refs:git('for-each-ref')
 });
 for(const [file,text] of Object.entries(files))write(file,text);
 git('init','-q','--template=');
 if(committed)commit();
 return {write,commit,cli,snapshot};
}

function game(repo){
 const before=repo.snapshot();
 const {value}=repo.cli('doctor','game');
 assert.deepEqual(repo.snapshot(),before);
 assert.equal(value.command,'doctor');
 assert.equal(typeof value.ok,'boolean');
 assert(Array.isArray(value.tentativeKinds));
 assert(Array.isArray(value.notes)&&value.notes.every(note=>typeof note==='string'));
 assert(Array.isArray(value.profiles));
 assert(Array.isArray(value.tools));
 const recommended=repo.cli('recommend').value;
 assert.equal(value.status,recommended.status);
 return {value,recommended};
}

const ids=list=>list.map(item=>typeof item==='string'?item:item.id).sort();

function assertDrafts(repo,{value,recommended},kind,names){
 assert.equal(value.status,'draft');
 assert.deepEqual(value.profiles.map(item=>item.name).sort(),names);
 for(const profile of value.profiles){
  const draft=recommended.drafts.find(item=>item.profile.name===profile.name);
  assert(draft,profile.name);
  assert.equal(profile.kind,profile.name==='javascript-root'?'javascript':kind);
  assert.equal(profile.files,draft.profile.files.length);
  assert.deepEqual(profile.checks,draft.profile.checks.map(check=>check.name));
  const single=repo.cli('doctor','draft',profile.name).value;
  assert.deepEqual([...profile.requirements].sort(),[...single.requirements].sort());
  const absent=[];
  for(const id of single.requirements){
   const expected=single.tools.find(item=>item.id===id);
   const row=value.tools.find(item=>item.id===id);
   assert(expected,id);
   assert(row,id);
   assert.equal(row.state,expected.state,id);
   if(expected.state==='missing')absent.push(id);
  }
  assert.deepEqual(ids(profile.missing),absent.sort());
 }
}

test('doctor game reports a JavaScript draft without running project scripts',t=>{
 const repo=repository(t,JAVASCRIPT);
 const result=game(repo);
 assertDrafts(repo,result,'javascript',['javascript-root']);
 const [profile]=result.value.profiles;
 assert(profile.requirements.includes('node'));
 assert.deepEqual(profile.missing,[]);
});

test('doctor game reports every TypeScript draft regardless of installed tsc',t=>{
 const repo=repository(t,TYPESCRIPT);
 const result=game(repo);
 assertDrafts(repo,result,'typescript',['javascript-root','typescript-api','typescript-web']);
 for(const profile of result.value.profiles)assert(profile.requirements.includes(profile.kind==='typescript'?'tsc':'node'),profile.name);
});

test('doctor game reports a Unity draft without a dotnet draft',t=>{
 const repo=repository(t,UNITY);
 const result=game(repo);
 assertDrafts(repo,result,'unity',['unity-root']);
 assert(result.value.profiles[0].requirements.includes('csharpier'));
});

for(const [kind,files] of Object.entries({javascript:JAVASCRIPT,typescript:TYPESCRIPT,unity:UNITY})){
 test(`doctor game keeps the ${kind} kind tentative before the first commit`,t=>{
  const files_=kind==='typescript'?{...files,'tsconfig.json':'{}\n'}:files;
  const repo=repository(t,files_,{committed:false});
  const {value,recommended}=game(repo);
  assert.equal(value.status,'unknown');
  assert.deepEqual(value.tentativeKinds,recommended.tentativeKinds);
  assert.deepEqual(value.tentativeKinds,[kind]);
  assert.deepEqual(value.profiles,[]);
  assert(value.notes.some(note=>note.includes('Сделайте первый коммит')));
 });
}

test('doctor game follows recommend for a tracked profile and runs no check',t=>{
 const repo=repository(t,JAVASCRIPT);
 const [draft]=repo.cli('recommend').value.drafts;
 const profile={...draft.profile,checks:[{name:'marker',argv:['node','trap.cjs'],timeoutMs:60000}]};
 delete profile.tools;
 repo.write('.zodchi/profile.json',JSON.stringify(profile)+'\n');
 repo.commit();
 const {value}=game(repo);
 assert.equal(value.status,'selected');
});
