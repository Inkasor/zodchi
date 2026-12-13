import {realpathSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import { recommend } from './tool-recommend.mjs';
import { discover } from './tool-intro.mjs';
import { kit } from './tool-kit.mjs';
import { firstTask } from './tool-first.mjs';
import { anchor } from './tool-anchor.mjs';
import { alternatives } from './tool-options.mjs';

const SAFE_TEST_PATH = /^(?:[A-Za-z0-9_][A-Za-z0-9_.-]*\/)*[A-Za-z0-9_][A-Za-z0-9_.-]*\.(?:js|mjs|cjs)$/;
const MAX_LINKED_CHECKS = 8;

function suggestProfile(profile, hint) {
  const checks = profile.checks || [];
  const editable = new Set([...profile.files, ...(profile.create || []), hint.file].map(f => f.toLowerCase()));
  const tests = [...new Set(hint.tests)].filter(path =>
    typeof path === 'string' && SAFE_TEST_PATH.test(path)
    && !editable.has(path.toLowerCase())
    && !checks.some(check => check.argv?.length === 2 && check.argv[0] === 'node' && check.argv[1] === path));
  if (!tests.length || checks.length >= 16) return null;
  const linked = tests.slice(0, Math.min(MAX_LINKED_CHECKS, 16 - checks.length)).map((path, index) => ({name:'linked-' + (index + 1), argv:['node', path], timeoutMs:120000}));
  return {...profile, checks:[...checks, ...linked]};
}

export function onboard(args) {
  const [choice] = args;
  if (args.length > 1 || (choice !== undefined && (!choice || choice.startsWith('-')))) {
    console.error('Ожидается один путь к профилю или имя черновика.');
    return 2;
  }
  let result;
  const root = process.cwd();
  let found;
  try {
    found = recommend(root);
    result = discover(root, choice, found);
  } catch {
    console.error('Проверьте корень проекта и выбор профиля. Запустите диагностику без аргументов.');
    console.log(JSON.stringify({ok:false,error:'onboard'}));
    return 1;
  }
  const { profile, status, options } = result;
  const tools = profile ? kit(profile) : null;
  const spot = profile ? anchor(root, profile) : null;
  const task = profile ? {...firstTask(profile, tools, spot), anchor:spot} : null;
  const hint = status === 'draft' && profile && found.drafts.find(d => d.profile.name === profile.name)?.testHint;
  const suggestedProfile = hint ? suggestProfile(profile, hint) : null;
  if (hint) {
    task.testHint = hint;
    task.title = 'Проверить изменение в ' + hint.file + ' на существующих тестах';
    task.why = 'Эти сценарии из npm test импортируют файл напрямую — ' + hint.tests.join(', ') + '. Базовый профиль проверяет синтаксис.';
    task.success = 'Ожидаемое поведение подтверждено, согласованные тесты проходят после правки.';
    task.next = suggestedProfile
      ? 'Проверьте зависимости и порядок запуска, просмотрите тесты из suggestedProfile. Только после согласования сохраните его как .zodchi/profiles/' + profile.name + '.json и добавьте в Git отдельным коммитом. Код проекта не запускался.'
      : 'Проверьте зависимости и порядок запуска. Согласуйте тесты перед добавлением в профиль. Код проекта не запускался.';
  }
  const variants = status === 'choose' ? alternatives(root, options, found) : [];
  if (options.length > variants.length && status === 'choose') result.notes.push('Показана часть вариантов. Полный список доступен в options.');
  const next = !profile
    ? (options.length ? 'Повторите диагностику с одним из значений options.' : result.notes.join(' '))
    : hint ? task.next : status === 'draft'
      ? 'Согласуйте файлы и команды. Сохраните profile как .zodchi/profiles/' + profile.name + '.json и добавьте в Git отдельным коммитом.'
      : tools.ready ? 'Перед первой правкой проверьте чистоту рабочей копии и согласуйте запуск проверок.' : 'Проверьте недостающие инструменты в kit.missing.';
  console.log(JSON.stringify({ok:true, command:'onboard', status, next, task, kit:tools, alternatives:variants, ...result, ...(suggestedProfile ? {suggestedProfile} : {})}, null, 2));
  return 0;
}

if (process.argv[1] && realpathSync.native(process.argv[1]) === realpathSync.native(fileURLToPath(import.meta.url))) {
  try { process.exitCode = onboard(process.argv.slice(2)); }
  catch { console.error('Не удалось проверить инструменты и профиль.'); process.exitCode = 1; }
}
