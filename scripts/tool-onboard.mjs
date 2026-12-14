import {realpathSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import { recommend } from './tool-recommend.mjs';
import { discover } from './tool-intro.mjs';
import { kit } from './tool-kit.mjs';
import { firstTask } from './tool-first.mjs';
import { anchor } from './tool-anchor.mjs';
import { alternatives } from './tool-options.mjs';
import { isSafePath } from './project-profile.mjs';

const SAFE_TEST_PATH = /^(?:[\p{L}\p{N}_][\p{L}\p{M}\p{N}_.-]*\/)*[\p{L}\p{N}_][\p{L}\p{M}\p{N}_.-]*\.(?:js|mjs|cjs)$/u;
const MAX_LINKED_CHECKS = 8;

const aliasKey = file => file.normalize('NFC').toLowerCase();

export function safeTestPath(path) {
  return typeof path === 'string' && path === path.normalize('NFC') && SAFE_TEST_PATH.test(path)
    && !path.split('/').some(part => part.endsWith('.')) && isSafePath(path);
}

function suggestProfile(profile, hint) {
  const checks = profile.checks || [];
  const editable = new Set([...profile.files, ...(profile.create || []), hint.file].filter(f => typeof f === 'string').map(aliasKey));
  const tests = [...new Set(hint.tests)].filter(path =>
    safeTestPath(path)
    && !editable.has(aliasKey(path))
    && !checks.some(check => check.argv?.length === 2 && check.argv[0] === 'node' && check.argv[1] === path));
  if (!tests.length || checks.length >= 16) return null;
  const linked = tests.slice(0, Math.min(MAX_LINKED_CHECKS, 16 - checks.length)).map((path, index) => ({name:'linked-' + (index + 1), argv:['node', path], timeoutMs:120000}));
  return {...profile, checks:[...checks, ...linked]};
}

// Только собирает подсказку о едином процессе: ничего не запускает и не пишет.
function workGuide(status, result, profile) {
  const selected = status === 'selected' && typeof result.source === 'string' && result.source !== '';
  const checks = selected
    ? (profile?.checks ?? []).map(check => check.name).filter(name => typeof name === 'string' && /^\S+$/.test(name))
    : [];
  const explanation = selected
    ? 'Перед запуском согласуйте с оператором цель и проверку. GOAL_FILE — файл цели вне проекта. Для CHECK выберите имя из work.checks. Добавьте --trust-here только после явного согласия на запуск в этом проекте. Для --prove неизменяемая проверка сначала должна упасть. Для --regression нужны проходящая базовая проверка и ревью; перенос результата — отдельный шаг.'
    : status === 'draft'
      ? 'Шаблонов запуска пока нет: согласуйте с оператором файлы и команды, сохраните профиль и до любой работы добавьте его в Git отдельным коммитом.'
      : status === 'choose'
        ? 'Шаблонов запуска пока нет: согласуйте с оператором один вариант из options. Для работы нужен отслеживаемый в Git профиль; черновик сначала сохраните и добавьте отдельным коммитом.'
        : 'Шаблонов запуска пока нет: профиль не определён. Согласуйте с оператором файлы и команды; для работы нужен профиль, отслеживаемый в Git.';
  return {
    version: '1.0.15',
    readOnly: true,
    profilePath: selected ? result.source : null,
    checks,
    commands: [['project', 'preset'], ['project', 'history']],
    templates: selected ? {
      prove: ['project', 'work', result.source, 'GOAL_FILE', '--prove', 'CHECK'],
      regression: ['project', 'work', result.source, 'GOAL_FILE', '--regression'],
    } : null,
    explanation,
  };
}

// Возвращает данные диагностики и ничего не выводит.
export function onboarding(args) {
  const [choice] = args;
  if (args.length > 1 || (choice !== undefined && (!choice || choice.startsWith('-')))) {
    return {ok:false, error:'args'};
  }
  let result;
  const root = process.cwd();
  let found;
  try {
    found = recommend(root);
    result = discover(root, choice, found);
  } catch {
    return {ok:false, error:'onboard'};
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
  return {ok:true, command:'onboard', status, next, work:workGuide(status, result, profile), task, kit:tools, alternatives:variants, ...result, ...(suggestedProfile ? {suggestedProfile} : {})};
}

export function onboard(args) {
  const value = onboarding(args);
  if (!value.ok && value.error === 'args') {
    console.error('Ожидается один путь к профилю или имя черновика.');
    return 2;
  }
  if (!value.ok && value.error === 'onboard') {
    console.error('Проверьте корень проекта и выбор профиля. Запустите диагностику без аргументов.');
    console.log(JSON.stringify({ok:false,error:'onboard'}));
    return 1;
  }
  console.log(JSON.stringify(value, null, 2));
  return 0;
}

if (process.argv[1] && realpathSync.native(process.argv[1]) === realpathSync.native(fileURLToPath(import.meta.url))) {
  try { process.exitCode = onboard(process.argv.slice(2)); }
  catch { console.error('Не удалось проверить инструменты и профиль.'); process.exitCode = 1; }
}
