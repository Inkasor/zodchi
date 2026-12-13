// Draft profiles built from tracked file names only. No IO and no process execution.
import {validateSlots} from './tool-slots.mjs';

const MAX_FILES=8;
const VERSION_FILE='ProjectSettings/ProjectVersion.txt';
const SKIP_DIRS=new Set(['node_modules','bower_components','vendor','third_party','third-party','thirdparty',
 'target','obj','dist','build','out','coverage','generated','gen','.next','temp',
 'test','tests','__tests__','spec','specs','fixtures','testdata']);
const SKIP_NAME=/\.(test|tests|spec)\.|_test\.|^test_|^tests?\.|\.min\.|\.g(\.i)?\.cs$|\.generated\.|\.designer\.(cs|vb)$|\.d\.[cm]?ts$/i;
const TEST_CLASS=/[a-z0-9]Tests?\.(cs|fs|vb)$/;
const TEST_DIR=/([._-][Tt]ests?|[a-z0-9]Tests)$/;
const SECRET=/secret|credential|passw|api[_-]?key|private[_-]?key|(^|\/)\.env/i;
const COMMON=['Это черновик, проверьте команды и список файлов перед добавлением в Git',
 'Инструменты должны быть уже установлены, черновик ничего не устанавливает'];

const compare=(a,b)=>a<b?-1:a>b?1:0;
const baseName=file=>file.slice(file.lastIndexOf('/')+1);
const dirName=file=>file.slice(0,Math.max(file.lastIndexOf('/'),0));
const join=(dir,name)=>dir?`${dir}/${name}`:name;
const under=(dir,file)=>dir===''||file.startsWith(`${dir}/`);
// A leading dash must not turn a path into an option.
const arg=file=>file.startsWith('-')?`./${file}`:file;
const check=(name,slot,argv,timeoutMs=600000)=>({name,slot,argv,timeoutMs});

function isSafe(file){
 return file.length<=240&&/^[\w.-]+(\/[\w.-]+)*$/.test(file)&&
  file.split('/').every(part=>!part.endsWith('.')&&!/^(\.git|con|prn|aux|nul|com\d|lpt\d)(\.|$)/i.test(part));
}

function isSource(file){
 const parts=file.split('/');
 const name=parts.pop();
 return !parts.some(part=>part==='Library'||SKIP_DIRS.has(part.toLowerCase())||TEST_DIR.test(part))&&
  !SKIP_NAME.test(name)&&!TEST_CLASS.test(name)&&!SECRET.test(file);
}

function withoutCollisions(files){
 const spellings=new Map();
 const prefixes=file=>file.split('/').map((_,index,parts)=>parts.slice(0,index+1).join('/'));
 for(const file of files){
  for(const prefix of prefixes(file)){
   const key=prefix.toLowerCase();
   spellings.set(key,(spellings.get(key)??new Set()).add(prefix));
  }
 }
 return files.filter(file=>prefixes(file).every(prefix=>spellings.get(prefix.toLowerCase()).size===1));
}

