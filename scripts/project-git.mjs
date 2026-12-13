import fs from 'node:fs';
import path from 'node:path';
import {spawnSync} from 'node:child_process';

const redirect=/^GIT_(DIR|WORK_TREE|COMMON_DIR|INDEX_FILE|OBJECT_DIRECTORY|ALTERNATE_OBJECT_DIRECTORIES|NAMESPACE|CONFIG(_.*)?|EXEC_PATH|TEMPLATE_DIR|EXTERNAL_DIFF|DIFF_OPTS|ATTR_SOURCE|REPLACE_REF_BASE|SHALLOW_FILE|GRAFT_FILE)$/i;
const config=['-c','core.fsmonitor=false','-c','core.longpaths=true'];
const flags=['--literal-pathspecs','--no-optional-locks',...config];
const operations=['MERGE_HEAD','CHERRY_PICK_HEAD','REVERT_HEAD','rebase-merge','rebase-apply','sequencer','BISECT_LOG'];
const real=file=>fs.realpathSync.native(file);
function ensure(ok,message){if(!ok)throw new Error('project-git: '+message);}
function git(cwd,args,input,{options=flags,vars={},timeout=120000}={}){
 const found=Object.keys(process.env).find(key=>redirect.test(key));
 ensure(!found,'redirected git environment '+found);
 const env={...process.env,GIT_ALLOW_PROTOCOL:'file',GIT_NO_LAZY_FETCH:'1',GIT_NO_REPLACE_OBJECTS:'1',GIT_TERMINAL_PROMPT:'0',...vars};
 const child=spawnSync('git',[...options,...args],{cwd,env,input,shell:false,windowsHide:true,timeout,maxBuffer:64*1024*1024});
 ensure(!child.error&&child.status===0,args[0]+' failed '+(child.error?.message??child.stderr.toString().slice(-2000)));
 return child.stdout;
}
const text=(cwd,args)=>git(cwd,args).toString().trim();
const records=(cwd,args)=>git(cwd,args).toString().split('\0').filter(Boolean);
const status=cwd=>records(cwd,['status','--porcelain=v1','-z','--untracked-files=all','--no-renames','--ignore-submodules=none']);
const head=cwd=>text(cwd,['rev-parse','--verify','HEAD^{commit}']);
const same=(a,b)=>JSON.stringify([...a].sort())===JSON.stringify([...b].sort());
const valid=file=>typeof file==='string'&&!/[\\:\x00-\x1f]/.test(file)&&file.split('/').every(part=>part&&part!=='.'&&part!=='..'&&part.toLowerCase()!=='.git');

function repository(dir){
 ensure(path.isAbsolute(dir),'repository path must be absolute');
 const root=real(dir);
 ensure(real(text(root,['rev-parse','--show-toplevel']))===root,'not a repository root');
 return root;
}
function idle(root){
 const files=text(root,['rev-parse',...operations.flatMap(name=>['--git-path',name])]).split('\n');
 const active=operations.filter((name,i)=>fs.lstatSync(path.resolve(root,files[i].trim()),{throwIfNoEntry:false}));
 ensure(!active.length,'repository has an unfinished operation '+active.join(', '));
}
export function absent(root,create){
 ensure(Array.isArray(create)&&create.every(valid)&&new Set(create.map(file=>file.toLowerCase())).size===create.length,'invalid create paths');
 for(const file of create){
  const target=path.join(root,file),parent=path.dirname(target);
  ensure(fs.lstatSync(parent,{throwIfNoEntry:false})?.isDirectory()&&real(parent)===parent&&!fs.lstatSync(target,{throwIfNoEntry:false}),'create path is taken or has no plain parent directory '+file);
 }
}
function state(root,base){
 try{
  const current=head(root);
  const staged=records(root,['diff','--cached','--name-only','-z','--no-renames','--']);
  const summary=current!==base?'HEAD moved from '+base+' to '+current:staged.length?'patch was applied without commit':'HEAD is unchanged';
  return summary+', staged '+JSON.stringify(staged)+', status '+JSON.stringify(status(root))+', no rollback was done, review the original manually';
 }catch{
  return 'original state is unknown and may contain staged edits, review it manually';
 }
}
function unchanged(root,base){
 idle(root);
 ensure(head(root)===base,'original HEAD changed');
 ensure(!status(root).length,'original is not clean');
}

