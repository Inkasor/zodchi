import test from 'node:test';
import assert from 'node:assert/strict';
import {restrictScope} from './project-cycle.mjs';

const frozen=[
 'scripts/check.mjs','scripts/verify.mjs','tests/x.mjs','checks/c.mjs','src/__tests__/y.js',
 'src/a.spec.js','src/b.test.mjs','scripts/test-z.mjs'
];
const fixture=()=>({
 name:'fixture',
 files:['src/a.mjs','src/b.mjs',...frozen],
 create:['src/new.mjs','src/other.mjs','tests/new.mjs'],
 checks:[
  {name:'first',argv:['node','./scripts/check.mjs']},
  {name:'second',argv:['node','.\\scripts\\verify.mjs']}
 ],
 tools:{}
});

test('scope keeps an exact subset with the original checks and tools',()=>{
 const profile=fixture();
 const result=restrictScope(profile,{files:['src/b.mjs','src/a.mjs'],create:['src/new.mjs']});
 assert.deepEqual(result.files,['src/b.mjs','src/a.mjs']);
 assert.deepEqual(result.create,['src/new.mjs']);
 assert.strictEqual(result.checks,profile.checks);
 assert.strictEqual(result.tools,profile.tools);
 assert.deepEqual(profile,fixture());
});

test('scope omits create when there are zero creations',()=>{
 const {create:_create,...bare}=fixture();
 for(const [profile,scope] of [
  [fixture(),{files:['src/a.mjs']}],
  [fixture(),{files:['src/a.mjs'],create:[]}],
  [bare,{files:['src/a.mjs']}]
 ]){
  const result=restrictScope(profile,scope);
  assert.equal(Object.hasOwn(result,'create'),false);
  assert.deepEqual(result.files,['src/a.mjs']);
 }
});

test('scope rejects a wrong shape and any expansion',()=>{
 const denied=[
  null,
  [],
  {},
  {files:[]},
  {files:'src/a.mjs'},
  {files:['src/a.mjs'],create:'src/new.mjs'},
  {files:['src/a.mjs'],extra:true},
  {files:['src/missing.mjs']},
  {files:['src/new.mjs']},
  {files:['./src/a.mjs']},
  {files:['src\\a.mjs']},
  {files:['src/a.mjs','src/a.mjs']},
  {files:['src/a.mjs'],create:['src/b.mjs']},
  {files:['src/a.mjs'],create:['src/new.mjs','src/new.mjs']}
 ];
 for(const scope of denied)assert.throws(()=>restrictScope(fixture(),scope),/scope/);
});

test('scope rejects frozen check scripts and test files',()=>{
 for(const file of frozen)assert.throws(()=>restrictScope(fixture(),{files:[file]}),/scope file is frozen/,file);
 assert.throws(()=>restrictScope(fixture(),{files:['src/a.mjs'],create:['tests/new.mjs']}),/scope file is frozen/);
});

const gates=['scripts/gate.mjs','scripts/hook.mjs','scripts/caf\u00e9.mjs'];
const gated=()=>({
 name:'gated',
 files:['src/a.mjs',...gates],
 create:[...gates],
 checks:[{name:'gate',argv:['node','SCRIPTS\\Gate.mjs','--import=./scripts/./HOOK.mjs','scripts/cafe\u0301.mjs']}],
 tools:{}
});

test('scope freezes declared check scripts in any spelling',()=>{
 for(const file of gates){
  assert.throws(()=>restrictScope(gated(),{files:[file]}),/scope file is frozen/,file);
  assert.throws(()=>restrictScope(gated(),{files:['src/a.mjs'],create:[file]}),/scope file is frozen/,file);
 }
 assert.deepEqual(restrictScope(gated(),{files:['src/a.mjs']}).files,['src/a.mjs']);
});

test('scope matches check paths regardless of case and dot prefix',()=>{
 for(const [file,arg] of [['checks/a.js','./CHECKS/a.js'],['CHECKS/A.js','checks/a.js'],['bin/Run.js','./BIN/run.js']]){
  const profile={files:[file],checks:[{name:'one',argv:['node',arg]}]};
  assert.throws(()=>restrictScope(profile,{files:[file]}),/scope file is frozen/,file);
 }
});

test('scope freezes test folders and suffixes for files and creations',()=>{
 const paths=[
  'test/x.js','Tests/X.mjs','specs/y.js','src/__TESTS__/z.js','checks/c.mjs','src\\test\\w.js',
  'src/x.spec.ts','src/y.test.js','pkg/foo_test.go','py/test_foo.py','scripts/test-a.mjs'
 ];
 for(const file of paths){
  const profile={files:['src/a.mjs',file],create:[file]};
  assert.throws(()=>restrictScope(profile,{files:[file]}),/scope file is frozen/,file);
  assert.throws(()=>restrictScope(profile,{files:['src/a.mjs'],create:[file]}),/scope file is frozen/,file);
 }
});

test('scope accepts production files with test inside unrelated names',()=>{
 const files=['src/contest.js','src/latest.mjs','src/attest.js'];
 const create=['src/testing.js','src/protest/main.js','lib/testimony.py'];
 const result=restrictScope({files,create},{files,create});
 assert.deepEqual(result.files,files);
 assert.deepEqual(result.create,create);
});

test('scope never mutates the profile or the requested paths',()=>{
 const profile=gated();
 const before=structuredClone(profile);
 const allowed={files:['src/a.mjs']};
 const denied={files:['scripts/caf\u00e9.mjs']};
 const result=restrictScope(profile,allowed);
 assert.throws(()=>restrictScope(profile,denied),/scope file is frozen/);
 assert.strictEqual(result.checks,profile.checks);
 assert.deepEqual(profile,before);
 assert.deepEqual(allowed,{files:['src/a.mjs']});
 assert.deepEqual(denied,{files:['scripts/caf\u00e9.mjs']});
});
