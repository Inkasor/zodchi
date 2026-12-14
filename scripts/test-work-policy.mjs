import test from 'node:test';
import assert from 'node:assert/strict';
import {parseWork,baselineFor,needsReview} from './project-work.mjs';

const ID='00000000-0000-4000-8000-000000000000';
const profile={checks:[{name:'unit'},{name:'lint'}]};
const plain={prove:null,regression:false,review:false};
const regression={...plain,regression:true};
function fake(outcome){
 const calls=[];
 return {calls,project:(...args)=>{
  calls.push(args);
  return outcome();
 }};
}
const passing=()=>({checks:[{name:'unit',code:0,ms:5},{name:'lint',code:0,ms:5}]});
const failing=(checks,failure='checks')=>()=>{
 throw Object.assign(new Error('hidden-log-text'),{failure,checks});
};
const run=(outcome,work=plain)=>baselineFor(fake(outcome).project,'demo',profile,work);

test('parseWork returns defaults',()=>{
 const parsed=parseWork(['P','G']);
 assert.deepEqual(parsed.args,['P','G']);
 assert.deepEqual(parsed.work,plain);
 assert.ok([parsed,parsed.args,parsed.work].every(Object.isFrozen));
});

test('parseWork strips work flags and orders staged arguments',()=>{
 const parsed=parseWork(['P','G','--commit','--review','--prove','unit','--resume',ID]);
 assert.deepEqual(parsed.args,['P','G','--resume',ID,'--commit']);
 assert.deepEqual(parsed.work,{prove:'unit',regression:false,review:true});
 const stopped=parseWork(['P','G','--stop-after','plan','--regression','--resume',ID]);
 assert.deepEqual(stopped.args,['P','G','--resume',ID,'--stop-after','plan']);
 assert.deepEqual(stopped.work,regression);
});

test('parseWork rejects invalid arguments',()=>{
 const bad=[
  [],['P'],['-P','G'],['P','-G'],
  ['P','G','--prove','unit','--regression'],
  ['P','G','--commit'],
  ['P','G','--resume',ID,'--commit','--stop-after','plan'],
  ['P','G','--review','--review'],
  ['P','G','--resume','nope'],
  ['P','G','--resume',ID.slice(0,8)],
  ['P','G','--resume',ID.slice(0,8),'--commit'],
  ['P','G','--stop-after','commit'],
  ['P','G','--prove','Bad Name'],
  ['P','G','--unknown'],
  ['P','G','--prove'],['P','G','--resume'],['P','G','--stop-after']
 ];
 for(const args of bad)assert.throws(()=>parseWork(args),/usage project work/,args.join(' '));
});

test('baselineFor rejects an unknown check before any call',()=>{
 const {project,calls}=fake(passing);
 assert.throws(()=>baselineFor(project,'demo',profile,{...plain,prove:'missing'}),/unknown check missing/);
 assert.equal(calls.length,0);
});

test('baselineFor calls the check command once and silently',()=>{
 const {project,calls}=fake(passing);
 baselineFor(project,'demo',profile,regression);
 assert.deepEqual(calls,[[['check','demo'],{silent:true}]]);
});

test('a passing baseline is accepted only as regression',()=>{
 assert.throws(()=>run(passing),/use --regression/);
 const result=run(passing,regression);
 assert.equal(result.kind,'regression');
 assert.equal(result.check,null);
 assert.deepEqual(result.checks,[{name:'unit',code:0},{name:'lint',code:0}]);
 assert.ok(Object.isFrozen(result)&&Object.isFrozen(result.checks));
});

test('a failing baseline is refused in regression mode',()=>{
 assert.throws(()=>run(failing([{name:'unit',code:1}]),regression),/requires a passing baseline/);
});

test('a failure outside checks is refused without its message',()=>{
 assert.throws(()=>run(failing([],'spawn')),error=>/outside checks/.test(error.message)&&!error.message.includes('hidden-log-text'));
});

