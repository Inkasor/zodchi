// Alternatives for onboard choose. Read-only: no writes, no tool probing.
import {readProfile} from './project-profile.mjs';
import {detectKinds} from './tool-intro.mjs';
import {firstTask} from './tool-first.mjs';
import {anchor} from './tool-anchor.mjs';
import {required} from './tool-doctor.mjs';

const LIMIT=6;

export function alternatives(root,options,found){
 const clean=found.candidates.filter(item=>item.score===1).map(item=>item.path);
 const choices=new Set(options??[...clean,...found.drafts.map(item=>item.profile.name)]);
 const list=[];

 for(const choice of choices){
  if(list.length===LIMIT)break;
  const paths=clean.filter(item=>item===choice);
  const matches=found.drafts.filter(item=>item.profile.name===choice);
  if(paths.length+matches.length!==1)continue;
  try{
   const draft=matches[0];
   const profile=draft?draft.profile:readProfile(root,paths[0]);
   const kinds=detectKinds(profile);
   if(draft&&!kinds.includes(draft.kind))kinds.push(draft.kind);
   list.push({
    choice,
    kinds,
    files:[...(profile.files??[])],
    checks:(profile.checks??[]).map(check=>check.name),
    tools:required(profile),
    task:firstTask(profile,{ready:true,missing:[]},anchor(root,profile)).title,
   });
  }catch{/* an unreadable or invalid alternative is not offered */}
 }
 return list;
}
