// Resumable run state in a trusted private receipt directory. Local processes only.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {createHash,randomUUID} from 'node:crypto';

const UUID=/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const need=(ok,message)=>{if(!ok)throw new Error('state: '+message);};
const plain=value=>value!==null&&typeof value==='object'&&[Object.prototype,null].includes(Object.getPrototypeOf(value));
const copy=value=>{
 need(plain(value),'expected a plain object');
 const result=JSON.parse(JSON.stringify(value));
 need(plain(result),'expected a plain object');
 return result;
};
// Key order does not affect identity or checksum.
const canon=value=>JSON.stringify(value,(_,item)=>plain(item)?Object.fromEntries(Object.keys(item).sort().map(name=>[name,item[name]])):item);
const checksum=(identity,data)=>createHash('sha256').update(canon([identity,data])).digest('hex');
const encode=(identity,data)=>JSON.stringify({identity,data,checksum:checksum(identity,data)});
const owner=()=>JSON.stringify({pid:process.pid,host:os.hostname()});
const create=(file,text)=>fs.writeFileSync(file,text,{flag:'wx',mode:0o600,flush:true});
const directory=dir=>need(fs.lstatSync(dir,{throwIfNoEntry:false})?.isDirectory(),'missing directory or link');

function read(file,links){
 const stat=fs.lstatSync(file,{throwIfNoEntry:false});
 need(stat?.isFile()&&(links||stat.nlink===1),'missing file or link');
 try{return JSON.parse(fs.readFileSync(file,'utf8'));}
 catch{throw new Error('state: corrupt file');}
}
function alive(pid){
 try{process.kill(pid,0);return true;}
 catch(error){return error.code!=='ESRCH';}
}
const latest=root=>fs.readdirSync(root).reduce((last,name)=>Math.max(last,Number(/^lock\.([1-9]\d*)$/.exec(name)?.[1]??0)),0);

// Lock generations are never removed or reused, so a takeover cannot delete a live lock.
function acquire(root){
 const last=latest(root);
 const current=path.join(root,'lock.'+last);
 if(last&&!fs.lstatSync(current+'.done',{throwIfNoEntry:false})){
  // A crash may leave the lock hard-linked to its temporary file.
  const holder=read(current,true);
  need(holder?.host===os.hostname()&&Number.isSafeInteger(holder.pid)&&holder.pid>0,'unknown lock owner');
  need(!alive(holder.pid),'locked by a live run');
 }
 const lock=path.join(root,'lock.'+(last+1));
 const temp=path.join(root,'tmp-'+randomUUID());
 try{
  create(temp,owner());
  // Publishes the complete lock exclusively.
  try{fs.linkSync(temp,lock);}
  catch{throw new Error('state: cannot take lock');}
 }finally{fs.rmSync(temp,{force:true});}
 return lock;
}

export function openState(store,key,identity,resume){
 need(typeof store==='string'&&path.isAbsolute(store),'store must be an absolute path');
 need(typeof key==='string'&&UUID.test(key),'invalid key');
 need(typeof resume==='boolean','resume must be boolean');
 const id=copy(identity);
 need(Object.keys(id).length>0,'identity is empty');
 directory(store);

 const root=path.join(store,'state-'+key);
 const dir=path.join(root,'files');
 const file=path.join(root,'state.json');
 let data={},lock,closed=false;
 const release=()=>create(lock+'.done','');

 if(resume){
  directory(root);
  lock=acquire(root);
  try{
   directory(dir);
   const saved=read(file);
   need(plain(saved?.identity)&&plain(saved.data)&&saved.checksum===checksum(saved.identity,saved.data),'corrupt state');
   need(canon(saved.identity)===canon(id),'identity changed');
   data=saved.data;
  }catch(error){
   release();
   throw error;
  }
 }else{
  need(!fs.lstatSync(root,{throwIfNoEntry:false}),'state already exists');
  // The state appears atomically, already locked.
  const temp=fs.mkdtempSync(path.join(store,'new-'));
  try{
   fs.mkdirSync(path.join(temp,'files'),{mode:0o700});
   create(path.join(temp,'lock.1'),owner());
   create(path.join(temp,'state.json'),encode(id,data));
   fs.renameSync(temp,root);
  }catch(error){
   fs.rmSync(temp,{recursive:true,force:true});
   throw error;
  }
  lock=path.join(root,'lock.1');
 }

 const state={
  dir,
  data,
  save(next){
   need(!closed,'already closed');
   directory(root);
   need(path.join(root,'lock.'+latest(root))===lock,'lock lost');
   read(file);
   const value=copy(next);
   const temp=file+'.'+randomUUID();
   try{
    create(temp,encode(id,value));
    fs.renameSync(temp,file);
   }finally{fs.rmSync(temp,{force:true});}
   state.data=value;
  },
  close(){
   if(closed)return;
   release();
   closed=true;
  }
 };
 return state;
}
