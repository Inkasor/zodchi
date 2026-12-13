import { realpathSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { readProfile } from './project-profile.mjs';
import { catalog } from './tool-catalog.mjs';
import { classify, inspect, required } from './tool-doctor.mjs';
import { install } from './tool-install.mjs';
import { recommend } from './tool-recommend.mjs';
import { onboard } from './tool-onboard.mjs';

const GROUPS = ['core', 'rust', 'bsl', 'dotnet', 'js', 'all'];
const PROVIDERS = ['claude', 'codex'];
const USAGE = 'Неверные аргументы. Допустимо onboard [PROFILE] | doctor GROUP | doctor game | doctor profile FILE [--provider claude|codex] | doctor draft NAME [--provider claude|codex] | install ID [--yes] | recommend';
const RECOMMEND_FAILED = 'Не удалось подобрать профиль. Проверьте репозиторий Git и отслеживаемые профили';

const available = (item) => item.state === 'ok' || item.state === 'present';

function emit(value) {
  process.stdout.write(`${JSON.stringify(value, null, 2)}\n`);
}

function warn(message) {
  process.stderr.write(`${message}\n`);
}

function fail(code, error, message) {
  emit({ ok: false, error });
  warn(message);
  return code;
}

function report(value, selected) {
  const unavailable = selected.filter((item) => !available(item));
  emit({ ok: unavailable.length === 0, ...value });
  if (unavailable.length === 0) return 0;
  warn(`Недоступны инструменты — ${unavailable.map((item) => `${item.id} (${item.state})`).join(', ')}`);
  return 1;
}

function doctorGroup(group) {
  const ids = Object.keys(catalog).filter((id) => group === 'all' || catalog[id].group === group);
  const results = inspect(ids);
  const isOptional = ({ id }) => PROVIDERS.includes(id) || (group === 'all' && catalog[id].group !== 'core');
  const tools = results.filter((item) => !isOptional(item));
  const optional = results.filter(isOptional);
  return report({ command: 'doctor', group, tools, optional }, tools);
}

function doctorProfile(file, provider) {
  let profile;
  try {
    profile = readProfile(process.cwd(), file);
  } catch {
    // The original message may contain private paths
    return fail(1, 'profile', 'Не удалось прочитать или проверить профиль. Проверьте имя файла, JSON и привязки tools');
  }
  return reportProfile(profile, provider);
}

export function findDraft(drafts, name) {
  const found = drafts.filter((item) => item.profile.name === name);
  return found.length === 1 ? found[0] : null;
}

// The draft stays in memory, nothing from the project is executed or written
function doctorDraft(name, provider) {
  let drafts;
  try {
    ({ drafts } = recommend(process.cwd()));
  } catch {
    // The original message may contain private paths
    return fail(1, 'recommend', RECOMMEND_FAILED);
  }
  const draft = findDraft(drafts, name);
  if (!draft) {
    return fail(1, 'draft', 'Черновик не найден или имя неоднозначно. Посмотрите имена в выводе node scripts/tools.mjs recommend. Черновики предлагаются, только когда отслеживаемых профилей нет');
  }
  return reportProfile(draft.profile, provider, { source: 'draft', notes: draft.notes });
}

function reportProfile(profile, provider, extra = {}) {
  const requirements = required(profile, provider);
  const results = classify(profile, provider, inspect(requirements));
  const byId = new Map(results.map((item) => [item.id, item]));
  const slots = Object.fromEntries(Object.entries(profile.tools ?? {}).map(([slot, id]) => {
    const { state, version } = byId.get(id);
    return [slot, { id, state, version }];
  }));
  return report({
    command: 'doctor',
    ...extra,
    profile: profile.name ?? null,
    provider: provider ?? null,
    requirements,
    tools: results,
    slots,
  }, results);
}

// Readiness of every proposed or tracked profile, project commands are never run
function doctorGame() {
  let recommended;
  try {
    recommended = recommend(process.cwd());
  } catch {
    // The original message may contain private paths
    return fail(1, 'recommend', RECOMMEND_FAILED);
  }
  const notes = new Set(recommended.notes);
  const found = [];
  let unread = 0;
  if (recommended.status === 'draft') {
    for (const draft of recommended.drafts) {
      for (const note of draft.notes) notes.add(note);
      found.push({ kind: draft.kind, profile: draft.profile });
    }
  } else {
    for (const { path: file } of recommended.candidates) {
      try {
        found.push({ kind: null, profile: readProfile(process.cwd(), file) });
      } catch {
        unread += 1;
        notes.add(`Не удалось прочитать профиль ${file}`);
      }
    }
  }

  const entries = found.map((item) => ({ ...item, requirements: required(item.profile) }));
  const rows = new Map(inspect([...new Set(entries.flatMap((item) => item.requirements))]).map((item) => [item.id, item]));
  const tools = new Map(rows);
  const profiles = entries.map(({ kind, profile, requirements }) => {
    const results = classify(profile, undefined, requirements.map((id) => rows.get(id)));
    const unavailable = results.filter((item) => !available(item));
    // A stricter per-profile state wins in the shared list
    for (const item of unavailable) tools.set(item.id, item);
    return {
      name: profile.name ?? null,
      kind,
      requirements,
      missing: unavailable.map((item) => item.id),
      checks: profile.checks.map((item) => item.name),
      files: profile.files.length,
    };
  });

  const ok = profiles.length > 0 && unread === 0 && profiles.every((item) => item.missing.length === 0);
  process.stdout.write(`${JSON.stringify({
    command: 'doctor',
    ok,
    status: recommended.status,
    tentativeKinds: recommended.tentativeKinds ?? [],
    notes: [...notes],
    profiles,
    tools: [...tools.values()],
  })}\n`);
  if (ok) return 0;
  const unavailable = [...tools.values()].filter((item) => !available(item));
  if (unavailable.length > 0) {
    warn(`Недоступны инструменты — ${unavailable.map((item) => `${item.id} (${item.state})`).join(', ')}`);
  } else {
    warn('Готовность не подтверждена. Подробности в поле notes');
  }
  return 1;
}

function installTool(id, yes) {
  let result;
  try {
    result = install(id, yes);
  } catch {
    // Only built-in catalog text is shown, the original message may contain private paths
    const { group, hint: note, install: command = null } = catalog[id];
    const hint = [
      note,
      command
        ? `Проверьте, что ${command[0]} доступен в PATH как native исполняемый файл, или выполните команду вручную ${JSON.stringify(command)}`
        : 'Установите или исправьте инструмент вручную',
      `Затем откройте новый терминал и выполните node scripts/tools.mjs doctor ${group}`,
    ].filter(Boolean).join('. ');
    emit({ ok: false, error: 'install', id, hint, command });
    warn(`Не удалось выполнить установку ${id}. ${hint}`);
    return 1;
  }
  emit({ ok: true, ...result });
  if (result.state === 'planned') warn('Ничего не установлено. Для установки повторите команду с --yes');
  return 0;
}

function recommendProfile() {
  let result;
  try {
    result = recommend(process.cwd());
  } catch {
    // The original message may contain private paths
    return fail(1, 'recommend', RECOMMEND_FAILED);
  }
  emit({ ok: true, command: 'recommend', ...result });
  return 0;
}

function parse(args) {
  const [command, target, ...rest] = args;
  if (command === 'onboard') return rest.length || (target !== undefined && (!target || target.startsWith('-'))) ? null : () => onboard(args.slice(1));
  if (command === 'recommend') return args.length === 1 ? recommendProfile : null;
  if (command === 'doctor' && (target === 'profile' || target === 'draft')) {
    const [value, flag, provider] = rest;
    if (!value || value.startsWith('-')) return null;
    const doctor = target === 'profile' ? doctorProfile : doctorDraft;
    if (rest.length === 1) return () => doctor(value);
    if (rest.length === 3 && flag === '--provider' && PROVIDERS.includes(provider)) {
      return () => doctor(value, provider);
    }
    return null;
  }
  if (command === 'doctor' && target === 'game') return rest.length === 0 ? doctorGame : null;
  if (command === 'doctor' && GROUPS.includes(target) && rest.length === 0) {
    return () => doctorGroup(target);
  }
  if (command === 'install' && target !== undefined && Object.hasOwn(catalog, target)) {
    if (rest.length === 0) return () => installTool(target, false);
    if (rest.length === 1 && rest[0] === '--yes') return () => installTool(target, true);
  }
  return null;
}

export function main(args) {
  const run = parse(args);
  if (!run) return fail(2, 'usage', USAGE);
  try {
    return run();
  } catch {
    return fail(1, 'internal', 'Не удалось проверить инструменты. Проверьте профиль и модули в scripts');
  }
}

function invokedDirectly() {
  if (!process.argv[1]) return false;
  try {
    return realpathSync.native(process.argv[1]) === realpathSync.native(fileURLToPath(import.meta.url));
  } catch {
    return false;
  }
}

if (invokedDirectly()) process.exitCode = main(process.argv.slice(2));
