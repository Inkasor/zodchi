// Applies a strict literal patch to an isolated clone. All edits are validated before the first write.
import fs from 'node:fs';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {verifyAbsent} from './project-profile.mjs';

function need(ok,message){
 if(!ok)throw new Error('patch '+message);
}

function exactKeys(value,keys){
 return value!==null&&typeof value==='object'&&!Array.isArray(value)&&Object.keys(value).sort().join()===keys;
}

function checkText(value,label){
 need(typeof value==='string'&&value.isWellFormed()&&!/[\0\r]/.test(value),'has invalid text in '+label);
}

// Rejects traversal, git metadata, Windows aliases, links and special files.
function locate(root,file){
 const parts=file.split('/');
 need(parts.every(part=>part&&!/[\\:\0]|[. ]$/.test(part)&&!/^(\.git|git~\d+)$/i.test(part)),'has unsafe path '+JSON.stringify(file));
 let full=root;
 for(const [index,part] of parts.entries()){
  full=path.join(full,part);
  const stat=fs.lstatSync(full);
  const expected=index<parts.length-1?stat.isDirectory():stat.isFile()&&stat.nlink===1;
  need(!stat.isSymbolicLink()&&expected,'has linked or special path '+file);
 }
 need(fs.realpathSync.native(full)===full,'has aliased path '+file);
 return full;
}

function checkTracked(root,file){
 const env=Object.fromEntries(Object.entries(process.env).filter(([key])=>!/^GIT_/i.test(key)));
 const argv=['--literal-pathspecs','-c','core.fsmonitor=false','ls-files','--stage','-z','--',file];
 const git=spawnSync('git',argv,{cwd:root,env,encoding:'utf8',windowsHide:true});
 need(git.status===0,'cannot list tracked file '+file);
 const entries=git.stdout.split('\0').filter(Boolean);
 const [entry='']=entries;
 need(entries.length===1&&/^100(644|755) [0-9a-f]+ 0\t/.test(entry)&&entry.slice(entry.indexOf('\t')+1)===file,'needs a tracked regular file '+file);
}

function load(root,file){
 const full=locate(root,file);
 checkTracked(root,file);
 const bytes=fs.readFileSync(full);
 let raw;
 try{raw=new TextDecoder('utf-8',{fatal:true,ignoreBOM:true}).decode(bytes);}
 catch{throw new Error('patch needs valid UTF-8 in '+file);}
 const crlf=raw.includes('\r\n');
 const text=raw.replaceAll('\r\n','\n');
 need(!/[\0\r]/.test(text)&&!(crlf&&/(^|[^\r])\n/.test(raw)),'found NUL or mixed newlines in '+file);
 return {full,crlf,before:text,after:text};
}

export function edit(root,profile,patch){
 const base=fs.realpathSync.native(root);
 const trusted=process.env.Z3_TRUSTED_ROOT;
 need(!trusted||fs.realpathSync.native(trusted)!==base,'refuses to edit the trusted original');
 need(fs.lstatSync(path.join(base,'.git')).isDirectory(),'root is not an isolated clone');
 need(exactKeys(patch,'edits')&&Array.isArray(patch.edits)&&patch.edits.length>0,'expects only a nonempty edits array');
 const allowed=new Set(profile.files),creatable=new Set(profile.create??[]);
 const files=new Map();
 for(const item of patch.edits){
  need(exactKeys(item,'file,new,old'),'edit expects only file, old and new');
  const {file,old,new:replacement}=item;
  need(allowed.has(file)||creatable.has(file),'file is not allowed '+JSON.stringify(file));
  checkText(old,file);
  checkText(replacement,file);
  if(creatable.has(file)){
   need(old===''&&replacement!==''&&!files.has(file),'needs a single edit with empty old and nonempty new for '+file);
   verifyAbsent(base,[file]);
   files.set(file,{full:path.join(base,file),create:true,before:'',after:replacement});
   continue;
  }
  need(old!==''&&old!==replacement,'has empty or no-op edit in '+file);
  if(!files.has(file))files.set(file,load(base,file));
  const state=files.get(file);
  const at=state.after.indexOf(old);
  need(at>=0,'cannot find old text in '+file);
  need(state.after.indexOf(old,at+1)<0,'found nonunique old text in '+file);
  state.after=state.after.slice(0,at)+replacement+state.after.slice(at+old.length);
 }
 for(const [file,{before,after}] of files)need(before!==after,'leaves no change in '+file);
 for(const {full,create,crlf,after} of files.values()){
  if(create)fs.writeFileSync(full,after,{flag:'wx'});
  else fs.writeFileSync(full,crlf?after.replaceAll('\n','\r\n'):after);
 }
 return [...files.keys()];
}
