// A proposed test is executable code. Only the lead can authorize its exact bytes and base.
import fs from 'node:fs';
import path from 'node:path';
import {createHash} from 'node:crypto';
import {verifyAbsent,verifyTracked,pathKey} from './project-profile.mjs';
import {isTestPath} from './project-work.mjs';
import {edit} from './project-patch.mjs';

const need=(ok,message)=>{if(!ok)throw new Error(message);};
const digest=value=>createHash('sha256').update(value).digest('hex');
function source(root,file,create){
 if(create){
  verifyAbsent(root,[file]);
  return null;
 }
 verifyTracked(root,[file]);
 const input=path.join(root,file);
 const stat=fs.lstatSync(input);
 need(stat.nlink===1&&stat.size<=128*1024&&fs.realpathSync.native(input)===input,'unsafe test source');
 const raw=new TextDecoder('utf-8',{fatal:true,ignoreBOM:true}).decode(fs.readFileSync(input));
 const text=raw.replaceAll('\r\n','\n');
 need(text.length>0&&!/[\0\r]/.test(text)&&!(raw.includes('\r\n')&&/(^|[^\r])\n/.test(raw)),'invalid existing test');
 return text;
}
export function requestTest(root,profile,profileName,{testFile:file,prove:check}){
 need(isTestPath(file)&&profile.checks.some(row=>row.name===check),'invalid test request');
 const protectedNames=[profileName,...profile.files,...(profile.create??[])];
 need(!protectedNames.some(p=>pathKey(p)===pathKey(file)),'test must be outside the editable profile');
 // The file must be a test, never a new executable, build manifest or automatic hook.
 need(!/^(?:build\.rs|package\.json|cargo\.toml|conftest\.py|sitecustomize\.py|.*\.(?:bat|cmd|exe|com|dll|so|dylib))$/i.test(path.basename(file)),'reserved test target');
 const create=!fs.existsSync(path.join(root,file));
 return {path:file,check,create,source:source(root,file,create)};
}
export function freezeTest(request,code,identity,key){
 const {path:file,check,create,source:original}=request;
 need(typeof code==='string'&&code.trim()&&code.isWellFormed()&&!/[\0\r]/.test(code)&&Buffer.byteLength(code)<=32768,'invalid proposed test');
 const before=original===null?null:digest(original);
 const {base,profileHash,profilePath,goalHash}=identity;
 const sha256=digest(JSON.stringify([1,key,base,profilePath,profileHash,goalHash,check,file,create,before,code]));
 return {path:file,check,create,code,sha256};
}
export function approvedTest(request,saved,identity,key){
 const expected=freezeTest(request,saved.code,identity,key);
 need(saved.sha256===expected.sha256&&saved.path===expected.path&&saved.check===expected.check&&saved.create===expected.create,'test proposal changed');
 const {path:file,create,code,sha256}=expected;
 return {path:file,create,sha256,install(clone){
  const old=source(clone,file,create);
  need(old===request.source,'test source changed');
  const next=create?code:old+(old.endsWith('\n')?'':'\n')+code;
  // A distinct single-file allowlist. The writer's permissions are never expanded.
  const profile=create?{files:[],create:[file]}:{files:[file]};
  edit(clone,profile,{edits:[{file,old:old??'',new:next}]});
 }};
}