test('a failed check is evidence without logs',()=>{
 const outcome=failing([{name:'unit',code:0,ms:1},{name:'lint',code:1,ms:2,output:'hidden-log-text'}]);
 for(const work of [plain,{...plain,prove:'lint'}]){
  const result=run(outcome,work);
  assert.deepEqual(result,{kind:'red',check:'lint',checks:[{name:'unit',code:0},{name:'lint',code:1}]});
  assert.ok(Object.isFrozen(result)&&Object.isFrozen(result.checks)&&result.checks.every(Object.isFrozen));
 }
});

test('the first failed check must match --prove',()=>{
 const outcome=failing([{name:'unit',code:1},{name:'lint',code:1}]);
 assert.throws(()=>run(outcome,{...plain,prove:'lint'}),/first failed check is unit, not lint/);
});

test('abnormal or missing failure codes are refused',()=>{
 for(const code of [null,0,126,127,256,-1,1.5])assert.throws(()=>run(failing([{name:'unit',code}])),Error,String(code));
});

test('severe abnormal exits are refused',()=>{
 for(const code of [128,130,134,137,139,143,255])assert.throws(()=>run(failing([{name:'unit',code}])),/check unit failed abnormally/,String(code));
 assert.throws(()=>run(failing([{name:'unit',code:137}]),{...plain,prove:'unit'}),/check unit failed abnormally/);
 assert.throws(()=>run(failing([{name:'unit',code:137},{name:'lint',code:1}])),/check unit failed abnormally/);
});

test('ordinary failure codes remain evidence',()=>{
 for(const code of [1,2,125])assert.deepEqual(run(failing([{name:'unit',code}])),{kind:'red',check:'unit',checks:[{name:'unit',code}]},String(code));
});

test('usage describes the work command line',()=>{
 assert.throws(()=>parseWork(['P','G','--unknown']),error=>
  ['usage project work',' auto ','--trust-here','--prove NAME','--regression','--resume UUID [--commit]'].every(part=>error.message.includes(part)));
});

test('needsReview follows flags and plan risk',()=>{
 assert.equal(needsReview({...plain,review:true},{}),true);
 assert.equal(needsReview(regression,{}),true);
 assert.equal(needsReview(plain,{risk:true}),true);
 assert.equal(needsReview(plain,{risk:[]}),false);
 assert.equal(needsReview(plain,{paths:['src/util.mjs']}),false);
});

test('needsReview flags sensitive paths',()=>{
 const paths=['.github/workflows/ci.yml','scripts/gateway.mjs','release-notes','install.sh','src/update.js',
  'scripts/project-profile.mjs','config/app.json','auth/login.js','credentials.txt','security.md',
  'package-lock.json','Cargo.lock','db/migrations/001.sql','.GitHub\\CI.yml','DB\\Migrations\\002.sql'];
 for(const file of paths){
  assert.equal(needsReview(plain,{paths:[file]}),true,file);
  assert.equal(needsReview(plain,{files:[file]}),true,file);
 }
});

test('needsReview ignores commands and fails closed on invalid paths',()=>{
 assert.equal(needsReview(plain,{paths:['src/util.mjs'],commands:['install']}),false);
 assert.equal(needsReview(plain,{paths:'src/util.mjs'}),true);
 assert.equal(needsReview(plain,{files:[1]}),true);
});

test('needsReview covers created files',()=>{
 assert.equal(needsReview(plain,{create:['gateway/new-route.mjs']}),true);
 assert.equal(needsReview(plain,{create:['.github/workflows/new.yml']}),true);
 assert.equal(needsReview(plain,{create:['src/new-module.mjs']}),false);
 assert.equal(needsReview(plain,{create:'src/new-module.mjs'}),true);
 assert.equal(needsReview(plain,{create:[1]}),true);
});

test('needsReview ignores author-like names',()=>{
 for(const key of ['paths','files','create']){
  for(const file of ['docs/author.md','src/authority.mjs'])assert.equal(needsReview(plain,{[key]:[file]}),false,file);
  for(const file of ['src/authorize.mjs','lib/oauth.js'])assert.equal(needsReview(plain,{[key]:[file]}),true,file);
 }
});
