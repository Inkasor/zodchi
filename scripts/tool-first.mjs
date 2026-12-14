// First development task for a draft profile. Pure: no IO, nothing is executed.
const MANIFEST=/(^|\/)(Cargo\.(toml|lock)|package\.json|tsconfig\.json|[^/]+\.(csproj|fsproj|vbproj|slnx?))$/i;
const TEST_FILE=/(^|\/)(tests?|__tests__|specs?)\/|\.(test|spec)\.|_test\.|(^|\/)test_|[a-z0-9]Tests?\.(cs|fs|vb)$/;
const PLUMBING=/(^|\/)(mod|index|build|AssemblyInfo|GlobalUsings)\.[a-z]+$/i;
const SOURCE={rust:/\.rs$/i,js:/\.([cm]?[jt]s|[jt]sx)$/i,dotnet:/\.(cs|fs|vb)$/i,unity:/\.cs$/i,
 bsl:/\.(bsl|os)$/i,unknown:/\.(?!(md|txt|json|toml|ya?ml|xml|lock)$)[a-z0-9]+$/i};

const tool=check=>String(check.argv?.[0]??'').toLowerCase().replace(/\.exe$/,'');
const stem=file=>file.slice(file.lastIndexOf('/')+1).split('.')[0].replace(/(_test|Tests?)$/,'').toLowerCase();
const isSyntax=check=>tool(check)==='node'&&check.argv.includes('--check');
const covers=(check,file)=>check.argv.includes(file)||check.argv.includes(`./${file}`);
const SCRIPT_FILE=/(^|\/)(checks?|tests?)\/.+\.([cm]?[jt]s|[jt]sx)$/u;
const isScript=check=>tool(check)==='node'&&!check.argv.includes('--test')&&!check.argv.includes('--check')&&
 check.argv.slice(1).some(arg=>!String(arg).startsWith('-')&&SCRIPT_FILE.test(arg));

function isTest(check){
 const exe=tool(check);
 return check.slot==='test'||(['cargo','dotnet','npm','pnpm','yarn'].includes(exe)&&check.argv[1]==='test')||
  (exe==='node'&&check.argv.includes('--test'));
}

function kindOf(profile,files,checks){
 const tools=checks.map(tool);
 if(tools.includes('cargo'))return 'rust';
 if(tools.includes('csharpier')||/^unity-/.test(profile?.name??''))return 'unity';
 if(tools.includes('dotnet'))return 'dotnet';
 if(tools.includes('bsl-analyzer'))return 'bsl';
 if(tools.some(exe=>['node','tsc','npm','pnpm','yarn'].includes(exe)))return 'js';
 return ['rust','js','dotnet','bsl'].find(kind=>files.some(file=>SOURCE[kind].test(file)))??'unknown';
}

function limits(kind,checks,target){
 if(!checks.length)return `Для ${target} в профиле нет проверки: результат подтверждается только вручную.`;
 if(checks.some(isTest))return 'В профиле есть запуск тестов, но их покрытие этого файла не проверялось.';
 if(checks.every(isSyntax))return 'node --check проверяет только синтаксис, не поведение. Тестов в профиле нет.';
 if(checks.some(isScript))return 'Профиль запускает проверочные скрипты Node, но покрыт ли ими этот файл, не подтверждено.';
 if(kind==='unity')return 'Отдельно проверьте сборку и поведение в Unity.';
 if(checks.some(check=>tool(check)==='tsc'))return 'tsc проверяет типы, а не поведение. Тестов в профиле нет.';
 if(kind==='bsl')return 'Статический анализ не проверяет поведение. Тестов в профиле нет.';
 if(checks.some(check=>check.slot==='build'))return 'В профиле есть команда сборки. Тестов в профиле нет.';
 return 'Тестов в профиле нет: поведение подтверждается вручную.';
}

export function firstTask(profile,kit,spot){
 const files=Array.isArray(profile?.files)?profile.files:[];
 const checks=Array.isArray(profile?.checks)?profile.checks:[];
 const kind=kindOf(profile,files,checks);
 const sources=files.filter(file=>SOURCE[kind].test(file)&&!MANIFEST.test(file)&&!TEST_FILE.test(file));
 const target=spot?.file??sources.find(file=>!PLUMBING.test(file)&&(kind!=='js'||checks.some(check=>covers(check,file))))??
  sources.find(file=>!PLUMBING.test(file))??sources[0];
 const missing=Array.isArray(kit?.missing)?kit.missing:[];
 const blocked=kit?.ready!==true||missing.length>0;
 const install=`Не хватает инструментов: ${missing.join(', ')||'состав не указан'}.`;

 if(!target){
  const anchor=files[0];
  return {
   title:anchor?`Подготовить первую задачу для ${anchor}`:'Добавить исходный файл в профиль',
   why:`В профиле нет подходящего исходного файла, поэтому изменение кода пока не выбрано.${blocked?` ${install}`:''}`,
   files:anchor?[anchor]:[],
   checks:checks.map(check=>check.name),
   success:'В списке files есть отслеживаемый исходный модуль, и для него определена проверка.',
   next:`${blocked?'Установите недостающие инструменты вручную. ':''}Добавьте в профиль один исходный файл и сформируйте задачу заново.`,
  };
 }

 // Per-file syntax checks of other files say nothing about the target.
 const relevant=checks.filter(check=>!isSyntax(check)||covers(check,target));
 const tested=relevant.some(isTest);
 const testFile=files.find(file=>TEST_FILE.test(file)&&SOURCE[kind].test(file)&&stem(file)===stem(target));
 const testPlace=tested?(kind==='rust'?target:testFile):undefined;
 const names=relevant.map(check=>check.name).join(', ');

 const place=spot ? `${spot.symbol} (${spot.file}:${spot.line})` : target;
 const example=spot?.example || 'Выберите обычный и граничный вход и сравните результаты.';
 return {
  title:testPlace ? `Добавить регрессионный тест для ${place}` : `Проверить граничный случай в ${place}`,
  why:`${example} ${limits(kind,relevant,target)}${blocked?' '+install:''}`,
  files:testPlace&&testPlace!==target?[target,testPlace]:[target],
  checks:relevant.map(check=>check.name),
  success:`Для каждого случая ожидаемый результат совпадает с фактическим. ${names?'Должны пройти проверки профиля — '+names+'.':'Требуется ручная проверка.'}`,
  next:blocked ? 'Проверьте недостающие инструменты перед запуском.' :
   `Сверьте ожидаемое поведение с требованиями, затем ${testPlace?'добавьте тест в '+testPlace:'проверьте пример отдельно от команд профиля'}.`,
 };
}
