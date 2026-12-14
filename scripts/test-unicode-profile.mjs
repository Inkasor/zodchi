import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {isSafePath,pathKey,readProfile} from './project-profile.mjs';
import {drafts} from './tool-drafts.mjs';
import {recommend} from './tool-recommend.mjs';

// Escapes keep both spellings stable even if an editor normalizes this file.
const NFC='\u0419';
const NFD='\u0418\u0306';
const PROFILE='config/профиль.json';

function git(cwd,args,input){
 const run=spawnSync('git',['-c','core.fsmonitor=false','-c','core.autocrlf=false','-c','core.precomposeunicode=false',
  '-c','commit.gpgsign=false','-c','user.name=test','-c','user.email='+['fixture','example.invalid'].join('@'),...args],
  {cwd,input,encoding:'utf8',shell:false,windowsHide:true});
 assert.equal(run.status,0,run.stderr);
 return run.stdout.trim();
}

// Index entries are added by exact name, independent of file system normalization.
function withRepo(entries,run){
 const root=fs.mkdtempSync(path.join(os.tmpdir(),'zodchi-unicode-'));
 try{
  git(root,['init','-q']);
  git(root,['config','core.precomposeunicode','false']);
  for(const [file,content] of Object.entries(entries)){
   const full=path.join(root,file);
   fs.mkdirSync(path.dirname(full),{recursive:true});
   fs.writeFileSync(full,content);
   const oid=git(root,['hash-object','-w','--stdin'],content);
   git(root,['update-index','--add','--cacheinfo',`100644,${oid},${file}`]);
  }
  git(root,['commit','-q','--no-verify','-m','test']);
  run(root);
 }finally{
  fs.rmSync(root,{recursive:true,force:true,maxRetries:5,retryDelay:200});
 }
}

function profile(files,create){
 return JSON.stringify({version:1,name:'unicode',files,...(create?{create}:{}),
  checks:[{name:'syntax',argv:['node','--check','main.js'],timeoutMs:60000}]});
}

test('pathKey lowercases and then normalizes',()=>{
 assert.equal(pathKey(NFD),pathKey(NFC));
 assert.equal(pathKey(NFD),'\u0439');
 for(const value of [NFC,NFD,'\u0130','Src/A.js'])assert.equal(pathKey(value),value.toLowerCase().normalize('NFC'));
});

test('device names and pathspec magic stay unsafe',()=>{
 for(const value of ['CON','con.txt','Nul','COM1.js','com\u00b9','LPT\u00b2 .txt','aux /x'])
  assert.equal(isSafePath(value),false,value);
 for(const value of ['Консоль.txt','con1'])assert.equal(isSafePath(value),true,value);
 for(const value of [':(glob)a','a*','a?b','[a]','a\\b','!a'])assert.equal(isSafePath(value),false,value);
});

test('drafts drop ambiguous parents and keep unique spellings',()=>{
 const chosen=files=>drafts(files).flatMap(draft=>draft.profile.files);
 assert.deepEqual(chosen([`src/${NFC}/a.js`,`src/${NFD}/b.js`,'src/main.js']),['src/main.js']);
 assert.deepEqual(chosen([`src/${NFD}/x.js`]),[`src/${NFD}/x.js`]);
 assert.deepEqual(chosen(['src/Проект/главный.js']),['src/Проект/главный.js']);
});

test('Cyrillic files and new files are accepted, ignored ones are not',()=>{
 withRepo({
  'Проект/главный.js':'\n',
  '.gitignore':'Проект/скрытый.js\n',
  [PROFILE]:profile(['Проект/главный.js'],['Проект/новый.js']),
  'config/hidden.json':profile(['Проект/главный.js'],['Проект/скрытый.js']),
 },root=>{
  const value=readProfile(root,PROFILE);
  assert.deepEqual(value.files,['Проект/главный.js']);
  assert.deepEqual(value.create,['Проект/новый.js']);
  assert.throws(()=>readProfile(root,'config/hidden.json'),/ignored/);
 });
});

test('unique decomposed spelling is accepted unchanged',()=>{
 withRepo({[`${NFD}/x.js`]:'\n',[PROFILE]:profile([`${NFD}/x.js`])},root=>{
  assert.deepEqual(readProfile(root,PROFILE).files,[`${NFD}/x.js`]);
 });
});

test('conflicting parents are rejected',()=>{
 withRepo({[`${NFC}/a.js`]:'\n',[`${NFD}/b.js`]:'\n',[PROFILE]:profile([`${NFC}/a.js`])},root=>{
  assert.throws(()=>readProfile(root,PROFILE),/collision/);
 });
});

test('new files collide with other spellings in the index and on disk',()=>{
 withRepo({
  'main.js':'\n',
  [`${NFD}/x.js`]:'\n',
  'Проект/x.js':'\n',
  [PROFILE]:profile(['main.js'],[`${NFC}/new.js`]),
  'config/disk.json':profile(['main.js'],[`Проект/${NFC}.js`]),
 },root=>{
  assert.throws(()=>readProfile(root,PROFILE),/index collision/);
  fs.writeFileSync(path.join(root,'Проект',`${NFD}.js`),'\n');
  assert.throws(()=>readProfile(root,'config/disk.json'),/existing file/);
 });
});

test('profile aliases are rejected',()=>{
 const own=`config/${NFC}.json`;
 withRepo({
  [own]:profile([`config/${NFD}.json`]),
  'config/twice.json':profile([`${NFC}/a.js`],[`${NFD}/a.js`]),
 },root=>{
  assert.throws(()=>readProfile(root,own),/profile cannot be editable/);
  assert.throws(()=>readProfile(root,'config/twice.json'),/duplicate file/);
 });
});

test('recommend skips ambiguous files',()=>{
 withRepo({'main.js':'\n',[`${NFC}/a.js`]:'\n',[`${NFD}/b.js`]:'\n'},root=>{
  const value=recommend(root);
  assert.equal(value.status,'draft');
  assert.deepEqual(value.drafts.flatMap(draft=>draft.profile.files),['main.js']);
  assert.ok(value.notes.some(note=>/^Пропущено .* 2$/.test(note)));
 });
});
