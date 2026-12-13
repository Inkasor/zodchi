import {recommend} from './tool-recommend.mjs';
import {readProfile} from './project-profile.mjs';

const MANUAL='Выберите профиль вручную';

export function detectKinds(profile){
 const files=profile.files??[];
 const tools=new Set([
  ...Object.values(profile.tools??{}),
  ...(profile.checks??[]).map(check=>check.argv?.[0]),
 ]);
 const file=pattern=>files.some(name=>pattern.test(name));
 const tool=(...names)=>names.some(name=>tools.has(name));
 const unity=file(/(^|\/)Assets\/.*\.cs$/i)&&!tool('dotnet');
 return [
  ['unity',unity],
  ['typescript',tool('tsc')||file(/(\.([cm]?ts|tsx)|(^|\/)tsconfig\.json)$/i)],
  ['javascript',tool('node')||file(/(\.([cm]?js|jsx)|(^|\/)package\.json)$/i)],
  ['rust',tool('cargo','rustfmt','clippy','rust-analyzer')||file(/(\.rs|(^|\/)Cargo\.toml)$/i)],
  ['dotnet',!unity&&(tool('dotnet','csharpier','csharp-ls')||file(/\.(cs|fs|vb|csproj|fsproj|vbproj|slnx?)$/i))],
  ['bsl',tool('bsl-analyzer')||file(/(\.bsl|(^|\/)Configuration\.xml)$/i)],
 ].filter(([,found])=>found).map(([kind])=>kind);
}

export function discover(root,choice,found=recommend(root)){
 const clean=found.candidates.filter(item=>item.score===1).map(item=>item.path);
 const options=[...clean,...found.drafts.map(item=>item.profile.name)];
 const explicit=choice!==undefined&&choice!==null;
 let source=null,draft=null;

 if(explicit){
  const paths=clean.filter(item=>item===choice);
  const matches=found.drafts.filter(item=>item.profile.name===choice);
  if(paths.length+matches.length!==1){
   const reason=found.candidates.some(item=>item.path===choice&&item.score!==1)
    ?'Профиль изменён после последнего коммита и не может быть выбран'
    :'Недопустимый выбор профиля';
   throw new Error([`${reason}: ${String(choice)}`,...found.notes].join('. '));
  }
  source=paths[0]??null;
  draft=matches[0]??null;
 }else if(found.status==='selected'){
  source=found.selected;
 }else if(found.status==='draft'&&found.drafts.length===1){
  draft=found.drafts[0];
 }

 const profile=source!==null?readProfile(root,source):draft?.profile??null;
 let status=found.status==='draft'?'choose':found.status;
 if(source!==null)status='selected';
 else if(draft)status='draft';

 const notes=found.notes.filter(note=>!(profile&&note===MANUAL));
 if(draft)notes.push(...draft.notes);
 else if(!profile&&status==='choose'){
  if(!options.length)notes.push('Нет доступных для выбора профилей. Проверьте изменения и сделайте коммит');
  else if(!notes.includes(MANUAL))notes.push(MANUAL);
 }

 const kinds=profile?detectKinds(profile):[...(found.tentativeKinds??[])];
 if(draft&&!kinds.includes(draft.kind))kinds.push(draft.kind);

 return {status,source,profile,options,notes:[...new Set(notes)],kinds};
}
