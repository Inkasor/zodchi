import fs from 'node:fs';
import path from 'node:path';
import {createHash} from 'node:crypto';
import {authorize} from './youtube-auth.mjs';
import {upload} from './youtube-upload.mjs';

const [manifest,client,flag]=process.argv.slice(2);
if(!manifest)throw Error('Expected manifest.json [desktop-client.json --private]');
const {channel,videos}=JSON.parse(fs.readFileSync(manifest,'utf8'));
if(!/^UC[\w-]{22}$/.test(channel)||!Array.isArray(videos)||!videos.length)throw Error('Invalid channel or empty list');
const jobs=videos.map(meta=>{
 const file=path.resolve(path.dirname(manifest),meta.file);
 const hash=createHash('sha256').update(fs.readFileSync(file)).digest('hex');
 if(!meta.title?.trim()||!meta.description?.trim()||meta.title.length>100||meta.privacyStatus!=='private'||hash!==meta.sha256)throw Error('Check metadata and SHA256 '+file);
 const receipt=file+'.'+channel+'.youtube.json';
 if(fs.existsSync(receipt)){
  const old=JSON.parse(fs.readFileSync(receipt,'utf8'));
  if(old.sha256!==hash||!old.id||old.channel!==channel)throw Error('Verify previous upload in Studio before retry '+file);
  console.log('Already uploaded',old.id);
  return null;
 }
 console.log('Private',meta.title,hash);
 return {meta,file,receipt};
}).filter(Boolean);
if(!client||!jobs.length)process.exit(0);
if(flag!=='--private')throw Error('Expected --private');
const token=await authorize(client);
for(const {meta,file,receipt} of jobs){
 const result=await upload(token,channel,file,meta,fetch,id=>{
  fs.writeFileSync(receipt,JSON.stringify({channel,sha256:meta.sha256,pending:id}),{flag:'wx'});
 });
 fs.writeFileSync(receipt,JSON.stringify({channel,sha256:meta.sha256,...result},null,2));
 console.log(result.id,result.status.privacyStatus);
}