function pick(files){
 const outside=file=>Number(!/(^|\/)src\//.test(file));
 const depth=file=>file.split('/').length;
 return [...files].sort((a,b)=>outside(a)-outside(b)||depth(a)-depth(b)||compare(a,b)).slice(0,MAX_FILES);
}

function nearest(file,dirs){
 let dir=dirName(file);
 while(!dirs.has(dir)){
  if(dir==='')return null;
  dir=dirName(dir);
 }
 return dir;
}

const dirsOf=(files,name)=>new Set(files.filter(file=>baseName(file)===name).map(dirName));

export function drafts(input){
 const tracked=Array.isArray(input)?input.filter(file=>typeof file==='string'):[];
 const files=[...new Set(withoutCollisions(tracked).filter(file=>isSafe(file)&&isSource(file)))].sort(compare);
 const present=new Set(files);
 const result=[];
 const names=new Set();

 function add(kind,dir,chosen,checks,tools,notes){
  const slug=`${kind}-${dir||'root'}`.toLowerCase().replace(/[^a-z0-9]+/g,'-').slice(0,60).replace(/-$/,'');
  let name=slug;
  for(let n=2;names.has(name);n++)name=`${slug}-${n}`;
  names.add(name);
  const profile={version:1,name,files:chosen,checks,tools};
  validateSlots(profile);
  result.push({kind,profile,notes:[...COMMON,...notes]});
 }

 // Rust, one draft per manifest, including nested ones.
 const rustDirs=dirsOf(files,'Cargo.toml');
 for(const dir of [...rustDirs].sort(compare)){
  const manifest=join(dir,'Cargo.toml');
  const own=files.filter(file=>file.endsWith('.rs')&&nearest(file,rustDirs)===dir);
  const at=['--manifest-path',arg(manifest)];
  const lock=present.has(join(dir,'Cargo.lock'))?['--locked']:[];
  add('rust',dir,own.length?pick(own):[manifest],[
   check('format','format',['cargo','fmt',...at,'--check'],120000),
   check('build','build',['cargo','check',...at,...lock]),
   check('lint','lint',['cargo','clippy',...at,...lock,'--all-targets','--','-D','warnings']),
   check('test','test',['cargo','test',...at,...lock],900000),
  ],{format:'rustfmt',build:'cargo',lint:'clippy',test:'cargo',lsp:'rust-analyzer'},[
   'Проверки Cargo выполняют код проекта, запускайте их только в доверенном репозитории',
   ...(rustDirs.size>1?['Найдено несколько Cargo.toml, состав workspace не проверялся']:[]),
  ]);
 }

 // Unity needs both the version file and the Assets directory.
 const unityDirs=files.filter(file=>file===VERSION_FILE||file.endsWith(`/${VERSION_FILE}`))
  .map(file=>file.slice(0,-VERSION_FILE.length).replace(/\/$/,''))
  .filter(dir=>files.some(file=>under(join(dir,'Assets'),file)));
 for(const dir of unityDirs){
  const assets=join(dir,'Assets');
  const own=files.filter(file=>under(assets,file)&&file.endsWith('.cs')&&!/\/plugins\//i.test(file));
  if(!own.length)continue;
  add('unity',dir,pick(own),[check('format','format',['csharpier','check',arg(assets)],120000)],
   {format:'csharpier',lsp:'csharp-ls'},[
    'Тесты Unity не настроены',
    'Компиляция в Unity не проверяется, запуск редактора не добавлен',
    'CSharpier проверяет всю папку Assets, а не только выбранные файлы',
   ]);
 }

 const dotnetFiles=files.filter(file=>!unityDirs.some(dir=>under(dir,file))&&!/(^|\/)bin\//i.test(file));
 const manifests=dotnetFiles.filter(file=>/\.(csproj|fsproj|vbproj|slnx?)$/i.test(file));
 const projectDirs=new Set(manifests.filter(file=>/proj$/i.test(file)).map(dirName));
 for(const manifest of manifests){
  const dir=dirName(manifest);
  const extension=manifest.slice(manifest.lastIndexOf('.')+1).toLowerCase();
  const solution=extension.startsWith('sln');
  const pattern=solution?/\.(cs|fs|vb)$/i:new RegExp(`\\.${extension.slice(0,2)}$`,'i');
  const own=dotnetFiles.filter(file=>pattern.test(file)&&(solution?under(dir,file):nearest(file,projectDirs)===dir));
  if(solution&&!own.length)continue;
  const csharp=extension==='csproj'||(solution&&own.some(file=>/\.cs$/i.test(file)));
  add('dotnet',dir,own.length?pick(own):[manifest],[check('build','build',['dotnet','build',arg(manifest)])],
   {build:'dotnet',...(csharp?{lsp:'csharp-ls'}:{})},[
    'Тесты не добавлены, настройте их вручную',
    'Сборка выполняет код MSBuild проекта, запускайте её только в доверенном репозитории',
   ]);
 }

 // TypeScript is checked only where a tsconfig.json exists.
 const tsDirs=dirsOf(files,'tsconfig.json');
 const typed=new Set();
 for(const dir of [...tsDirs].sort(compare)){
  const own=files.filter(file=>/\.([cm]?ts|tsx)$/i.test(file)&&nearest(file,tsDirs)===dir);
  if(!own.length)continue;
  typed.add(dir);
  add('typescript',dir,pick(own),
   [check('types','analysis',['tsc','--noEmit','--project',arg(join(dir,'tsconfig.json'))])],
   {analysis:'tsc',lsp:'tsc'},['Содержимое tsconfig.json не читалось, проверьте, что он охватывает нужные файлы','Тесты не добавлены']);
 }

 const jsDirs=new Set(['',...dirsOf(files,'package.json'),...tsDirs]);
 for(const dir of [...jsDirs].sort(compare)){
  if(typed.has(dir))continue;
  const own=files.filter(file=>/\.[cm]?js$/i.test(file)&&nearest(file,jsDirs)===dir);
  if(!own.length)continue;
  const chosen=pick(own);
  add('javascript',dir,chosen,
   chosen.map((file,index)=>check(`syntax-${index+1}`,'build',['node','--check',arg(file)],60000)),
   {build:'node'},['node --check проверяет только синтаксис выбранных файлов','Тесты не добавлены']);
 }

 const bsl=files.filter(file=>/\.bsl$/i.test(file));
 if(bsl.length){
  add('bsl','',pick(bsl),[check('analyze','analysis',['bsl-analyzer','analyze'])],
   {analysis:'bsl-analyzer',lsp:'bsl-analyzer'},[
    'Анализ запускается из корня репозитория без дополнительных аргументов',
    'Файлы с недопустимыми для профиля путями, в том числе с кириллицей, в список не включены',
   ]);
 }

 return result;
}