export function prepare(root,temp){
 const source=repository(root);
 ensure(path.isAbsolute(temp)&&!fs.lstatSync(temp,{throwIfNoEntry:false}),'temp must be a new absolute path');
 const target=path.join(real(path.dirname(temp)),path.basename(temp));
 const relative=path.relative(source,target);
 ensure(relative==='..'||relative.startsWith('..'+path.sep)||path.isAbsolute(relative),'temp must be outside the repository');
 const base=head(source);
 unchanged(source,base);
 git(source,['clone','--no-local','--no-hardlinks','--quiet','--no-recurse-submodules','-c','core.autocrlf=false','-c','core.eol=lf','--',source,target]);
 git(target,['remote','remove','origin']);
 ensure(head(target)===base,'clone HEAD differs');
 ensure(!status(target).length,'clone is not clean');
 unchanged(source,base);
 return base;
}

export function land(root,temp,base,paths,commit,create=[]){
 ensure(typeof commit==='boolean','commit must be boolean');
 ensure(Array.isArray(paths)&&paths.length&&paths.every(valid)&&new Set(paths).size===paths.length,'invalid paths');
 const source=repository(root),clone=repository(temp);
 ensure(source!==clone,'clone must differ from original');
 unchanged(source,base);
 absent(source,create);
 ensure(head(clone)===base,'clone HEAD changed');
 const added=new Set(create.filter(file=>paths.includes(file)));
 absent(clone,create.filter(file=>!added.has(file)));
 for(const file of added){
  const target=path.join(clone,file);
  ensure(fs.lstatSync(target).isFile()&&real(target)===target,'new path is not a plain file '+file);
 }
 ensure(same(status(clone),paths.map(file=>(added.has(file)?'?? ':' M ')+file)),'unexpected changes in clone');

 git(clone,['add','--',...paths]);
 const raw=records(clone,['diff','--cached','--raw','-z','--no-renames',base,'--']);
 const changed=[];
 for(let i=0;i<raw.length;i+=2){
  ensure((added.has(raw[i+1])?/^:000000 100644 \S+ \S+ A$/:/^:(100644|100755) \1 \S+ \S+ M$/).test(raw[i]),'unsupported file or mode change');
  changed.push(raw[i+1]);
 }
 ensure(same(changed,paths),'staged paths differ');
 const tree=text(clone,['write-tree']);
 const patch=git(clone,['diff','--cached','--binary','--full-index','--no-renames','--no-ext-diff','--no-textconv','--no-color','--src-prefix=a/','--dst-prefix=b/','--unified=3',base,'--']);
 const apply=['apply','--index','--whitespace=nowarn'];
 git(source,[...apply,'--check'],patch);
 ensure(records(source,['ls-files','-v','-z','--',...paths]).every(entry=>entry.startsWith('H ')),'assume-unchanged or skip-worktree path in original');
 unchanged(source,base);
 if(!commit)return null;

 git(source,['var','GIT_AUTHOR_IDENT']);
 git(source,['var','GIT_COMMITTER_IDENT']);
 const branch=()=>text(source,['rev-parse','--symbolic-full-name','HEAD']);
 const ref=branch();
 try{
  git(source,apply,patch);
  ensure(text(source,['write-tree'])===tree,'index differs from verified tree');
  ensure(same(status(source),paths.map(file=>(added.has(file)?'A  ':'M  ')+file)),'unexpected changes in original');
  idle(source);
  ensure(head(source)===base&&branch()===ref,'original HEAD changed');
  git(source,['commit','--only','-m','Apply verified project patch','--',...paths.map(file=>':(literal)'+file)],undefined,{options:config,vars:{GIT_LITERAL_PATHSPECS:'0'},timeout:600000});
  const hash=head(source);
  ensure(hash!==base&&branch()===ref,'commit did not advance the original branch');
  ensure(text(source,['rev-list','--parents','-n','1',hash])===hash+' '+base,'commit parent differs from base');
  ensure(text(source,['rev-parse',hash+'^{tree}'])===tree,'commit tree differs from verified tree');
  unchanged(source,hash);
  return hash;
 }catch(error){
  throw new Error(error.message+' ('+state(source,base)+')',{cause:error});
 }
}
