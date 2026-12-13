// The parent holds the per-project journal lock until it records the commit id.
import fs from 'node:fs';
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import assert from 'node:assert/strict';

const git=(...args)=>execFileSync('git',['--no-optional-locks',...args],{windowsHide:true,stdio:['ignore','pipe','pipe'],encoding:'utf8'});
const hash=bytes=>createHash('sha256').update(bytes).digest('hex');
const read=p=>fs.readFileSync(p,'utf8');
const stat=p=>fs.lstatSync(p,{bigint:true});
function same(a,b){
 const x=stat(a),y=stat(b);
 return x.isFile()&&y.isFile()&&x.dev===y.dev&&x.ino===y.ino&&x.nlink===2n;
}
const meta=['config/frames.json','config/baseline.json'];
function write(p,text,run){
 assert(meta.includes(p));
 if(read(p)===text)return;
 const temp='target/.z3-'+run+'-'+p.split('/').pop();
 if(!fs.existsSync(temp)){
  const fd=fs.openSync(temp,'wx');
  try{fs.writeFileSync(fd,text);fs.fsyncSync(fd)}finally{fs.closeSync(fd)}
 }
 assert(stat(temp).isFile()&&stat(temp).nlink===1n&&read(temp)===text);
 fs.renameSync(temp,p);
}
function land(){
 const [run,base]=process.argv.slice(2);
 assert(/^[1-9]\d*$/.test(run)&&/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(base));
 assert(!['GIT_DIR','GIT_WORK_TREE','GIT_INDEX_FILE'].some(k=>k in process.env));
 const line=read(0),r=JSON.parse(line);
 assert(r.verdict==='green'&&r.piece==='trial'&&r.trial.run===run&&r.case_failures===0&&!r.breaches.length);
 const {files,cases}=r.trial;
 const prefix=git('rev-parse','--show-prefix').trimEnd();
 const show=(id,p)=>git('show',id+':'+prefix+p);
 const sources=show(base,'config/write.txt').trimEnd().split(/\r?\n/);
 const inputs=Object.keys(files),paths=[...inputs,...meta];
 const head=()=>git('rev-parse','--verify','HEAD').trim();
 const title='z3: accept run '+run+' ('+hash(line).slice(0,16)+')';
 const status=()=>git('status','--porcelain=v1','-z','--untracked-files=all','--ignore-submodules=none').split('\0').filter(Boolean);
 const committed=()=>git('log','-1','--format=%P%n%s').trim()===base+'\n'+title;
 assert(inputs.length>Object.keys(cases).length&&Object.keys(cases).length);
 const frames=JSON.parse(show(base,'config/frames.json'));
 for(const p of Object.keys(cases)){
  assert(/^cases\/base\/[a-z0-9_-]+\.case$/.test(p)&&Object.hasOwn(files,p)&&!Object.hasOwn(frames.frozen,p));
  assert(hash(read(p).replace(/\r\n/g,'\n'))===cases[p]);
  frames.frozen[p]=cases[p];
 }
 const updates={'config/frames.json':JSON.stringify(frames,null,2)+'\n','config/baseline.json':line+'\n'};
 const anchors=[];
 function verify(){
  const done=head()!==base;
  if(done)assert(committed());
  for(const p of inputs){
   const isCase=Object.hasOwn(cases,p);
   assert(isCase||sources.includes(p));
   assert(stat(p).isFile()&&hash(fs.readFileSync(p))===files[p]);
   const stem='target/.z3-'+run+'-'+(isCase?p.split('/').pop():'source-'+p.replaceAll('/','-'));
   const anchor=isCase?stem:stem+'-candidate';
   if(!done||fs.existsSync(anchor)){
    if(!isCase&&!fs.existsSync(anchor)&&read(p)===show(base,p))continue;
    assert(same(p,anchor));
   }
   if(!isCase) {
    const original=stem+'-original';
    if(!done||fs.existsSync(original)){
     assert(stat(original).isFile()&&stat(original).nlink===1n);
     assert(read(original).replace(/\r\n/g,'\n')===show(base,p));
    }
   }
   anchors.push([p,anchor,isCase?null:stem+'-original']);
  }
  for(const p of meta){
   assert(stat(p).isFile()&&stat(p).nlink===1n);
   assert(read(p)===updates[p]||(!done&&read(p).replace(/\r\n/g,'\n')===show(base,p)));
  }
  for(const row of status()){
   assert(!done&&[' M','??','M ','A '].includes(row.slice(0,2))&&paths.some(p=>row.slice(3)===prefix+p));
  }
  return done;
 }
 if(!verify()){
  for(const p of meta)write(p,updates[p],run);
  verify();
  git('add','--',...paths);
  assert(!verify()&&head()===base);
  git('commit','--only','-m',title,'--',...paths);
 }
 assert(committed()&&verify());
 for(const [p,anchor,original] of anchors){
  if(fs.existsSync(anchor)&&same(p,anchor))fs.unlinkSync(anchor);
  if(original&&fs.existsSync(original)&&stat(original).isFile()&&stat(original).nlink===1n&&read(original).replace(/\r\n/g,'\n')===show(base,p))fs.unlinkSync(original);
 }
 console.log(head());
}
try{land()}catch(e){console.error(e.code==='ERR_ASSERTION'?'workspace or receipt mismatch':('Git or file operation failed '+(e.code||e.status||'')));process.exitCode=1}
